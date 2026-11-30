use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rune::{AppHandle, TextEdit, Tray, TrayIcon, TrayItem, Tx};
use rune_kit::NumberFieldState;

use crate::config::{self, Config};
use crate::gsr::{self, GsrInfo};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Common,
    Record,
    Replay,
    Stream,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectKey {
    RecordArea,
    View,
    Quality,
    Codec,
    AudioCodec,
    ColorRange,
    FramerateMode,
    StreamService,
    RecordContainer,
    ReplayContainer,
    CustomContainer,
    AudioDevice(u64),
    AudioApp(u64),
}

pub enum AudioRowKind {
    Device { selected: usize },
    App { selected: usize },
    Custom { input: Box<TextEdit> },
}

pub struct AudioRow {
    pub id: u64,
    pub kind: AudioRowKind,
}

pub struct DialogState {
    pub title: String,
    pub message: String,
}

#[derive(Clone, Debug)]
pub struct ProcessExit {
    pub code: i32,
    pub success: bool,
    pub error_message: Option<String>,
}

impl ProcessExit {
    pub fn from_status(status: Option<gsr::RecorderExit>) -> Self {
        match status {
            Some(status) => Self {
                code: status.code,
                success: status.success,
                error_message: status.error_message,
            },
            None => Self {
                code: -1,
                success: true,
                error_message: None,
            },
        }
    }

    pub fn failure_message(&self, fallback: &str) -> String {
        match self.error_message.as_deref() {
            Some(detail) if !detail.trim().is_empty() => {
                format!("{}: {detail}", fallback.trim_end_matches('.'))
            }
            _ => fallback.to_owned(),
        }
    }
}

pub enum RecorderControl {
    Real(Recorder),
    #[cfg(test)]
    Fake(FakeRecorder),
}

use crate::gsr::Recorder;

impl RecorderControl {
    pub fn spawn(args: &[String]) -> std::io::Result<Self> {
        Recorder::spawn(args).map(Self::Real)
    }

    pub fn stop(&mut self) -> Option<gsr::RecorderExit> {
        match self {
            Self::Real(recorder) => recorder.stop(),
            #[cfg(test)]
            Self::Fake(recorder) => recorder.stop(),
        }
    }

    pub fn try_wait(&mut self) -> Option<gsr::RecorderExit> {
        match self {
            Self::Real(recorder) => recorder.try_wait(),
            #[cfg(test)]
            Self::Fake(recorder) => recorder.try_wait(),
        }
    }

    pub fn toggle_pause(&self) {
        match self {
            Self::Real(recorder) => recorder.toggle_pause(),
            #[cfg(test)]
            Self::Fake(recorder) => recorder.toggle_pause(),
        }
    }

    pub fn save_replay(&self) {
        match self {
            Self::Real(recorder) => recorder.save_replay(),
            #[cfg(test)]
            Self::Fake(recorder) => recorder.save_replay(),
        }
    }
}

#[cfg(test)]
#[derive(Default)]
pub struct FakeRecorder {
    pub stop_exit: Option<gsr::RecorderExit>,
    pub wait_exit: Option<gsr::RecorderExit>,
}

#[cfg(test)]
impl FakeRecorder {
    fn stop(&mut self) -> Option<gsr::RecorderExit> {
        Some(self.stop_exit.clone().unwrap_or(gsr::RecorderExit {
            code: 0,
            success: true,
            error_message: None,
        }))
    }

    fn try_wait(&mut self) -> Option<gsr::RecorderExit> {
        self.wait_exit.clone()
    }

    fn toggle_pause(&self) {}

    fn save_replay(&self) {}
}

#[derive(Clone)]
pub struct TrayLink {
    tray: Arc<Mutex<Option<Tray>>>,
}

impl Default for TrayLink {
    fn default() -> Self {
        Self {
            tray: Arc::new(Mutex::new(None)),
        }
    }
}

