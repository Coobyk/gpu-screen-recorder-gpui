use std::fs::File;
use std::io::{BufWriter, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::PCWSTR;

use super::encoder::{
    annexb_to_avcc, build_avcc_config, extract_h264_sps_pps, extract_hevc_vps_sps_pps,
    split_annexb_nalus,
};
use super::types::{
    AAC_LC_48KHZ_STEREO_ASC, EncodedAudioPacket, EncodedVideoCodec, EncodedVideoPacket,
    StreamConfig,
};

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
                format!("MFStartup failed: {err:?}")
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
            }
            if self.com_initialized {
                CoUninitialize();
            }
        }
    }
}

fn pack_u32_pair(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

fn mf_err(context: &str, err: windows_core::Error) -> String {
    format!("{context}: {:?} (0x{:08x})", err, err.code().0 as u32)
}

fn video_subtype(codec: EncodedVideoCodec) -> windows_core::GUID {
    match codec {
        EncodedVideoCodec::H264 => MFVideoFormat_H264,
        EncodedVideoCodec::Hevc => MFVideoFormat_HEVC,
        EncodedVideoCodec::Av1 => MFVideoFormat_AV1,
    }
}

fn aac_user_data(audio_specific_config: &[u8]) -> Vec<u8> {
    let asc = if audio_specific_config.len() >= 2 {
        &audio_specific_config[..2]
    } else {
        &AAC_LC_48KHZ_STEREO_ASC[..]
    };
    let mut out = vec![0, 0, 0x29, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    out.extend_from_slice(&asc[..2]);
    out
}

fn create_mf_sample(
    data: &[u8],
    pts: i64,
    dts: Option<i64>,
    duration: i64,
    keyframe: bool,
) -> Result<IMFSample, String> {
    unsafe {
        let buffer = MFCreateMemoryBuffer(data.len().max(1) as u32)
            .map_err(|err| mf_err("MFCreateMemoryBuffer failed", err))?;
        let mut locked = std::ptr::null_mut();
        buffer
            .Lock(&mut locked, None, None)
            .map_err(|err| mf_err("IMFMediaBuffer::Lock failed", err))?;
        if !data.is_empty() {
            std::ptr::copy_nonoverlapping(data.as_ptr(), locked, data.len());
        }
        buffer
            .Unlock()
            .map_err(|err| mf_err("IMFMediaBuffer::Unlock failed", err))?;
        buffer
            .SetCurrentLength(data.len() as u32)
            .map_err(|err| mf_err("IMFMediaBuffer::SetCurrentLength failed", err))?;
        let sample = MFCreateSample().map_err(|err| mf_err("MFCreateSample failed", err))?;
        sample
            .AddBuffer(&buffer)
            .map_err(|err| mf_err("IMFSample::AddBuffer failed", err))?;
        sample
            .SetSampleTime(pts)
            .map_err(|err| mf_err("IMFSample::SetSampleTime failed", err))?;
        sample
            .SetSampleDuration(duration.max(1))
            .map_err(|err| mf_err("IMFSample::SetSampleDuration failed", err))?;
        if let Some(dts) = dts {
            sample
                .SetUINT64(&MFSampleExtension_DecodeTimestamp, dts.max(0) as u64)
                .map_err(|err| mf_err("IMFSample::SetUINT64(DecodeTimestamp) failed", err))?;
        }
        if keyframe {
            let _ = sample.SetUINT32(&MFSampleExtension_CleanPoint, 1);
        }
        Ok(sample)
    }
}

struct Mp4Muxer {
    writer: IMFSinkWriter,
    video_stream: u32,
    audio_streams: Vec<u32>,
    last_audio_pts: Vec<i64>,
    finalized: bool,
    _guard: ComMfGuard,
}

impl Mp4Muxer {
    fn create(path: &Path, config: &StreamConfig) -> Result<Self, String> {
        unsafe {
            let guard = ComMfGuard::new()?;
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            let writer = MFCreateSinkWriterFromURL(PCWSTR::from_raw(wide.as_ptr()), None, None)
                .map_err(|err| mf_err("MFCreateSinkWriterFromURL failed", err))?;

            let video_type = MFCreateMediaType()
                .map_err(|err| mf_err("MP4 video MFCreateMediaType failed", err))?;
            video_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|err| mf_err("MP4 video major type failed", err))?;
            video_type
                .SetGUID(&MF_MT_SUBTYPE, &video_subtype(config.video_codec))
                .map_err(|err| mf_err("MP4 video subtype failed", err))?;
            video_type
                .SetUINT32(&MF_MT_AVG_BITRATE, config.bitrate_bps)
                .map_err(|err| mf_err("MP4 video bitrate failed", err))?;
            video_type
                .SetUINT64(
                    &MF_MT_FRAME_SIZE,
                    pack_u32_pair(config.width, config.height),
                )
                .map_err(|err| mf_err("MP4 video frame size failed", err))?;
            video_type
                .SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(config.fps, 1))
                .map_err(|err| mf_err("MP4 video frame rate failed", err))?;
            video_type
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(|err| mf_err("MP4 video interlace mode failed", err))?;
            if !config.video_sequence_header.is_empty() {
                video_type
                    .SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &config.video_sequence_header)
                    .map_err(|err| mf_err("MP4 video sequence header failed", err))?;
            }
            let video_stream = writer
                .AddStream(&video_type)
                .map_err(|err| mf_err("MP4 AddStream(video) failed", err))?;
            writer
                .SetInputMediaType(video_stream, &video_type, None)
                .map_err(|err| mf_err("MP4 SetInputMediaType(video) failed", err))?;

            let mut audio_streams = Vec::new();
            for _ in 0..config.audio_track_count {
                let audio_type = MFCreateMediaType()
                    .map_err(|err| mf_err("MP4 audio MFCreateMediaType failed", err))?;
                audio_type
                    .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                    .map_err(|err| mf_err("MP4 audio major type failed", err))?;
                audio_type
                    .SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)
                    .map_err(|err| mf_err("MP4 audio subtype failed", err))?;
                audio_type
                    .SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, config.audio_sample_rate)
                    .map_err(|err| mf_err("MP4 audio sample rate failed", err))?;
                audio_type
                    .SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, config.audio_channels as u32)
                    .map_err(|err| mf_err("MP4 audio channels failed", err))?;
                audio_type
                    .SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)
                    .map_err(|err| mf_err("MP4 audio bit depth failed", err))?;
                audio_type
                    .SetUINT32(
                        &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
                        config.audio_bitrate_bps / 8,
                    )
                    .map_err(|err| mf_err("MP4 audio byte rate failed", err))?;
                audio_type
                    .SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)
                    .map_err(|err| mf_err("MP4 AAC payload type failed", err))?;
                audio_type
                    .SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)
                    .map_err(|err| mf_err("MP4 AAC profile level failed", err))?;
                audio_type
                    .SetBlob(
                        &MF_MT_USER_DATA,
                        &aac_user_data(&config.audio_specific_config),
                    )
                    .map_err(|err| mf_err("MP4 AAC user data failed", err))?;
                let stream = writer
                    .AddStream(&audio_type)
                    .map_err(|err| mf_err("MP4 AddStream(audio) failed", err))?;
                writer
                    .SetInputMediaType(stream, &audio_type, None)
                    .map_err(|err| mf_err("MP4 SetInputMediaType(audio) failed", err))?;
                audio_streams.push(stream);
            }
            writer
                .BeginWriting()
                .map_err(|err| mf_err("MP4 BeginWriting failed", err))?;
            Ok(Self {
                writer,
                video_stream,
                last_audio_pts: vec![i64::MIN; audio_streams.len()],
                audio_streams,
                finalized: false,
                _guard: guard,
            })
        }
    }

    fn write_video(&mut self, pkt: &EncodedVideoPacket) -> Result<(), String> {
        // Encoded video packets arrive in decode order. With B-frames their
        // presentation timestamps are intentionally non-monotonic; the MP4 sink
        // uses MFSampleExtension_DecodeTimestamp for decode ordering, so PTS must
        // not be clamped into fake monotonic order here.
        let pts = pkt.pts_100ns.max(0);
        let sample = create_mf_sample(
            &pkt.data,
            pts,
            Some(pkt.dts_100ns),
            pkt.duration_100ns,
            pkt.is_keyframe,
        )?;
        unsafe {
            self.writer
                .WriteSample(self.video_stream, &sample)
                .map_err(|err| mf_err("MP4 WriteSample(video) failed", err))
        }
    }

    fn write_audio(&mut self, pkt: &EncodedAudioPacket) -> Result<(), String> {
        let Some(&stream) = self.audio_streams.get(pkt.track_index) else {
            return Err(format!(
                "audio track {} was not configured",
                pkt.track_index
            ));
        };
        let pts = if self.last_audio_pts[pkt.track_index] == i64::MIN {
            pkt.pts_100ns.max(0)
        } else {
            pkt.pts_100ns.max(self.last_audio_pts[pkt.track_index])
        };
        self.last_audio_pts[pkt.track_index] = pts + pkt.duration_100ns.max(1);
        let sample = create_mf_sample(&pkt.data, pts, None, pkt.duration_100ns, false)?;
        unsafe {
            self.writer
                .WriteSample(stream, &sample)
                .map_err(|err| mf_err("MP4 WriteSample(audio) failed", err))
        }
    }

    fn finish(mut self) -> Result<(), String> {
        unsafe {
            self.writer
                .Finalize()
                .map_err(|err| mf_err("MP4 Finalize failed", err))?;
            self.finalized = true;
        }
        Ok(())
    }
}

