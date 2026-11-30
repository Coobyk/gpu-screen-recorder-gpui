use std::path::Path;

use super::state::{
    AudioRowKind, GsrState, SelectKey, app_audio_prefix, is_webm_codec, is_webm_container, yes_no,
};
use crate::config;
use crate::gsr::{self, RunMode};

impl GsrState {
    pub fn build_recorder_args(&self, mode: RunMode) -> Result<(Vec<String>, String), String> {
        let fps = self.read_int(&self.fps, 1, 500, 60);
        let area = self.value_of(SelectKey::RecordArea);
        let color_range = self.value_of(SelectKey::ColorRange);
        let quality = self.value_of(SelectKey::Quality);
        let audio_codec = self.value_of(SelectKey::AudioCodec);
        let framerate_mode = self.value_of(SelectKey::FramerateMode);
        let video_bitrate = self.read_int(&self.video_bitrate, 1, 500_000, 15_000);
        let record_width = self.read_int(&self.video_width, 5, 10_000, 1920);
        let record_height = self.read_int(&self.video_height, 5, 10_000, 1080);

        let codecs = &self.gsr_info.supported_video_codecs;
        let mut encoder = "gpu";
        let mut video_codec = self.value_of(SelectKey::Codec);
        if video_codec == "h264_software"
            || (video_codec == "auto" && codecs.has_no_hardware_codec())
        {
            video_codec = "h264".to_owned();
            encoder = "cpu";
        }

        let container;
        let output;
        let mut current_filename = String::new();
        let audio_tracks = self.audio_tracks();

        if self.on_windows() && mode != RunMode::Streaming {
            let selected_container = match mode {
                RunMode::Recording => self.value_of(SelectKey::RecordContainer),
                RunMode::Replay => self.value_of(SelectKey::ReplayContainer),
                RunMode::Streaming => String::new(),
            };
            if selected_container == "flv" {
                validate_windows_flv_combination(
                    &video_codec,
                    self.split_audio,
                    audio_tracks.len(),
                )?;
            }
            if matches!(selected_container.as_str(), "mp4" | "mov")
                && self.split_audio
                && audio_tracks.len() > 1
            {
                return Err(format!(
                    "Cannot use {selected_container} on Windows with multiple audio tracks: Media Foundation supports only one audio track in MP4/MOV. Merge audio tracks or use Matroska."
                ));
            }
        }

        if self.on_windows() && mode == RunMode::Streaming {
            if !matches!(video_codec.as_str(), "auto" | "h264") {
                return Err("Cannot stream on Windows: RTMP supports only H.264 video. Select H264 or Auto.".to_owned());
            }
            if self.split_audio && audio_tracks.len() > 1 {
                return Err("Cannot stream on Windows: RTMP supports only one audio track. Merge audio tracks or remove extra audio tracks.".to_owned());
            }
        }

        match mode {
            RunMode::Recording => {
                let mut chosen = self.value_of(SelectKey::RecordContainer);
                let mut extension = self.label_of(SelectKey::RecordContainer);
                if is_webm_codec(&video_codec) && !is_webm_container(&chosen) {
                    chosen = "webm".to_owned();
                    extension = "webm".to_owned();
                }
                container = chosen;
                let directory = self.record_dir.text.clone();
                if let Err(err) = gsr::create_directory(Path::new(&directory)) {
                    return Err(format!(
                        "Failed to start recording. Failed to create {directory}: {err}"
                    ));
                }
                current_filename = Path::new(&directory)
                    .join(format!("Video_{}.{extension}", gsr::get_date_str()))
                    .to_string_lossy()
                    .into_owned();
                output = current_filename.clone();
            }
            RunMode::Replay => {
                let mut chosen = self.value_of(SelectKey::ReplayContainer);
                if is_webm_codec(&video_codec) && !is_webm_container(&chosen) {
                    chosen = "webm".to_owned();
                }
                container = chosen;
                let directory = self.replay_dir.text.clone();
                if let Err(err) = gsr::create_directory(Path::new(&directory)) {
                    return Err(format!(
                        "Failed to start replay. Failed to create {directory}: {err}"
                    ));
                }
                output = directory;
            }
            RunMode::Streaming => {
                let service = self.value_of(SelectKey::StreamService);
                let mut chosen = "flv".to_owned();
                output = match service.as_str() {
                    "twitch" => format!("rtmp://live.twitch.tv/app/{}", self.twitch_key.text),
                    "youtube" => {
                        format!("rtmp://a.rtmp.youtube.com/live2/{}", self.youtube_key.text)
                    }
                    "custom" => {
                        chosen = if self.on_windows() {
                            "flv".to_owned()
                        } else {
                            self.value_of(SelectKey::CustomContainer)
                        };
                        let url = self.custom_url.text.clone();
                        if self.on_windows() {
                            normalize_windows_rtmp_url(&url)?
                        } else if has_stream_scheme(&url) {
                            url
                        } else {
                            format!("rtmp://{url}")
                        }
                    }
                    _ => {
                        return Err(
                            "Failed to stream video: no streaming service selected".to_owned()
                        );
                    }
                };
                if is_webm_codec(&video_codec) && !is_webm_container(&chosen) {
                    chosen = "webm".to_owned();
                }
                container = chosen;
            }
        }

        let mut args = vec![
            "-w".into(),
            area,
            "-c".into(),
            container,
            "-k".into(),
            video_codec,
            "-ac".into(),
            audio_codec,
            "-f".into(),
            fps.to_string(),
            "-cursor".into(),
            yes_no(self.record_cursor),
            "-restore-portal-session".into(),
            yes_no(self.restore_portal_session),
            "-cr".into(),
            color_range,
        ];

        if mode == RunMode::Replay {
            args.push("-r".into());
            args.push(self.read_int(&self.replay_time, 5, 1200, 30).to_string());
        }

        args.push("-encoder".into());
        args.push(encoder.to_owned());
        args.push("-o".into());
        args.push(output);

        if quality == "custom" {
            args.push("-bm".into());
            args.push("cbr".into());
            args.push("-q".into());
            args.push(video_bitrate.to_string());
        } else {
            args.push("-q".into());
            args.push(quality);
        }

        if self.overclock {
            args.push("-oc".into());
            args.push("yes".into());
        }
        if !self.on_windows() && framerate_mode != "auto" {
            args.push("-fm".into());
            args.push(framerate_mode);
        }

        if self.split_audio {
            for track in &audio_tracks {
                args.push("-a".into());
                args.push(track.clone());
            }
        } else if !audio_tracks.is_empty() {
            args.push("-a".into());
            args.push(audio_tracks.join("|"));
        }

        if self.change_video_resolution {
            args.push("-s".into());
            args.push(format!("{record_width}x{record_height}"));
        }

        Ok((args, current_filename))
    }