impl TrayLink {
    pub fn install(&self, tray: Tray) {
        *self.tray.lock().unwrap_or_else(|e| e.into_inner()) = Some(tray);
    }

    pub fn remove(&self) {
        let _ = self.tray.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    fn update(&self, menu: Vec<TrayItem>, recording: bool, paused: bool) {
        let guard = self.tray.lock().unwrap_or_else(|e| e.into_inner());
        let Some(tray) = guard.as_ref() else { return };
        tray.set_menu(menu);
        tray.set_tooltip("GPU Screen Recorder");
        if let Err(err) = tray.set_icon(tray_icon(recording, paused)) {
            eprintln!("warning: failed to update tray icon: {err}");
        }
    }
}

pub struct GsrState {
    pub config: Config,
    pub gsr_info: GsrInfo,
    pub page: Page,
    pub record_area: usize,
    pub view: usize,
    pub quality: usize,
    pub codec: usize,
    pub audio_codec: usize,
    pub color_range: usize,
    pub framerate_mode: usize,
    pub change_video_resolution: bool,
    pub restore_portal_session: bool,
    pub split_audio: bool,
    pub invert_app_audio: bool,
    pub record_cursor: bool,
    pub overclock: bool,
    pub show_started_notifications: bool,
    pub show_stopped_notifications: bool,
    pub show_saved_notifications: bool,
    pub hide_window_when_recording: bool,
    pub record_container: usize,
    pub replay_container: usize,
    pub custom_container: usize,
    pub stream_service: usize,
    pub area_width: NumberFieldState,
    pub area_height: NumberFieldState,
    pub video_width: NumberFieldState,
    pub video_height: NumberFieldState,
    pub fps: NumberFieldState,
    pub video_bitrate: NumberFieldState,
    pub replay_time: NumberFieldState,
    pub record_dir: TextEdit,
    pub replay_dir: TextEdit,
    pub youtube_key: TextEdit,
    pub twitch_key: TextEdit,
    pub custom_url: TextEdit,
    pub reveal_youtube_key: bool,
    pub reveal_twitch_key: bool,
    pub audio_rows: Vec<AudioRow>,
    pub next_audio_row_id: u64,
    pub audio_inputs: Vec<gsr::AudioInput>,
    pub application_audio: Vec<String>,
    pub open_select: Option<SelectKey>,
    pub dialog: Option<DialogState>,
    pub startup_error: Option<(String, String)>,
    pub recorder: Option<RecorderControl>,
    pub recording: bool,
    pub paused: bool,
    pub replaying: bool,
    pub streaming: bool,
    pub prev_exit_status: i32,
    pub record_start: Option<Instant>,
    pub paused_offset: Duration,
    pub pause_started: Option<Instant>,
    pub current_filename: String,
    pub record_timer: String,
    pub replay_timer: String,
    pub stream_timer: String,
    pub window_hidden: bool,
    pub tray_link: TrayLink,
    pub app_handle: Option<AppHandle<GsrState>>,
    pub persist_config: bool,
    pub shutdown_finalized: bool,
    pub window_title_synced: bool,
}

impl GsrState {
    pub fn new(
        config: Config,
        config_empty: bool,
        gsr_info: GsrInfo,
        startup_error: Option<(String, String)>,
    ) -> Self {
        Self::with_audio(
            config,
            config_empty,
            gsr_info,
            startup_error,
            gsr::list_audio_devices(),
            gsr::list_application_audio(),
        )
    }

