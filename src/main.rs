#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Entry point for the Rune frontend.

mod config;
mod events;
mod gsr;
mod rune_ui;
#[cfg(windows)]
mod windows_backend;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use crate::gsr::{DisplayServer, GpuVendor, GsrInfo, GsrInfoExitStatus};

const APP_ID: &str = "com.coobyk.gpu_screen_recorder";

pub(crate) static TERMINATE_REQUESTED: AtomicBool = AtomicBool::new(false);
static SHUTDOWN_PUMP_ACTIVE: AtomicBool = AtomicBool::new(false);
static SHUTDOWN_COMPLETED: AtomicBool = AtomicBool::new(false);
static SHUTDOWN_LOCK: Mutex<()> = Mutex::new(());
static SHUTDOWN_CONDVAR: Condvar = Condvar::new();

fn lock_shutdown() -> std::sync::MutexGuard<'static, ()> {
    SHUTDOWN_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn set_shutdown_pump_active(active: bool) {
    let _guard = lock_shutdown();
    SHUTDOWN_PUMP_ACTIVE.store(active, Ordering::SeqCst);
    SHUTDOWN_CONDVAR.notify_all();
}

pub(crate) fn mark_shutdown_complete() {
    let _guard = lock_shutdown();
    SHUTDOWN_COMPLETED.store(true, Ordering::SeqCst);
    SHUTDOWN_CONDVAR.notify_all();
}

#[cfg(windows)]
fn wait_for_shutdown_completion(timeout: Duration) -> bool {
    let started = std::time::Instant::now();
    let mut guard = lock_shutdown();
    if !SHUTDOWN_PUMP_ACTIVE.load(Ordering::SeqCst) {
        return SHUTDOWN_COMPLETED.load(Ordering::SeqCst);
    }
    while !SHUTDOWN_COMPLETED.load(Ordering::SeqCst) {
        if !SHUTDOWN_PUMP_ACTIVE.load(Ordering::SeqCst) {
            return false;
        }
        let elapsed = started.elapsed();
        if elapsed >= timeout {
            return false;
        }
        let (next_guard, wait_result) = SHUTDOWN_CONDVAR
            .wait_timeout(guard, timeout - elapsed)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard = next_guard;
        if wait_result.timed_out() {
            return false;
        }
    }
    true
}

#[cfg(unix)]
extern "C" fn request_termination(_signal: libc::c_int) {
    TERMINATE_REQUESTED.store(true, Ordering::SeqCst);
}

#[cfg(windows)]
unsafe extern "system" fn request_termination(ctrl_type: u32) -> windows_core::BOOL {
    use windows::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT};
    if matches!(
        ctrl_type,
        CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT
    ) {
        TERMINATE_REQUESTED.store(true, Ordering::SeqCst);
        let completed = wait_for_shutdown_completion(Duration::from_secs(4));
        windows_core::BOOL(if completed { 1 } else { 0 })
    } else {
        windows_core::BOOL(0)
    }
}

#[cfg(unix)]
fn install_termination_handler() {
    let handler = request_termination as *const () as libc::sighandler_t;
    unsafe {
        libc::signal(libc::SIGINT, handler);
        libc::signal(libc::SIGTERM, handler);
        libc::signal(libc::SIGHUP, handler);
    }
}

#[cfg(windows)]
fn install_termination_handler() {
    use windows::Win32::System::Console::SetConsoleCtrlHandler;
    if let Err(err) = unsafe { SetConsoleCtrlHandler(Some(request_termination), true) } {
        eprintln!("warning: failed to install console control handler: {err}");
    }
}

fn main() {
    #[cfg(unix)]
    unsafe {
        libc::setlocale(libc::LC_ALL, c"C".as_ptr());
    }

    if let Err(err) =
        rune_notify::register(&rune_notify::Identity::new(APP_ID, "GPU Screen Recorder"))
    {
        eprintln!("warning: failed to register notification identity: {err}");
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    let use_old_ui = args.iter().any(|arg| arg == "use-old-ui");
    let launched_by_daemon = args.iter().any(|arg| arg == "gsr-ui");

    #[cfg(unix)]
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("Error: don't run as root");
        std::process::exit(1);
    }

    let (mut config, config_empty) = config::read_config();
    let (gsr_info, gsr_status) = gsr::get_gpu_screen_recorder_info();
    let flatpak = gsr::is_inside_flatpak();

    if use_old_ui {
        config.main_config.use_new_ui = false;
        config::save_config(&config);
    }

    let startup_error = validate_startup(&gsr_info, gsr_status, flatpak);
    if startup_error.is_none() {
        install_termination_handler();
    }

    rune_ui::run(
        config,
        config_empty,
        gsr_info,
        startup_error,
        launched_by_daemon,
    );
}

/// The Qt frontend's `gsr_startup_validation`: every failure is reported to the
/// user instead of starting a window the recorder cannot work under.
fn validate_startup(
    gsr_info: &GsrInfo,
    status: GsrInfoExitStatus,
    flatpak: bool,
) -> Option<(String, String)> {
    let error = |message: String| Some(("GPU Screen Recorder".to_owned(), message));

    match status {
        GsrInfoExitStatus::Ok => {}
        GsrInfoExitStatus::FailedToRunCommand => {
            let command = if flatpak {
                "flatpak run --command=gpu-screen-recorder \
                 com.dec05eba.gpu_screen_recorder -w screen -f 60 -o video.mp4"
            } else {
                "gpu-screen-recorder -w screen -f 60 -o video.mp4"
            };
            return error(format!(
                "Failed to run 'gpu-screen-recorder'. Make sure it's installed.\nRun:\n{command}\nin a terminal."
            ));
        }
        GsrInfoExitStatus::OpenGlFailed => {
            return error(
                "Failed to get OpenGL info. Make sure your GPU drivers are installed.".to_owned(),
            );
        }
        GsrInfoExitStatus::NoDrmCard => {
            let message = if gsr_info.system_info.display_server == DisplayServer::Windows {
                "Failed to find an active display output via DXGI."
            } else {
                "Failed to find a valid DRM card."
            };
            return error(message.to_owned());
        }
    }

    if gsr_info.system_info.display_server == DisplayServer::Windows {
        if gsr_info.supported_capture_options.monitors.is_empty() {
            return error(
                "Failed to find an active display output through DXGI. The native Windows backend requires at least one DXGI monitor attached to the desktop."
                    .to_owned(),
            );
        }
        let codecs = &gsr_info.supported_video_codecs;
        if !(codecs.h264 || codecs.h264_software || codecs.hevc) {
            return error(
                "No usable H.264 or HEVC video encoder was found through Media Foundation. Install or repair the Windows Media Foundation H.264/HEVC encoder support and your GPU drivers."
                    .to_owned(),
            );
        }
    }

    if gsr_info.system_info.display_server == DisplayServer::Unknown {
        return error("Neither X11 nor Wayland is running.".to_owned());
    }

    if gsr_info.gpu_info.vendor == GpuVendor::Nvidia
        && gsr_info.system_info.display_server != DisplayServer::Windows
    {
        if !gsr::is_cuda_installed() {
            return error(
                "CUDA is not installed. GPU Screen Recorder requires CUDA for NVIDIA GPUs."
                    .to_owned(),
            );
        }
        if !gsr::is_nvenc_installed() {
            return error(
                "NVENC is not installed. GPU Screen Recorder requires NVENC for NVIDIA GPUs."
                    .to_owned(),
            );
        }
    }

    None
}