    pub fn audio_tracks(&self) -> Vec<String> {
        let mut tracks = Vec::new();
        let invert = self.invert_app_audio;
        let mut num_app_audio = 0;
        for row in &self.audio_rows {
            match &row.kind {
                AudioRowKind::Device { .. } => tracks.push(format!(
                    "device:{}",
                    self.value_of(SelectKey::AudioDevice(row.id))
                )),
                AudioRowKind::App { .. } => {
                    if !self.supports_app_audio() {
                        continue;
                    }
                    tracks.push(format!(
                        "{}{}",
                        app_audio_prefix(invert),
                        self.value_of(SelectKey::AudioApp(row.id))
                    ));
                    num_app_audio += 1;
                }
                AudioRowKind::Custom { input } => {
                    if !self.supports_app_audio() {
                        continue;
                    }
                    tracks.push(format!("{}{}", app_audio_prefix(invert), input.text));
                    num_app_audio += 1;
                }
            }
        }
        if num_app_audio == 0 && invert {
            tracks.push("app-inverse:".into());
        }
        tracks
    }

    pub fn save_config(&mut self) {
        let mut main = std::mem::take(&mut self.config.main_config);
        main.record_area_option = self.value_of(SelectKey::RecordArea);
        if !self.on_x11() {
            main.record_area_width = self.read_int(&self.area_width, 5, 10_000, 1920);
            main.record_area_height = self.read_int(&self.area_height, 5, 10_000, 1080);
        }
        main.video_width = self.read_int(&self.video_width, 5, 10_000, 1920);
        main.video_height = self.read_int(&self.video_height, 5, 10_000, 1080);
        main.fps = self.read_int(&self.fps, 1, 500, 60);
        main.video_bitrate = self.read_int(&self.video_bitrate, 1, 500_000, 15_000);
        main.merge_audio_tracks = !self.split_audio;
        main.record_app_audio_inverted = self.invert_app_audio;
        main.change_video_resolution = self.change_video_resolution;
        main.color_range = self.value_of(SelectKey::ColorRange);
        main.quality = self.value_of(SelectKey::Quality);
        main.codec = self.value_of(SelectKey::Codec);
        main.audio_codec = self.value_of(SelectKey::AudioCodec);
        main.framerate_mode = self.value_of(SelectKey::FramerateMode);
        main.advanced_view = self.is_advanced();
        main.overclock = self.overclock;
        main.show_recording_started_notifications = self.show_started_notifications;
        main.show_recording_stopped_notifications = self.show_stopped_notifications;
        main.show_recording_saved_notifications = self.show_saved_notifications;
        main.record_cursor = self.record_cursor;
        main.hide_window_when_recording = self.hide_window_when_recording;
        main.restore_portal_session = self.restore_portal_session;
        main.audio_input = self
            .audio_rows
            .iter()
            .map(|row| match &row.kind {
                AudioRowKind::Device { .. } => {
                    format!("device:{}", self.value_of(SelectKey::AudioDevice(row.id)))
                }
                AudioRowKind::App { .. } => {
                    format!("app:{}", self.value_of(SelectKey::AudioApp(row.id)))
                }
                AudioRowKind::Custom { input } => format!("app:{}", input.text),
            })
            .collect();
        self.config.main_config = main;

        self.config.streaming_config.streaming_service = self.value_of(SelectKey::StreamService);
        self.config.streaming_config.youtube.stream_key = self.youtube_key.text.clone();
        self.config.streaming_config.twitch.stream_key = self.twitch_key.text.clone();
        self.config.streaming_config.custom.url = self.custom_url.text.clone();
        self.config.streaming_config.custom.container = self.value_of(SelectKey::CustomContainer);
        self.config.record_config.save_directory = self.record_dir.text.clone();
        self.config.record_config.container = self.value_of(SelectKey::RecordContainer);
        self.config.replay_config.save_directory = self.replay_dir.text.clone();
        self.config.replay_config.container = self.value_of(SelectKey::ReplayContainer);
        self.config.replay_config.replay_time = self.read_int(&self.replay_time, 5, 1200, 30);
        if self.persist_config {
            config::save_config(&self.config);
        }
    }
}