    pub fn with_audio(
        config: Config,
        config_empty: bool,
        gsr_info: GsrInfo,
        startup_error: Option<(String, String)>,
        audio_inputs: Vec<gsr::AudioInput>,
        application_audio: Vec<String>,
    ) -> Self {
        let main = config.main_config.clone();
        let replay = config.replay_config.clone();
        let mut state = Self {
            record_area: 0,
            view: index_of(
                VIEWS,
                if main.advanced_view {
                    "advanced"
                } else {
                    "simple"
                },
            ),
            quality: index_of(QUALITIES, &normalize(&main.quality, QUALITIES, "very_high")),
            codec: 0,
            audio_codec: index_of(
                AUDIO_CODECS,
                &normalize(&main.audio_codec, AUDIO_CODECS, "opus"),
            ),
            color_range: index_of(
                COLOR_RANGES,
                &normalize(&main.color_range, COLOR_RANGES, "limited"),
            ),
            framerate_mode: index_of(
                FRAMERATE_MODES,
                &normalize(&main.framerate_mode, FRAMERATE_MODES, "auto"),
            ),
            change_video_resolution: main.change_video_resolution,
            restore_portal_session: main.restore_portal_session,
            split_audio: !main.merge_audio_tracks,
            invert_app_audio: main.record_app_audio_inverted,
            record_cursor: main.record_cursor,
            overclock: main.overclock,
            show_started_notifications: main.show_recording_started_notifications,
            show_stopped_notifications: main.show_recording_stopped_notifications,
            show_saved_notifications: main.show_recording_saved_notifications,
            hide_window_when_recording: main.hide_window_when_recording,
            record_container: 0,
            replay_container: 0,
            custom_container: 0,
            stream_service: index_of(STREAM_SERVICES, &config.streaming_config.streaming_service),
            area_width: NumberFieldState::new(
                Some(nonzero_or(main.record_area_width, 1920) as f64),
            ),
            area_height: NumberFieldState::new(Some(
                nonzero_or(main.record_area_height, 1080) as f64
            )),
            video_width: NumberFieldState::new(Some(nonzero_or(main.video_width, 1920) as f64)),
            video_height: NumberFieldState::new(Some(nonzero_or(main.video_height, 1080) as f64)),
            fps: NumberFieldState::new(Some((if main.fps <= 0 { 60 } else { main.fps }) as f64)),
            video_bitrate: NumberFieldState::new(Some(
                (if main.video_bitrate <= 0 {
                    15000
                } else {
                    main.video_bitrate
                }) as f64,
            )),
            replay_time: NumberFieldState::new(Some(replay.replay_time.clamp(5, 1200) as f64)),
            record_dir: TextEdit::new(if config.record_config.save_directory.is_empty() {
                config::get_videos_dir().to_string_lossy().into_owned()
            } else {
                config.record_config.save_directory.clone()
            }),
            replay_dir: TextEdit::new(if config.replay_config.save_directory.is_empty() {
                config::get_videos_dir().to_string_lossy().into_owned()
            } else {
                config.replay_config.save_directory.clone()
            }),
            youtube_key: TextEdit::new(config.streaming_config.youtube.stream_key.clone()),
            twitch_key: TextEdit::new(config.streaming_config.twitch.stream_key.clone()),
            custom_url: TextEdit::new(config.streaming_config.custom.url.clone()),
            reveal_youtube_key: false,
            reveal_twitch_key: false,
            audio_rows: Vec::new(),
            next_audio_row_id: 1,
            audio_inputs,
            application_audio,
            open_select: None,
            dialog: None,
            startup_error,
            recorder: None,
            recording: false,
            paused: false,
            replaying: false,
            streaming: false,
            prev_exit_status: -1,
            record_start: None,
            paused_offset: Duration::ZERO,
            pause_started: None,
            current_filename: String::new(),
            record_timer: "00:00:00".into(),
            replay_timer: "00:00:00".into(),
            stream_timer: "00:00:00".into(),
            window_hidden: false,
            tray_link: TrayLink::default(),
            app_handle: None,
            persist_config: true,
            shutdown_finalized: false,
            window_title_synced: false,
            config,
            gsr_info,
            page: Page::Common,
        };

        let areas = state.record_areas();
        let wanted = if state.config.main_config.record_area_option.is_empty() {
            areas
                .first()
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| "portal".into())
        } else {
            state.config.main_config.record_area_option.clone()
        };
        state.record_area = index_of_owned(&areas, &wanted);