impl Drop for Mp4Muxer {
    fn drop(&mut self) {
        if !self.finalized {
            unsafe {
                let _ = self.writer.Finalize();
            }
            self.finalized = true;
        }
    }
}

fn amf0_string(value: &str, out: &mut Vec<u8>) {
    out.push(0x02);
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(value.as_bytes());
}

fn amf0_property(name: &str, value_type: u8, value_bytes: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(&(name.len() as u16).to_be_bytes());
    out.extend_from_slice(name.as_bytes());
    out.push(value_type);
    out.extend_from_slice(value_bytes);
}

fn build_on_metadata(config: &StreamConfig, video: bool, audio: bool) -> Vec<u8> {
    let mut out = Vec::new();
    amf0_string("onMetaData", &mut out);
    out.push(0x08);
    out.extend_from_slice(&11u32.to_be_bytes());
    amf0_property(
        "width",
        0x00,
        &(config.width as f64).to_be_bytes(),
        &mut out,
    );
    amf0_property(
        "height",
        0x00,
        &(config.height as f64).to_be_bytes(),
        &mut out,
    );
    amf0_property(
        "framerate",
        0x00,
        &(config.fps as f64).to_be_bytes(),
        &mut out,
    );
    amf0_property(
        "videodatarate",
        0x00,
        &(config.bitrate_bps as f64 / 1000.0).to_be_bytes(),
        &mut out,
    );
    amf0_property("videocodecid", 0x00, &7f64.to_be_bytes(), &mut out);
    amf0_property(
        "audiodatarate",
        0x00,
        &(config.audio_bitrate_bps as f64 / 1000.0).to_be_bytes(),
        &mut out,
    );
    amf0_property(
        "audiosamplerate",
        0x00,
        &(config.audio_sample_rate as f64).to_be_bytes(),
        &mut out,
    );
    amf0_property("stereo", 0x01, &[1], &mut out);
    amf0_property("audiocodecid", 0x00, &10f64.to_be_bytes(), &mut out);
    amf0_property("hasvideo", 0x01, &[video as u8], &mut out);
    amf0_property("hasaudio", 0x01, &[audio as u8], &mut out);
    out.extend_from_slice(&[0, 0, 0x09]);
    out
}

