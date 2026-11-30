//! Orchestrates the native Windows capture, encode, mux, replay and RTMP pipeline.

use std::collections::{HashSet, VecDeque};
use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};

use super::args;
use super::audio::AudioCapture;
use super::capture::ScreenCapturer;
use super::encoder::{AudioEncoder, VideoEncoder, quality_to_bitrate_and_qp};
use super::mux::OutputMuxer;
use super::replay::{self, ReplayBuffer};
use super::rtmp::RtmpPublisher;
use super::types::{
    AAC_LC_48KHZ_STEREO_ASC, AUDIO_CHANNELS, AUDIO_SAMPLE_RATE, CaptureRequest, CapturedAudioChunk,
    EncodedAudioPacket, EncodedVideoCodec, EncodedVideoPacket, HNS_PER_SEC, ReplayEvent,
    StreamConfig,
};
use crate::gsr::{RecorderExit, RunMode};

const TIMERR_NOERROR: u32 = 0;

/// Raising the timer resolution makes the short sleeps in the frame pacing loop
/// accurate enough for 60/120/144 fps capture. Windows restores the process-wide
/// resolution when the guard is dropped.
struct TimerResolutionGuard {
    enabled: bool,
}

impl TimerResolutionGuard {
    fn new() -> Self {
        let enabled = unsafe { timeBeginPeriod(1) } == TIMERR_NOERROR;
        if !enabled {
            eprintln!("warning: timeBeginPeriod(1) failed; capture pacing may be less smooth");
        }
        Self { enabled }
    }
}

impl Drop for TimerResolutionGuard {
    fn drop(&mut self) {
        if self.enabled {
            unsafe {
                timeEndPeriod(1);
            }
        }
    }
}

#[derive(Clone)]
struct PipelineShared {
    stop_flag: Arc<AtomicBool>,
    paused_flag: Arc<AtomicBool>,
    paused_offset_100ns: Arc<AtomicI64>,
    save_replay_count: Arc<AtomicU64>,
    replay_events: Arc<Mutex<VecDeque<ReplayEvent>>>,
}

/// A running native Windows recorder.
pub struct WindowsRecorder {
    shared: PipelineShared,
    thread: Option<JoinHandle<RecorderExit>>,
    exit: Option<RecorderExit>,
}

impl WindowsRecorder {
    /// Starts the recorder pipeline. Initialization is synchronous from the
    /// caller's point of view: invalid targets, encoder failures, unwritable
    /// outputs and unreachable RTMP hosts are returned before `Ok` is produced.
    pub fn spawn(args: &[String]) -> io::Result<Self> {
        let request = args::parse_capture_request(args)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;

        let shared = PipelineShared {
            stop_flag: Arc::new(AtomicBool::new(false)),
            paused_flag: Arc::new(AtomicBool::new(false)),
            paused_offset_100ns: Arc::new(AtomicI64::new(0)),
            save_replay_count: Arc::new(AtomicU64::new(0)),
            replay_events: Arc::new(Mutex::new(VecDeque::new())),
        };
        let thread_shared = shared.clone();
        let (startup_tx, startup_rx) = mpsc::sync_channel::<Result<(), String>>(1);

        let thread = thread::Builder::new()
            .name("gsr-win-pipeline".to_owned())
            .spawn(move || pipeline_main(request, thread_shared, startup_tx))?;

        match startup_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                shared,
                thread: Some(thread),
                exit: None,
            }),
            Ok(Err(err)) => {
                let _ = thread.join();
                Err(io::Error::other(err))
            }
            Err(_) => {
                let _ = thread.join();
                Err(io::Error::other(
                    "Windows recorder pipeline exited before reporting startup status",
                ))
            }
        }
    }

    /// Toggles pause/unpause. Video and audio timestamps resume without a jump.
    pub fn toggle_pause(&self) {
        self.shared.paused_flag.fetch_xor(true, Ordering::SeqCst);
    }

    /// Requests that the current replay buffer is written to disk.
    pub fn save_replay(&self) {
        self.shared.save_replay_count.fetch_add(1, Ordering::SeqCst);
    }

    /// Drains replay-save completion notifications produced since the last call.
    #[allow(dead_code)]
    pub fn drain_replay_events(&self) -> Vec<ReplayEvent> {
        let mut events = self
            .shared
            .replay_events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        events.drain(..).collect()
    }

    fn join_thread(&mut self, wait: bool) -> Option<RecorderExit> {
        if let Some(exit) = self.exit.clone() {
            return Some(exit);
        }
        let should_join = self
            .thread
            .as_ref()
            .is_some_and(|thread| wait || thread.is_finished());
        if !should_join {
            return None;
        }
        let thread = self.thread.take()?;
        let exit = thread.join().unwrap_or(RecorderExit {
            code: 1,
            success: false,
            error_message: Some("recorder pipeline thread panicked".to_string()),
        });
        self.exit = Some(exit.clone());
        Some(exit)
    }

    /// Stops the pipeline and waits for finalization and any in-flight replay save.
    pub fn stop(&mut self) -> Option<RecorderExit> {
        self.shared.stop_flag.store(true, Ordering::SeqCst);
        self.join_thread(true)
    }

    /// Non-blocking exit check used by the UI timer.
    pub fn try_wait(&mut self) -> Option<RecorderExit> {
        self.join_thread(false)
    }
}

