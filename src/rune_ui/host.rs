use rune::{App, AppSpec, Tray, TrayEvent, TraySpec};

use super::state::{GsrState, tray_icon, tray_menu};
use super::{on_close, on_quit, poll, view};
use crate::config::Config;
use crate::events::ShortcutId;
use crate::gsr::{DisplayServer, GsrInfo};

fn unreachable_state() -> GsrState {
    unreachable!("App::init replaces the specification initializer before the app runs")
}

fn shortcut_start_stop(s: &mut GsrState, tx: &mut rune::Tx) {
    s.on_shortcut(ShortcutId::StartStopRecording, tx);
}

fn shortcut_pause(s: &mut GsrState, tx: &mut rune::Tx) {
    s.on_shortcut(ShortcutId::PauseUnpauseRecording, tx);
}

fn shortcut_save_replay(s: &mut GsrState, tx: &mut rune::Tx) {
    s.on_shortcut(ShortcutId::SaveReplay, tx);
}

pub fn run(
    config: Config,
    config_empty: bool,
    gsr_info: GsrInfo,
    startup_error: Option<(String, String)>,
    launched_by_daemon: bool,
) {
    let state = if startup_error.is_some() {
        GsrState::with_audio(
            config,
            config_empty,
            gsr_info,
            startup_error,
            Vec::new(),
            Vec::new(),
        )
    } else {
        GsrState::new(config, config_empty, gsr_info, startup_error)
    };
    let initial_menu = tray_menu(&state);
    let initial_recording = state.recording || state.replaying || state.streaming;
    let initial_paused = state.paused;
    let tray_link = state.tray_link.clone();
    let display_server = state.gsr_info.system_info.display_server;
    let has_startup_error = state.startup_error.is_some();

    let spec = AppSpec {
        min_size: Some((560.0, 640.0)),
        poll: Some(poll),
        ..AppSpec::new(
            "GPU Screen Recorder",
            (640.0, 760.0),
            unreachable_state,
            view,
        )
    };

    let mut app = App::new(spec)
        .init(move || state)
        .keep_running()
        .app_id(crate::APP_ID)
        .on_close(on_close)
        .on_quit(on_quit);

    if launched_by_daemon && !has_startup_error {
        app = app.open_inactive();
    }

    if matches!(
        display_server,
        DisplayServer::Wayland | DisplayServer::Windows
    ) {
        app = app
            .global_shortcut_named(
                "alt+f9",
                ShortcutId::StartStopRecording.portal_id(),
                ShortcutId::StartStopRecording.description(),
                shortcut_start_stop,
            )
            .global_shortcut_named(
                "alt+f8",
                ShortcutId::PauseUnpauseRecording.portal_id(),
                ShortcutId::PauseUnpauseRecording.description(),
                shortcut_pause,
            )
            .global_shortcut_named(
                "alt+f10",
                ShortcutId::SaveReplay.portal_id(),
                ShortcutId::SaveReplay.description(),
                shortcut_save_replay,
            );
    }

    let app_handle = app.handle();
    app.handle().update(move |s, _| {
        s.app_handle = Some(app_handle);
        s.sync_tray();
    });

    if !has_startup_error {
        let terminator = app.handle();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_millis(100));
                if crate::TERMINATE_REQUESTED.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    terminator.update(|s, tx| s.shutdown(tx));
                }
            }
        });
    }

    let tray_app = app.handle();
    let tray_spec = TraySpec::new(
        "com.coobyk.gpu_screen_recorder",
        "GPU Screen Recorder",
        tray_icon(initial_recording, initial_paused),
    )
    .tooltip("GPU Screen Recorder")
    .menu(initial_menu);

    match Tray::new(tray_spec, move |event| match event {
        TrayEvent::Activate { token } => {
            if let Some(token) = token {
                tray_app.activate(token);
            } else {
                tray_app.open();
            }
            tray_app.update(|s, _| {
                s.window_hidden = false;
                s.sync_tray();
            });
        }
        TrayEvent::Menu(id) => {
            tray_app.update(move |s, tx| match id.as_str() {
                "toggle-window" => s.toggle_window(tx),
                "hide-when-recording" => {
                    s.hide_window_when_recording = !s.hide_window_when_recording;
                    s.sync_tray();
                }
                "toggle-streaming" => s.toggle_streaming(tx),
                "toggle-recording" => s.toggle_recording(tx),
                "toggle-pause" => s.toggle_pause(),
                "toggle-replay" => s.toggle_replay(tx),
                "save-replay" => s.save_replay(),
                "quit" => s.shutdown(tx),
                _ => {}
            });
        }
        _ => {}
    }) {
        Ok(tray) => tray_link.install(tray),
        Err(err) => eprintln!("warning: failed to start system tray: {err}"),
    }

    crate::set_shutdown_pump_active(true);
    app.run();
    crate::set_shutdown_pump_active(false);
    crate::mark_shutdown_complete();
}