fn timestamp_ms(pts_100ns: i64) -> u32 {
    (pts_100ns.max(0) / 10_000).clamp(0, u32::MAX as i64) as u32
}

fn write_flv_tag(
    writer: &mut BufWriter<File>,
    tag_type: u8,
    timestamp: u32,
    data: &[u8],
) -> Result<(), String> {
    let len = data.len();
    if len > 0x00ff_ffff {
        return Err("FLV tag is larger than 16 MiB".to_string());
    }
    writer
        .write_all(&[
            tag_type,
            ((len >> 16) & 0xff) as u8,
            ((len >> 8) & 0xff) as u8,
            (len & 0xff) as u8,
        ])
        .map_err(|err| err.to_string())?;
    writer
        .write_all(&[
            ((timestamp >> 16) & 0xff) as u8,
            ((timestamp >> 8) & 0xff) as u8,
            (timestamp & 0xff) as u8,
            ((timestamp >> 24) & 0xff) as u8,
            0,
            0,
            0,
        ])
        .map_err(|err| err.to_string())?;
    writer.write_all(data).map_err(|err| err.to_string())?;
    writer
        .write_all(&((11 + len) as u32).to_be_bytes())
        .map_err(|err| err.to_string())
}

struct FlvMuxer {
    writer: BufWriter<File>,
    avc_config: Option<Vec<u8>>,
    audio_specific_config: Vec<u8>,
    video_sequence_sent: bool,
    audio_sequence_sent: bool,
}