        let codecs = state.codec_options();
        let wanted = state.config.main_config.codec.clone();
        let wanted = if wanted.is_empty() {
            "auto"
        } else {
            wanted.as_str()
        };
        state.codec = index_of_owned(&codecs, wanted);
        state.record_container = container_index(
            &state.container_options(),
            &state.config.record_config.container,
        );
        state.replay_container = container_index(
            &state.container_options(),
            &state.config.replay_config.container,
        );
        state.custom_container = container_index(
            &state.container_options(),
            &state.config.streaming_config.custom.container,
        );

        let inputs = state.config.main_config.audio_input.clone();
        for input in &inputs {
            if let Some(name) = input.strip_prefix("app:") {
                if let Some(pos) = state
                    .application_audio
                    .iter()
                    .position(|entry| entry.eq_ignore_ascii_case(name))
                {
                    state.push_audio_row(AudioRowKind::App { selected: pos });
                } else {
                    state.push_audio_row(AudioRowKind::Custom {
                        input: Box::new(TextEdit::new(name)),
                    });
                }
            } else {
                let name = input.strip_prefix("device:").unwrap_or(input);
                let selected = state
                    .audio_inputs
                    .iter()
                    .position(|candidate| candidate.name == name)
                    .unwrap_or(0);
                state.push_audio_row(AudioRowKind::Device { selected });
            }
        }
        if config_empty && state.audio_rows.is_empty() {
            let selected = state
                .audio_inputs
                .iter()
                .position(|candidate| candidate.name == "Default output")
                .unwrap_or(0);
            state.push_audio_row(AudioRowKind::Device { selected });
        }

        if !state.config.main_config.software_encoding_warning_shown
            && state
                .gsr_info
                .supported_video_codecs
                .has_no_hardware_codec()
        {
            state.config.main_config.software_encoding_warning_shown = true;
            state.view = index_of(VIEWS, "advanced");
            state.codec = index_of_owned(&state.codec_options(), "h264_software");
            state.dialog = Some(DialogState {
                title: "GPU Screen Recorder".into(),
                message: "Unable to find a hardware video encoder on your system, using software video encoder instead (slow!). If you have an AMD, Intel or NVIDIA GPU then your GPU driver may be too old or not installed correctly.".into(),
            });
        }
        state
    }

    pub fn push_audio_row(&mut self, kind: AudioRowKind) -> u64 {
        let id = self.next_audio_row_id;
        self.next_audio_row_id += 1;
        self.audio_rows.push(AudioRow { id, kind });
        id
    }

    pub fn remove_audio_row(&mut self, id: u64) {
        self.audio_rows.retain(|row| row.id != id);
    }

    pub fn audio_row_mut(&mut self, id: u64) -> Option<&mut AudioRow> {
        self.audio_rows.iter_mut().find(|row| row.id == id)
    }

    pub fn record_areas(&self) -> Vec<(String, String)> {
        let mut options = Vec::new();
        for monitor in &self.gsr_info.supported_capture_options.monitors {
            options.push((
                format!(
                    "Monitor {} ({}x{})",
                    monitor.name, monitor.width, monitor.height
                ),
                monitor.name.clone(),
            ));
        }
        if !self.on_windows() {
            let label = if self.gsr_info.supported_capture_options.portal {
                "Desktop portal (HDR not supported)"
            } else {
                "Desktop portal (Not available on your system)"
            };
            options.push((label.into(), "portal".into()));
        }
        options
    }

    pub fn container_options(&self) -> Vec<(String, String)> {
        let mut options: Vec<(String, String)> = gsr::SUPPORTED_CONTAINERS
            .iter()
            .filter(|container| {
                !self.on_windows() || matches!(container.name, "mp4" | "flv" | "matroska" | "mov")
            })
            .map(|container| (container.extension.into(), container.name.into()))
            .collect();
        if !self.on_windows()
            && (self.gsr_info.supported_video_codecs.vp8
                || self.gsr_info.supported_video_codecs.vp9)
        {
            options.push(("webm".into(), "webm".into()));
        }
        options
    }

