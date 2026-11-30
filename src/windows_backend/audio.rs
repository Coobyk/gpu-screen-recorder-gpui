//! WASAPI audio capture, format conversion, resampling, and per-track mixing.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, mpsc::Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::args::validate_audio_track_combinations;
use super::types::{AUDIO_CHANNELS, AUDIO_SAMPLE_RATE, AudioSourceSpec, CapturedAudioChunk};

#[cfg(windows)]
use std::collections::HashSet;
#[cfg(windows)]
use std::mem::{ManuallyDrop, size_of};
#[cfg(windows)]
use std::ops::Deref;
#[cfg(windows)]
use std::pin::Pin;
#[cfg(windows)]
use std::ptr;
#[cfg(windows)]
use std::sync::Condvar;

#[cfg(windows)]
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, RPC_E_CHANGED_MODE};
#[cfg(windows)]
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync, DEVICE_STATE_ACTIVE,
    EDataFlow, IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator, PROCESS_LOOPBACK_MODE,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eCapture, eConsole, eRender,
};
#[cfg(windows)]
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
#[cfg(windows)]
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
#[cfg(windows)]
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0, PropVariantClear,
    PropVariantToStringAlloc,
};
#[cfg(windows)]
use windows::Win32::System::Com::{
    BLOB, CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, IAgileObject, IAgileObject_Impl, STGM_READ,
};
#[cfg(windows)]
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
#[cfg(windows)]
use windows::Win32::System::Variant::VT_BLOB;
#[cfg(windows)]
use windows_core::{HRESULT, IUnknown, Interface, PCWSTR, PWSTR, Ref};

const CHUNK_FRAMES: usize = (AUDIO_SAMPLE_RATE as usize) / 50;
const CHUNK_DURATION_100NS: i64 = 200_000;
const SOURCE_BUFFER_SAMPLES: usize = (AUDIO_SAMPLE_RATE as usize) * (AUDIO_CHANNELS as usize) / 5;
const SOURCE_BUFFER_CHUNKS: usize =
    SOURCE_BUFFER_SAMPLES / (CHUNK_FRAMES * AUDIO_CHANNELS as usize);
const PROCESS_RETRY_INTERVAL: Duration = Duration::from_secs(1);
const INVERSE_TRANSITION_CHECK_INTERVAL: Duration = Duration::from_millis(500);
const WARNING_INTERVAL: Duration = Duration::from_secs(10);
const CAPTURE_BUFFER_DURATION_100NS: i64 = 2_000_000;

/// Owns all audio capture and track mixing workers.
pub struct AudioCapture {
    stop_flag: Arc<AtomicBool>,
    workers: Vec<JoinHandle<()>>,
}

impl AudioCapture {
    /// Starts capturing all configured audio tracks.
    ///
    /// - `tracks`: outer Vec = output audio tracks (`0..N`); inner Vec = sources mixed into that track.
    ///   If `tracks` is empty, returns an idle `AudioCapture` with no threads.
    /// - `stop_flag`: set to `true` to terminate capture threads cleanly.
    /// - `paused_flag`: while `true`, drains WASAPI buffers and emits no chunks.
    /// - `paused_offset_100ns`: cumulative paused duration in 100ns units, subtracted from elapsed time
    ///   when stamping chunk PTS (or used to keep audio PTS aligned with the video clock).
    /// - `start_instant`: shared recording start `Instant` so audio PTS aligns with video PTS.
    /// - `tx`: channel receiving 48 kHz, stereo, 16-bit signed PCM chunks (`CapturedAudioChunk`).
    pub fn start(
        tracks: Vec<Vec<AudioSourceSpec>>,
        stop_flag: Arc<AtomicBool>,
        paused_flag: Arc<AtomicBool>,
        paused_offset_100ns: Arc<AtomicI64>,
        start_instant: Instant,
        tx: Sender<CapturedAudioChunk>,
    ) -> Result<Self, String> {
        validate_audio_track_combinations(&tracks)?;
        if tracks.is_empty() {
            return Ok(Self {
                stop_flag,
                workers: Vec::new(),
            });
        }

        #[cfg(not(windows))]
        {
            let _ = (tracks, paused_flag, paused_offset_100ns, start_instant, tx);
            return Err("WASAPI audio capture is only available on Windows".to_string());
        }

        #[cfg(windows)]
        {
            let mut workers: Vec<JoinHandle<()>> = Vec::new();

            for (track_index, sources) in tracks.into_iter().enumerate() {
                let mut source_buffers = Vec::with_capacity(sources.len());

                for (source_index, spec) in sources.into_iter().enumerate() {
                    let buffer = Arc::new(SourceBuffer::default());
                    source_buffers.push(Arc::clone(&buffer));

                    let worker_stop = Arc::clone(&stop_flag);
                    let worker_paused = Arc::clone(&paused_flag);
                    let name = format!("audio-source-{track_index}-{source_index}");
                    let spawn_result = std::thread::Builder::new().name(name).spawn(move || {
                        capture_source_worker(spec, buffer, worker_stop, worker_paused);
                    });

                    if let Err(err) = spawn_result {
                        stop_flag.store(true, Ordering::Relaxed);
                        for worker in workers.drain(..) {
                            let _ = worker.join();
                        }
                        return Err(format!("failed to spawn audio source worker: {err}"));
                    }
                    workers.push(spawn_result.unwrap());
                }

                let mixer_stop = Arc::clone(&stop_flag);
                let mixer_paused = Arc::clone(&paused_flag);
                let mixer_paused_offset = Arc::clone(&paused_offset_100ns);
                let mixer_tx = tx.clone();
                let name = format!("audio-mixer-{track_index}");
                let spawn_result = std::thread::Builder::new().name(name).spawn(move || {
                    mix_track_worker(
                        track_index,
                        source_buffers,
                        mixer_stop,
                        mixer_paused,
                        mixer_paused_offset,
                        start_instant,
                        mixer_tx,
                    );
                });

                if let Err(err) = spawn_result {
                    stop_flag.store(true, Ordering::Relaxed);
                    for worker in workers.drain(..) {
                        let _ = worker.join();
                    }
                    return Err(format!("failed to spawn audio mixer worker: {err}"));
                }
                workers.push(spawn_result.unwrap());
            }

            Ok(Self { stop_flag, workers })
        }
    }

    /// Signals stop (if not already set) and joins all audio worker threads.
    pub fn stop(self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        for worker in self.workers {
            let _ = worker.join();
        }
    }
}

#[derive(Default)]
struct SourceBuffer {
    samples: Mutex<VecDeque<f32>>,
}