impl FlvMuxer {
    fn create(path: &Path, config: &StreamConfig) -> Result<Self, String> {
        if config.video_codec != EncodedVideoCodec::H264 {
            return Err("FLV output supports only H.264 video".to_string());
        }
        if config.audio_track_count > 1 {
            return Err(format!(
                "FLV output supports at most one audio track, but {} were configured",
                config.audio_track_count
            ));
        }
        let file = File::create(path)
            .map_err(|err| format!("failed to create {}: {err}", path.display()))?;
        let mut writer = BufWriter::new(file);
        let has_audio = config.audio_track_count > 0;
        writer
            .write_all(&[
                b'F',
                b'L',
                b'V',
                1,
                if has_audio { 0x05 } else { 0x01 },
                0,
                0,
                0,
                9,
                0,
                0,
                0,
                0,
            ])
            .map_err(|err| err.to_string())?;
        let metadata = build_on_metadata(config, true, has_audio);
        write_flv_tag(&mut writer, 18, 0, &metadata)?;
        let (sps, pps) = extract_h264_sps_pps(&config.video_sequence_header);
        let avc_config = match (sps, pps) {
            (Some(sps), Some(pps)) => Some(build_avcc_config(&sps, &pps)),
            _ => None,
        };
        Ok(Self {
            writer,
            avc_config,
            audio_specific_config: if config.audio_specific_config.len() >= 2 {
                config.audio_specific_config[..2].to_vec()
            } else {
                AAC_LC_48KHZ_STEREO_ASC.to_vec()
            },
            video_sequence_sent: false,
            audio_sequence_sent: false,
        })
    }

    fn ensure_video_sequence_header(&mut self, pkt: &EncodedVideoPacket) -> Result<(), String> {
        if self.video_sequence_sent {
            return Ok(());
        }
        if self.avc_config.is_none()
            && pkt.is_keyframe
            && let (Some(sps), Some(pps)) = extract_h264_sps_pps(&pkt.data)
        {
            self.avc_config = Some(build_avcc_config(&sps, &pps));
        }
        let Some(avc_config) = self.avc_config.clone() else {
            return Err(
                "cannot write FLV video before an H.264 sequence header is available".to_string(),
            );
        };
        let mut data = vec![0x17, 0x00, 0, 0, 0];
        data.extend_from_slice(&avc_config);
        write_flv_tag(&mut self.writer, 9, timestamp_ms(pkt.pts_100ns), &data)?;
        self.video_sequence_sent = true;
        Ok(())
    }

    fn write_video(&mut self, pkt: &EncodedVideoPacket) -> Result<(), String> {
        self.ensure_video_sequence_header(pkt)?;
        let avcc = annexb_to_avcc(&pkt.data);
        if avcc.is_empty() {
            return Ok(());
        }
        let cts = (pkt.pts_100ns.saturating_sub(pkt.dts_100ns).max(0) / 10_000).clamp(0, 0xff_ffff)
            as u32;
        let mut data = vec![if pkt.is_keyframe { 0x17 } else { 0x27 }, 0x01];
        data.extend_from_slice(&cts.to_be_bytes()[1..]);
        data.extend_from_slice(&avcc);
        write_flv_tag(&mut self.writer, 9, timestamp_ms(pkt.dts_100ns), &data)
    }

    fn write_audio(&mut self, pkt: &EncodedAudioPacket) -> Result<(), String> {
        if pkt.track_index != 0 {
            return Ok(());
        }
        if !self.audio_sequence_sent {
            let mut data = vec![0xaf, 0x00];
            data.extend_from_slice(&self.audio_specific_config);
            write_flv_tag(&mut self.writer, 8, timestamp_ms(pkt.pts_100ns), &data)?;
            self.audio_sequence_sent = true;
        }
        let mut data = vec![0xaf, 0x01];
        data.extend_from_slice(&pkt.data);
        write_flv_tag(&mut self.writer, 8, timestamp_ms(pkt.pts_100ns), &data)
    }

    fn finish(mut self) -> Result<(), String> {
        self.writer.flush().map_err(|err| err.to_string())
    }
}

fn ebml_id(id: u32) -> Vec<u8> {
    if id <= 0xff {
        vec![id as u8]
    } else if id <= 0xffff {
        (id as u16).to_be_bytes().to_vec()
    } else if id <= 0xff_ffff {
        id.to_be_bytes()[1..].to_vec()
    } else {
        id.to_be_bytes().to_vec()
    }
}

fn ebml_size(len: u64) -> Vec<u8> {
    for bytes in 1..=8u8 {
        let bits = bytes as u64 * 7;
        let max = (1u64 << bits) - 2;
        if len <= max {
            let marker = 1u64 << (bytes * 7);
            let value = marker | len;
            return value.to_be_bytes()[8 - bytes as usize..].to_vec();
        }
    }
    vec![0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]
}

fn ebml_element(id: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = ebml_id(id);
    out.extend_from_slice(&ebml_size(payload.len() as u64));
    out.extend_from_slice(payload);
    out
}

