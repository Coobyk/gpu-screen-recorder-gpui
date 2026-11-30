//! Shared types connecting the Windows capture, audio, encoder, muxer, replay,
//! and RTMP streaming modules.

use std::path::PathBuf;

use crate::gsr::RunMode;

/// Completion notification for an asynchronous replay save.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayEvent {
    /// The replay file was fully muxed at this output path.
    Completed { path: PathBuf },
    /// The replay could not be saved. The error is diagnostic text only.
    Failed { error: String },
}

/// Parsed recording/replay/streaming request (mirrors the CLI arguments built by
/// `app.rs` for `gpu-screen-recorder`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureRequest {
    pub mode: RunMode,
    /// Target identifier: monitor name (e.g. `DISPLAY1`), `"screen"`, `"focused"`, etc.
    pub target: String,
    /// Container name (`"mp4"`, `"matroska"`, `"flv"`, `"mov"`, `"mpegts"`, `"hls"`, `"webm"`).
    pub container: String,
    /// Requested video codec (`"auto"`, `"h264"`, `"hevc"`, `"hevc_10bit"`, `"hevc_hdr"`,
    /// `"av1"`, `"av1_10bit"`, `"av1_hdr"`, `"vp8"`, `"vp9"`).
    pub video_codec: String,
    /// Requested audio codec (`"opus"`, `"aac"`).
    pub audio_codec: String,
    /// Target frames per second.
    pub fps: u32,
    /// Whether to draw the cursor into captured frames.
    pub record_cursor: bool,
    /// Color range (`"limited"` or `"full"`).
    pub color_range: String,
    /// Replay buffer duration in seconds (only used in `RunMode::Replay`).
    pub replay_secs: u32,
    /// `"gpu"` or `"cpu"`.
    pub encoder: String,
    /// Output file path (Recording), directory (Replay), or URL (Streaming).
    pub output: String,
    /// Bitrate mode: `true` for CBR (`-bm cbr`), `false` for quality preset.
    pub cbr: bool,
    /// Quality preset (`"medium"`, `"high"`, `"very_high"`, `"ultra"`) or bitrate in kbps when `cbr == true`.
    pub quality: String,
    /// Framerate mode (`"auto"`, `"cfr"`, `"vfr"`).
    pub framerate_mode: String,
    /// Audio track specifications. Each outer element is one output audio track;
    /// each inner `Vec` lists sources mixed together into that track.
    pub audio_tracks: Vec<Vec<AudioSourceSpec>>,
    /// Optional scaled output resolution `(width, height)` (`-s WxH`).
    pub scale_size: Option<(u32, u32)>,
}

/// One audio source inside a track.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioSourceSpec {
    /// Audio device by name (`"Default output"`, `"Default input"`, or device id/name).
    Device(String),
    /// Per-application audio by process name (e.g. `"firefox.exe"` or `"firefox"`).
    App(String),
    /// Inverted per-application audio (all system audio except these apps).
    AppInverse(String),
}

/// One captured NV12 video frame ready for encoding.
#[derive(Clone, Debug)]
pub struct CapturedVideoFrame {
    pub width: u32,
    pub height: u32,
    /// Presentation timestamp in 100-nanosecond units (Media Foundation HNS).
    pub pts_100ns: i64,
    /// Frame duration in 100-nanosecond units.
    pub duration_100ns: i64,
    /// Tightly packed NV12 plane data: Y plane (`width * height`) followed by
    /// interleaved UV plane (`width * height / 2`).
    pub nv12: Vec<u8>,
}

/// One captured PCM audio chunk (48 kHz, stereo, 16-bit signed little-endian).
#[derive(Clone, Debug)]
pub struct CapturedAudioChunk {
    /// 0-based track index (0 for merged mode, `0..N` for split tracks).
    pub track_index: usize,
    /// Presentation timestamp in 100-nanosecond units.
    pub pts_100ns: i64,
    /// Duration in 100-nanosecond units.
    #[allow(dead_code)]
    pub duration_100ns: i64,
    /// Interleaved stereo `i16` samples (`L, R, L, R, ...`).
    pub samples: Vec<i16>,
}

/// Video codec selected by the encoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncodedVideoCodec {
    H264,
    Hevc,
    Av1,
}

/// One compressed video access unit emitted by the video encoder.
#[derive(Clone, Debug)]
pub struct EncodedVideoPacket {
    pub codec: EncodedVideoCodec,
    pub pts_100ns: i64,
    pub dts_100ns: i64,
    pub duration_100ns: i64,
    pub is_keyframe: bool,
    /// Annex-B bitstream payload (start-code prefixed NAL units for H.264/HEVC,
    /// or OBU stream for AV1).
    pub data: Vec<u8>,
}

/// One compressed audio frame emitted by the audio encoder (raw AAC-LC frame, no ADTS header).
#[derive(Clone, Debug)]
pub struct EncodedAudioPacket {
    pub track_index: usize,
    pub pts_100ns: i64,
    pub duration_100ns: i64,
    pub data: Vec<u8>,
}

/// Stream-level codec parameters needed by muxers and RTMP.
#[derive(Clone, Debug)]
pub struct StreamConfig {
    pub video_codec: EncodedVideoCodec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
    /// Annex-B SPS/PPS (H.264), VPS/SPS/PPS (HEVC), or sequence header OBU (AV1).
    pub video_sequence_header: Vec<u8>,
    pub audio_track_count: usize,
    pub audio_sample_rate: u32,
    pub audio_channels: u16,
    pub audio_bitrate_bps: u32,
    /// 2-byte ISO 14496-3 AudioSpecificConfig for AAC-LC (e.g. `[0x11, 0x90]` for 48 kHz stereo).
    pub audio_specific_config: Vec<u8>,
}

/// Standard 48 kHz stereo AAC-LC AudioSpecificConfig:
/// objectType = 2 (AAC-LC, 5 bits: 00010), freqIndex = 3 (48000 Hz, 4 bits: 0011),
/// channelConfig = 2 (stereo, 4 bits: 0010), padding = 000 -> 0x11, 0x90.
pub const AAC_LC_48KHZ_STEREO_ASC: [u8; 2] = [0x11, 0x90];

/// Number of 100-nanosecond ticks per second.
pub const HNS_PER_SEC: i64 = 10_000_000;

/// Standard audio sample rate used throughout the Windows capture/encode pipeline.
pub const AUDIO_SAMPLE_RATE: u32 = 48_000;

/// Standard audio channel count (stereo).
pub const AUDIO_CHANNELS: u16 = 2;