    pub fn codec_options(&self) -> Vec<(String, String)> {
        let codecs = &self.gsr_info.supported_video_codecs;
        let mut options = vec![("Auto (Recommended)".to_owned(), "auto".to_owned())];
        if self.on_windows() {
            if codecs.h264 {
                options.push((
                    "H264 (Largest file size, best software compatibility)".into(),
                    "h264".into(),
                ));
            }
            if codecs.hevc {
                options.push(("HEVC".into(), "hevc".into()));
            }
            if codecs.h264_software {
                options.push((
                    "H264 Software Encoder (Not recommended, slow)".into(),
                    "h264_software".into(),
                ));
            }
            return options;
        }
        let mut push = |label: &str, id: &str, available: bool| {
            options.push((
                if available {
                    label.to_owned()
                } else {
                    format!("{label} (Not available on your system)")
                },
                id.into(),
            ));
        };
        push(
            "H264 (Largest file size, best software compatibility)",
            "h264",
            codecs.h264,
        );
        push("HEVC", "hevc", codecs.hevc);
        push("HEVC (10 bit, reduces banding)", "hevc_10bit", codecs.hevc);
        push("HEVC (HDR)", "hevc_hdr", codecs.hevc);
        push(
            "AV1 (Smallest file size, worst software compatibility)",
            "av1",
            codecs.av1,
        );
        push("AV1 (10 bit, reduces banding)", "av1_10bit", codecs.av1);
        push("AV1 (HDR)", "av1_hdr", codecs.av1);
        push("VP8", "vp8", codecs.vp8);
        push("VP9", "vp9", codecs.vp9);
        push(
            "H264 Software Encoder (Not recommended, slow)",
            "h264_software",
            codecs.h264_software,
        );
        options
    }

    pub fn options(&self, key: SelectKey) -> Vec<(String, String)> {
        match key {
            SelectKey::RecordArea => self.record_areas(),
            SelectKey::View => pairs(VIEWS),
            SelectKey::Quality => pairs(QUALITIES),
            SelectKey::Codec => self.codec_options(),
            SelectKey::AudioCodec => {
                if self.on_windows() {
                    pairs(&AUDIO_CODECS[1..])
                } else {
                    pairs(AUDIO_CODECS)
                }
            }
            SelectKey::ColorRange => pairs(COLOR_RANGES),
            SelectKey::FramerateMode => pairs(FRAMERATE_MODES),
            SelectKey::StreamService => pairs(STREAM_SERVICES),
            SelectKey::RecordContainer
            | SelectKey::ReplayContainer
            | SelectKey::CustomContainer => self.container_options(),
            SelectKey::AudioDevice(_) => self
                .audio_inputs
                .iter()
                .map(|input| (input.description.clone(), input.name.clone()))
                .collect(),
            SelectKey::AudioApp(_) => self
                .application_audio
                .iter()
                .map(|name| (name.clone(), name.clone()))
                .collect(),
        }
    }

    pub fn index(&self, key: SelectKey) -> usize {
        match key {
            SelectKey::RecordArea => self.record_area,
            SelectKey::View => self.view,
            SelectKey::Quality => self.quality,
            SelectKey::Codec => self.codec,
            SelectKey::AudioCodec => self.audio_codec,
            SelectKey::ColorRange => self.color_range,
            SelectKey::FramerateMode => self.framerate_mode,
            SelectKey::StreamService => self.stream_service,
            SelectKey::RecordContainer => self.record_container,
            SelectKey::ReplayContainer => self.replay_container,
            SelectKey::CustomContainer => self.custom_container,
            SelectKey::AudioDevice(row) => self
                .audio_rows
                .iter()
                .find(|r| r.id == row)
                .map(|r| match r.kind {
                    AudioRowKind::Device { selected } => selected,
                    _ => 0,
                })
                .unwrap_or(0),
            SelectKey::AudioApp(row) => self
                .audio_rows
                .iter()
                .find(|r| r.id == row)
                .map(|r| match r.kind {
                    AudioRowKind::App { selected } => selected,
                    _ => 0,
                })
                .unwrap_or(0),
        }
    }