fn ebml_uint(id: u32, value: u64) -> Vec<u8> {
    let bytes = if value == 0 {
        1
    } else {
        (64 - value.leading_zeros() as usize).div_ceil(8)
    };
    ebml_element(id, &value.to_be_bytes()[8 - bytes..])
}

fn ebml_string(id: u32, value: &str) -> Vec<u8> {
    ebml_element(id, value.as_bytes())
}

fn ebml_float64(id: u32, value: f64) -> Vec<u8> {
    ebml_element(id, &value.to_be_bytes())
}

fn build_hvcc_config(annexb: &[u8]) -> Vec<u8> {
    let (vps, sps, pps) = extract_hevc_vps_sps_pps(annexb);
    let sps_ref = sps.as_deref().unwrap_or(&[]);
    let profile_byte = sps_ref.get(3).copied().unwrap_or(1);
    let compatibility = sps_ref.get(4..8).unwrap_or(&[0, 0, 0, 0]);
    let constraints = sps_ref.get(8..14).unwrap_or(&[0, 0, 0, 0, 0, 0]);
    let level = sps_ref.get(14).copied().unwrap_or(120);
    let mut out = vec![1, profile_byte];
    out.extend_from_slice(compatibility);
    out.extend_from_slice(constraints);
    out.push(level);
    out.extend_from_slice(&0xf000u16.to_be_bytes());
    out.push(0xfc);
    out.push(0xfd);
    out.push(0xf8);
    out.push(0xf8);
    out.extend_from_slice(&0u16.to_be_bytes());
    out.push(0x0f);
    let arrays = [
        (32u8, vps),
        (33u8, sps.map(|v| v.to_vec())),
        (34u8, pps.map(|v| v.to_vec())),
    ];
    out.push(arrays.iter().filter(|(_, nalu)| nalu.is_some()).count() as u8);
    for (nalu_type, nalu) in arrays {
        let Some(nalu) = nalu else { continue };
        out.push(0x80 | nalu_type);
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&(nalu.len() as u16).to_be_bytes());
        out.extend_from_slice(&nalu);
    }
    out
}

fn annexb_to_avcc_for_codec(annexb: &[u8], codec: EncodedVideoCodec) -> Vec<u8> {
    if codec == EncodedVideoCodec::H264 {
        return annexb_to_avcc(annexb);
    }
    let mut out = Vec::with_capacity(annexb.len());
    for nalu in split_annexb_nalus(annexb) {
        let Some(&header) = nalu.first() else {
            continue;
        };
        if codec == EncodedVideoCodec::Hevc && matches!((header >> 1) & 0x3f, 32..=35) {
            continue;
        }
        out.extend_from_slice(&(nalu.len() as u32).to_be_bytes());
        out.extend_from_slice(nalu);
    }
    out
}

struct MkvMuxer {
    writer: BufWriter<File>,
    video_track: u64,
    audio_tracks: Vec<u64>,
    cluster: Vec<u8>,
    cluster_time_ms: Option<i64>,
}