fn validate_windows_flv_combination(
    video_codec: &str,
    split_audio: bool,
    audio_track_count: usize,
) -> Result<(), String> {
    if video_codec.starts_with("hevc") {
        return Err("Cannot use FLV on Windows: FLV supports only H.264 video. Select H264 or choose MP4, MOV, or Matroska.".to_owned());
    }
    if split_audio && audio_track_count > 1 {
        return Err("Cannot use FLV on Windows: FLV supports only one audio track. Merge audio tracks, remove extra audio tracks, or choose MP4, MOV, or Matroska.".to_owned());
    }
    Ok(())
}

pub fn normalize_windows_rtmp_url(raw: &str) -> Result<String, String> {
    const HINT: &str = "Enter rtmp://host/application/stream-key or host/application/stream-key.";
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("Custom streaming URL is empty. {HINT}"));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(format!(
            "Custom streaming URL must not contain whitespace. {HINT}"
        ));
    }
    let lowercase = trimmed.to_ascii_lowercase();
    let target = if lowercase.starts_with("rtmp://") {
        &trimmed["rtmp://".len()..]
    } else {
        if let Some(scheme_end) = trimmed.find("://") {
            let scheme = &trimmed[..scheme_end];
            return Err(format!(
                "Custom streaming URL scheme '{scheme}' is not supported on Windows; only rtmp:// is implemented. {HINT}"
            ));
        }
        trimmed
    };
    validate_rtmp_target(target)
        .map_err(|reason| format!("Custom streaming URL {reason}. {HINT}"))?;
    Ok(format!("rtmp://{target}"))
}

fn validate_rtmp_target(target: &str) -> Result<(), &'static str> {
    if target.is_empty() {
        return Err("is missing a host, application path, and stream key");
    }
    let Some((authority, path)) = target.split_once('/') else {
        return Err("is missing an application path and stream key");
    };
    if authority.is_empty() {
        return Err("is missing a host");
    }
    if !valid_rtmp_authority(authority) {
        return Err("has an invalid host or port");
    }
    let path = path.trim_matches('/');
    let segments: Vec<&str> = path.split('/').collect();
    if segments.len() != 2 || segments.iter().any(|segment| segment.is_empty()) {
        return Err("must contain exactly an application and a stream key");
    }
    Ok(())
}

fn valid_rtmp_authority(authority: &str) -> bool {
    if let Some(rest) = authority.strip_prefix('[') {
        let Some((host, after)) = rest.split_once(']') else {
            return false;
        };
        if host.is_empty() {
            return false;
        }
        return after.is_empty()
            || after
                .strip_prefix(':')
                .is_some_and(|port| !port.is_empty() && port.parse::<u16>().is_ok());
    }
    match authority.matches(':').count() {
        0 => !authority.is_empty(),
        1 => {
            let Some((host, port)) = authority.rsplit_once(':') else {
                return false;
            };
            !host.is_empty() && !port.is_empty() && port.parse::<u16>().is_ok()
        }
        _ => false,
    }
}

fn has_stream_scheme(url: &str) -> bool {
    [
        "rtmp://", "rtmps://", "rtsp://", "srt://", "http://", "https://", "tcp://", "udp://",
    ]
    .iter()
    .any(|scheme| url.starts_with(scheme))
}