    pub fn set_index(&mut self, key: SelectKey, index: usize) {
        match key {
            SelectKey::RecordArea => self.record_area = index,
            SelectKey::View => self.view = index,
            SelectKey::Quality => self.quality = index,
            SelectKey::Codec => self.codec = index,
            SelectKey::AudioCodec => self.audio_codec = index,
            SelectKey::ColorRange => self.color_range = index,
            SelectKey::FramerateMode => self.framerate_mode = index,
            SelectKey::StreamService => self.stream_service = index,
            SelectKey::RecordContainer => self.record_container = index,
            SelectKey::ReplayContainer => self.replay_container = index,
            SelectKey::CustomContainer => self.custom_container = index,
            SelectKey::AudioDevice(row) => {
                if let Some(row) = self.audio_row_mut(row)
                    && let AudioRowKind::Device { selected } = &mut row.kind
                {
                    *selected = index;
                }
            }
            SelectKey::AudioApp(row) => {
                if let Some(row) = self.audio_row_mut(row)
                    && let AudioRowKind::App { selected } = &mut row.kind
                {
                    *selected = index;
                }
            }
        }
        if key == SelectKey::View {
            self.config.main_config.advanced_view = self.value_of(SelectKey::View) == "advanced";
        }
    }

    pub fn value_of(&self, key: SelectKey) -> String {
        let options = self.options(key);
        if options.is_empty() {
            return String::new();
        }
        options[self.index(key).min(options.len() - 1)].1.clone()
    }

    pub fn label_of(&self, key: SelectKey) -> String {
        let options = self.options(key);
        if options.is_empty() {
            return String::new();
        }
        options[self.index(key).min(options.len() - 1)].0.clone()
    }

    pub fn read_int(&self, field: &NumberFieldState, min: i32, max: i32, fallback: i32) -> i32 {
        field
            .text()
            .trim()
            .parse::<i32>()
            .unwrap_or(fallback)
            .clamp(min, max)
    }

    pub fn is_advanced(&self) -> bool {
        self.value_of(SelectKey::View) == "advanced"
    }
    pub fn supports_app_audio(&self) -> bool {
        self.gsr_info.system_info.supports_app_audio
    }
    pub fn on_wayland(&self) -> bool {
        self.gsr_info.system_info.display_server == gsr::DisplayServer::Wayland
    }
    pub fn on_x11(&self) -> bool {
        self.gsr_info.system_info.display_server == gsr::DisplayServer::X11
    }
    pub fn on_windows(&self) -> bool {
        self.gsr_info.system_info.display_server == gsr::DisplayServer::Windows
    }
    pub fn capture_active(&self) -> bool {
        self.recorder.is_some() || self.recording || self.replaying || self.streaming
    }

    pub fn notify(&self, title: &str, body: impl Into<String>, urgent: bool) {
        let notification = rune_notify::Notification::new("gpu-screen-recorder", title)
            .body(body.into())
            .sound(urgent);
        if !rune_notify::post(&notification) {
            eprintln!("notification: {title}");
        }
    }

    pub fn set_page(&mut self, page: Page) {
        self.page = page;
        self.sync_tray();
    }

    pub fn sync_tray(&self) {
        self.tray_link.update(
            tray_menu(self),
            self.recording || self.replaying || self.streaming,
            self.paused,
        );
    }

    pub fn toggle_window(&mut self, _tx: &mut Tx) {
        if self.window_hidden {
            if let Some(handle) = &self.app_handle {
                handle.open();
            }
            self.window_hidden = false;
        } else if let Some(handle) = &self.app_handle {
            handle.hide();
            self.window_hidden = true;
        } else {
            self.window_hidden = true;
        }
        self.sync_tray();
    }