impl SourceBuffer {
    fn push_interleaved_stereo(&self, input: &[f32]) {
        if input.is_empty() {
            return;
        }
        let mut samples = self.samples.lock().unwrap();
        samples.extend(input.iter().copied());
        let overflow = samples.len().saturating_sub(SOURCE_BUFFER_SAMPLES);
        if overflow > 0 {
            samples.drain(..overflow);
        }
    }

    fn pull_interleaved_stereo(&self, output: &mut [f32]) {
        let mut samples = self.samples.lock().unwrap();
        for slot in output {
            *slot = samples.pop_front().unwrap_or(0.0);
        }
    }

    fn drain(&self) {
        self.samples.lock().unwrap().clear();
    }
}

fn mix_track_worker(
    track_index: usize,
    sources: Vec<Arc<SourceBuffer>>,
    stop_flag: Arc<AtomicBool>,
    paused_flag: Arc<AtomicBool>,
    paused_offset_100ns: Arc<AtomicI64>,
    start_instant: Instant,
    tx: Sender<CapturedAudioChunk>,
) {
    #[cfg(windows)]
    let _com_guard = match ComGuard::initialize_mta() {
        Ok(guard) => guard,
        Err(err) => {
            eprintln!("warning: failed to initialize COM for audio mixer {track_index}: {err}");
            return;
        }
    };

    let chunk_samples = CHUNK_FRAMES * AUDIO_CHANNELS as usize;
    let mut next_tick = start_instant;
    let mut emitted_chunks = 0_u64;
    let mut was_paused = false;

    while !stop_flag.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now < next_tick {
            std::thread::sleep((next_tick - now).min(Duration::from_millis(2)));
            continue;
        }

        if paused_flag.load(Ordering::Relaxed) {
            for source in &sources {
                source.drain();
            }
            was_paused = true;
            next_tick = Instant::now() + Duration::from_millis(20);
            continue;
        }

        if was_paused {
            was_paused = false;
            next_tick = Instant::now();
        }

        let elapsed_100ns = duration_to_100ns(start_instant.elapsed())
            .saturating_sub(paused_offset_100ns.load(Ordering::Relaxed));
        let due_chunks = due_chunk_count(emitted_chunks, elapsed_100ns);
        if due_chunks > SOURCE_BUFFER_CHUNKS as u64 {
            // Source queues are deliberately only 200 ms deep. After a longer
            // stall their contents are the newest samples but carry no absolute
            // timestamps, so playing them at the oldest missing interval would
            // time-shift audio. Treat those intervals as starved and emit catch-up
            // silence instead; every wall-clock interval is still represented.
            for source in &sources {
                source.drain();
            }
        }
        let emit_count = due_chunks.min(MAX_CATCHUP_CHUNKS_PER_ITERATION);
        for _ in 0..emit_count {
            if !emit_mixed_chunk(
                track_index,
                &sources,
                chunk_samples,
                &mut emitted_chunks,
                &tx,
            ) {
                return;
            }
        }

        next_tick += Duration::from_millis(20) * emit_count.max(1) as u32;
        if emit_count == MAX_CATCHUP_CHUNKS_PER_ITERATION {
            // Large suspend/stutter catch-up bursts are bounded so the unbounded
            // mixer channel cannot fill faster than the encoder thread can drain
            // it. The remaining intervals stay due and are emitted on later
            // iterations; they are never silently skipped.
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

const MAX_CATCHUP_CHUNKS_PER_ITERATION: u64 = 5;

/// Number of chunk-start intervals currently due. Chunk zero starts at the
/// recording origin, so a wall-clock position exactly at a chunk boundary makes
/// that new chunk due immediately.
fn due_chunk_count(emitted_chunks: u64, active_elapsed_100ns: i64) -> u64 {
    let wall_chunks = active_elapsed_100ns.div_euclid(CHUNK_DURATION_100NS).max(0) as u64;
    wall_chunks.saturating_add(1).saturating_sub(emitted_chunks)
}

fn emit_mixed_chunk(
    track_index: usize,
    sources: &[Arc<SourceBuffer>],
    chunk_samples: usize,
    emitted_chunks: &mut u64,
    tx: &Sender<CapturedAudioChunk>,
) -> bool {
    let mut scratch = vec![vec![0.0_f32; chunk_samples]; sources.len()];
    for (source, samples) in sources.iter().zip(scratch.iter_mut()) {
        source.pull_interleaved_stereo(samples);
    }
    let source_slices: Vec<&[f32]> = scratch.iter().map(Vec::as_slice).collect();
    let samples = mix_sources_to_i16(&source_slices, CHUNK_FRAMES);

    let pts_100ns = emitted_chunks.saturating_mul(CHUNK_DURATION_100NS as u64) as i64;
    *emitted_chunks = emitted_chunks.saturating_add(1);
    tx.send(CapturedAudioChunk {
        track_index,
        pts_100ns,
        duration_100ns: CHUNK_DURATION_100NS,
        samples,
    })
    .is_ok()
}

fn duration_to_100ns(duration: Duration) -> i64 {
    (duration.as_nanos() / 100).min(i64::MAX as u128) as i64
}

fn mix_sources_to_i16(sources: &[&[f32]], frame_count: usize) -> Vec<i16> {
    let sample_count = frame_count * AUDIO_CHANNELS as usize;
    let mut output = Vec::with_capacity(sample_count);

    for index in 0..sample_count {
        let mixed = sources
            .iter()
            .map(|source| source.get(index).copied().unwrap_or(0.0))
            .sum::<f32>();
        output.push(float_to_i16(mixed));
    }

    output
}

fn float_to_i16(sample: f32) -> i16 {
    let limited = sample.clamp(-1.0, 1.0);
    (limited * 32767.0).round() as i16
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PcmEncoding {
    Float32,
    Int16,
    Int24,
    Int32,
}

impl PcmEncoding {
    fn bytes_per_sample(self) -> usize {
        match self {
            Self::Float32 | Self::Int32 => 4,
            Self::Int16 => 2,
            Self::Int24 => 3,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WaveFormatInfo {
    encoding: PcmEncoding,
    channels: usize,
    sample_rate: u32,
    channel_mask: u32,
    block_align: usize,
}

fn decode_pcm_interleaved(data: &[u8], encoding: PcmEncoding, channels: usize) -> Vec<f32> {
    if channels == 0 {
        return Vec::new();
    }

    let bytes_per_sample = encoding.bytes_per_sample();
    let bytes_per_frame = bytes_per_sample * channels;
    let frame_count = data.len() / bytes_per_frame;
    let mut output = Vec::with_capacity(frame_count * channels);

    for frame in 0..frame_count {
        let frame_start = frame * bytes_per_frame;
        for channel in 0..channels {
            let start = frame_start + channel * bytes_per_sample;
            let bytes = &data[start..start + bytes_per_sample];
            let sample = match encoding {
                PcmEncoding::Float32 => {
                    f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
                }
                PcmEncoding::Int16 => i16::from_le_bytes([bytes[0], bytes[1]]) as f32 / 32768.0,
                PcmEncoding::Int24 => {
                    let raw =
                        (bytes[0] as i32) | ((bytes[1] as i32) << 8) | ((bytes[2] as i32) << 16);
                    let signed = if raw & 0x80_0000 != 0 {
                        raw | !0x00ff_ffff
                    } else {
                        raw
                    };
                    signed as f32 / 8_388_608.0
                }
                PcmEncoding::Int32 => {
                    i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f32
                        / 2_147_483_648.0
                }
            };
            output.push(sample);
        }
    }

    output
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChannelRole {
    FrontLeft,
    FrontRight,
    Center,
    LowFrequency,
    BackLeft,
    BackRight,
    BackCenter,
    SideLeft,
    SideRight,
    Other,
}

fn channel_roles(channels: usize, channel_mask: u32) -> Vec<ChannelRole> {
    const SPEAKER_FRONT_LEFT: u32 = 0x1;
    const SPEAKER_FRONT_RIGHT: u32 = 0x2;
    const SPEAKER_FRONT_CENTER: u32 = 0x4;
    const SPEAKER_LOW_FREQUENCY: u32 = 0x8;
    const SPEAKER_BACK_LEFT: u32 = 0x10;
    const SPEAKER_BACK_RIGHT: u32 = 0x20;
    const SPEAKER_BACK_CENTER: u32 = 0x100;
    const SPEAKER_SIDE_LEFT: u32 = 0x200;
    const SPEAKER_SIDE_RIGHT: u32 = 0x400;

    if channel_mask != 0 {
        let mut roles = Vec::new();
        for bit in 0..32 {
            let flag = 1_u32 << bit;
            if channel_mask & flag == 0 {
                continue;
            }
            roles.push(match flag {
                SPEAKER_FRONT_LEFT => ChannelRole::FrontLeft,
                SPEAKER_FRONT_RIGHT => ChannelRole::FrontRight,
                SPEAKER_FRONT_CENTER => ChannelRole::Center,
                SPEAKER_LOW_FREQUENCY => ChannelRole::LowFrequency,
                SPEAKER_BACK_LEFT => ChannelRole::BackLeft,
                SPEAKER_BACK_RIGHT => ChannelRole::BackRight,
                SPEAKER_BACK_CENTER => ChannelRole::BackCenter,
                SPEAKER_SIDE_LEFT => ChannelRole::SideLeft,
                SPEAKER_SIDE_RIGHT => ChannelRole::SideRight,
                _ => ChannelRole::Other,
            });
            if roles.len() == channels {
                break;
            }
        }
        if roles.len() == channels {
            return roles;
        }
    }

    match channels {
        1 => vec![ChannelRole::FrontLeft],
        2 => vec![ChannelRole::FrontLeft, ChannelRole::FrontRight],
        3 => vec![
            ChannelRole::FrontLeft,
            ChannelRole::FrontRight,
            ChannelRole::Center,
        ],
        4 => vec![
            ChannelRole::FrontLeft,
            ChannelRole::FrontRight,
            ChannelRole::BackLeft,
            ChannelRole::BackRight,
        ],
        5 => vec![
            ChannelRole::FrontLeft,
            ChannelRole::FrontRight,
            ChannelRole::Center,
            ChannelRole::BackLeft,
            ChannelRole::BackRight,
        ],
        6 => vec![
            ChannelRole::FrontLeft,
            ChannelRole::FrontRight,
            ChannelRole::Center,
            ChannelRole::LowFrequency,
            ChannelRole::BackLeft,
            ChannelRole::BackRight,
        ],
        7 => vec![
            ChannelRole::FrontLeft,
            ChannelRole::FrontRight,
            ChannelRole::Center,
            ChannelRole::LowFrequency,
            ChannelRole::BackLeft,
            ChannelRole::BackRight,
            ChannelRole::BackCenter,
        ],
        8 => vec![
            ChannelRole::FrontLeft,
            ChannelRole::FrontRight,
            ChannelRole::Center,
            ChannelRole::LowFrequency,
            ChannelRole::BackLeft,
            ChannelRole::BackRight,
            ChannelRole::SideLeft,
            ChannelRole::SideRight,
        ],
        _ => {
            let mut roles = vec![ChannelRole::Other; channels];
            if channels > 0 {
                roles[0] = ChannelRole::FrontLeft;
            }
            if channels > 1 {
                roles[1] = ChannelRole::FrontRight;
            }
            roles
        }
    }
}

fn convert_to_stereo(input: &[f32], channels: usize, channel_mask: u32) -> Vec<f32> {
    if channels == 0 {
        return Vec::new();
    }
    let frame_count = input.len() / channels;
    if channels == 2 {
        return input[..frame_count * 2].to_vec();
    }

    let roles = channel_roles(channels, channel_mask);
    let mut output = Vec::with_capacity(frame_count * 2);
    let surround_gain = std::f32::consts::FRAC_1_SQRT_2;

    for frame in 0..frame_count {
        let samples = &input[frame * channels..(frame + 1) * channels];
        if channels == 1 {
            output.extend_from_slice(&[samples[0], samples[0]]);
            continue;
        }

        let mut left = 0.0_f32;
        let mut right = 0.0_f32;
        for (sample, role) in samples.iter().zip(roles.iter()) {
            match role {
                ChannelRole::FrontLeft => left += sample,
                ChannelRole::FrontRight => right += sample,
                ChannelRole::Center => {
                    left += sample * surround_gain;
                    right += sample * surround_gain;
                }
                ChannelRole::BackLeft | ChannelRole::SideLeft => left += sample * surround_gain,
                ChannelRole::BackRight | ChannelRole::SideRight => right += sample * surround_gain,
                ChannelRole::BackCenter => {
                    left += sample * 0.5;
                    right += sample * 0.5;
                }
                ChannelRole::LowFrequency => {}
                ChannelRole::Other => {
                    left += sample * 0.25;
                    right += sample * 0.25;
                }
            }
        }
        output.extend_from_slice(&[left, right]);
    }

    output
}

struct LinearResampler {
    step: f64,
    next_input_position: f64,
    frames_seen: u64,
    previous_frame: [f32; 2],
    have_previous_frame: bool,
}

impl LinearResampler {
    fn new(input_sample_rate: u32, output_sample_rate: u32) -> Self {
        Self {
            step: input_sample_rate as f64 / output_sample_rate as f64,
            next_input_position: 0.0,
            frames_seen: 0,
            previous_frame: [0.0, 0.0],
            have_previous_frame: false,
        }
    }

    fn process(&mut self, input: &[f32], output: &mut Vec<f32>) {
        let input_frames = input.len() / 2;
        if input_frames == 0 {
            return;
        }

        if (self.step - 1.0).abs() < f64::EPSILON {
            output.extend_from_slice(&input[..input_frames * 2]);
            self.frames_seen += input_frames as u64;
            self.previous_frame = [
                input[(input_frames - 1) * 2],
                input[(input_frames - 1) * 2 + 1],
            ];
            self.have_previous_frame = true;
            return;
        }

        output.reserve((input_frames as f64 / self.step).ceil() as usize + 4);
        let block_start = self.frames_seen;
        self.frames_seen += input_frames as u64;
        let block_end = self.frames_seen;

        loop {
            let position = self.next_input_position.max(0.0);
            let base = position.floor() as i64;
            if base < 0 || base as u64 + 1 >= block_end {
                break;
            }

            let fractional = position - base as f64;
            let Some(first) = self.frame_at(base as u64, block_start, input) else {
                break;
            };
            let Some(second) = self.frame_at(base as u64 + 1, block_start, input) else {
                break;
            };

            output.push(first[0] + (second[0] - first[0]) * fractional as f32);
            output.push(first[1] + (second[1] - first[1]) * fractional as f32);
            self.next_input_position = position + self.step;
        }

        self.previous_frame = [
            input[(input_frames - 1) * 2],
            input[(input_frames - 1) * 2 + 1],
        ];
        self.have_previous_frame = true;
    }

    fn frame_at(&self, index: u64, block_start: u64, input: &[f32]) -> Option<[f32; 2]> {
        if index >= block_start {
            let frame = (index - block_start) as usize;
            let offset = frame * 2;
            return input
                .get(offset..offset + 2)
                .map(|frame| [frame[0], frame[1]]);
        }
        if self.have_previous_frame && index + 1 == block_start {
            return Some(self.previous_frame);
        }
        None
    }
}

fn process_names_match(requested: &str, executable: &str) -> bool {
    fn normalize(name: &str) -> String {
        let lowercase = name.trim().to_lowercase();
        lowercase
            .strip_suffix(".exe")
            .map(str::to_string)
            .unwrap_or(lowercase)
    }

    !requested.trim().is_empty() && normalize(requested) == normalize(executable)
}

#[cfg(windows)]
struct ComGuard {
    should_uninitialize: bool,
}

#[cfg(windows)]
impl ComGuard {
    fn initialize_mta() -> Result<Self, String> {
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if result == RPC_E_CHANGED_MODE {
            return Ok(Self {
                should_uninitialize: false,
            });
        }
        if result.is_err() {
            return Err(format!(
                "CoInitializeEx failed: {}",
                windows_core::Error::from(result)
            ));
        }
        Ok(Self {
            should_uninitialize: result.is_ok(),
        })
    }
}

#[cfg(windows)]
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninitialize {
            unsafe { CoUninitialize() };
        }
    }
}

#[cfg(windows)]
#[windows_core::implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct ActivationHandler {
    state: Arc<(Mutex<bool>, Condvar)>,
}

#[cfg(windows)]
impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationHandler_Impl {
    fn ActivateCompleted(
        &self,
        _activateoperation: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows_core::Result<()> {
        let (lock, condvar) = &*self.state;
        *lock.lock().unwrap() = true;
        condvar.notify_one();
        Ok(())
    }
}

#[cfg(windows)]
impl IAgileObject_Impl for ActivationHandler_Impl {}

#[cfg(windows)]
fn activate_process_loopback_client(
    process_id: u32,
    loopback_mode: PROCESS_LOOPBACK_MODE,
) -> Result<IAudioClient, String> {
    let mut activation_params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: process_id,
                ProcessLoopbackMode: loopback_mode,
            },
        },
    };
    let pinned_params = Pin::new(&mut activation_params);

    let raw_propvariant = PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: ptr::from_mut(pinned_params.get_mut()).cast(),
                    },
                },
            }),
        },
    };
    let activation_propvariant = ManuallyDrop::new(raw_propvariant);
    let pinned_propvariant = Pin::new(activation_propvariant.deref());
    let activation_params_ptr = Some(ptr::from_ref(pinned_propvariant.get_ref()));

    activate_audio_interface(activation_params_ptr)
}

