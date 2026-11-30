//! The system tray icon (StatusNotifierItem via `ksni` on Unix, Win32 on Windows).
//!
//! The original Qt frontend mirrored its tray menu on the current page: only the
//! actions that make sense for the page the user is on are visible. The same menu
//! is built here, driven by a small shared [`TrayState`] that the UI thread keeps
//! up to date.

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

#[cfg(unix)]
use ksni::menu::{CheckmarkItem, MenuItem, StandardItem, SubMenu};
#[cfg(unix)]
use ksni::{ToolTip, Tray};

use crate::events::AppEvent;

/// Which page the window is showing. Mirrors the Qt frontend's `SystrayPage`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TrayPage {
    #[default]
    Front,
    Streaming,
    Recording,
    Replay,
}

/// The slice of application state the tray menu depends on.
#[derive(Clone, Debug, Default)]
pub struct TrayState {
    pub window_hidden: bool,
    pub hide_window_when_recording: bool,
    pub recording: bool,
    pub paused: bool,
    pub replaying: bool,
    pub streaming: bool,
    pub page: TrayPage,
}

/// Opaque tray handle used by the UI thread to refresh the tray.
pub struct TrayHandle {
    #[cfg(unix)]
    inner: ksni::blocking::Handle<GsrTray>,
    #[cfg(windows)]
    hwnd: usize,
    #[cfg(windows)]
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TrayHandle {
    pub fn refresh(&self) {
        #[cfg(unix)]
        self.inner.update(|_| {});

        #[cfg(windows)]
        unsafe {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

            let _ = PostMessageW(
                Some(windows_imp::hwnd_from_usize(self.hwnd)),
                windows_imp::WM_TRAY_REFRESH,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

#[cfg(windows)]
impl Drop for TrayHandle {
    fn drop(&mut self) {
        unsafe {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

            let _ = PostMessageW(
                Some(windows_imp::hwnd_from_usize(self.hwnd)),
                windows_imp::WM_TRAY_SHUTDOWN,
                WPARAM(0),
                LPARAM(0),
            );
        }

        let on_tray_thread = self
            .thread
            .as_ref()
            .is_some_and(|thread| thread.thread().id() == std::thread::current().id());
        if on_tray_thread {
            return;
        }

        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
        while self
            .thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if self
            .thread
            .as_ref()
            .is_some_and(|thread| thread.is_finished())
            && let Some(thread) = self.thread.take()
        {
            let _ = thread.join();
        }
    }
}

#[cfg(unix)]
pub struct GsrTray {
    state: Arc<Mutex<TrayState>>,
    events: Sender<AppEvent>,
}

#[cfg(unix)]
impl GsrTray {
    fn item(&self, label: &str, enabled: bool, visible: bool, event: AppEvent) -> MenuItem<Self> {
        let events = self.events.clone();
        StandardItem {
            label: label.to_owned(),
            enabled,
            visible,
            activate: Box::new(move |_tray: &mut GsrTray| {
                let _ = events.send(event.clone());
            }),
            ..Default::default()
        }
        .into()
    }
}

#[cfg(unix)]
impl Tray for GsrTray {
    fn id(&self) -> String {
        "com.coobyk.gpu_screen_recorder".to_owned()
    }

    fn title(&self) -> String {
        "GPU Screen Recorder".to_owned()
    }

    fn icon_name(&self) -> String {
        let state = self.state.lock().unwrap();
        let status = if state.paused {
            "tray-paused"
        } else if state.recording || state.replaying || state.streaming {
            "tray-recording"
        } else {
            "tray-idle"
        };
        format!("com.coobyk.gpu_screen_recorder.{status}")
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            icon_name: self.icon_name(),
            title: "GPU Screen Recorder".to_owned(),
            description: String::new(),
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let state = self.state.lock().unwrap().clone();

        let mut items = vec![self.item(
            if state.window_hidden {
                "Show window"
            } else {
                "Hide window"
            },
            true,
            true,
            AppEvent::ToggleWindow,
        )];

        items.push(
            SubMenu {
                label: "Options".to_owned(),
                enabled: true,
                visible: true,
                submenu: {
                    let events = self.events.clone();
                    vec![
                        CheckmarkItem {
                            label: "Hide window when recording starts".to_owned(),
                            checked: state.hide_window_when_recording,
                            enabled: true,
                            visible: true,
                            activate: Box::new(move |_tray: &mut GsrTray| {
                                let _ = events.send(AppEvent::SetHideWindowWhenRecording(
                                    !state.hide_window_when_recording,
                                ));
                            }),
                            ..Default::default()
                        }
                        .into(),
                    ]
                },
                ..Default::default()
            }
            .into(),
        );

        items.push(MenuItem::Separator);

        let page = state.page;
        items.push(self.item(
            if state.streaming {
                "Stop streaming"
            } else {
                "Start streaming"
            },
            true,
            page == TrayPage::Streaming,
            AppEvent::ToggleStreaming,
        ));
        items.push(self.item(
            if state.recording {
                "Stop recording"
            } else {
                "Start recording"
            },
            true,
            page == TrayPage::Recording,
            AppEvent::ToggleRecording,
        ));
        items.push(self.item(
            if state.paused {
                "Unpause recording"
            } else {
                "Pause recording"
            },
            state.recording,
            page == TrayPage::Recording,
            AppEvent::TogglePause,
        ));
        items.push(self.item(
            if state.replaying {
                "Stop replay"
            } else {
                "Start replay"
            },
            true,
            page == TrayPage::Replay,
            AppEvent::ToggleReplay,
        ));
        items.push(self.item(
            "Save replay",
            state.replaying,
            page == TrayPage::Replay,
            AppEvent::SaveReplay,
        ));

        items.push(MenuItem::Separator);
        items.push(self.item("Exit", true, true, AppEvent::QuitApplication));

        items
    }
}

/// Starts the tray service on its own thread. Returns the handle used by the UI
/// thread to refresh the menu; a missing StatusNotifierWatcher is not fatal.
#[cfg(unix)]
pub fn spawn(state: Arc<Mutex<TrayState>>, events: Sender<AppEvent>) -> Option<TrayHandle> {
    use ksni::blocking::TrayMethods;

    let tray = GsrTray { state, events };
    let handle = tray
        // Without a watcher (a bare X11 session, `Xvfb`, a test run) the tray is
        // simply never shown instead of taking the application down with it.
        .assume_sni_available(true)
        .spawn();

    match handle {
        Ok(handle) => Some(TrayHandle { inner: handle }),
        Err(err) => {
            eprintln!("warning: failed to start system tray: {err}");
            None
        }
    }
}

/// Starts the native Win32 tray service on its own thread.
#[cfg(windows)]
pub fn spawn(state: Arc<Mutex<TrayState>>, events: Sender<AppEvent>) -> Option<TrayHandle> {
    windows_imp::spawn(state, events)
}

#[cfg(windows)]
pub fn show_balloon(title: &str, body: &str, urgent: bool) -> bool {
    windows_imp::show_balloon(title, body, urgent)
}

#[cfg(windows)]
mod windows_imp {
    use super::*;
    use std::ffi::c_void;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{self, Receiver};
    use std::thread;
    use std::time::Duration;

    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
        DeleteObject, HGDIOBJ,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIIF_WARNING, NIM_ADD,
        NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NIN_SELECT, NINF_KEY, NOTIFYICON_VERSION_4,
        NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetCursorPos,
        GetMessageW, GetWindowLongPtrW, HICON, ICONINFO, MF_CHECKED, MF_DISABLED, MF_GRAYED,
        MF_POPUP, MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassExW,
        SetForegroundWindow, SetWindowLongPtrW, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx,
        TranslateMessage, UnregisterClassW, WINDOW_EX_STYLE, WM_APP, WM_CONTEXTMENU, WM_DESTROY,
        WM_NULL, WNDCLASSEXW, WS_OVERLAPPED,
    };
    use windows::core::{BOOL, PCWSTR};

    const TRAY_ICON_ID: u32 = 1;
    const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
    pub(super) const WM_TRAY_REFRESH: u32 = WM_APP + 2;
    const WM_TRAY_BALLOON: u32 = WM_APP + 3;
    pub(super) const WM_TRAY_SHUTDOWN: u32 = WM_APP + 4;
    const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;

    const CMD_TOGGLE_WINDOW: usize = 1001;
    const CMD_SET_HIDE_WHEN_RECORDING: usize = 1002;
    const CMD_TOGGLE_STREAMING: usize = 1003;
    const CMD_TOGGLE_RECORDING: usize = 1004;
    const CMD_TOGGLE_PAUSE: usize = 1005;
    const CMD_TOGGLE_REPLAY: usize = 1006;
    const CMD_SAVE_REPLAY: usize = 1007;
    const CMD_QUIT: usize = 1008;

    pub(super) fn hwnd_from_usize(hwnd: usize) -> HWND {
        HWND(hwnd as *mut c_void)
    }

    #[derive(Clone, Debug)]
    struct Balloon {
        title: String,
        body: String,
        urgent: bool,
    }

    struct TrayNotificationTarget {
        sender: Sender<Balloon>,
        hwnd: usize,
    }

    static ACTIVE_TRAY: OnceLock<Mutex<Option<TrayNotificationTarget>>> = OnceLock::new();
    static TRAY_INSTANCE_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn active_tray() -> &'static Mutex<Option<TrayNotificationTarget>> {
        ACTIVE_TRAY.get_or_init(|| Mutex::new(None))
    }

    struct TrayWindowContext {
        state: Arc<Mutex<TrayState>>,
        events: Sender<AppEvent>,
        balloon_rx: Receiver<Balloon>,
        icons: [HICON; 3],
        icon_added: bool,
    }

    struct TrayWindowSetup {
        hwnd: HWND,
        class_name: Vec<u16>,
        instance: HINSTANCE,
    }

    pub(super) fn spawn(
        state: Arc<Mutex<TrayState>>,
        events: Sender<AppEvent>,
    ) -> Option<TrayHandle> {
        let (ready_tx, ready_rx) = mpsc::channel();
        let spawn_result = thread::Builder::new()
            .name("gsr-tray-win32".to_owned())
            .spawn(move || tray_thread(state, events, ready_tx));

        let join_handle = match spawn_result {
            Ok(handle) => handle,
            Err(err) => {
                eprintln!("warning: failed to spawn Win32 tray thread: {err}");
                return None;
            }
        };

        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(hwnd)) => Some(TrayHandle {
                hwnd,
                thread: Some(join_handle),
            }),
            Ok(Err(err)) => {
                eprintln!("warning: failed to start Win32 tray: {err}");
                None
            }
            Err(err) => {
                eprintln!("warning: timed out waiting for Win32 tray: {err}");
                None
            }
        }
    }

    pub(super) fn show_balloon(title: &str, body: &str, urgent: bool) -> bool {
        let Some((sender, hwnd)) = ({
            let guard = active_tray().lock().unwrap();
            guard
                .as_ref()
                .map(|target| (target.sender.clone(), target.hwnd))
        }) else {
            return false;
        };

        if sender
            .send(Balloon {
                title: title.to_owned(),
                body: body.to_owned(),
                urgent,
            })
            .is_err()
        {
            return false;
        }

        unsafe {
            PostMessageW(
                Some(hwnd_from_usize(hwnd)),
                WM_TRAY_BALLOON,
                WPARAM(0),
                LPARAM(0),
            )
            .is_ok()
        }
    }

    fn tray_thread(
        state: Arc<Mutex<TrayState>>,
        events: Sender<AppEvent>,
        ready: Sender<Result<usize, String>>,
    ) {
        let setup = unsafe { setup_tray_window(state, events) };
        let setup = match setup {
            Ok(setup) => {
                let _ = ready.send(Ok(setup.hwnd.0 as usize));
                setup
            }
            Err(err) => {
                let _ = ready.send(Err(err));
                return;
            }
        };

        unsafe {
            let mut msg = MSG::default();
            loop {
                let result = GetMessageW(&mut msg, None, 0, 0);
                if result.0 <= 0 {
                    break;
                }
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }

            let _ = UnregisterClassW(PCWSTR(setup.class_name.as_ptr()), Some(setup.instance));
        }
    }

    unsafe fn setup_tray_window(
        state: Arc<Mutex<TrayState>>,
        events: Sender<AppEvent>,
    ) -> Result<TrayWindowSetup, String> {
        let instance = HINSTANCE(
            unsafe { GetModuleHandleW(PCWSTR::null()) }
                .map_err(|err| format!("GetModuleHandleW failed: {err}"))?
                .0,
        );
        let class_name_text = format!(
            "GpuScreenRecorderTrayWin32.{}.{}",
            std::process::id(),
            TRAY_INSTANCE_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let class_name = wide_null_terminated(&class_name_text);

        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: instance,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        if unsafe { RegisterClassExW(&class) } == 0 {
            return Err("RegisterClassExW failed".to_owned());
        }

        let idle = create_icon(IconKind::Idle);
        let recording = create_icon(IconKind::Recording);
        let paused = create_icon(IconKind::Paused);
        let (Some(idle), Some(recording), Some(paused)) = (idle, recording, paused) else {
            for icon in [idle, recording, paused].into_iter().flatten() {
                let _ = unsafe { DestroyIcon(icon) };
            }
            let _ = unsafe { UnregisterClassW(PCWSTR(class_name.as_ptr()), Some(instance)) };
            return Err("failed to create tray icons".to_owned());
        };

        let (balloon_tx, balloon_rx) = mpsc::channel();
        let context = Box::new(TrayWindowContext {
            state,
            events,
            balloon_rx,
            icons: [idle, recording, paused],
            icon_added: false,
        });
        let context_ptr = Box::into_raw(context);

        let window_name = wide_null_terminated("GPU Screen Recorder Tray");
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_name.as_ptr()),
                PCWSTR(window_name.as_ptr()),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )
        };
        let hwnd = match hwnd {
            Ok(hwnd) => hwnd,
            Err(err) => {
                unsafe { drop(Box::from_raw(context_ptr)) };
                for icon in [idle, recording, paused] {
                    let _ = unsafe { DestroyIcon(icon) };
                }
                let _ = unsafe { UnregisterClassW(PCWSTR(class_name.as_ptr()), Some(instance)) };
                return Err(format!("CreateWindowExW failed: {err}"));
            }
        };

        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, context_ptr as isize) };

        let mut data = notify_icon_data(hwnd);
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = WM_TRAY_CALLBACK;
        data.hIcon = idle;
        copy_wide_truncated("GPU Screen Recorder", &mut data.szTip);

        if unsafe { Shell_NotifyIconW(NIM_ADD, &data) }.0 == 0 {
            unsafe { cleanup_tray_context(hwnd, &mut *context_ptr) };
            let _ = unsafe { DestroyWindow(hwnd) };
            let _ = unsafe { UnregisterClassW(PCWSTR(class_name.as_ptr()), Some(instance)) };
            return Err("Shell_NotifyIconW(NIM_ADD) failed".to_owned());
        }

        unsafe {
            (*context_ptr).icon_added = true;
            let mut version_data = notify_icon_data(hwnd);
            version_data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &version_data);
        }

        *active_tray().lock().unwrap() = Some(TrayNotificationTarget {
            sender: balloon_tx,
            hwnd: hwnd.0 as usize,
        });

        update_icon_and_tooltip(hwnd, unsafe { &*context_ptr });

        Ok(TrayWindowSetup {
            hwnd,
            class_name,
            instance,
        })
    }

    fn notify_icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            ..Default::default()
        }
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_TRAY_CALLBACK => {
                if let Some(context) = context_mut(hwnd) {
                    match (lparam.0 as u32) & 0xffff {
                        NIN_SELECT | NIN_KEYSELECT => {
                            let _ = context.events.send(AppEvent::ToggleWindow);
                        }
                        WM_CONTEXTMENU => show_context_menu(hwnd, context),
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            WM_CONTEXTMENU => {
                if let Some(context) = context_mut(hwnd) {
                    show_context_menu(hwnd, context);
                }
                LRESULT(0)
            }
            WM_TRAY_REFRESH => {
                if let Some(context) = context_mut(hwnd) {
                    update_icon_and_tooltip(hwnd, context);
                }
                LRESULT(0)
            }
            WM_TRAY_BALLOON => {
                if let Some(context) = context_mut(hwnd) {
                    while let Ok(balloon) = context.balloon_rx.try_recv() {
                        show_balloon_now(hwnd, &balloon);
                    }
                }
                LRESULT(0)
            }
            WM_TRAY_SHUTDOWN => {
                if let Some(context) = context_mut(hwnd) {
                    unsafe { cleanup_tray_context(hwnd, context) };
                }
                let _ = unsafe { DestroyWindow(hwnd) };
                LRESULT(0)
            }
            WM_DESTROY => {
                let context_ptr =
                    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut TrayWindowContext;
                if !context_ptr.is_null() {
                    unsafe { cleanup_tray_context(hwnd, &mut *context_ptr) };
                    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
                    drop(unsafe { Box::from_raw(context_ptr) });
                }
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn context_mut(hwnd: HWND) -> Option<&'static mut TrayWindowContext> {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut TrayWindowContext;
        unsafe { ptr.as_mut() }
    }

    fn update_icon_and_tooltip(hwnd: HWND, context: &TrayWindowContext) {
        if !context.icon_added {
            return;
        }

        let state = context.state.lock().unwrap().clone();
        let (icon, status) = if state.paused {
            (context.icons[2], "Paused")
        } else if state.recording || state.replaying || state.streaming {
            (context.icons[1], "Active")
        } else {
            (context.icons[0], "Ready")
        };

        let mut data = notify_icon_data(hwnd);
        data.uFlags = NIF_ICON | NIF_TIP;
        data.hIcon = icon;
        let tooltip = format!("GPU Screen Recorder - {status}");
        copy_wide_truncated(&tooltip, &mut data.szTip);
        let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    }

    fn show_balloon_now(hwnd: HWND, balloon: &Balloon) {
        let mut data = notify_icon_data(hwnd);
        data.uFlags = NIF_INFO;
        copy_wide_truncated(&balloon.body, &mut data.szInfo);
        copy_wide_truncated(&balloon.title, &mut data.szInfoTitle);
        data.dwInfoFlags = if balloon.urgent {
            NIIF_WARNING
        } else {
            NIIF_INFO
        };
        data.Anonymous.uTimeout = if balloon.urgent { 10_000 } else { 3_000 };
        let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    }

    unsafe fn cleanup_tray_context(hwnd: HWND, context: &mut TrayWindowContext) {
        if context.icon_added {
            let data = notify_icon_data(hwnd);
            let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
            context.icon_added = false;
        }

        for icon in &mut context.icons {
            if !icon.is_invalid() {
                let _ = unsafe { DestroyIcon(*icon) };
                *icon = HICON::default();
            }
        }

        clear_active_tray(hwnd.0 as usize);
    }

    fn clear_active_tray(hwnd: usize) {
        let mut guard = active_tray().lock().unwrap();
        if guard.as_ref().is_some_and(|target| target.hwnd == hwnd) {
            *guard = None;
        }
    }

    fn show_context_menu(hwnd: HWND, context: &TrayWindowContext) {
        let state = context.state.lock().unwrap().clone();
        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };

            append_item(
                menu,
                if state.window_hidden {
                    "Show window"
                } else {
                    "Hide window"
                },
                true,
                false,
                CMD_TOGGLE_WINDOW,
            );

            if let Ok(options) = CreatePopupMenu() {
                append_item(
                    options,
                    "Hide window when recording starts",
                    true,
                    state.hide_window_when_recording,
                    CMD_SET_HIDE_WHEN_RECORDING,
                );
                append_submenu(menu, options, "Options");
            }

            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            if state.page == TrayPage::Streaming {
                append_item(
                    menu,
                    if state.streaming {
                        "Stop streaming"
                    } else {
                        "Start streaming"
                    },
                    true,
                    false,
                    CMD_TOGGLE_STREAMING,
                );
            }
            if state.page == TrayPage::Recording {
                append_item(
                    menu,
                    if state.recording {
                        "Stop recording"
                    } else {
                        "Start recording"
                    },
                    true,
                    false,
                    CMD_TOGGLE_RECORDING,
                );
                append_item(
                    menu,
                    if state.paused {
                        "Unpause recording"
                    } else {
                        "Pause recording"
                    },
                    state.recording,
                    false,
                    CMD_TOGGLE_PAUSE,
                );
            }
            if state.page == TrayPage::Replay {
                append_item(
                    menu,
                    if state.replaying {
                        "Stop replay"
                    } else {
                        "Start replay"
                    },
                    true,
                    false,
                    CMD_TOGGLE_REPLAY,
                );
                append_item(menu, "Save replay", state.replaying, false, CMD_SAVE_REPLAY);
            }

            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            append_item(menu, "Exit", true, false, CMD_QUIT);

            let mut point = POINT::default();
            let _ = GetCursorPos(&mut point);
            let _ = SetForegroundWindow(hwnd);
            let command = TrackPopupMenuEx(
                menu,
                (TPM_RETURNCMD | TPM_RIGHTBUTTON).0,
                point.x,
                point.y,
                hwnd,
                None,
            );
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);

            if command.0 == 0 {
                return;
            }

            let event = match command.0 as usize {
                CMD_TOGGLE_WINDOW => Some(AppEvent::ToggleWindow),
                CMD_SET_HIDE_WHEN_RECORDING => Some(AppEvent::SetHideWindowWhenRecording(
                    !state.hide_window_when_recording,
                )),
                CMD_TOGGLE_STREAMING => Some(AppEvent::ToggleStreaming),
                CMD_TOGGLE_RECORDING => Some(AppEvent::ToggleRecording),
                CMD_TOGGLE_PAUSE => Some(AppEvent::TogglePause),
                CMD_TOGGLE_REPLAY => Some(AppEvent::ToggleReplay),
                CMD_SAVE_REPLAY => Some(AppEvent::SaveReplay),
                CMD_QUIT => Some(AppEvent::QuitApplication),
                _ => None,
            };
            if let Some(event) = event {
                let _ = context.events.send(event);
            }
        }
    }

    unsafe fn append_item(
        menu: windows::Win32::UI::WindowsAndMessaging::HMENU,
        label: &str,
        enabled: bool,
        checked: bool,
        command: usize,
    ) {
        let label = wide_null_terminated(label);
        let mut flags = MF_STRING;
        if !enabled {
            flags |= MF_DISABLED | MF_GRAYED;
        }
        if checked {
            flags |= MF_CHECKED;
        }
        let _ = unsafe { AppendMenuW(menu, flags, command, PCWSTR(label.as_ptr())) };
    }

    unsafe fn append_submenu(
        menu: windows::Win32::UI::WindowsAndMessaging::HMENU,
        submenu: windows::Win32::UI::WindowsAndMessaging::HMENU,
        label: &str,
    ) {
        let label = wide_null_terminated(label);
        let _ = unsafe { AppendMenuW(menu, MF_POPUP, submenu.0 as usize, PCWSTR(label.as_ptr())) };
    }

    #[derive(Clone, Copy)]
    enum IconKind {
        Idle,
        Recording,
        Paused,
    }

    fn create_icon(kind: IconKind) -> Option<HICON> {
        const SIZE: i32 = 32;
        const PIXELS: usize = (SIZE * SIZE * 4) as usize;

        let bitmap_info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: SIZE,
                biHeight: -SIZE,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits = std::ptr::null_mut();
        let color =
            unsafe { CreateDIBSection(None, &bitmap_info, DIB_RGB_COLORS, &mut bits, None, 0) }
                .ok()?;
        if bits.is_null() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(color.0));
            }
            return None;
        }

        unsafe {
            let pixels = std::slice::from_raw_parts_mut(bits as *mut u8, PIXELS);
            draw_icon(kind, pixels);
        }

        let mask_bits = [0u8; (SIZE * 4) as usize];
        let mask =
            unsafe { CreateBitmap(SIZE, SIZE, 1, 1, Some(mask_bits.as_ptr() as *const c_void)) };
        if mask.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(color.0));
            }
            return None;
        }

        let icon_info = ICONINFO {
            fIcon: BOOL(1),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        };
        let icon = unsafe { CreateIconIndirect(&icon_info).ok() };

        unsafe {
            let _ = DeleteObject(HGDIOBJ(color.0));
            let _ = DeleteObject(HGDIOBJ(mask.0));
        }

        icon
    }

    fn draw_icon(kind: IconKind, pixels: &mut [u8]) {
        match kind {
            IconKind::Idle => {
                draw_circle(pixels, 15.5, 15.5, 15.0, (38, 43, 52));
                fill_rect(pixels, 9, 13, 20, 21, (226, 232, 240));
                fill_rect(pixels, 20, 15, 23, 19, (226, 232, 240));
                draw_circle(pixels, 14.5, 17.0, 3.0, (38, 43, 52));
                draw_circle(pixels, 14.5, 17.0, 1.5, (125, 211, 252));
            }
            IconKind::Recording => {
                draw_circle(pixels, 15.5, 15.5, 15.0, (220, 38, 38));
                draw_circle(pixels, 11.0, 10.5, 4.0, (248, 113, 113));
            }
            IconKind::Paused => {
                draw_circle(pixels, 15.5, 15.5, 15.0, (245, 158, 11));
                fill_rect(pixels, 11, 10, 14, 22, (67, 40, 2));
                fill_rect(pixels, 18, 10, 21, 22, (67, 40, 2));
            }
        }
    }

    fn fill_rect(
        pixels: &mut [u8],
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
        color: (u8, u8, u8),
    ) {
        for y in top..bottom {
            for x in left..right {
                blend_pixel(pixels, x, y, color, 255);
            }
        }
    }

    fn draw_circle(pixels: &mut [u8], cx: f32, cy: f32, radius: f32, color: (u8, u8, u8)) {
        for y in 0..32 {
            for x in 0..32 {
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                let distance = (dx * dx + dy * dy).sqrt();
                let coverage = (radius + 0.5 - distance).clamp(0.0, 1.0);
                if coverage > 0.0 {
                    blend_pixel(pixels, x, y, color, (coverage * 255.0) as u8);
                }
            }
        }
    }

    fn blend_pixel(pixels: &mut [u8], x: i32, y: i32, color: (u8, u8, u8), alpha: u8) {
        if !(0..32).contains(&x) || !(0..32).contains(&y) || alpha == 0 {
            return;
        }

        let index = ((y * 32 + x) * 4) as usize;
        let alpha = u32::from(alpha);
        let inverse = 255 - alpha;
        let source = [color.2, color.1, color.0];
        for channel in 0..3 {
            let destination = u32::from(pixels[index + channel]);
            pixels[index + channel] =
                ((u32::from(source[channel]) * alpha + destination * inverse) / 255) as u8;
        }
        pixels[index + 3] = pixels[index + 3].max(alpha as u8);
    }

    fn wide_null_terminated(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn copy_wide_truncated<const N: usize>(value: &str, output: &mut [u16; N]) {
        output.fill(0);
        if N == 0 {
            return;
        }
        for (slot, code_unit) in output.iter_mut().zip(value.encode_utf16()).take(N - 1) {
            *slot = code_unit;
        }
    }

    #[cfg(test)]
    mod tests {
        use super::copy_wide_truncated;

        #[test]
        fn wide_copy_truncates_and_terminates() {
            let mut output = [0xffffu16; 8];
            copy_wide_truncated("abcdefgh", &mut output);
            assert_eq!(
                &output[..7],
                &[
                    b'a' as u16,
                    b'b' as u16,
                    b'c' as u16,
                    b'd' as u16,
                    b'e' as u16,
                    b'f' as u16,
                    b'g' as u16,
                ]
            );
            assert_eq!(output[7], 0);
        }

        #[test]
        fn wide_copy_handles_short_empty_and_non_bmp_text() {
            let mut output = [0xffffu16; 8];
            copy_wide_truncated("abc", &mut output);
            assert_eq!(&output[..4], &[b'a' as u16, b'b' as u16, b'c' as u16, 0]);

            copy_wide_truncated("", &mut output);
            assert!(output.iter().all(|unit| *unit == 0));

            copy_wide_truncated("ab\u{1f600}cd", &mut output);
            let expected: Vec<u16> = "ab\u{1f600}cd".encode_utf16().collect();
            assert_eq!(&output[..expected.len()], expected.as_slice());
            assert_eq!(output[expected.len()], 0);
        }
    }
}