impl MkvMuxer {
    fn create(path: &Path, config: &StreamConfig) -> Result<Self, String> {
        let file = File::create(path)
            .map_err(|err| format!("failed to create {}: {err}", path.display()))?;
        let mut writer = BufWriter::new(file);

        let mut ebml_head = Vec::new();
        ebml_head.extend_from_slice(&ebml_uint(0x4286, 1));
        ebml_head.extend_from_slice(&ebml_uint(0x42f7, 1));
        ebml_head.extend_from_slice(&ebml_uint(0x42f2, 4));
        ebml_head.extend_from_slice(&ebml_uint(0x42f3, 8));
        ebml_head.extend_from_slice(&ebml_string(0x4282, "matroska"));
        ebml_head.extend_from_slice(&ebml_uint(0x4287, 4));
        ebml_head.extend_from_slice(&ebml_uint(0x4285, 2));
        writer
            .write_all(&ebml_element(0x1a45dfa3, &ebml_head))
            .map_err(|err| err.to_string())?;

        writer
            .write_all(&ebml_id(0x18538067))
            .map_err(|err| err.to_string())?;
        writer
            .write_all(&[0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff])
            .map_err(|err| err.to_string())?;

        let mut info = Vec::new();
        info.extend_from_slice(&ebml_uint(0x2ad7b1, 1_000_000));
        info.extend_from_slice(&ebml_string(0x4d80, "gpu-screen-recorder-gpui"));
        info.extend_from_slice(&ebml_string(0x5741, "gpu-screen-recorder-gpui"));
        writer
            .write_all(&ebml_element(0x1549a966, &info))
            .map_err(|err| err.to_string())?;

        let mut tracks = Vec::new();
        let video_track = 1u64;
        let mut video_entry = Vec::new();
        video_entry.extend_from_slice(&ebml_uint(0xd7, video_track));
        video_entry.extend_from_slice(&ebml_uint(0x73c5, video_track));
        video_entry.extend_from_slice(&ebml_uint(0x83, 1));
        video_entry.extend_from_slice(&ebml_uint(0xb9, 1));
        video_entry.extend_from_slice(&ebml_uint(0x88, 1));
        video_entry.extend_from_slice(&ebml_string(
            0x86,
            match config.video_codec {
                EncodedVideoCodec::H264 => "V_MPEG4/ISO/AVC",
                EncodedVideoCodec::Hevc => "V_MPEGH/ISO/HEVC",
                EncodedVideoCodec::Av1 => "V_AV1",
            },
        ));
        let codec_private = match config.video_codec {
            EncodedVideoCodec::H264 => {
                let (sps, pps) = extract_h264_sps_pps(&config.video_sequence_header);
                match (sps, pps) {
                    (Some(sps), Some(pps)) => build_avcc_config(&sps, &pps),
                    _ => Vec::new(),
                }
            }
            EncodedVideoCodec::Hevc => build_hvcc_config(&config.video_sequence_header),
            EncodedVideoCodec::Av1 => Vec::new(),
        };
        if !codec_private.is_empty() {
            video_entry.extend_from_slice(&ebml_element(0x63a2, &codec_private));
        }
        let mut video_settings = Vec::new();
        video_settings.extend_from_slice(&ebml_uint(0xb0, config.width as u64));
        video_settings.extend_from_slice(&ebml_uint(0xba, config.height as u64));
        video_entry.extend_from_slice(&ebml_element(0xe0, &video_settings));
        tracks.extend_from_slice(&ebml_element(0xae, &video_entry));

        let mut audio_tracks = Vec::new();
        for index in 0..config.audio_track_count {
            let track_number = index as u64 + 2;
            audio_tracks.push(track_number);
            let mut audio_entry = Vec::new();
            audio_entry.extend_from_slice(&ebml_uint(0xd7, track_number));
            audio_entry.extend_from_slice(&ebml_uint(0x73c5, track_number));
            audio_entry.extend_from_slice(&ebml_uint(0x83, 2));
            audio_entry.extend_from_slice(&ebml_uint(0xb9, 1));
            audio_entry.extend_from_slice(&ebml_uint(0x88, if index == 0 { 1 } else { 0 }));
            audio_entry.extend_from_slice(&ebml_string(0x86, "A_AAC"));
            if !config.audio_specific_config.is_empty() {
                audio_entry.extend_from_slice(&ebml_element(0x63a2, &config.audio_specific_config));
            }
            let mut audio_settings = Vec::new();
            audio_settings.extend_from_slice(&ebml_float64(0xb5, config.audio_sample_rate as f64));
            audio_settings.extend_from_slice(&ebml_uint(0x9f, config.audio_channels as u64));
            audio_settings.extend_from_slice(&ebml_uint(0x6264, 16));
            audio_entry.extend_from_slice(&ebml_element(0xe1, &audio_settings));
            tracks.extend_from_slice(&ebml_element(0xae, &audio_entry));
        }
        writer
            .write_all(&ebml_element(0x1654ae6b, &tracks))
            .map_err(|err| err.to_string())?;

        Ok(Self {
            writer,
            video_track,
            audio_tracks,
            cluster: Vec::new(),
            cluster_time_ms: None,
        })
    }

    fn close_cluster(&mut self) -> Result<(), String> {
        if self.cluster.is_empty() {
            return Ok(());
        }
        let payload = std::mem::take(&mut self.cluster);
        self.writer
            .write_all(&ebml_element(0x1f43b675, &payload))
            .map_err(|err| err.to_string())?;
        self.cluster_time_ms = None;
        Ok(())
    }

    fn ensure_cluster(&mut self, time_ms: i64) -> Result<(), String> {
        if self.cluster_time_ms.is_none() {
            self.cluster_time_ms = Some(time_ms.max(0));
            self.cluster
                .extend_from_slice(&ebml_uint(0xe7, time_ms.max(0) as u64));
        }
        Ok(())
    }

    fn write_block(
        &mut self,
        track: u64,
        time_ms: i64,
        keyframe: bool,
        data: &[u8],
    ) -> Result<(), String> {
        self.ensure_cluster(time_ms)?;
        let cluster_time = self.cluster_time_ms.unwrap_or(0);
        let relative = (time_ms - cluster_time).clamp(i16::MIN as i64, i16::MAX as i64) as i16;
        let mut block = Vec::with_capacity(data.len() + 4);
        block.push(0x80 | track as u8);
        block.extend_from_slice(&relative.to_be_bytes());
        block.push(if keyframe { 0x80 } else { 0 });
        block.extend_from_slice(data);
        self.cluster.extend_from_slice(&ebml_element(0xa3, &block));
        Ok(())
    }

