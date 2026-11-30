use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::ptr;
use std::time::{Duration, Instant};

use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::core::Interface;
use windows_core::GUID;

use super::types::{
    AAC_LC_48KHZ_STEREO_ASC, AUDIO_CHANNELS, AUDIO_SAMPLE_RATE, CapturedAudioChunk,
    CapturedVideoFrame, EncodedAudioPacket, EncodedVideoCodec, EncodedVideoPacket, HNS_PER_SEC,
};

pub fn quality_to_bitrate_and_qp(
    quality: &str,
    cbr: bool,
    width: u32,
    height: u32,
    fps: u32,
) -> (u32, u32) {
    if cbr {
        let kbps = quality.parse::<u32>().unwrap_or(15_000).clamp(100, 500_000);
        return (kbps * 1000, 70);
    }

    let (base_bitrate, quality_value) = match quality {
        "high" => (10_000_000u32, 75u32),
        "very_high" => (16_000_000, 85),
        "ultra" => (24_000_000, 95),
        _ => (6_000_000, 60),
    };
    let reference_pixels = 1920.0 * 1080.0;
    let pixels = width.max(1) as f64 * height.max(1) as f64;
    let fps_scale = fps.max(1) as f64 / 60.0;
    let scaled = base_bitrate as f64 * (pixels / reference_pixels) * fps_scale;
    (
        (scaled.round() as u32).clamp(500_000, 200_000_000),
        quality_value,
    )
}

pub fn split_annexb_nalus(data: &[u8]) -> Vec<&[u8]> {
    fn start_code_at(data: &[u8], pos: usize) -> Option<usize> {
        if pos + 4 <= data.len() && data[pos..pos + 4] == [0, 0, 0, 1] {
            Some(4)
        } else if pos + 3 <= data.len() && data[pos..pos + 3] == [0, 0, 1] {
            Some(3)
        } else {
            None
        }
    }

    let mut starts = Vec::new();
    let mut i = 0usize;
    while i + 3 <= data.len() {
        if let Some(prefix_len) = start_code_at(data, i) {
            starts.push((i, prefix_len));
            i += prefix_len;
        } else {
            i += 1;
        }
    }

    let mut nalus = Vec::new();
    for (index, &(start, prefix_len)) in starts.iter().enumerate() {
        let nalu_start = start + prefix_len;
        let nalu_end = starts.get(index + 1).map_or(data.len(), |(next, _)| *next);
        if nalu_start < nalu_end {
            nalus.push(&data[nalu_start..nalu_end]);
        }
    }
    nalus
}

pub fn extract_h264_sps_pps(annexb: &[u8]) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    let mut sps = None;
    let mut pps = None;
    for nalu in split_annexb_nalus(annexb) {
        match nalu.first().map(|byte| byte & 0x1f) {
            Some(7) if sps.is_none() => sps = Some(nalu.to_vec()),
            Some(8) if pps.is_none() => pps = Some(nalu.to_vec()),
            _ => {}
        }
    }
    (sps, pps)
}

#[allow(clippy::type_complexity)]
pub fn extract_hevc_vps_sps_pps(
    annexb: &[u8],
) -> (Option<Vec<u8>>, Option<Vec<u8>>, Option<Vec<u8>>) {
    let mut vps = None;
    let mut sps = None;
    let mut pps = None;
    for nalu in split_annexb_nalus(annexb) {
        match nalu.first().map(|byte| (byte >> 1) & 0x3f) {
            Some(32) if vps.is_none() => vps = Some(nalu.to_vec()),
            Some(33) if sps.is_none() => sps = Some(nalu.to_vec()),
            Some(34) if pps.is_none() => pps = Some(nalu.to_vec()),
            _ => {}
        }
    }
    (vps, sps, pps)
}

pub fn build_avcc_config(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(sps.len() + pps.len() + 11);
    out.push(1);
    out.extend_from_slice(if sps.len() >= 4 {
        &sps[1..4]
    } else {
        &[0, 0, 0]
    });
    out.push(0xff);
    out.push(0xe1);
    out.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    out.extend_from_slice(sps);
    out.push(1);
    out.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    out.extend_from_slice(pps);
    out
}

pub fn annexb_to_avcc(annexb: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(annexb.len());
    for nalu in split_annexb_nalus(annexb) {
        let Some(&header) = nalu.first() else {
            continue;
        };
        let h264_type = header & 0x1f;
        if matches!(h264_type, 7..=9) {
            continue;
        }
        out.extend_from_slice(&(nalu.len() as u32).to_be_bytes());
        out.extend_from_slice(nalu);
    }
    out
}

fn annexb_startcoded(nalus: &[Option<Vec<u8>>]) -> Vec<u8> {
    let mut out = Vec::new();
    for nalu in nalus.iter().flatten() {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nalu);
    }
    out
}