#[cfg(windows)]
fn activate_audio_interface(params: Option<*const PROPVARIANT>) -> Result<IAudioClient, String> {
    let state = Arc::new((Mutex::new(false), Condvar::new()));
    let callback: IActivateAudioInterfaceCompletionHandler = ActivationHandler {
        state: Arc::clone(&state),
    }
    .into();

    let operation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            params,
            &callback,
        )
    }
    .map_err(|err| format!("ActivateAudioInterfaceAsync failed: {err}"))?;

    let (lock, condvar) = &*state;
    let mut completed = lock.lock().unwrap();
    let mut remaining = Duration::from_secs(2);
    while !*completed {
        let started = Instant::now();
        let (guard, timeout) = condvar.wait_timeout(completed, remaining).unwrap();
        completed = guard;
        if *completed {
            break;
        }
        if timeout.timed_out() {
            return Err("timed out activating process loopback audio interface".to_string());
        }
        remaining = remaining.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err("timed out activating process loopback audio interface".to_string());
        }
    }
    drop(completed);

    let mut activation_result = HRESULT::default();
    let mut activated_interface: Option<IUnknown> = None;
    unsafe {
        operation
            .GetActivateResult(&mut activation_result, &mut activated_interface)
            .map_err(|err| format!("GetActivateResult failed: {err}"))?;
    }
    activation_result
        .ok()
        .map_err(|err| format!("process loopback activation failed: {err}"))?;

    let unknown = activated_interface
        .ok_or_else(|| "process loopback activation returned no interface".to_string())?;
    let client = unknown
        .cast::<IAudioClient>()
        .map_err(|err| format!("activated interface is not IAudioClient: {err}"))?;
    drop(unknown);
    drop(operation);
    Ok(client)
}