    fn write_video(&mut self, pkt: &EncodedVideoPacket) -> Result<(), String> {
        let time = timestamp_ms(pkt.pts_100ns) as i64;
        if let Some(start) = self.cluster_time_ms
            && (pkt.is_keyframe || time - start >= 5_000)
        {
            self.close_cluster()?;
        }
        let data = match pkt.codec {
            EncodedVideoCodec::H264 | EncodedVideoCodec::Hevc => {
                annexb_to_avcc_for_codec(&pkt.data, pkt.codec)
            }
            EncodedVideoCodec::Av1 => pkt.data.clone(),
        };
        if data.is_empty() {
            return Ok(());
        }
        self.write_block(self.video_track, time, pkt.is_keyframe, &data)
    }

    fn write_audio(&mut self, pkt: &EncodedAudioPacket) -> Result<(), String> {
        let Some(&track) = self.audio_tracks.get(pkt.track_index) else {
            return Err(format!(
                "audio track {} was not configured",
                pkt.track_index
            ));
        };
        self.write_block(track, timestamp_ms(pkt.pts_100ns) as i64, true, &pkt.data)
    }

    fn finish(mut self) -> Result<(), String> {
        self.close_cluster()?;
        self.writer.flush().map_err(|err| err.to_string())
    }
}

enum MuxerBackend {
    Mp4(Box<Mp4Muxer>),
    Flv(Box<FlvMuxer>),
    Mkv(Box<MkvMuxer>),
}

pub struct OutputMuxer {
    backend: MuxerBackend,
}

impl OutputMuxer {
    pub fn create(path: &Path, container: &str, config: &StreamConfig) -> Result<Self, String> {
        let normalized = container.to_ascii_lowercase();
        let backend = match normalized.as_str() {
            "flv" => MuxerBackend::Flv(Box::new(FlvMuxer::create(path, config)?)),
            "matroska" | "mkv" | "webm" => {
                MuxerBackend::Mkv(Box::new(MkvMuxer::create(path, config)?))
            }
            "mp4" | "mov" | "mpegts" | "hls" => {
                MuxerBackend::Mp4(Box::new(Mp4Muxer::create(path, config)?))
            }
            other => return Err(format!("unsupported container '{other}'")),
        };
        Ok(Self { backend })
    }

    pub fn write_video(&mut self, pkt: &EncodedVideoPacket) -> Result<(), String> {
        match &mut self.backend {
            MuxerBackend::Mp4(muxer) => muxer.write_video(pkt),
            MuxerBackend::Flv(muxer) => muxer.write_video(pkt),
            MuxerBackend::Mkv(muxer) => muxer.write_video(pkt),
        }
    }

    pub fn write_audio(&mut self, pkt: &EncodedAudioPacket) -> Result<(), String> {
        match &mut self.backend {
            MuxerBackend::Mp4(muxer) => muxer.write_audio(pkt),
            MuxerBackend::Flv(muxer) => muxer.write_audio(pkt),
            MuxerBackend::Mkv(muxer) => muxer.write_audio(pkt),
        }
    }