fn pack_u32_pair(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

fn mf_err(context: &str, err: windows_core::Error) -> String {
    format!("{context}: {:?} (0x{:08x})", err, err.code().0 as u32)
}

/// Calls `IMFActivate::ShutdownObject` if activation succeeded but encoder
/// configuration fails before ownership is transferred to the encoder object.
struct ActivateShutdownGuard {
    activate: IMFActivate,
    armed: bool,
}

impl ActivateShutdownGuard {
    fn new(activate: &IMFActivate) -> Self {
        Self {
            activate: activate.clone(),
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ActivateShutdownGuard {
    fn drop(&mut self) {
        if self.armed {
            unsafe {
                let _ = self.activate.ShutdownObject();
            }
        }
    }
}

struct ComMfGuard {
    com_initialized: bool,
    mf_started: bool,
}

impl ComMfGuard {
    fn new() -> Result<Self, String> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let com_initialized = hr.0 >= 0;
            if hr.0 < 0 && hr != windows_core::HRESULT(0x80010106u32 as i32) {
                return Err(format!("CoInitializeEx failed: 0x{:08x}", hr.0 as u32));
            }
            MFStartup(MF_VERSION, MFSTARTUP_LITE).map_err(|err| {
                if com_initialized {
                    CoUninitialize();
                }
                mf_err("MFStartup failed", err)
            })?;
            Ok(Self {
                com_initialized,
                mf_started: true,
            })
        }
    }
}

impl Drop for ComMfGuard {
    fn drop(&mut self) {
        unsafe {
            if self.mf_started {
                let _ = MFShutdown();
                self.mf_started = false;
            }
            if self.com_initialized {
                CoUninitialize();
                self.com_initialized = false;
            }
        }
    }
}

#[repr(C)]
struct RawVariant {
    vt: u16,
    reserved1: u16,
    reserved2: u16,
    reserved3: u16,
    payload: [u8; 16],
}

impl RawVariant {
    fn u32(value: u32) -> Self {
        let mut variant = Self {
            vt: 19,
            reserved1: 0,
            reserved2: 0,
            reserved3: 0,
            payload: [0; 16],
        };
        variant.payload[..4].copy_from_slice(&value.to_le_bytes());
        variant
    }

    fn bool(value: bool) -> Self {
        let mut variant = Self::u32(0);
        variant.vt = 11;
        variant.payload[..2].copy_from_slice(&(if value { -1i16 } else { 0i16 }).to_le_bytes());
        variant
    }
}

type CodecApiSetValue =
    unsafe extern "system" fn(*mut c_void, *const GUID, *const RawVariant) -> windows_core::HRESULT;

#[repr(C)]
struct RawCodecApiVtable {
    query_interface: usize,
    add_ref: usize,
    release: usize,
    is_supported: usize,
    is_modifiable: usize,
    get_parameter_range: usize,
    get_parameter_values: usize,
    get_default_value: usize,
    get_value: usize,
    set_value: CodecApiSetValue,
}

fn set_codec_api_value(codec_api: &ICodecAPI, key: &GUID, value: &RawVariant) {
    unsafe {
        let this = Interface::as_raw(codec_api);
        if this.is_null() {
            return;
        }
        let vtable = *(this as *const *const RawCodecApiVtable);
        if !vtable.is_null() {
            let _ = ((*vtable).set_value)(this, key, value);
        }
    }
}

fn configure_codec_api(
    transform: &IMFTransform,
    bitrate_bps: u32,
    cbr: bool,
    quality_value: u32,
    fps: u32,
) {
    let Ok(codec_api) = transform.cast::<ICodecAPI>() else {
        return;
    };
    let rate_control = if cbr {
        eAVEncCommonRateControlMode_CBR
    } else {
        eAVEncCommonRateControlMode_Quality
    };
    set_codec_api_value(
        &codec_api,
        &CODECAPI_AVEncCommonRateControlMode,
        &RawVariant::u32(rate_control.0 as u32),
    );
    set_codec_api_value(
        &codec_api,
        &CODECAPI_AVEncCommonMeanBitRate,
        &RawVariant::u32(bitrate_bps),
    );
    set_codec_api_value(
        &codec_api,
        &CODECAPI_AVEncCommonQuality,
        &RawVariant::u32(quality_value.clamp(1, 100)),
    );
    set_codec_api_value(
        &codec_api,
        &CODECAPI_AVEncMPVGOPSize,
        &RawVariant::u32(fps.max(1) * 2),
    );
    set_codec_api_value(
        &codec_api,
        &CODECAPI_AVLowLatencyMode,
        &RawVariant::bool(true),
    );
}

fn video_subtype(codec: EncodedVideoCodec) -> GUID {
    match codec {
        EncodedVideoCodec::H264 => MFVideoFormat_H264,
        EncodedVideoCodec::Hevc => MFVideoFormat_HEVC,
        EncodedVideoCodec::Av1 => MFVideoFormat_AV1,
    }
}

unsafe fn enumerate_video_encoder_mfts(
    codec: EncodedVideoCodec,
    flags: MFT_ENUM_FLAG,
) -> Result<Vec<IMFActivate>, String> {
    unsafe {
        let input_type = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let output_type = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: video_subtype(codec),
        };
        let mut activates: *mut Option<IMFActivate> = ptr::null_mut();
        let mut count = 0u32;
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            Some(&input_type),
            Some(&output_type),
            &mut activates,
            &mut count,
        )
        .map_err(|err| mf_err("MFTEnumEx(video) failed", err))?;

        let mut result = Vec::with_capacity(count as usize);
        for index in 0..count as usize {
            if !activates.is_null() {
                result.push(ptr::read(activates.add(index)));
            }
        }
        if !activates.is_null() {
            CoTaskMemFree(Some(activates as *const c_void));
        }
        Ok(result.into_iter().flatten().collect())
    }
}