#[cfg(windows)]
fn capture_source_worker(
    spec: AudioSourceSpec,
    buffer: Arc<SourceBuffer>,
    stop_flag: Arc<AtomicBool>,
    paused_flag: Arc<AtomicBool>,
) {
    let _com_guard = match ComGuard::initialize_mta() {
        Ok(guard) => guard,
        Err(err) => {
            eprintln!("warning: failed to initialize COM for audio source {spec:?}: {err}");
            return;
        }
    };

    let mut last_warning: Option<Instant> = None;
    while !stop_flag.load(Ordering::Relaxed) {
        let result = prepare_capture(&spec)
            .and_then(|prepared| run_capture_session(prepared, &buffer, &stop_flag, &paused_flag));
        match result {
            Ok(()) => break,
            Err(err) => {
                if last_warning.is_none_or(|when| when.elapsed() >= WARNING_INTERVAL) {
                    eprintln!(
                        "warning: audio source {spec:?} unavailable ({err}); emitting silence and retrying"
                    );
                    last_warning = Some(Instant::now());
                }
                sleep_interruptible(PROCESS_RETRY_INTERVAL, &stop_flag);
            }
        }
    }
}

#[cfg(windows)]
fn sleep_interruptible(duration: Duration, stop_flag: &Arc<AtomicBool>) {
    let started = Instant::now();
    while started.elapsed() < duration && !stop_flag.load(Ordering::Relaxed) {
        let remaining = duration - started.elapsed();
        std::thread::sleep(remaining.min(Duration::from_millis(20)));
    }
}