    pub fn hide_window_for_capture(&mut self, tx: &mut Tx) {
        if !self.hide_window_when_recording {
            return;
        }
        if let Some(handle) = &self.app_handle {
            handle.hide();
        } else {
            tx.minimize();
        }
        self.window_hidden = true;
    }

    pub fn shutdown(&mut self, tx: &mut Tx) {
        self.finalize_shutdown();
        tx.quit();
    }

    pub fn finalize_shutdown(&mut self) {
        if self.shutdown_finalized {
            return;
        }
        if let Some(recorder) = self.recorder.as_mut() {
            recorder.stop();
        }
        self.recorder = None;
        self.save_config();
        self.tray_link.remove();
        crate::mark_shutdown_complete();
        self.shutdown_finalized = true;
    }

    pub fn tick(&mut self) -> bool {
        let exited = match self.recorder.as_mut() {
            Some(recorder) => recorder.try_wait(),
            None => None,
        };
        if let Some(status) = exited {
            self.recorder = None;
            let exit = ProcessExit::from_status(Some(status));
            if self.replaying {
                self.finish_replay(exit);
            } else if self.recording {
                self.finish_recording(exit);
            } else if self.streaming {
                self.finish_streaming(exit);
            }
            return true;
        }

        let mut changed = false;
        if (self.streaming || self.replaying)
            && let Some(start) = self.record_start
        {
            let text = format_elapsed(start.elapsed());
            if self.streaming && self.stream_timer != text {
                self.stream_timer = text.clone();
                changed = true;
            }
            if self.replaying && self.replay_timer != text {
                self.replay_timer = text;
                changed = true;
            }
        }
        if self.recording
            && !self.paused
            && let Some(start) = self.record_start
        {
            let text = format_elapsed(start.elapsed().saturating_sub(self.paused_offset));
            if self.record_timer != text {
                self.record_timer = text;
                changed = true;
            }
        }
        changed
    }
}

pub fn poll(state: &mut GsrState, _clock: f64, tx: &mut Tx) -> bool {
    if state.capture_active() {
        tx.wake_after(Duration::from_millis(200));
    }
    let mut changed = state.tick();
    if !state.window_title_synced {
        tx.set_title(format!(
            "GPU Screen Recorder | Running on {}",
            state.gsr_info.gpu_info.vendor.name()
        ));
        state.window_title_synced = true;
        changed = true;
    }
    changed
}

pub fn on_close(state: &mut GsrState, tx: &mut Tx) {
    if state.startup_error.is_some() {
        tx.quit();
        return;
    }
    state.window_hidden = true;
    state.sync_tray();
}

pub fn on_quit(state: &mut GsrState, _tx: &mut Tx) {
    state.finalize_shutdown();
}

pub(crate) fn tray_menu(state: &GsrState) -> Vec<TrayItem> {
    let mut items = vec![
        TrayItem::action(
            "toggle-window",
            if state.window_hidden {
                "Show window"
            } else {
                "Hide window"
            },
        ),
        TrayItem::check(
            "hide-when-recording",
            "Hide window when recording starts",
            state.hide_window_when_recording,
        ),
        TrayItem::Separator,
    ];
    match state.page {
        Page::Stream => items.push(TrayItem::action(
            "toggle-streaming",
            if state.streaming {
                "Stop streaming"
            } else {
                "Start streaming"
            },
        )),
        Page::Record => {
            items.push(TrayItem::action(
                "toggle-recording",
                if state.recording {
                    "Stop recording"
                } else {
                    "Start recording"
                },
            ));
            items.push(
                TrayItem::action(
                    "toggle-pause",
                    if state.paused {
                        "Unpause recording"
                    } else {
                        "Pause recording"
                    },
                )
                .enabled(state.recording),
            );
        }
        Page::Replay => {
            items.push(TrayItem::action(
                "toggle-replay",
                if state.replaying {
                    "Stop replay"
                } else {
                    "Start replay"
                },
            ));
            items.push(TrayItem::action("save-replay", "Save replay").enabled(state.replaying));
        }
        Page::Common => {}
    }
    items.push(TrayItem::Separator);
    items.push(TrayItem::action("quit", "Exit"));
    items
}