unsafe fn enumerate_audio_encoder_mfts() -> Result<Vec<IMFActivate>, String> {
    unsafe {
        let input_type = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Audio,
            guidSubtype: MFAudioFormat_PCM,
        };
        let output_type = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Audio,
            guidSubtype: MFAudioFormat_AAC,
        };
        let mut activates: *mut Option<IMFActivate> = ptr::null_mut();
        let mut count = 0u32;
        MFTEnumEx(
            MFT_CATEGORY_AUDIO_ENCODER,
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input_type),
            Some(&output_type),
            &mut activates,
            &mut count,
        )
        .map_err(|err| mf_err("MFTEnumEx(audio) failed", err))?;

        let mut result = Vec::with_capacity(count as usize);
        for index in 0..count as usize {
            if !activates.is_null() {
                result.push(ptr::read(activates.add(index)));
            }
        }
        if !activates.is_null() {
            CoTaskMemFree(Some(activates as *const c_void));
        }
        Ok(result.into_iter().flatten().collect())
    }
}

fn create_sample(data: &[u8], pts_100ns: i64, duration_100ns: i64) -> Result<IMFSample, String> {
    unsafe {
        let buffer = MFCreateMemoryBuffer(data.len().max(1) as u32)
            .map_err(|err| mf_err("MFCreateMemoryBuffer failed", err))?;
        {
            let mut locked = ptr::null_mut();
            buffer
                .Lock(&mut locked, None, None)
                .map_err(|err| mf_err("IMFMediaBuffer::Lock failed", err))?;
            if !data.is_empty() {
                ptr::copy_nonoverlapping(data.as_ptr(), locked, data.len());
            }
            buffer
                .Unlock()
                .map_err(|err| mf_err("IMFMediaBuffer::Unlock failed", err))?;
        }
        buffer
            .SetCurrentLength(data.len() as u32)
            .map_err(|err| mf_err("IMFMediaBuffer::SetCurrentLength failed", err))?;
        let sample = MFCreateSample().map_err(|err| mf_err("MFCreateSample failed", err))?;
        sample
            .AddBuffer(&buffer)
            .map_err(|err| mf_err("IMFSample::AddBuffer failed", err))?;
        sample
            .SetSampleTime(pts_100ns)
            .map_err(|err| mf_err("IMFSample::SetSampleTime failed", err))?;
        sample
            .SetSampleDuration(duration_100ns.max(0))
            .map_err(|err| mf_err("IMFSample::SetSampleDuration failed", err))?;
        Ok(sample)
    }
}

fn sample_bytes(sample: &IMFSample) -> Result<Vec<u8>, String> {
    unsafe {
        let buffer = sample
            .ConvertToContiguousBuffer()
            .map_err(|err| mf_err("IMFSample::ConvertToContiguousBuffer failed", err))?;
        let len = buffer
            .GetCurrentLength()
            .map_err(|err| mf_err("IMFMediaBuffer::GetCurrentLength failed", err))?
            as usize;
        let mut locked = ptr::null_mut();
        buffer
            .Lock(&mut locked, None, None)
            .map_err(|err| mf_err("output IMFMediaBuffer::Lock failed", err))?;
        let bytes = if len == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(locked, len).to_vec()
        };
        buffer
            .Unlock()
            .map_err(|err| mf_err("output IMFMediaBuffer::Unlock failed", err))?;
        Ok(bytes)
    }
}

fn decode_timestamp_or_pts(encoded_dts: Option<u64>, pts_100ns: i64) -> i64 {
    encoded_dts
        .map(|dts| dts.min(i64::MAX as u64) as i64)
        .unwrap_or(pts_100ns)
}

fn annexb_is_keyframe(codec: EncodedVideoCodec, data: &[u8]) -> bool {
    match codec {
        EncodedVideoCodec::H264 => split_annexb_nalus(data)
            .iter()
            .any(|nalu| nalu.first().is_some_and(|byte| byte & 0x1f == 5)),
        EncodedVideoCodec::Hevc => split_annexb_nalus(data).iter().any(|nalu| {
            nalu.first()
                .is_some_and(|byte| matches!((byte >> 1) & 0x3f, 19..=21))
        }),
        EncodedVideoCodec::Av1 => false,
    }
}

fn extract_sequence_header(codec: EncodedVideoCodec, data: &[u8]) -> Vec<u8> {
    match codec {
        EncodedVideoCodec::H264 => {
            let (sps, pps) = extract_h264_sps_pps(data);
            annexb_startcoded(&[sps, pps])
        }
        EncodedVideoCodec::Hevc => {
            let (vps, sps, pps) = extract_hevc_vps_sps_pps(data);
            annexb_startcoded(&[vps, sps, pps])
        }
        EncodedVideoCodec::Av1 => Vec::new(),
    }
}

fn media_type_blob(media_type: &IMFMediaType, key: &GUID) -> Option<Vec<u8>> {
    unsafe {
        let size = media_type.GetBlobSize(key).ok()? as usize;
        if size == 0 {
            return None;
        }
        let mut blob = vec![0u8; size];
        media_type.GetBlob(key, &mut blob, None).ok()?;
        Some(blob)
    }
}

struct OutputSample {
    sample: IMFSample,
    data: Vec<u8>,
}

struct MftOutputProcessor {
    output_buffer_size: usize,
    provides_samples: bool,
}

impl MftOutputProcessor {
    fn new(transform: &IMFTransform, minimum_size: usize) -> Self {
        let (size, provides) = unsafe {
            transform
                .GetOutputStreamInfo(0)
                .map(|info| {
                    (
                        info.cbSize as usize,
                        info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0,
                    )
                })
                .unwrap_or((0, false))
        };
        Self {
            output_buffer_size: size.max(minimum_size),
            provides_samples: provides,
        }
    }