#[cfg(windows)]
struct InverseTargetWatch {
    name: String,
    captured_process_id: Option<u32>,
}

#[cfg(windows)]
struct PreparedCapture {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    format: WaveFormatInfo,
    inverse_target: Option<InverseTargetWatch>,
}

#[cfg(windows)]
fn prepare_capture(spec: &AudioSourceSpec) -> Result<PreparedCapture, String> {
    match spec {
        AudioSourceSpec::Device(name) => prepare_device_capture(name),
        AudioSourceSpec::App(name) => {
            let process_id = find_target_process_id(name)
                .ok_or_else(|| format!("process '{name}' is not running"))?;
            prepare_process_capture(
                process_id,
                PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            )
        }
        AudioSourceSpec::AppInverse(name) => {
            if name.is_empty() {
                prepare_device_capture("Default output")
            } else if let Some(process_id) = find_target_process_id(name) {
                let mut prepared = prepare_process_capture(
                    process_id,
                    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
                )?;
                prepared.inverse_target = Some(InverseTargetWatch {
                    name: name.clone(),
                    captured_process_id: Some(process_id),
                });
                Ok(prepared)
            } else {
                let mut prepared = prepare_device_capture("Default output")?;
                prepared.inverse_target = Some(InverseTargetWatch {
                    name: name.clone(),
                    captured_process_id: None,
                });
                Ok(prepared)
            }
        }
    }
}

#[cfg(windows)]
fn prepare_process_capture(
    process_id: u32,
    loopback_mode: PROCESS_LOOPBACK_MODE,
) -> Result<PreparedCapture, String> {
    let client = activate_process_loopback_client(process_id, loopback_mode)?;
    let mut wave_format = WAVEFORMATEX::default();
    wave_format.wFormatTag = WAVE_FORMAT_IEEE_FLOAT as u16;
    wave_format.nChannels = AUDIO_CHANNELS;
    wave_format.nSamplesPerSec = AUDIO_SAMPLE_RATE;
    wave_format.wBitsPerSample = 32;
    wave_format.nBlockAlign = AUDIO_CHANNELS * 4;
    wave_format.nAvgBytesPerSec = AUDIO_SAMPLE_RATE * u32::from(wave_format.nBlockAlign);
    wave_format.cbSize = 0;

    unsafe {
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                0,
                0,
                &wave_format,
                None,
            )
            .map_err(|err| format!("failed to initialize process loopback audio client: {err}"))?;
    }

    let capture = unsafe { client.GetService::<IAudioCaptureClient>() }
        .map_err(|err| format!("failed to get process loopback capture service: {err}"))?;

    Ok(PreparedCapture {
        client,
        capture,
        format: WaveFormatInfo {
            encoding: PcmEncoding::Float32,
            channels: AUDIO_CHANNELS as usize,
            sample_rate: AUDIO_SAMPLE_RATE,
            channel_mask: 0x3,
            block_align: 8,
        },
        inverse_target: None,
    })
}

#[cfg(windows)]
struct DeviceSelection {
    device: IMMDevice,
    loopback: bool,
    description: String,
}

#[cfg(windows)]
fn prepare_device_capture(name: &str) -> Result<PreparedCapture, String> {
    let selection = resolve_device(name)?;
    let client =
        unsafe { selection.device.Activate::<IAudioClient>(CLSCTX_ALL, None) }.map_err(|err| {
            format!(
                "failed to activate audio device '{}': {err}",
                selection.description
            )
        })?;
    let mix_format_ptr = unsafe { client.GetMixFormat() }.map_err(|err| {
        format!(
            "failed to get mix format for '{}': {err}",
            selection.description
        )
    })?;
    if mix_format_ptr.is_null() {
        return Err(format!(
            "device '{}' returned a null mix format",
            selection.description
        ));
    }

    let format = unsafe { parse_wave_format(mix_format_ptr) };
    let stream_flags = if selection.loopback {
        AUDCLNT_STREAMFLAGS_LOOPBACK
    } else {
        0
    };
    let initialize_result = unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            stream_flags,
            CAPTURE_BUFFER_DURATION_100NS,
            0,
            mix_format_ptr,
            None,
        )
    };
    unsafe { CoTaskMemFree(Some(mix_format_ptr.cast())) };
    initialize_result.map_err(|err| {
        format!(
            "failed to initialize audio client for '{}': {err}",
            selection.description
        )
    })?;

    let format = format?;
    validate_wave_format(format)?;
    let capture = unsafe { client.GetService::<IAudioCaptureClient>() }.map_err(|err| {
        format!(
            "failed to get capture service for '{}': {err}",
            selection.description
        )
    })?;

    Ok(PreparedCapture {
        client,
        capture,
        format,
        inverse_target: None,
    })
}

#[cfg(windows)]
fn validate_wave_format(format: WaveFormatInfo) -> Result<(), String> {
    if format.channels == 0 {
        return Err("audio format has zero channels".to_string());
    }
    if format.sample_rate == 0 {
        return Err("audio format has a zero sample rate".to_string());
    }
    let expected_align = format.channels * format.encoding.bytes_per_sample();
    if format.block_align != expected_align {
        return Err(format!(
            "unsupported audio block align {} (expected {expected_align})",
            format.block_align
        ));
    }
    Ok(())
}