pub(crate) fn tray_icon(recording: bool, paused: bool) -> TrayIcon {
    const SIZE: u32 = 44;
    let center = (SIZE as f32 - 1.0) * 0.5;
    let rgb = if paused {
        [245, 180, 60]
    } else if recording {
        [235, 87, 68]
    } else {
        [240, 240, 240]
    };
    let mut pixels = vec![0u8; (SIZE * SIZE * 4) as usize];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let alpha = ((1.5 - (dist - 12.5).abs())
                .clamp(0.0, 1.0)
                .max((4.5 - dist).clamp(0.0, 1.0))
                * 255.0)
                .round() as u8;
            let idx = ((y * SIZE + x) * 4) as usize;
            pixels[idx..idx + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], alpha]);
        }
    }
    TrayIcon::rgba(SIZE, SIZE, pixels)
}

pub const VIEWS: &[(&str, &str)] = &[("Simple", "simple"), ("Advanced", "advanced")];
pub const QUALITIES: &[(&str, &str)] = &[
    (
        "Constant bitrate (Recommended for live streaming and replay)",
        "custom",
    ),
    ("Medium", "medium"),
    ("High", "high"),
    ("Very High (Recommended for recording)", "very_high"),
    ("Ultra", "ultra"),
];
pub const COLOR_RANGES: &[(&str, &str)] = &[("Limited", "limited"), ("Full", "full")];
pub const AUDIO_CODECS: &[(&str, &str)] = &[("Opus (Recommended)", "opus"), ("AAC", "aac")];
pub const FRAMERATE_MODES: &[(&str, &str)] = &[
    ("Auto (Recommended)", "auto"),
    ("Constant", "cfr"),
    ("Variable", "vfr"),
];
pub const STREAM_SERVICES: &[(&str, &str)] = &[
    ("Twitch", "twitch"),
    ("Youtube", "youtube"),
    ("Custom", "custom"),
];

fn nonzero_or(value: i32, fallback: i32) -> i32 {
    if value == 0 { fallback } else { value }
}
fn pairs(table: &[(&str, &str)]) -> Vec<(String, String)> {
    table
        .iter()
        .map(|(l, v)| ((*l).into(), (*v).into()))
        .collect()
}
fn index_of(table: &[(&str, &str)], value: &str) -> usize {
    table
        .iter()
        .position(|(_, candidate)| *candidate == value)
        .unwrap_or(0)
}
fn index_of_owned(options: &[(String, String)], value: &str) -> usize {
    options
        .iter()
        .position(|(_, candidate)| candidate == value)
        .unwrap_or(0)
}
fn container_index(options: &[(String, String)], value: &str) -> usize {
    if value.is_empty() {
        0
    } else {
        index_of_owned(options, value)
    }
}
fn normalize(value: &str, table: &[(&str, &str)], fallback: &str) -> String {
    if table.iter().any(|(_, candidate)| *candidate == value) {
        value.into()
    } else {
        fallback.into()
    }
}
pub fn yes_no(value: bool) -> String {
    if value { "yes" } else { "no" }.into()
}
pub fn is_webm_codec(codec: &str) -> bool {
    codec == "vp8" || codec == "vp9"
}
pub fn is_webm_container(container: &str) -> bool {
    container == "webm" || container == "matroska"
}
pub fn app_audio_prefix(inverted: bool) -> &'static str {
    if inverted { "app-inverse:" } else { "app:" }
}
pub fn format_elapsed(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    )
}