    fn process(&self, transform: &IMFTransform) -> Result<Option<OutputSample>, String> {
        unsafe {
            loop {
                let input_sample = if self.provides_samples {
                    None
                } else {
                    let buffer = MFCreateMemoryBuffer(self.output_buffer_size as u32)
                        .map_err(|err| mf_err("output MFCreateMemoryBuffer failed", err))?;
                    let sample = MFCreateSample()
                        .map_err(|err| mf_err("output MFCreateSample failed", err))?;
                    sample
                        .AddBuffer(&buffer)
                        .map_err(|err| mf_err("output IMFSample::AddBuffer failed", err))?;
                    Some(sample)
                };
                let mut output = MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(input_sample),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                };
                let mut status = 0u32;
                let result =
                    transform.ProcessOutput(0, std::slice::from_mut(&mut output), &mut status);
                let sample = ManuallyDrop::into_inner(ptr::read(&output.pSample));
                let events = ManuallyDrop::into_inner(ptr::read(&output.pEvents));
                drop(events);

                match result {
                    Ok(()) => {
                        if let Some(sample) = sample {
                            let data = sample_bytes(&sample)?;
                            return Ok(Some(OutputSample { sample, data }));
                        }
                    }
                    Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                    Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        let media_type = transform.GetOutputAvailableType(0, 0).map_err(|err| {
                            mf_err("GetOutputAvailableType after stream change failed", err)
                        })?;
                        transform.SetOutputType(0, &media_type, 0).map_err(|err| {
                            mf_err("SetOutputType after stream change failed", err)
                        })?;
                    }
                    Err(err) => return Err(mf_err("IMFTransform::ProcessOutput failed", err)),
                }
            }
        }
    }
}

struct VideoMft {
    transform: IMFTransform,
    activate: IMFActivate,
    output_processor: MftOutputProcessor,
    is_async: bool,
    input_credits: usize,
    drain_complete: bool,
}