#[cfg(windows)]
unsafe fn parse_wave_format(format_ptr: *const WAVEFORMATEX) -> Result<WaveFormatInfo, String> {
    let format = unsafe { ptr::read_unaligned(format_ptr) };
    let tag = u32::from(format.wFormatTag);
    let bits = format.wBitsPerSample;
    let mut channel_mask = 0;
    let mut effective_tag = tag;

    if tag == WAVE_FORMAT_EXTENSIBLE {
        if format.cbSize < 22 {
            return Err("truncated WAVE_FORMAT_EXTENSIBLE format".to_string());
        }
        let extensible = unsafe { ptr::read_unaligned(format_ptr.cast::<WAVEFORMATEXTENSIBLE>()) };
        channel_mask = extensible.dwChannelMask;
        let sub_format = extensible.SubFormat;
        if sub_format == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
            effective_tag = WAVE_FORMAT_IEEE_FLOAT;
        } else if sub_format == KSDATAFORMAT_SUBTYPE_PCM {
            effective_tag = windows::Win32::Media::Audio::WAVE_FORMAT_PCM;
        } else {
            return Err(format!(
                "unsupported extensible audio subtype {:?}",
                sub_format
            ));
        }
    }

    let encoding = if effective_tag == WAVE_FORMAT_IEEE_FLOAT && bits == 32 {
        PcmEncoding::Float32
    } else if effective_tag == windows::Win32::Media::Audio::WAVE_FORMAT_PCM {
        match bits {
            16 => PcmEncoding::Int16,
            24 => PcmEncoding::Int24,
            32 => PcmEncoding::Int32,
            _ => return Err(format!("unsupported PCM bit depth {bits}")),
        }
    } else {
        return Err(format!(
            "unsupported audio format tag {tag} with {bits}-bit samples"
        ));
    };

    Ok(WaveFormatInfo {
        encoding,
        channels: usize::from(format.nChannels),
        sample_rate: format.nSamplesPerSec,
        channel_mask,
        block_align: usize::from(format.nBlockAlign),
    })
}

#[cfg(windows)]
fn resolve_device(name: &str) -> Result<DeviceSelection, String> {
    let enumerator = create_device_enumerator()?;
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();

    if lower == "default output" {
        let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
            .map_err(|err| format!("failed to get default output endpoint: {err}"))?;
        return Ok(DeviceSelection {
            device,
            loopback: true,
            description: "Default output".to_string(),
        });
    }
    if lower == "default input" {
        let device = unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }
            .map_err(|err| format!("failed to get default input endpoint: {err}"))?;
        return Ok(DeviceSelection {
            device,
            loopback: false,
            description: "Default input".to_string(),
        });
    }

    if lower.starts_with("output:") {
        let id = &trimmed["output:".len()..];
        let device = get_device_by_id(&enumerator, id)
            .map_err(|err| format!("failed to open output endpoint '{id}': {err}"))?;
        return Ok(DeviceSelection {
            device,
            loopback: true,
            description: format!("output:{id}"),
        });
    }
    if lower.starts_with("input:") {
        let id = &trimmed["input:".len()..];
        let device = get_device_by_id(&enumerator, id)
            .map_err(|err| format!("failed to open input endpoint '{id}': {err}"))?;
        return Ok(DeviceSelection {
            device,
            loopback: false,
            description: format!("input:{id}"),
        });
    }

    if let Some((device, description)) = find_endpoint_by_id_or_name(&enumerator, eRender, trimmed)?
    {
        return Ok(DeviceSelection {
            device,
            loopback: true,
            description,
        });
    }
    if let Some((device, description)) =
        find_endpoint_by_id_or_name(&enumerator, eCapture, trimmed)?
    {
        return Ok(DeviceSelection {
            device,
            loopback: false,
            description,
        });
    }

    Err(format!("no active audio endpoint matching '{trimmed}'"))
}

#[cfg(windows)]
fn create_device_enumerator() -> Result<IMMDeviceEnumerator, String> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .map_err(|err| format!("failed to create MMDeviceEnumerator: {err}"))
}

#[cfg(windows)]
fn get_device_by_id(enumerator: &IMMDeviceEnumerator, id: &str) -> Result<IMMDevice, String> {
    let wide = wide_null_terminated(id);
    unsafe { enumerator.GetDevice(PCWSTR::from_raw(wide.as_ptr())) }
        .map_err(|err| format!("GetDevice failed: {err}"))
}

#[cfg(windows)]
fn find_endpoint_by_id_or_name(
    enumerator: &IMMDeviceEnumerator,
    data_flow: EDataFlow,
    needle: &str,
) -> Result<Option<(IMMDevice, String)>, String> {
    let collection = unsafe { enumerator.EnumAudioEndpoints(data_flow, DEVICE_STATE_ACTIVE) }
        .map_err(|err| format!("failed to enumerate audio endpoints: {err}"))?;
    let count = unsafe { collection.GetCount() }
        .map_err(|err| format!("failed to count audio endpoints: {err}"))?;

    for index in 0..count {
        let device = match unsafe { collection.Item(index) } {
            Ok(device) => device,
            Err(_) => continue,
        };
        let id = endpoint_id(&device).unwrap_or_default();
        let friendly_name = endpoint_friendly_name(&device).unwrap_or_default();
        if strings_equal_insensitive(&id, needle)
            || strings_equal_insensitive(&friendly_name, needle)
        {
            let description = if friendly_name.is_empty() {
                id
            } else {
                friendly_name
            };
            return Ok(Some((device, description)));
        }
    }

    Ok(None)
}

#[cfg(windows)]
fn endpoint_id(device: &IMMDevice) -> Result<String, String> {
    let id = unsafe { device.GetId() }.map_err(|err| format!("GetId failed: {err}"))?;
    unsafe { take_pwstr(id) }
}

#[cfg(windows)]
fn endpoint_friendly_name(device: &IMMDevice) -> Result<String, String> {
    let store = unsafe { device.OpenPropertyStore(STGM_READ) }
        .map_err(|err| format!("OpenPropertyStore failed: {err}"))?;
    let mut property = unsafe { store.GetValue(&PKEY_Device_FriendlyName) }
        .map_err(|err| format!("GetValue(PKEY_Device_FriendlyName) failed: {err}"))?;

    let parsed = (|| {
        let allocated = unsafe { PropVariantToStringAlloc(&property) }
            .map_err(|err| format!("PropVariantToStringAlloc failed: {err}"))?;
        unsafe { take_pwstr(allocated) }
    })();
    let _ = unsafe { PropVariantClear(&mut property) };
    parsed
}

