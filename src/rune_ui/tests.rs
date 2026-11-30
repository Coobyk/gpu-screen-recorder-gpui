use rune::{Env, Runtime};

use super::logic::normalize_windows_rtmp_url;
use super::state::{
    AudioRowKind, FakeRecorder, GsrState, Page, ProcessExit, RecorderControl, SelectKey,
};
use super::view;
use crate::config::Config;
use crate::gsr::{self, DisplayServer, GsrInfo};

fn info(display_server: DisplayServer) -> GsrInfo {
    GsrInfo {
        system_info: gsr::SystemInfo {
            display_server,
            supports_app_audio: true,
            is_steam_deck: false,
        },
        gpu_info: gsr::GpuInfo {
            vendor: gsr::GpuVendor::Amd,
        },
        supported_video_codecs: gsr::SupportedVideoCodecs {
            h264: true,
            h264_software: true,
            hevc: true,
            hevc_hdr: true,
            hevc_10bit: true,
            av1: true,
            av1_hdr: true,
            av1_10bit: true,
            vp8: true,
            vp9: true,
        },
        supported_capture_options: gsr::SupportedCaptureOptions {
            window: true,
            focused: true,
            portal: true,
            monitors: vec![gsr::GsrMonitor {
                name: "\\\\.\\DISPLAY1".into(),
                width: 1920,
                height: 1080,
            }],
        },
    }
}

fn test_state(display_server: DisplayServer) -> GsrState {
    let mut config = Config::default();
    config.main_config.software_encoding_warning_shown = true;
    let mut state = GsrState::with_audio(
        config,
        false,
        info(display_server),
        None,
        vec![gsr::AudioInput {
            name: "Default output".into(),
            description: "Default output".into(),
        }],
        vec!["example-app".into()],
    );
    state.persist_config = false;
    state.show_started_notifications = false;
    state.show_stopped_notifications = false;
    state.show_saved_notifications = false;
    state.hide_window_when_recording = false;
    let dir = std::env::temp_dir().join(format!("gsr-rune-test-{}", std::process::id()));
    state
        .record_dir
        .replace_text(dir.join("record").to_string_lossy().into_owned());
    state
        .replay_dir
        .replace_text(dir.join("replay").to_string_lossy().into_owned());
    state
}

fn click(rt: &mut Runtime<GsrState>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("missing element {key}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

#[test]
fn headless_navigation_moves_from_common_to_record_and_back() {
    let mut rt = Runtime::new(
        test_state(DisplayServer::Windows),
        view,
        (640.0, 760.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.page, Page::Common);
    assert!(rt.find("record-button").is_some());

    click(&mut rt, "record-button");
    assert_eq!(rt.state.page, Page::Record);
    assert!(rt.find("start-recording").is_some());

    click(&mut rt, "back");
    assert_eq!(rt.state.page, Page::Common);
}

#[test]
fn record_start_stop_transition_runs_without_hardware() {
    let mut rt = Runtime::new(
        test_state(DisplayServer::Windows),
        view,
        (640.0, 760.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.start_recording_with(tx, |_| {
            Ok(RecorderControl::Fake(FakeRecorder {
                stop_exit: Some(gsr::RecorderExit {
                    code: 0,
                    success: true,
                    error_message: None,
                }),
                wait_exit: None,
            }))
        });
    });
    assert!(rt.state.recording);
    assert!(rt.state.recorder.is_some());

    rt.update(|s, tx| s.toggle_recording(tx));
    assert!(!rt.state.recording);
    assert!(rt.state.recorder.is_none());
    assert_eq!(rt.state.prev_exit_status, 0);
}

#[test]
fn process_exit_failure_message_includes_backend_detail() {
    let exit = ProcessExit {
        code: 1,
        success: false,
        error_message: Some("encoder busy".into()),
    };
    assert_eq!(
        exit.failure_message("Failed to save video."),
        "Failed to save video: encoder busy"
    );
    let plain = ProcessExit {
        code: 1,
        success: false,
        error_message: None,
    };
    assert_eq!(
        plain.failure_message("Failed to save video."),
        "Failed to save video."
    );
}

#[test]
fn windows_rtmp_urls_are_normalized_and_validated() {
    assert_eq!(
        normalize_windows_rtmp_url("example.com/live/key").unwrap(),
        "rtmp://example.com/live/key"
    );
    assert_eq!(
        normalize_windows_rtmp_url("rtmp://example.com:1935/live/key").unwrap(),
        "rtmp://example.com:1935/live/key"
    );
    assert!(
        normalize_windows_rtmp_url("rtsp://example.com/live/key")
            .unwrap_err()
            .contains("not supported")
    );
    assert!(
        normalize_windows_rtmp_url("example.com/key")
            .unwrap_err()
            .contains("application")
    );
    assert!(
        normalize_windows_rtmp_url("example.com/live/key/extra")
            .unwrap_err()
            .contains("exactly")
    );
}

#[test]
fn windows_flv_and_mp4_track_restrictions_are_enforced() {
    let mut state = test_state(DisplayServer::Windows);
    let flv = state
        .options(SelectKey::RecordContainer)
        .iter()
        .position(|(_, value)| value == "flv")
        .unwrap();
    state.record_container = flv;
    let hevc = state
        .options(SelectKey::Codec)
        .iter()
        .position(|(_, value)| value == "hevc")
        .unwrap();
    state.codec = hevc;
    let err = state
        .build_recorder_args(gsr::RunMode::Recording)
        .unwrap_err();
    assert!(err.contains("FLV supports only H.264"), "{err}");

    let h264 = state
        .options(SelectKey::Codec)
        .iter()
        .position(|(_, value)| value == "h264")
        .unwrap();
    state.codec = h264;
    state.push_audio_row(AudioRowKind::Device { selected: 0 });
    state.push_audio_row(AudioRowKind::Device { selected: 0 });
    state.split_audio = true;
    let err = state
        .build_recorder_args(gsr::RunMode::Recording)
        .unwrap_err();
    assert!(err.contains("FLV supports only one audio track"), "{err}");

    let mp4 = state
        .options(SelectKey::RecordContainer)
        .iter()
        .position(|(_, value)| value == "mp4")
        .unwrap();
    state.record_container = mp4;
    let err = state
        .build_recorder_args(gsr::RunMode::Recording)
        .unwrap_err();
    assert!(err.contains("only one audio track in MP4/MOV"), "{err}");
}

#[test]
fn recorder_arguments_match_backend_shape() {
    let mut state = test_state(DisplayServer::Windows);
    state.push_audio_row(AudioRowKind::Device { selected: 0 });
    state.split_audio = false;
    state.codec = state
        .options(SelectKey::Codec)
        .iter()
        .position(|(_, value)| value == "h264")
        .unwrap();
    let (args, filename) = state.build_recorder_args(gsr::RunMode::Recording).unwrap();
    assert!(filename.contains("Video_"));
    assert_eq!(
        args.windows(2)
            .find_map(|w| (w[0] == "-w").then(|| w[1].as_str())),
        Some("\\\\.\\DISPLAY1")
    );
    assert_eq!(
        args.windows(2)
            .find_map(|w| (w[0] == "-k").then(|| w[1].as_str())),
        Some("h264")
    );
    assert!(
        args.windows(2)
            .any(|w| w[0] == "-a" && w[1] == "device:Default output")
    );
}