impl VideoMft {
    #[allow(clippy::too_many_arguments)]
    fn activate_and_configure(
        activate: IMFActivate,
        codec: EncodedVideoCodec,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
        cbr: bool,
        quality_value: u32,
        full_range: bool,
    ) -> Result<Self, String> {
        unsafe {
            let transform: IMFTransform = activate
                .ActivateObject()
                .map_err(|err| mf_err("IMFActivate::ActivateObject<IMFTransform> failed", err))?;
            let mut shutdown_guard = ActivateShutdownGuard::new(&activate);

            let mut is_async = false;
            if let Ok(attributes) = transform.GetAttributes() {
                is_async = attributes.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0;
                if is_async {
                    let _ = attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
                }
            }

            configure_codec_api(&transform, bitrate_bps, cbr, quality_value, fps);

            let output_type = MFCreateMediaType()
                .map_err(|err| mf_err("MFCreateMediaType(output) failed", err))?;
            output_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|err| mf_err("video output SetGUID(major) failed", err))?;
            output_type
                .SetGUID(&MF_MT_SUBTYPE, &video_subtype(codec))
                .map_err(|err| mf_err("video output SetGUID(subtype) failed", err))?;
            output_type
                .SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps)
                .map_err(|err| mf_err("video output MF_MT_AVG_BITRATE failed", err))?;
            output_type
                .SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))
                .map_err(|err| mf_err("video output MF_MT_FRAME_SIZE failed", err))?;
            output_type
                .SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))
                .map_err(|err| mf_err("video output MF_MT_FRAME_RATE failed", err))?;
            output_type
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(|err| mf_err("video output MF_MT_INTERLACE_MODE failed", err))?;
            output_type
                .SetUINT32(
                    &MF_MT_VIDEO_NOMINAL_RANGE,
                    if full_range {
                        MFNominalRange_0_255.0
                    } else {
                        MFNominalRange_16_235.0
                    } as u32,
                )
                .map_err(|err| mf_err("video output MF_MT_VIDEO_NOMINAL_RANGE failed", err))?;
            match codec {
                EncodedVideoCodec::H264 => {
                    let _ = output_type
                        .SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32);
                }
                EncodedVideoCodec::Hevc => {
                    let _ = output_type
                        .SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH265VProfile_Main_420_8.0 as u32);
                }
                EncodedVideoCodec::Av1 => {}
            }

            transform
                .SetOutputType(0, &output_type, 0)
                .map_err(|err| mf_err("video SetOutputType failed", err))?;

            let input_type = MFCreateMediaType()
                .map_err(|err| mf_err("MFCreateMediaType(input) failed", err))?;
            input_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|err| mf_err("video input SetGUID(major) failed", err))?;
            input_type
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
                .map_err(|err| mf_err("video input SetGUID(subtype) failed", err))?;
            input_type
                .SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))
                .map_err(|err| mf_err("video input MF_MT_FRAME_SIZE failed", err))?;
            input_type
                .SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))
                .map_err(|err| mf_err("video input MF_MT_FRAME_RATE failed", err))?;
            input_type
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(|err| mf_err("video input MF_MT_INTERLACE_MODE failed", err))?;
            transform
                .SetInputType(0, &input_type, 0)
                .map_err(|err| mf_err("video SetInputType failed", err))?;

            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(|err| mf_err("MFT_MESSAGE_NOTIFY_BEGIN_STREAMING failed", err))?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(|err| mf_err("MFT_MESSAGE_NOTIFY_START_OF_STREAM failed", err))?;

            let minimum_size = (width as usize * height as usize).max(65_536);
            shutdown_guard.disarm();
            Ok(Self {
                output_processor: MftOutputProcessor::new(&transform, minimum_size),
                transform,
                activate,
                is_async,
                input_credits: 0,
                drain_complete: false,
            })
        }
    }

    fn pump_async_events(&mut self) -> Result<Vec<OutputSample>, String> {
        let mut outputs = Vec::new();
        if !self.is_async {
            return Ok(outputs);
        }
        unsafe {
            let Ok(events) = self.transform.cast::<IMFMediaEventGenerator>() else {
                return Ok(outputs);
            };
            loop {
                let event = match events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                    Ok(event) => event,
                    Err(err) if err.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                    Err(err) => return Err(mf_err("IMFMediaEventGenerator::GetEvent failed", err)),
                };
                let event_type = event.GetType().unwrap_or(0);
                if event_type == METransformNeedInput.0 as u32 {
                    self.input_credits = self.input_credits.saturating_add(1);
                } else if event_type == METransformHaveOutput.0 as u32 {
                    if let Some(output) = self.output_processor.process(&self.transform)? {
                        outputs.push(output);
                    }
                } else if event_type == METransformDrainComplete.0 as u32 {
                    self.drain_complete = true;
                }
            }
        }
        Ok(outputs)
    }

    fn wait_for_input_credit(&mut self) -> Result<Vec<OutputSample>, String> {
        let mut outputs = Vec::new();
        let deadline = Instant::now() + Duration::from_millis(1500);
        while self.input_credits == 0 {
            outputs.extend(self.pump_async_events()?);
            if self.input_credits != 0 {
                break;
            }
            if Instant::now() >= deadline {
                return Err(
                    "timed out waiting for the asynchronous video encoder to request input"
                        .to_string(),
                );
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(outputs)
    }

    fn encode_sample(&mut self, sample: IMFSample) -> Result<Vec<OutputSample>, String> {
        unsafe {
            if self.is_async {
                let mut outputs = self.wait_for_input_credit()?;
                self.input_credits = self.input_credits.saturating_sub(1);
                self.transform
                    .ProcessInput(0, &sample, 0)
                    .map_err(|err| mf_err("async video ProcessInput failed", err))?;
                outputs.extend(self.pump_async_events()?);
                Ok(outputs)
            } else {
                let mut outputs = Vec::new();
                let mut input_result = self.transform.ProcessInput(0, &sample, 0);
                if let Err(err) = &input_result
                    && err.code() == MF_E_NOTACCEPTING
                {
                    while let Some(output) = self.output_processor.process(&self.transform)? {
                        outputs.push(output);
                    }
                    input_result = self.transform.ProcessInput(0, &sample, 0);
                }
                input_result.map_err(|err| mf_err("video ProcessInput failed", err))?;
                while let Some(output) = self.output_processor.process(&self.transform)? {
                    outputs.push(output);
                }
                Ok(outputs)
            }
        }
    }

    fn drain(&mut self) -> Result<Vec<OutputSample>, String> {
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)
                .map_err(|err| mf_err("video MFT_MESSAGE_COMMAND_DRAIN failed", err))?;
            let mut outputs = Vec::new();
            if self.is_async {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !self.drain_complete {
                    outputs.extend(self.pump_async_events()?);
                    if self.drain_complete {
                        break;
                    }
                    if Instant::now() >= deadline {
                        return Err("timed out draining the asynchronous video encoder".to_string());
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                outputs.extend(self.pump_async_events()?);
            } else {
                while let Some(output) = self.output_processor.process(&self.transform)? {
                    outputs.push(output);
                }
            }
            Ok(outputs)
        }
    }

    fn output_sequence_header(&self) -> Vec<u8> {
        unsafe {
            self.transform
                .GetOutputCurrentType(0)
                .ok()
                .and_then(|media_type| media_type_blob(&media_type, &MF_MT_MPEG_SEQUENCE_HEADER))
                .unwrap_or_default()
        }
    }

    fn shutdown(&mut self) {
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.activate.ShutdownObject();
        }
    }
}

impl Drop for VideoMft {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub struct VideoEncoder {
    codec: EncodedVideoCodec,
    sequence_header: Vec<u8>,
    mft: VideoMft,
    finished: bool,
    _guard: ComMfGuard,
}

impl VideoEncoder {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        codec: EncodedVideoCodec,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
        cbr: bool,
        quality_value: u32,
        prefer_gpu: bool,
        full_range: bool,
        allow_cross_codec_fallback: bool,
    ) -> Result<Self, String> {
        if width == 0 || height == 0 || fps == 0 {
            return Err("video width, height, and fps must be non-zero".to_string());
        }
        let guard = ComMfGuard::new()?;
        let mut errors = Vec::new();

        unsafe {
            let mut attempts: Vec<(EncodedVideoCodec, MFT_ENUM_FLAG, &str)> = Vec::new();
            if prefer_gpu {
                attempts.push((
                    codec,
                    MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                    "hardware",
                ));
                if allow_cross_codec_fallback && codec != EncodedVideoCodec::H264 {
                    attempts.push((
                        EncodedVideoCodec::H264,
                        MFT_ENUM_FLAG_HARDWARE
                            | MFT_ENUM_FLAG_ASYNCMFT
                            | MFT_ENUM_FLAG_SORTANDFILTER,
                        "hardware H.264 fallback",
                    ));
                }
            }
            attempts.push((
                codec,
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                if prefer_gpu {
                    "software same-codec fallback"
                } else {
                    "software"
                },
            ));
            if allow_cross_codec_fallback && codec != EncodedVideoCodec::H264 {
                attempts.push((
                    EncodedVideoCodec::H264,
                    MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                    "software H.264 fallback",
                ));
            }

            let mut selected = None;
            for (attempt_codec, flags, label) in attempts {
                match enumerate_video_encoder_mfts(attempt_codec, flags) {
                    Ok(activates) => {
                        for activate in activates {
                            match VideoMft::activate_and_configure(
                                activate,
                                attempt_codec,
                                width,
                                height,
                                fps,
                                bitrate_bps,
                                cbr,
                                quality_value,
                                full_range,
                            ) {
                                Ok(mft) => {
                                    selected = Some((attempt_codec, mft));
                                    break;
                                }
                                Err(err) => {
                                    errors.push(format!("{label} encoder candidate: {err}"))
                                }
                            }
                        }
                    }
                    Err(err) => errors.push(format!("{label} encoder enumeration: {err}")),
                }
                if selected.is_some() {
                    break;
                }
            }

            let Some((actual_codec, mft)) = selected else {
                return Err(format!(
                    "no usable Media Foundation video encoder found ({})",
                    errors.join("; ")
                ));
            };
            let sequence_header = mft.output_sequence_header();
            Ok(Self {
                codec: actual_codec,
                sequence_header,
                mft,
                finished: false,
                _guard: guard,
            })
        }
    }