#[cfg(windows)]
unsafe fn take_pwstr(pwstr: PWSTR) -> Result<String, String> {
    if pwstr.is_null() {
        return Ok(String::new());
    }
    let value = unsafe { pwstr.to_string() };
    unsafe { CoTaskMemFree(Some(pwstr.as_ptr().cast())) };
    value.map_err(|err| format!("invalid UTF-16 device string: {err}"))
}

#[cfg(windows)]
fn wide_null_terminated(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn strings_equal_insensitive(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right) || left.to_lowercase() == right.to_lowercase()
}

#[cfg(windows)]
struct SnapshotHandle(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for SnapshotHandle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

#[cfg(windows)]
#[derive(Clone, Copy)]
struct ProcessEntry {
    process_id: u32,
    parent_process_id: u32,
}

#[cfg(windows)]
fn find_target_process_id(name: &str) -> Option<u32> {
    let entries = find_matching_processes(name).ok()?;
    if entries.is_empty() {
        return None;
    }

    let matching_ids: HashSet<u32> = entries.iter().map(|entry| entry.process_id).collect();
    entries
        .iter()
        .filter(|entry| !matching_ids.contains(&entry.parent_process_id))
        .map(|entry| entry.process_id)
        .min()
        .or_else(|| entries.iter().map(|entry| entry.process_id).min())
}

#[cfg(windows)]
fn find_matching_processes(name: &str) -> Result<Vec<ProcessEntry>, String> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
        .map_err(|err| format!("CreateToolhelp32Snapshot failed: {err}"))?;
    let _snapshot = SnapshotHandle(snapshot);
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..PROCESSENTRY32W::default()
    };

    if unsafe { Process32FirstW(snapshot, &mut entry) }.is_err() {
        return Ok(Vec::new());
    }

    let mut matches = Vec::new();
    loop {
        let executable = utf16_array_to_string(&entry.szExeFile);
        if process_names_match(name, &executable) {
            matches.push(ProcessEntry {
                process_id: entry.th32ProcessID,
                parent_process_id: entry.th32ParentProcessID,
            });
        }
        if unsafe { Process32NextW(snapshot, &mut entry) }.is_err() {
            break;
        }
    }

    Ok(matches)
}

#[cfg(windows)]
fn utf16_array_to_string(value: &[u16]) -> String {
    let end = value
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(value.len());
    String::from_utf16_lossy(&value[..end])
}

#[cfg(windows)]
fn run_capture_session(
    prepared: PreparedCapture,
    buffer: &Arc<SourceBuffer>,
    stop_flag: &Arc<AtomicBool>,
    paused_flag: &Arc<AtomicBool>,
) -> Result<(), String> {
    unsafe { prepared.client.Start() }
        .map_err(|err| format!("failed to start audio client: {err}"))?;
    let result = run_capture_loop(&prepared, buffer, stop_flag, paused_flag);
    let _ = unsafe { prepared.client.Stop() };
    result
}

#[cfg(windows)]
fn run_capture_loop(
    prepared: &PreparedCapture,
    buffer: &Arc<SourceBuffer>,
    stop_flag: &Arc<AtomicBool>,
    paused_flag: &Arc<AtomicBool>,
) -> Result<(), String> {
    let mut resampler = LinearResampler::new(prepared.format.sample_rate, AUDIO_SAMPLE_RATE);
    let channels = prepared.format.channels;
    let encoding = prepared.format.encoding;
    let bytes_per_frame = prepared.format.block_align.max(1);
    let channel_mask = prepared.format.channel_mask;
    let mut last_inverse_transition_check = Instant::now();

    while !stop_flag.load(Ordering::Relaxed) {
        if let Some(watch) = &prepared.inverse_target
            && last_inverse_transition_check.elapsed() >= INVERSE_TRANSITION_CHECK_INTERVAL
        {
            last_inverse_transition_check = Instant::now();
            let target_state_changed = match watch.captured_process_id {
                Some(process_id) => find_matching_processes(&watch.name)
                    .map(|entries| entries.iter().all(|entry| entry.process_id != process_id))
                    .unwrap_or(false),
                None => find_target_process_id(&watch.name).is_some(),
            };
            if target_state_changed {
                return Err(if watch.captured_process_id.is_none() {
                    format!(
                        "inverse audio target '{}' started; reopening capture to exclude it",
                        watch.name
                    )
                } else {
                    format!(
                        "inverse audio target '{}' exited; reopening capture as system audio",
                        watch.name
                    )
                });
            }
        }

        let packet_size = match unsafe { prepared.capture.GetNextPacketSize() } {
            Ok(packet_size) => packet_size,
            Err(err) => return Err(capture_error("GetNextPacketSize failed", &err)),
        };

        if packet_size == 0 {
            std::thread::sleep(Duration::from_millis(3));
            continue;
        }

        let mut remaining_packet_size = packet_size;
        while remaining_packet_size > 0 && !stop_flag.load(Ordering::Relaxed) {
            let mut data = ptr::null_mut::<u8>();
            let mut frames = 0_u32;
            let mut flags = 0_u32;
            unsafe {
                prepared
                    .capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                    .map_err(|err| capture_error("GetBuffer failed", &err))?;
            }

            if !paused_flag.load(Ordering::Relaxed) && frames > 0 {
                let stereo = if flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null()
                {
                    vec![0.0_f32; frames as usize * 2]
                } else {
                    let byte_len = frames as usize * bytes_per_frame;
                    let bytes = unsafe { std::slice::from_raw_parts(data, byte_len) };
                    let decoded = decode_pcm_interleaved(bytes, encoding, channels);
                    convert_to_stereo(&decoded, channels, channel_mask)
                };

                let mut resampled = Vec::new();
                resampler.process(&stereo, &mut resampled);
                buffer.push_interleaved_stereo(&resampled);
            }

            unsafe {
                prepared
                    .capture
                    .ReleaseBuffer(frames)
                    .map_err(|err| capture_error("ReleaseBuffer failed", &err))?;
            }

            remaining_packet_size = match unsafe { prepared.capture.GetNextPacketSize() } {
                Ok(next) => next,
                Err(err) => return Err(capture_error("GetNextPacketSize failed", &err)),
            };
        }
    }

    Ok(())
}