impl Drop for WindowsRecorder {
    fn drop(&mut self) {
        self.shared.stop_flag.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn pipeline_main(
    request: CaptureRequest,
    shared: PipelineShared,
    startup_tx: SyncSender<Result<(), String>>,
) -> RecorderExit {
    let _timer_resolution = TimerResolutionGuard::new();

    let mut state = match PipelineState::new(request, shared) {
        Ok(state) => state,
        Err(err) => {
            let error_message = err.clone();
            let _ = startup_tx.send(Err(err));
            return RecorderExit {
                code: 1,
                success: false,
                error_message: Some(error_message),
            };
        }
    };

    if startup_tx.send(Ok(())).is_err() {
        return RecorderExit {
            code: 1,
            success: false,
            error_message: Some("recorder startup receiver disconnected".to_string()),
        };
    }

    let runtime_result = state.run();
    state.shared.stop_flag.store(true, Ordering::SeqCst);
    let finish_result = state.finish();

    let error = runtime_result.err().or_else(|| finish_result.err());
    if let Some(err) = error {
        eprintln!("Windows recorder pipeline failed: {err}");
        RecorderExit {
            code: 1,
            success: false,
            error_message: Some(err),
        }
    } else {
        RecorderExit {
            code: 0,
            success: true,
            error_message: None,
        }
    }
}

enum PendingPacket {
    Video(EncodedVideoPacket),
    Audio(EncodedAudioPacket),
}

struct PipelineState {
    req: CaptureRequest,
    shared: PipelineShared,
    capturer: ScreenCapturer,
    video_encoder: VideoEncoder,
    audio_encoders: Vec<AudioEncoder>,
    audio_capture: Option<AudioCapture>,
    audio_rx: Receiver<CapturedAudioChunk>,
    stream_config: StreamConfig,
    start_instant: Instant,
    muxer: Option<OutputMuxer>,
    rtmp: Option<RtmpPublisher>,
    replay_buffer: Option<ReplayBuffer>,
    replay_savers: Vec<JoinHandle<Result<PathBuf, String>>>,
    reserved_replay_paths: HashSet<PathBuf>,
    last_replay_save_count: u64,
    pending_packets: Vec<PendingPacket>,
    pause_started: Option<Instant>,
    pause_base_offset_100ns: i64,
}

impl PipelineState {
    fn new(req: CaptureRequest, shared: PipelineShared) -> Result<Self, String> {
        let capturer = ScreenCapturer::new(
            &req.target,
            req.scale_size,
            req.color_range == "full",
            req.record_cursor,
        )?;
        let (width, height) = capturer.output_size();

        let requested_codec = match req.mode {
            RunMode::Streaming => EncodedVideoCodec::H264,
            RunMode::Recording | RunMode::Replay => match req.video_codec.as_str() {
                "hevc" | "hevc_10bit" | "hevc_hdr" => EncodedVideoCodec::Hevc,
                "av1" | "av1_10bit" | "av1_hdr" => EncodedVideoCodec::Av1,
                _ => EncodedVideoCodec::H264,
            },
        };
        let prefer_gpu = req.encoder != "cpu";
        let (bitrate_bps, quality_value) =
            quality_to_bitrate_and_qp(&req.quality, req.cbr, width, height, req.fps);
        let video_encoder = VideoEncoder::new(
            requested_codec,
            width,
            height,
            req.fps,
            bitrate_bps,
            req.cbr,
            quality_value,
            prefer_gpu,
            req.color_range == "full",
            req.video_codec == "auto",
        )?;

        let audio_tracks = req.audio_tracks.clone();
        if req.mode == RunMode::Streaming && audio_tracks.len() > 1 {
            return Err(format!(
                "RTMP streaming supports at most one audio track, but {} were configured",
                audio_tracks.len()
            ));
        }
        let mut audio_encoders = Vec::with_capacity(audio_tracks.len());
        for track_index in 0..audio_tracks.len() {
            audio_encoders.push(AudioEncoder::new(track_index, 192_000)?);
        }

        let audio_specific_config = audio_encoders
            .first()
            .map(AudioEncoder::audio_specific_config)
            .unwrap_or_else(|| AAC_LC_48KHZ_STEREO_ASC.to_vec());
        let stream_config = StreamConfig {
            video_codec: video_encoder.codec(),
            width,
            height,
            fps: req.fps,
            bitrate_bps,
            video_sequence_header: video_encoder.sequence_header().to_vec(),
            audio_track_count: audio_encoders.len(),
            audio_sample_rate: AUDIO_SAMPLE_RATE,
            audio_channels: AUDIO_CHANNELS,
            audio_bitrate_bps: 192_000,
            audio_specific_config,
        };

        let mut muxer = None;
        let mut rtmp = None;
        let mut replay_buffer = None;
        match req.mode {
            RunMode::Recording => {
                let output = Path::new(&req.output);
                if stream_config.video_sequence_header.is_empty() {
                    validate_recording_output(output)?;
                } else {
                    muxer = Some(OutputMuxer::create(output, &req.container, &stream_config)?);
                }
            }
            RunMode::Replay => {
                validate_replay_output_dir(Path::new(&req.output))?;
                replay_buffer = Some(ReplayBuffer::new(req.replay_secs));
            }
            RunMode::Streaming => {
                rtmp = Some(RtmpPublisher::connect(&req.output, &stream_config)?);
            }
        }

        // Audio capture starts last: no fallible initialization step after this
        // point can leak its worker threads.
        let (audio_tx, audio_rx) = mpsc::channel();
        let start_instant = Instant::now();
        let audio_capture = AudioCapture::start(
            audio_tracks,
            Arc::clone(&shared.stop_flag),
            Arc::clone(&shared.paused_flag),
            Arc::clone(&shared.paused_offset_100ns),
            start_instant,
            audio_tx,
        )?;

        let last_replay_save_count = shared.save_replay_count.load(Ordering::SeqCst);
        Ok(Self {
            req,
            shared,
            capturer,
            video_encoder,
            audio_encoders,
            audio_capture: Some(audio_capture),
            audio_rx,
            stream_config,
            start_instant,
            muxer,
            rtmp,
            replay_buffer,
            replay_savers: Vec::new(),
            reserved_replay_paths: HashSet::new(),
            last_replay_save_count,
            pending_packets: Vec::new(),
            pause_started: None,
            pause_base_offset_100ns: 0,
        })
    }

    fn run(&mut self) -> Result<(), String> {
        let fps = self.req.fps.max(1);
        let frame_interval = Duration::from_secs_f64(1.0 / fps as f64);
        let frame_duration_100ns = (HNS_PER_SEC + i64::from(fps) / 2) / i64::from(fps);
        let timeout_ms = ((1000 / fps) / 2).clamp(1, 33);

        while !self.shared.stop_flag.load(Ordering::SeqCst) {
            self.process_replay_requests();

            if self.shared.paused_flag.load(Ordering::SeqCst) {
                if self.pause_started.is_none() {
                    self.pause_started = Some(Instant::now());
                    self.pause_base_offset_100ns =
                        self.shared.paused_offset_100ns.load(Ordering::SeqCst);
                }
                if let Some(started) = self.pause_started {
                    let paused = duration_to_100ns(started.elapsed());
                    self.shared.paused_offset_100ns.store(
                        self.pause_base_offset_100ns.saturating_add(paused),
                        Ordering::SeqCst,
                    );
                }
                // Do not drain audio_rx here. Mixer threads stop emitting while
                // the pause flag is set, so chunks already in the channel were
                // produced for the pre-pause active timeline and must still be
                // encoded on resume/finalization. Since no new chunks are produced
                // during pause, leaving this small bounded backlog queued does not
                // grow memory with pause duration.
                thread::sleep(Duration::from_millis(15));
                continue;
            }

            if let Some(started) = self.pause_started.take() {
                let paused = duration_to_100ns(started.elapsed());
                self.shared.paused_offset_100ns.store(
                    self.pause_base_offset_100ns.saturating_add(paused),
                    Ordering::SeqCst,
                );
            }

            let frame_started = Instant::now();
            let pts_100ns = self.active_pts_100ns();
            let frame = self
                .capturer
                .capture_frame(pts_100ns, frame_duration_100ns, timeout_ms)?;
            let video_packets = self.video_encoder.encode(&frame)?;
            self.refresh_sequence_header();
            for packet in video_packets {
                self.dispatch_video(packet)?;
            }
            self.encode_pending_audio()?;

            let elapsed = frame_started.elapsed();
            if elapsed < frame_interval {
                thread::sleep(frame_interval - elapsed);
            }
        }

        Ok(())
    }

    fn active_pts_100ns(&self) -> i64 {
        duration_to_100ns(self.start_instant.elapsed())
            .saturating_sub(self.shared.paused_offset_100ns.load(Ordering::SeqCst))
            .max(0)
    }

    fn refresh_sequence_header(&mut self) {
        let header = self.video_encoder.sequence_header();
        if !header.is_empty() {
            self.stream_config.video_sequence_header = header.to_vec();
        }
    }

    fn encode_pending_audio(&mut self) -> Result<(), String> {
        while let Ok(chunk) = self.audio_rx.try_recv() {
            let track_index = chunk.track_index;
            let Some(encoder) = self.audio_encoders.get_mut(track_index) else {
                return Err(format!("received audio for unknown track {track_index}"));
            };
            for packet in encoder.encode(&chunk)? {
                self.dispatch_audio(packet)?;
            }
        }
        Ok(())
    }

    fn dispatch_video(&mut self, packet: EncodedVideoPacket) -> Result<(), String> {
        match self.req.mode {
            RunMode::Recording => {
                if self.ensure_recording_muxer()? {
                    if let Some(muxer) = &mut self.muxer {
                        muxer.write_video(&packet)?;
                    }
                } else {
                    self.pending_packets.push(PendingPacket::Video(packet));
                }
                Ok(())
            }
            RunMode::Replay => {
                if let Some(buffer) = &mut self.replay_buffer {
                    buffer.push_video(packet);
                }
                Ok(())
            }
            RunMode::Streaming => {
                let Some(rtmp) = &mut self.rtmp else {
                    return Err("RTMP publisher is not initialized".to_owned());
                };
                rtmp.send_video(&packet)
            }
        }
    }

    fn dispatch_audio(&mut self, packet: EncodedAudioPacket) -> Result<(), String> {
        match self.req.mode {
            RunMode::Recording => {
                if self.ensure_recording_muxer()? {
                    if let Some(muxer) = &mut self.muxer {
                        muxer.write_audio(&packet)?;
                    }
                } else {
                    self.pending_packets.push(PendingPacket::Audio(packet));
                }
                Ok(())
            }
            RunMode::Replay => {
                if let Some(buffer) = &mut self.replay_buffer {
                    buffer.push_audio(packet);
                }
                Ok(())
            }
            RunMode::Streaming => {
                let Some(rtmp) = &mut self.rtmp else {
                    return Err("RTMP publisher is not initialized".to_owned());
                };
                rtmp.send_audio(&packet)
            }
        }
    }

    /// Opens the recording muxer once the encoder has exposed SPS/PPS/VPS. Very
    /// early packets (most often audio produced while an asynchronous hardware
    /// MFT still has no video output ready) are retained and flushed in order.
    fn ensure_recording_muxer(&mut self) -> Result<bool, String> {
        if self.muxer.is_some() {
            return Ok(true);
        }
        if self.stream_config.video_sequence_header.is_empty() {
            return Ok(false);
        }

        let mut muxer = OutputMuxer::create(
            Path::new(&self.req.output),
            &self.req.container,
            &self.stream_config,
        )?;
        for pending in self.pending_packets.drain(..) {
            match pending {
                PendingPacket::Video(packet) => muxer.write_video(&packet)?,
                PendingPacket::Audio(packet) => muxer.write_audio(&packet)?,
            }
        }
        self.muxer = Some(muxer);
        Ok(true)
    }

    fn process_replay_requests(&mut self) {
        if self.req.mode != RunMode::Replay {
            return;
        }
        self.reap_finished_replay_savers();

        let count = self.shared.save_replay_count.load(Ordering::SeqCst);
        if count == self.last_replay_save_count {
            return;
        }
        if !self.replay_savers.is_empty() {
            // Serialize snapshot copies/muxing. Leave last_replay_save_count
            // unchanged so one trailing save with the newest counter is started
            // after the active saver finishes; repeated hotkeys coalesce into it.
            return;
        }
        self.last_replay_save_count = count;

        let Some(buffer) = &self.replay_buffer else {
            return;
        };
        let snapshot = buffer.snapshot();
        let output_path = self.next_replay_path();
        let mut config = self.stream_config.clone();
        let sequence_header = self.video_encoder.sequence_header();
        if !sequence_header.is_empty() {
            config.video_sequence_header = sequence_header.to_vec();
        }
        let container = self.req.container.clone();

        let saver = thread::Builder::new()
            .name("gsr-win-replay-save".to_owned())
            .spawn(move || {
                let result = replay::save_snapshot(snapshot, &output_path, &container, &config);
                result.map(|()| output_path)
            });
        match saver {
            Ok(handle) => self.replay_savers.push(handle),
            Err(err) => {
                let error = format!("failed to spawn replay saver thread: {err}");
                eprintln!("warning: {error}");
                self.push_replay_event(ReplayEvent::Failed { error });
            }
        }
    }

    fn next_replay_path(&mut self) -> PathBuf {
        let extension = match self.req.container.as_str() {
            "matroska" => "mkv",
            "mpegts" => "ts",
            "hls" => "m3u8",
            other => other,
        };
        let directory = Path::new(&self.req.output);
        let stem = format!("Replay_{}", crate::gsr::get_date_str());

        let mut candidate = directory.join(format!("{stem}.{extension}"));
        let mut suffix = 2u32;
        while candidate.exists() || self.reserved_replay_paths.contains(&candidate) {
            candidate = directory.join(format!("{stem}_{suffix}.{extension}"));
            suffix += 1;
        }
        self.reserved_replay_paths.insert(candidate.clone());
        candidate
    }

    fn reap_finished_replay_savers(&mut self) {
        let mut index = 0usize;
        while index < self.replay_savers.len() {
            if self.replay_savers[index].is_finished() {
                let handle = self.replay_savers.swap_remove(index);
                self.record_replay_save_result(handle);
            } else {
                index += 1;
            }
        }
    }

    fn join_replay_savers(&mut self) {
        let handles = std::mem::take(&mut self.replay_savers);
        for handle in handles {
            self.record_replay_save_result(handle);
        }
    }

    fn push_replay_event(&self, event: ReplayEvent) {
        self.shared
            .replay_events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(event);
    }

    fn record_replay_save_result(&self, handle: JoinHandle<Result<PathBuf, String>>) {
        let event = match handle.join() {
            Ok(Ok(path)) => ReplayEvent::Completed { path },
            Ok(Err(error)) => {
                eprintln!("warning: failed to save replay: {error}");
                ReplayEvent::Failed { error }
            }
            Err(_) => {
                let error = "replay saver thread panicked".to_owned();
                eprintln!("warning: {error}");
                ReplayEvent::Failed { error }
            }
        };
        self.push_replay_event(event);
    }

    fn finish(&mut self) -> Result<(), String> {
        self.shared.stop_flag.store(true, Ordering::SeqCst);
        // A save hotkey can race the final frame-loop iteration with the stop
        // request. Honor it before the replay buffer is discarded rather than
        // only when another loop iteration happens to start.
        self.process_replay_requests();
        if let Some(audio_capture) = self.audio_capture.take() {
            audio_capture.stop();
        }

        let encode_result = (|| {
            self.encode_pending_audio()?;
            let video_packets = self.video_encoder.finish()?;
            self.refresh_sequence_header();
            for packet in video_packets {
                self.dispatch_video(packet)?;
            }
            for track_index in 0..self.audio_encoders.len() {
                let packets = self.audio_encoders[track_index].finish()?;
                for packet in packets {
                    self.dispatch_audio(packet)?;
                }
            }
            Ok(())
        })();

        let output_result = self.finish_output();
        self.join_replay_savers();
        // If a hotkey arrived while another save was serialized, start the single
        // coalesced trailing save now that the earlier saver has finished.
        self.process_replay_requests();
        self.join_replay_savers();

        match (encode_result, output_result) {
            (Err(err), _) => Err(err),
            (Ok(()), Err(err)) => Err(err),
            (Ok(()), Ok(())) => Ok(()),
        }
    }

    fn finish_output(&mut self) -> Result<(), String> {
        match self.req.mode {
            RunMode::Recording => {
                self.refresh_sequence_header();
                if !self.ensure_recording_muxer()? {
                    return Err(
                        "video encoder did not produce a sequence header before shutdown"
                            .to_owned(),
                    );
                }
                let Some(muxer) = self.muxer.take() else {
                    return Err("recording muxer is not initialized".to_owned());
                };
                muxer.finish()
            }
            RunMode::Replay => Ok(()),
            RunMode::Streaming => {
                if let Some(rtmp) = self.rtmp.take() {
                    rtmp.finish();
                }
                Ok(())
            }
        }
    }
}

fn duration_to_100ns(duration: Duration) -> i64 {
    (duration.as_nanos() / 100).min(i64::MAX as u128) as i64
}

fn validate_recording_output(path: &Path) -> Result<(), String> {
    if path.as_os_str().is_empty() {
        return Err("recording output path is empty".to_owned());
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.is_dir()
    {
        return Err(format!(
            "recording output directory {} does not exist",
            parent.display()
        ));
    }

    // Probe writability without truncation or a create/delete race. create_new
    // proves that a missing path can be created; an already-existing path is only
    // opened for write access. Actual replacement is deferred to muxer creation,
    // after expensive encoder/capture initialization has succeeded.
    let created_by_probe = match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => {
            drop(file);
            true
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            OpenOptions::new()
                .write(true)
                .truncate(false)
                .open(path)
                .map_err(|err| format!("cannot open recording output {}: {err}", path.display()))?;
            false
        }
        Err(err) => {
            return Err(format!(
                "cannot open recording output {}: {err}",
                path.display()
            ));
        }
    };
    if created_by_probe {
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}

fn validate_replay_output_dir(path: &Path) -> Result<(), String> {
    if !path.is_dir() {
        return Err(format!(
            "replay output directory {} does not exist",
            path.display()
        ));
    }
    let probe = path.join(format!(
        ".gsr-write-probe-{}-{}",
        std::process::id(),
        std::thread::current().name().unwrap_or("pipeline")
    ));
    std::fs::write(&probe, b"").map_err(|err| {
        format!(
            "replay output directory {} is not writable: {err}",
            path.display()
        )
    })?;
    let _ = std::fs::remove_file(probe);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};

    static LIVE_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    fn temp_test_dir(name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "gsr-win-pipeline-{name}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn base_args(output: &Path) -> Vec<String> {
        let mut args = strings(&[
            "-w", "screen", "-c", "mp4", "-k", "h264", "-ac", "aac", "-f", "30", "-cursor", "yes",
            "-cr", "limited", "-encoder", "gpu", "-o",
        ]);
        args.push(output.to_string_lossy().into_owned());
        args.extend(strings(&["-q", "medium"]));
        args
    }

    fn assert_valid_mp4(path: &Path) {
        let metadata = std::fs::metadata(path).expect("output file metadata");
        assert!(
            metadata.len() > 4 * 1024,
            "{} is too small: {} bytes",
            path.display(),
            metadata.len()
        );
        let bytes = std::fs::read(path).expect("read output file");
        assert!(
            bytes.len() >= 12,
            "{} is shorter than an ISO BMFF header",
            path.display()
        );
        assert_eq!(
            &bytes[4..8],
            b"ftyp",
            "{} does not start with an ISO BMFF ftyp box",
            path.display()
        );
    }

    #[test]
    fn output_writability_probe_does_not_truncate_existing_file() {
        let directory = temp_test_dir("probe");
        let output = directory.join("existing.mp4");
        std::fs::write(&output, b"important existing bytes").unwrap();
        validate_recording_output(&output).unwrap();
        assert_eq!(std::fs::read(&output).unwrap(), b"important existing bytes");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn live_recording_mp4_smoke() {
        let _lock = LIVE_TEST_LOCK.lock().unwrap();
        let directory = temp_test_dir("recording");
        let output = directory.join("recording.mp4");
        let args = base_args(&output);

        let mut recorder = WindowsRecorder::spawn(&args).expect("start live recording");
        thread::sleep(Duration::from_millis(350));
        recorder.toggle_pause();
        thread::sleep(Duration::from_millis(250));
        recorder.toggle_pause();
        thread::sleep(Duration::from_millis(400));
        let exit = recorder.stop().expect("recording exit status");

        assert!(exit.success, "recording failed with code {}", exit.code);
        assert_valid_mp4(&output);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn live_replay_save_smoke() {
        let _lock = LIVE_TEST_LOCK.lock().unwrap();
        let directory = temp_test_dir("replay");
        let mut args = base_args(&directory);
        let insert_at = args.len() - 2;
        args.splice(insert_at..insert_at, strings(&["-r", "5"]));

        let mut recorder = WindowsRecorder::spawn(&args).expect("start live replay");
        thread::sleep(Duration::from_millis(2500));
        recorder.save_replay();
        let exit = recorder.stop().expect("replay exit status");

        assert!(exit.success, "replay failed with code {}", exit.code);
        let replay_file = std::fs::read_dir(&directory)
            .expect("read replay directory")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("Replay_") && name.ends_with(".mp4"))
            })
            .expect("a Replay_*.mp4 file was written");
        assert_valid_mp4(&replay_file);
        let _ = std::fs::remove_dir_all(directory);
    }
}