    pub fn codec(&self) -> EncodedVideoCodec {
        self.codec
    }

    pub fn sequence_header(&self) -> &[u8] {
        &self.sequence_header
    }

    fn packet_from_output(&mut self, output: OutputSample) -> Result<EncodedVideoPacket, String> {
        unsafe {
            let pts = output.sample.GetSampleTime().unwrap_or(0);
            let duration = output.sample.GetSampleDuration().unwrap_or(0);
            // Low-latency mode asks hardware encoders not to reorder frames, but
            // CodecAPI settings are hints and are not reliable enough to assume
            // PTS == DTS. Preserve a real decode timestamp whenever the MFT emits
            // one; only then fall back to the presentation timestamp.
            let dts = decode_timestamp_or_pts(
                output
                    .sample
                    .GetUINT64(&MFSampleExtension_DecodeTimestamp)
                    .ok(),
                pts,
            );
            let mut keyframe = output
                .sample
                .GetUINT32(&MFSampleExtension_CleanPoint)
                .map(|value| value != 0)
                .unwrap_or(false);
            if !keyframe {
                keyframe = annexb_is_keyframe(self.codec, &output.data);
            }
            if keyframe {
                let extracted = extract_sequence_header(self.codec, &output.data);
                if !extracted.is_empty() {
                    self.sequence_header = extracted;
                } else if self.sequence_header.is_empty() {
                    self.sequence_header = self.mft.output_sequence_header();
                }
            }
            Ok(EncodedVideoPacket {
                codec: self.codec,
                pts_100ns: pts,
                dts_100ns: dts,
                duration_100ns: duration,
                is_keyframe: keyframe,
                data: output.data,
            })
        }
    }

    pub fn encode(
        &mut self,
        frame: &CapturedVideoFrame,
    ) -> Result<Vec<EncodedVideoPacket>, String> {
        if self.finished {
            return Err("cannot encode video after finish".to_string());
        }
        let expected_len = frame.width as usize * frame.height as usize * 3 / 2;
        if frame.nv12.len() != expected_len {
            return Err(format!(
                "invalid NV12 frame size: got {} bytes, expected {expected_len}",
                frame.nv12.len()
            ));
        }
        let sample = create_sample(&frame.nv12, frame.pts_100ns, frame.duration_100ns)?;
        let outputs = self.mft.encode_sample(sample)?;
        let mut packets = Vec::new();
        for output in outputs {
            packets.push(self.packet_from_output(output)?);
        }
        Ok(packets)
    }

    pub fn finish(&mut self) -> Result<Vec<EncodedVideoPacket>, String> {
        if self.finished {
            return Ok(Vec::new());
        }
        self.finished = true;
        let outputs = self.mft.drain()?;
        let mut packets = Vec::new();
        for output in outputs {
            packets.push(self.packet_from_output(output)?);
        }
        Ok(packets)
    }
}

pub struct AudioEncoder {
    track_index: usize,
    transform: IMFTransform,
    activate: IMFActivate,
    output_processor: MftOutputProcessor,
    audio_specific_config: Vec<u8>,
    buffered_samples: Vec<i16>,
    base_pts_100ns: Option<i64>,
    input_frames_received: u64,
    input_frames_fed: u64,
    finished: bool,
    _guard: ComMfGuard,
}

impl AudioEncoder {
    pub fn new(track_index: usize, bitrate_bps: u32) -> Result<Self, String> {
        let guard = ComMfGuard::new()?;
        unsafe {
            let activates = enumerate_audio_encoder_mfts()?;
            let mut errors = Vec::new();
            for activate in activates {
                match Self::activate_and_configure(activate, bitrate_bps) {
                    Ok((transform, activate, audio_specific_config)) => {
                        return Ok(Self {
                            track_index,
                            output_processor: MftOutputProcessor::new(&transform, 16_384),
                            transform,
                            activate,
                            audio_specific_config,
                            buffered_samples: Vec::new(),
                            base_pts_100ns: None,
                            input_frames_received: 0,
                            input_frames_fed: 0,
                            finished: false,
                            _guard: guard,
                        });
                    }
                    Err(err) => errors.push(err),
                }
            }
            Err(format!(
                "no usable Media Foundation AAC encoder found ({})",
                if errors.is_empty() {
                    "no candidates".to_string()
                } else {
                    errors.join("; ")
                }
            ))
        }
    }