#[cfg(windows)]
fn capture_error(context: &str, err: &windows_core::Error) -> String {
    if err.code() == AUDCLNT_E_DEVICE_INVALIDATED {
        format!("{context}: audio device was invalidated or unplugged")
    } else {
        format!("{context}: {err}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 0.001,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn decodes_float32_pcm() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0.5_f32.to_le_bytes());
        bytes.extend_from_slice(&(-0.25_f32).to_le_bytes());
        let decoded = decode_pcm_interleaved(&bytes, PcmEncoding::Float32, 2);
        assert_eq!(decoded.len(), 2);
        assert_close(decoded[0], 0.5);
        assert_close(decoded[1], -0.25);
    }

    #[test]
    fn decodes_int16_pcm() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&16384_i16.to_le_bytes());
        bytes.extend_from_slice(&(-8192_i16).to_le_bytes());
        let decoded = decode_pcm_interleaved(&bytes, PcmEncoding::Int16, 2);
        assert_close(decoded[0], 0.5);
        assert_close(decoded[1], -0.25);
    }

    #[test]
    fn decodes_int24_pcm() {
        let bytes = [
            0x00, 0x00, 0x40, // +0.5
            0x00, 0x00, 0xc0, // -0.5
        ];
        let decoded = decode_pcm_interleaved(&bytes, PcmEncoding::Int24, 2);
        assert_close(decoded[0], 0.5);
        assert_close(decoded[1], -0.5);
    }

    #[test]
    fn decodes_int32_pcm() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(1_i32 << 30).to_le_bytes());
        bytes.extend_from_slice(&(-(1_i32 << 29)).to_le_bytes());
        let decoded = decode_pcm_interleaved(&bytes, PcmEncoding::Int32, 2);
        assert_close(decoded[0], 0.5);
        assert_close(decoded[1], -0.25);
    }

    #[test]
    fn upmixes_mono_to_stereo() {
        let stereo = convert_to_stereo(&[0.25, -0.5], 1, 0);
        assert_eq!(stereo, vec![0.25, 0.25, -0.5, -0.5]);
    }

    #[test]
    fn downmixes_5_1_to_stereo() {
        let frame = [1.0, 1.0, 0.5, 0.9, 0.5, 0.5];
        let stereo = convert_to_stereo(&frame, 6, 0x3f);
        assert_eq!(stereo.len(), 2);
        let expected = 1.0 + 0.5 * std::f32::consts::FRAC_1_SQRT_2 * 2.0;
        assert_close(stereo[0], expected);
        assert_close(stereo[1], expected);
    }

    #[test]
    fn resamples_44_1_to_48_khz_with_stable_length_and_continuity() {
        let input_frames = 4410;
        let mut input = Vec::with_capacity(input_frames * 2);
        for frame in 0..input_frames {
            let sample = (frame as f32 * 2.0 * std::f32::consts::PI * 50.0 / 44_100.0).sin();
            input.extend_from_slice(&[sample, sample * 0.75]);
        }

        let mut resampler = LinearResampler::new(44_100, 48_000);
        let mut output = Vec::new();
        for chunk in input.chunks(317 * 2) {
            resampler.process(chunk, &mut output);
        }

        let output_frames = output.len() / 2;
        assert!(
            (4797..=4801).contains(&output_frames),
            "unexpected resampled frame count {output_frames}"
        );
        for pair in output.as_chunks::<2>().0.windows(2) {
            let left_delta = (pair[1][0] - pair[0][0]).abs();
            let right_delta = (pair[1][1] - pair[0][1]).abs();
            assert!(left_delta < 0.02, "left channel discontinuity {left_delta}");
            assert!(
                right_delta < 0.02,
                "right channel discontinuity {right_delta}"
            );
        }
    }

    #[test]
    fn mixes_multiple_sources_and_clamps_without_overflow() {
        let first = vec![0.8_f32, 0.8, -0.8, -0.8];
        let second = vec![0.7_f32, 0.7, -0.7, -0.7];
        let mixed = mix_sources_to_i16(&[&first, &second], 2);
        assert_eq!(mixed, vec![i16::MAX, i16::MAX, -32767, -32767]);

        let positive = vec![0.75_f32, 0.75];
        let negative = vec![-0.75_f32, -0.75];
        let cancelled = mix_sources_to_i16(&[&positive, &negative], 1);
        assert_eq!(cancelled, vec![0, 0]);
    }

    #[test]
    fn catchup_due_count_represents_every_missed_interval() {
        assert_eq!(due_chunk_count(0, 0), 1);
        assert_eq!(due_chunk_count(1, 0), 0);
        assert_eq!(due_chunk_count(1, CHUNK_DURATION_100NS), 1);
        assert_eq!(due_chunk_count(2, 10 * CHUNK_DURATION_100NS), 9);
        assert_eq!(due_chunk_count(2, 10 * CHUNK_DURATION_100NS - 1), 8);
        assert_eq!(due_chunk_count(7, 3 * CHUNK_DURATION_100NS), 0);
    }

    #[test]
    fn starved_catchup_chunks_are_emitted_as_silence() {
        let source = Arc::new(SourceBuffer::default());
        source.push_interleaved_stereo(&[0.75, -0.75]);
        source.drain();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut emitted = 2;
        assert!(emit_mixed_chunk(
            0,
            &[source],
            CHUNK_FRAMES * 2,
            &mut emitted,
            &tx
        ));
        assert_eq!(emitted, 3);
        let chunk = rx.recv().unwrap();
        assert_eq!(chunk.pts_100ns, 2 * CHUNK_DURATION_100NS);
        assert!(chunk.samples.iter().all(|sample| *sample == 0));
        assert_eq!(chunk.samples.len(), CHUNK_FRAMES * 2);
    }

    #[test]
    fn invalid_inverse_source_combinations_are_rejected_before_thread_start() {
        let tracks = vec![vec![
            AudioSourceSpec::AppInverse("one.exe".to_owned()),
            AudioSourceSpec::AppInverse("two.exe".to_owned()),
        ]];
        let stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let paused_offset = Arc::new(AtomicI64::new(0));
        let (tx, _rx) = std::sync::mpsc::channel();
        let err = match AudioCapture::start(tracks, stop, paused, paused_offset, Instant::now(), tx)
        {
            Ok(_) => panic!("invalid inverse combination unexpectedly started"),
            Err(err) => err,
        };
        assert!(err.contains("multiple app-inverse sources"), "{err}");
    }

    #[test]
    fn matches_process_names_case_insensitively_with_or_without_exe() {
        assert!(process_names_match("firefox", "firefox.exe"));
        assert!(process_names_match("firefox.exe", "firefox.exe"));
        assert!(process_names_match("FIREFOX.EXE", "firefox.exe"));
        assert!(process_names_match("firefox", "FIREFOX.EXE"));
        assert!(process_names_match("firefox", "Firefox.Exe"));
        assert!(!process_names_match("firefox", "chrome.exe"));
        assert!(!process_names_match("", "firefox.exe"));
    }
}