    pub fn finish(self) -> Result<(), String> {
        // Remaining AAC limitation: the encoder quantizes PCM into 1024-sample
        // AAC frames and final partial input is zero-padded. Media Foundation may
        // additionally include codec priming/trailing padding in encoded output;
        // these muxers do not yet write edit-list/roll-distance metadata to trim
        // it sample-accurately. This can add up to roughly one AAC frame of silence
        // or padding at stream boundaries, but avoids guessing incorrect timestamps.
        match self.backend {
            MuxerBackend::Mp4(muxer) => muxer.finish(),
            MuxerBackend::Flv(muxer) => muxer.finish(),
            MuxerBackend::Mkv(muxer) => muxer.finish(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::types::HNS_PER_SEC;
    use super::*;

    fn test_config() -> StreamConfig {
        StreamConfig {
            video_codec: EncodedVideoCodec::H264,
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_bps: 6_000_000,
            video_sequence_header: vec![0, 0, 0, 1, 0x67, 100, 0, 31, 0, 0, 0, 1, 0x68, 0xee],
            audio_track_count: 1,
            audio_sample_rate: 48_000,
            audio_channels: 2,
            audio_bitrate_bps: 128_000,
            audio_specific_config: AAC_LC_48KHZ_STEREO_ASC.to_vec(),
        }
    }

    fn temp_path(extension: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "gsr-mux-test-{}-{}.{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            extension
        ))
    }

    fn video_packet(keyframe: bool, pts: i64) -> EncodedVideoPacket {
        EncodedVideoPacket {
            codec: EncodedVideoCodec::H264,
            pts_100ns: pts,
            dts_100ns: pts,
            duration_100ns: HNS_PER_SEC / 60,
            is_keyframe: keyframe,
            data: vec![0, 0, 0, 1, if keyframe { 0x65 } else { 0x41 }, 1, 2, 3],
        }
    }

    #[test]
    fn mf_samples_carry_explicit_decode_timestamps() {
        let _guard = ComMfGuard::new().unwrap();
        let sample = create_mf_sample(&[1, 2, 3], 1_000, Some(800), 100, true).unwrap();
        unsafe {
            assert_eq!(
                sample
                    .GetUINT64(&MFSampleExtension_DecodeTimestamp)
                    .unwrap(),
                800
            );
            assert_eq!(sample.GetSampleTime().unwrap(), 1_000);
        }
    }

    #[test]
    fn flv_rejects_multiple_audio_tracks_at_creation() {
        let path = temp_path("flv");
        let mut config = test_config();
        config.audio_track_count = 2;
        let err = match OutputMuxer::create(&path, "flv", &config) {
            Ok(_) => panic!("FLV unexpectedly accepted multiple audio tracks"),
            Err(err) => err,
        };
        assert!(err.contains("at most one audio track"), "{err}");
        assert!(!path.exists());
    }

    #[test]
    fn flv_header_and_tags_are_binary_correct() {
        let path = temp_path("flv");
        let config = test_config();
        let mut muxer = OutputMuxer::create(&path, "flv", &config).unwrap();
        muxer.write_video(&video_packet(true, 0)).unwrap();
        muxer
            .write_audio(&EncodedAudioPacket {
                track_index: 0,
                pts_100ns: 0,
                duration_100ns: 213_333,
                data: vec![1, 2, 3],
            })
            .unwrap();
        muxer.finish().unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(&bytes[..4], b"FLV\x01");
        assert_eq!(bytes[4], 0x05);
        assert_eq!(&bytes[5..9], &[0, 0, 0, 9]);
        assert_eq!(bytes[13], 18);
        assert!(
            bytes
                .windows(b"onMetaData".len())
                .any(|window| window == b"onMetaData")
        );
        assert!(bytes.windows(5).any(|window| window == [0x17, 0, 0, 0, 0]));
        assert!(bytes.windows(2).any(|window| window == [0xaf, 0]));
        assert!(bytes.windows(2).any(|window| window == [0xaf, 1]));
    }

    #[test]
    fn mkv_contains_ebml_segment_tracks_and_cluster() {
        let path = temp_path("mkv");
        let config = test_config();
        let mut muxer = OutputMuxer::create(&path, "mkv", &config).unwrap();
        muxer.write_video(&video_packet(true, 0)).unwrap();
        muxer
            .write_audio(&EncodedAudioPacket {
                track_index: 0,
                pts_100ns: 10_000,
                duration_100ns: 213_333,
                data: vec![1, 2, 3],
            })
            .unwrap();
        muxer.finish().unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(&bytes[..4], &[0x1a, 0x45, 0xdf, 0xa3]);
        assert!(
            bytes
                .windows(4)
                .any(|window| window == [0x18, 0x53, 0x80, 0x67])
        );
        assert!(
            bytes
                .windows(4)
                .any(|window| window == [0x15, 0x49, 0xa9, 0x66])
        );
        assert!(
            bytes
                .windows(4)
                .any(|window| window == [0x16, 0x54, 0xae, 0x6b])
        );
        assert!(
            bytes
                .windows(4)
                .any(|window| window == [0x1f, 0x43, 0xb6, 0x75])
        );
        assert!(
            bytes
                .windows(b"V_MPEG4/ISO/AVC".len())
                .any(|window| window == b"V_MPEG4/ISO/AVC")
        );
        assert!(
            bytes
                .windows(b"A_AAC".len())
                .any(|window| window == b"A_AAC")
        );
    }

    #[test]
    fn ebml_sizes_use_correct_vint_width() {
        assert_eq!(ebml_size(0x7f - 1), vec![0x80 | (0x7f - 1)]);
        assert_eq!(
            ebml_size(0x3fff - 1),
            vec![
                0x40 | (((0x3fff - 1) >> 8) as u8),
                ((0x3fff - 1) & 0xff) as u8
            ]
        );
    }
}