    fn activate_and_configure(
        activate: IMFActivate,
        bitrate_bps: u32,
    ) -> Result<(IMFTransform, IMFActivate, Vec<u8>), String> {
        unsafe {
            let transform: IMFTransform = activate
                .ActivateObject()
                .map_err(|err| mf_err("audio IMFActivate::ActivateObject failed", err))?;
            let mut shutdown_guard = ActivateShutdownGuard::new(&activate);

            let input_type = MFCreateMediaType()
                .map_err(|err| mf_err("audio MFCreateMediaType(input) failed", err))?;
            input_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .map_err(|err| mf_err("audio input SetGUID(major) failed", err))?;
            input_type
                .SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)
                .map_err(|err| mf_err("audio input SetGUID(subtype) failed", err))?;
            input_type
                .SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_SAMPLE_RATE)
                .map_err(|err| mf_err("audio input sample rate failed", err))?;
            input_type
                .SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, AUDIO_CHANNELS as u32)
                .map_err(|err| mf_err("audio input channels failed", err))?;
            input_type
                .SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)
                .map_err(|err| mf_err("audio input bits per sample failed", err))?;
            input_type
                .SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)
                .map_err(|err| mf_err("audio input block alignment failed", err))?;
            input_type
                .SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, AUDIO_SAMPLE_RATE * 4)
                .map_err(|err| mf_err("audio input average bytes/sec failed", err))?;

            let valid_byte_rates = [12_000u32, 16_000, 20_000, 24_000];
            let requested = bitrate_bps / 8;
            let byte_rate = *valid_byte_rates
                .iter()
                .min_by_key(|rate| rate.abs_diff(requested))
                .unwrap_or(&16_000);
            let output_type = MFCreateMediaType()
                .map_err(|err| mf_err("audio MFCreateMediaType(output) failed", err))?;
            output_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .map_err(|err| mf_err("audio output SetGUID(major) failed", err))?;
            output_type
                .SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)
                .map_err(|err| mf_err("audio output SetGUID(subtype) failed", err))?;
            output_type
                .SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_SAMPLE_RATE)
                .map_err(|err| mf_err("audio output sample rate failed", err))?;
            output_type
                .SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, AUDIO_CHANNELS as u32)
                .map_err(|err| mf_err("audio output channels failed", err))?;
            output_type
                .SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)
                .map_err(|err| mf_err("audio output bits per sample failed", err))?;
            output_type
                .SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)
                .map_err(|err| mf_err("audio output AAC payload type failed", err))?;
            output_type
                .SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)
                .map_err(|err| mf_err("audio output AAC profile level failed", err))?;
            output_type
                .SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, byte_rate)
                .map_err(|err| mf_err("audio output average bytes/sec failed", err))?;
            let _ = output_type.SetUINT32(&MF_MT_AVG_BITRATE, byte_rate * 8);

            transform
                .SetInputType(0, &input_type, 0)
                .map_err(|err| mf_err("audio SetInputType failed", err))?;
            transform
                .SetOutputType(0, &output_type, 0)
                .map_err(|err| mf_err("audio SetOutputType failed", err))?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(|err| mf_err("audio MFT_MESSAGE_NOTIFY_BEGIN_STREAMING failed", err))?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(|err| mf_err("audio MFT_MESSAGE_NOTIFY_START_OF_STREAM failed", err))?;

            let audio_specific_config = transform
                .GetOutputCurrentType(0)
                .ok()
                .and_then(|media_type| media_type_blob(&media_type, &MF_MT_USER_DATA))
                .and_then(|blob| {
                    if blob.len() >= 14 {
                        Some(vec![blob[12], blob[13]])
                    } else if blob.len() >= 2 {
                        Some(blob[blob.len() - 2..].to_vec())
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| AAC_LC_48KHZ_STEREO_ASC.to_vec());
            shutdown_guard.disarm();
            Ok((transform, activate, audio_specific_config))
        }
    }

    pub fn audio_specific_config(&self) -> Vec<u8> {
        self.audio_specific_config.clone()
    }

    fn packet_from_output(&self, output: OutputSample) -> Result<EncodedAudioPacket, String> {
        unsafe {
            Ok(EncodedAudioPacket {
                track_index: self.track_index,
                pts_100ns: output.sample.GetSampleTime().unwrap_or(0),
                duration_100ns: output.sample.GetSampleDuration().unwrap_or(0),
                data: output.data,
            })
        }
    }

    fn pcm_pts(base_pts: i64, frame_index: u64) -> i64 {
        base_pts + (frame_index * 1024 * HNS_PER_SEC as u64 / AUDIO_SAMPLE_RATE as u64) as i64
    }

    fn feed_pcm_frame(
        &mut self,
        samples: &[i16],
        pts_100ns: i64,
    ) -> Result<Vec<EncodedAudioPacket>, String> {
        let bytes =
            unsafe { std::slice::from_raw_parts(samples.as_ptr() as *const u8, samples.len() * 2) };
        let next_pts = Self::pcm_pts(pts_100ns, 1) - pts_100ns;
        let sample = create_sample(bytes, pts_100ns, next_pts.max(1))?;
        let mut packets = Vec::new();
        unsafe {
            let mut input_result = self.transform.ProcessInput(0, &sample, 0);
            if let Err(err) = &input_result
                && err.code() == MF_E_NOTACCEPTING
            {
                while let Some(output) = self.output_processor.process(&self.transform)? {
                    packets.push(self.packet_from_output(output)?);
                }
                input_result = self.transform.ProcessInput(0, &sample, 0);
            }
            input_result.map_err(|err| mf_err("audio ProcessInput failed", err))?;
        }
        while let Some(output) = self.output_processor.process(&self.transform)? {
            packets.push(self.packet_from_output(output)?);
        }
        Ok(packets)
    }

    pub fn encode(
        &mut self,
        chunk: &CapturedAudioChunk,
    ) -> Result<Vec<EncodedAudioPacket>, String> {
        if self.finished {
            return Err("cannot encode audio after finish".to_string());
        }
        if chunk.track_index != self.track_index {
            return Ok(Vec::new());
        }
        if !chunk.samples.len().is_multiple_of(2) {
            return Err("PCM audio chunk has an odd number of interleaved i16 samples".to_string());
        }
        if chunk.samples.is_empty() {
            return Ok(Vec::new());
        }
        if self.base_pts_100ns.is_none() {
            self.base_pts_100ns = Some(chunk.pts_100ns);
        }
        self.input_frames_received = self
            .input_frames_received
            .saturating_add((chunk.samples.len() / 2) as u64);
        self.buffered_samples.extend_from_slice(&chunk.samples);

        let mut packets = Vec::new();
        while self.buffered_samples.len() >= 2048 {
            let frame: Vec<i16> = self.buffered_samples.drain(..2048).collect();
            let pts = Self::pcm_pts(
                self.base_pts_100ns.unwrap_or(chunk.pts_100ns),
                self.input_frames_fed,
            );
            self.input_frames_fed += 1;
            packets.extend(self.feed_pcm_frame(&frame, pts)?);
        }
        Ok(packets)
    }

    pub fn finish(&mut self) -> Result<Vec<EncodedAudioPacket>, String> {
        if self.finished {
            return Ok(Vec::new());
        }
        self.finished = true;
        let mut packets = Vec::new();
        if !self.buffered_samples.is_empty() {
            let mut frame = std::mem::take(&mut self.buffered_samples);
            frame.resize(2048, 0);
            let pts = Self::pcm_pts(self.base_pts_100ns.unwrap_or(0), self.input_frames_fed);
            self.input_frames_fed += 1;
            packets.extend(self.feed_pcm_frame(&frame, pts)?);
        }
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)
                .map_err(|err| mf_err("audio MFT_MESSAGE_COMMAND_DRAIN failed", err))?;
        }
        while let Some(output) = self.output_processor.process(&self.transform)? {
            packets.push(self.packet_from_output(output)?);
        }
        Ok(packets)
    }
}

impl Drop for AudioEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.activate.ShutdownObject();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitrate_presets_scale_with_resolution_and_fps() {
        let (medium, q) = quality_to_bitrate_and_qp("medium", false, 1920, 1080, 60);
        assert_eq!(medium, 6_000_000);
        assert_eq!(q, 60);
        let (high_4k, q) = quality_to_bitrate_and_qp("high", false, 3840, 2160, 60);
        assert_eq!(high_4k, 40_000_000);
        assert_eq!(q, 75);
        let (cbr, q) = quality_to_bitrate_and_qp("2500", true, 1920, 1080, 60);
        assert_eq!(cbr, 2_500_000);
        assert_eq!(q, 70);
    }

    #[test]
    fn decode_timestamp_uses_real_dts_and_pts_only_as_fallback() {
        assert_eq!(decode_timestamp_or_pts(Some(900), 1_000), 900);
        assert_eq!(decode_timestamp_or_pts(None, 1_000), 1_000);
        assert_eq!(decode_timestamp_or_pts(Some(u64::MAX), 1_000), i64::MAX);
    }

    #[test]
    fn annexb_splitter_handles_three_and_four_byte_start_codes() {
        let data = [0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 4];
        let nalus = split_annexb_nalus(&data);
        assert_eq!(nalus.len(), 3);
        assert_eq!(nalus[0], &[0x67, 1, 2]);
        assert_eq!(nalus[1], &[0x68, 3]);
        assert_eq!(nalus[2], &[0x65, 4]);
    }

    #[test]
    fn h264_extraction_and_avcc_conversion() {
        let data = [
            0, 0, 0, 1, 0x67, 100, 0, 31, 0, 0, 1, 0x68, 0xee, 0, 0, 1, 0x65, 9, 0, 0, 1, 0x41, 7,
        ];
        let (sps, pps) = extract_h264_sps_pps(&data);
        assert_eq!(sps.as_deref(), Some(&[0x67, 100, 0, 31][..]));
        assert_eq!(pps.as_deref(), Some(&[0x68, 0xee][..]));
        let config = build_avcc_config(sps.as_deref().unwrap(), pps.as_deref().unwrap());
        assert_eq!(&config[..5], &[1, 100, 0, 31, 0xff]);
        let avcc = annexb_to_avcc(&data);
        assert_eq!(avcc, [0, 0, 0, 2, 0x65, 9, 0, 0, 0, 2, 0x41, 7]);
    }

    #[test]
    fn hevc_parameter_sets_are_extracted() {
        let data = [
            0, 0, 0, 1, 0x40, 1, 0, 0, 0, 1, 0x42, 1, 0, 0, 0, 1, 0x44, 1, 0, 0, 0, 1, 0x26, 1,
        ];
        let (vps, sps, pps) = extract_hevc_vps_sps_pps(&data);
        assert_eq!(vps.as_deref(), Some(&[0x40, 1][..]));
        assert_eq!(sps.as_deref(), Some(&[0x42, 1][..]));
        assert_eq!(pps.as_deref(), Some(&[0x44, 1][..]));
    }
}
