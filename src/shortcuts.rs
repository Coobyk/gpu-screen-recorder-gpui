//! Global shortcuts through the `org.freedesktop.portal.GlobalShortcuts` portal
//! on Unix and native Win32 hotkeys on Windows.
//!
//! This is the same flow the Qt frontend drives with `QDBusInterface`: create a
//! portal session, bind the three recorder shortcuts, then react to the portal's
//! `Activated` signal. It runs on a dedicated thread because the portal calls are
//! blocking, and because the signal needs to be awaited for the lifetime of the
//! application.

#[cfg(unix)]
use std::collections::HashMap;
#[cfg(unix)]
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
#[cfg(unix)]
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use zbus::MatchRule;
#[cfg(unix)]
use zbus::blocking::{Connection, MessageIterator};
#[cfg(unix)]
use zbus::message::Type as MessageType;
#[cfg(unix)]
use zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

use crate::events::{AppEvent, ShortcutId};

#[cfg(unix)]
const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
#[cfg(unix)]
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
#[cfg(unix)]
const GLOBAL_SHORTCUTS_IFACE: &str = "org.freedesktop.portal.GlobalShortcuts";
#[cfg(unix)]
const SESSION_IFACE: &str = "org.freedesktop.portal.Session";

/// Same token length as the Qt frontend (`DBUS_RANDOM_STR_SIZE`).
#[cfg(unix)]
const RANDOM_STR_SIZE: usize = 16;

/// Messages from the UI thread to the shortcut thread.
enum Command {
    Bind(Vec<ShortcutId>),
    Shutdown,
}

/// Handle to the shortcut thread. Dropping it unregisters the shortcuts.
pub struct ShortcutService {
    commands: Sender<Command>,
    #[cfg(windows)]
    thread_id: u32,
}

impl ShortcutService {
    /// Registers `shortcuts`. On Unix the compositor may prompt the user the
    /// first time; on Windows the default hotkeys are registered immediately.
    pub fn bind(&self, shortcuts: impl IntoIterator<Item = ShortcutId>) {
        let shortcuts: Vec<ShortcutId> = shortcuts.into_iter().collect();
        let _ = self.commands.send(Command::Bind(shortcuts));
        #[cfg(windows)]
        self.wake_shortcut_thread();
    }

    #[cfg(windows)]
    fn wake_shortcut_thread(&self) {
        if self.thread_id == 0 {
            return;
        }
        unsafe {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW;

            if let Err(err) = PostThreadMessageW(
                self.thread_id,
                windows_imp::WM_SHORTCUT_COMMAND,
                WPARAM(0),
                LPARAM(0),
            ) {
                eprintln!("warning: failed to wake global shortcuts thread: {err}");
            }
        }
    }
}

impl Drop for ShortcutService {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Shutdown);
        #[cfg(windows)]
        self.wake_shortcut_thread();
    }
}

/// Starts the portal thread. Events are delivered through `events`.
#[cfg(unix)]
pub fn spawn(events: Sender<AppEvent>) -> ShortcutService {
    let (commands, command_rx) = mpsc::channel();
    thread::Builder::new()
        .name("gsr-global-shortcuts".to_owned())
        .spawn(move || {
            if let Err(err) = run(events, command_rx) {
                eprintln!("warning: failed to init global shortcuts: {err}");
            }
        })
        .expect("failed to spawn global shortcuts thread");

    ShortcutService { commands }
}

/// Starts the Win32 hotkey thread. Events are delivered through `events`.
#[cfg(windows)]
pub fn spawn(events: Sender<AppEvent>) -> ShortcutService {
    let (commands, command_rx) = mpsc::channel();
    let (ready_tx, ready_rx) = mpsc::channel();
    thread::Builder::new()
        .name("gsr-global-shortcuts".to_owned())
        .spawn(move || windows_imp::run(events, command_rx, ready_tx))
        .expect("failed to spawn global shortcuts thread");

    let thread_id = ready_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap_or_else(|err| {
            eprintln!("warning: timed out waiting for global shortcuts thread: {err}");
            0
        });

    ShortcutService {
        commands,
        thread_id,
    }
}

#[cfg(unix)]
fn run(events: Sender<AppEvent>, commands: Receiver<Command>) -> zbus::Result<()> {
    let connection = Connection::session()?;

    let unique_name = connection
        .unique_name()
        .map(ToString::to_string)
        .unwrap_or_default();
    let sender_token = unique_name.trim_start_matches(':').replace('.', "_");

    // The portal derives the request and session handles from the tokens we pass
    // in, so both paths are known before the reply arrives. That lets us install
    // the signal match before calling, which avoids missing a fast reply.
    let handle_token = format!(
        "gpu_screen_recorder_gtk_handle_{}_{}",
        random_string(RANDOM_STR_SIZE),
        0
    );
    let session_token = "gpu_screen_recorder_gtk";
    let session_handle = format!("{PORTAL_PATH}/session/{sender_token}/{session_token}");

    let mut options: HashMap<String, Value<'static>> = HashMap::new();
    options.insert("handle_token".to_owned(), Value::from(handle_token));
    options.insert(
        "session_handle_token".to_owned(),
        Value::from(session_token.to_owned()),
    );

    connection.call_method(
        Some(PORTAL_DEST),
        PORTAL_PATH,
        Some(GLOBAL_SHORTCUTS_IFACE),
        "CreateSession",
        &options,
    )?;

    let session = Arc::new(session_handle.clone());
    let listener = {
        let connection = connection.clone();
        let events = events.clone();
        let session = session.clone();
        thread::Builder::new()
            .name("gsr-global-shortcuts-signals".to_owned())
            .spawn(move || listen_activated(connection, events, session))
            .expect("failed to spawn global shortcuts signal thread")
    };

    while let Ok(command) = commands.recv() {
        match command {
            Command::Bind(shortcuts) => bind(&connection, &session_handle, &shortcuts),
            Command::Shutdown => break,
        }
    }

    let _ = connection.call_method(
        Some(PORTAL_DEST),
        session_handle.as_str(),
        Some(SESSION_IFACE),
        "Close",
        &(),
    );

    drop(listener);
    Ok(())
}

#[cfg(unix)]
fn bind(connection: &Connection, session_handle: &str, shortcuts: &[ShortcutId]) {
    let mut options: HashMap<String, Value<'static>> = HashMap::new();
    options.insert(
        "handle_token".to_owned(),
        Value::from(format!(
            "gpu_screen_recorder_gtk_handle_{}_{}",
            random_string(RANDOM_STR_SIZE),
            1
        )),
    );

    let mut entries: Vec<(String, HashMap<String, Value<'static>>)> =
        Vec::with_capacity(shortcuts.len());
    for shortcut in shortcuts {
        let mut properties: HashMap<String, Value<'static>> = HashMap::new();
        properties.insert(
            "description".to_owned(),
            Value::from(shortcut.description().to_owned()),
        );
        // No `preferred_trigger`: the compositor picks a binding for the user to
        // confirm, which is also what the Qt frontend leaves it to.
        entries.push((shortcut.portal_id().to_owned(), properties));
    }

    let Ok(session_path) = ObjectPath::try_from(session_handle) else {
        eprintln!("warning: invalid global shortcuts session handle");
        return;
    };

    let body = (session_path, entries, String::new(), options);

    if let Err(err) = connection.call_method(
        Some(PORTAL_DEST),
        PORTAL_PATH,
        Some(GLOBAL_SHORTCUTS_IFACE),
        "BindShortcuts",
        &body,
    ) {
        eprintln!("warning: failed to bind global shortcuts: {err}");
    }
}

#[cfg(unix)]
fn listen_activated(connection: Connection, events: Sender<AppEvent>, session: Arc<String>) {
    let rule = match MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender(PORTAL_DEST)
        .and_then(|builder| builder.path(PORTAL_PATH))
        .and_then(|builder| builder.interface(GLOBAL_SHORTCUTS_IFACE))
        .and_then(|builder| builder.member("Activated"))
    {
        Ok(builder) => builder.build(),
        Err(err) => {
            eprintln!("warning: failed to build global shortcuts match rule: {err}");
            return;
        }
    };

    let mut messages = match MessageIterator::for_match_rule(rule, &connection, Some(64)) {
        Ok(messages) => messages,
        Err(err) => {
            eprintln!("warning: failed to subscribe to global shortcuts: {err}");
            return;
        }
    };

    for message in messages.by_ref() {
        let Ok(message) = message else {
            break;
        };
        // (session_handle, shortcut_id, timestamp, options)
        let Ok((handle, shortcut_id, _, _)) =
            message
                .body()
                .deserialize::<(OwnedObjectPath, String, u32, HashMap<String, OwnedValue>)>()
        else {
            continue;
        };
        if handle.as_str() != session.as_str() {
            continue;
        }
        let Some(id) = ShortcutId::from_portal_id(&shortcut_id) else {
            continue;
        };
        if events.send(AppEvent::ShortcutActivated(id)).is_err() {
            break;
        }
    }
}

/// A short alphanumeric token, matching the Qt frontend's `generateRandomString`
/// (which is only ever used to make D-Bus handle tokens unique).
#[cfg(unix)]
fn random_string(length: usize) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

    let mut seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() ^ u64::from(elapsed.subsec_nanos()))
        .unwrap_or(0)
        ^ (u64::from(std::process::id()) << 32);

    let mut result = String::with_capacity(length);
    for _ in 0..length {
        // xorshift64; plenty for a handle token.
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        result.push(ALPHABET[(seed % 62) as usize] as char);
    }
    result
}

#[cfg(windows)]
mod windows_imp {
    use super::*;
    use std::collections::HashMap as StdHashMap;

    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        HOT_KEY_MODIFIERS, MOD_ALT, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey, VK_F8, VK_F9,
        VK_F10,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostQuitMessage,
        TranslateMessage, WM_APP, WM_HOTKEY, WM_USER,
    };

    pub(super) const WM_SHORTCUT_COMMAND: u32 = WM_APP + 20;

    const HOTKEY_START_STOP_RECORDING: i32 = 1;
    const HOTKEY_PAUSE_UNPAUSE_RECORDING: i32 = 2;
    const HOTKEY_SAVE_REPLAY: i32 = 3;

    pub(super) fn run(events: Sender<AppEvent>, commands: Receiver<Command>, ready: Sender<u32>) {
        unsafe {
            let mut startup_message = MSG::default();
            let _ = PeekMessageW(&mut startup_message, None, WM_USER, WM_USER, PM_NOREMOVE);
        }
        let _ = ready.send(unsafe { GetCurrentThreadId() });

        let mut registered: StdHashMap<i32, ShortcutId> = StdHashMap::new();
        let mut msg = MSG::default();
        loop {
            let result = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            if result.0 <= 0 {
                break;
            }

            match msg.message {
                WM_SHORTCUT_COMMAND => {
                    let mut shutdown = false;
                    while let Ok(command) = commands.try_recv() {
                        match command {
                            Command::Bind(shortcuts) => bind_hotkeys(&shortcuts, &mut registered),
                            Command::Shutdown => shutdown = true,
                        }
                    }
                    if shutdown {
                        unregister_all(&mut registered);
                        unsafe { PostQuitMessage(0) };
                    }
                }
                WM_HOTKEY => {
                    if let Some(shortcut) = shortcut_from_hotkey_id(msg.wParam.0 as i32)
                        && events.send(AppEvent::ShortcutActivated(shortcut)).is_err()
                    {
                        unregister_all(&mut registered);
                        break;
                    }
                }
                _ => unsafe {
                    let _ = TranslateMessage(&msg);
                    let _ = DispatchMessageW(&msg);
                },
            }
        }

        unregister_all(&mut registered);
    }

    fn bind_hotkeys(shortcuts: &[ShortcutId], registered: &mut StdHashMap<i32, ShortcutId>) {
        unregister_all(registered);

        for shortcut in shortcuts {
            let (hotkey_id, modifiers, virtual_key, label) = hotkey_definition(*shortcut);
            if registered.contains_key(&hotkey_id) {
                continue;
            }
            match unsafe { RegisterHotKey(None, hotkey_id, modifiers, virtual_key) } {
                Ok(()) => {
                    registered.insert(hotkey_id, *shortcut);
                }
                Err(err) => {
                    eprintln!(
                        "warning: failed to register global hotkey {label} for '{}'; it may already be registered by another application: {err}",
                        shortcut.description()
                    );
                }
            }
        }
    }

    fn unregister_all(registered: &mut StdHashMap<i32, ShortcutId>) {
        for hotkey_id in registered.keys() {
            let _ = unsafe { UnregisterHotKey(None, *hotkey_id) };
        }
        registered.clear();
    }

    fn hotkey_definition(shortcut: ShortcutId) -> (i32, HOT_KEY_MODIFIERS, u32, &'static str) {
        match shortcut {
            ShortcutId::StartStopRecording => (
                HOTKEY_START_STOP_RECORDING,
                MOD_ALT | MOD_NOREPEAT,
                u32::from(VK_F9.0),
                "Alt+F9",
            ),
            ShortcutId::PauseUnpauseRecording => (
                HOTKEY_PAUSE_UNPAUSE_RECORDING,
                MOD_ALT | MOD_NOREPEAT,
                u32::from(VK_F8.0),
                "Alt+F8",
            ),
            ShortcutId::SaveReplay => (
                HOTKEY_SAVE_REPLAY,
                MOD_ALT | MOD_NOREPEAT,
                u32::from(VK_F10.0),
                "Alt+F10",
            ),
        }
    }

    fn shortcut_from_hotkey_id(hotkey_id: i32) -> Option<ShortcutId> {
        match hotkey_id {
            HOTKEY_START_STOP_RECORDING => Some(ShortcutId::StartStopRecording),
            HOTKEY_PAUSE_UNPAUSE_RECORDING => Some(ShortcutId::PauseUnpauseRecording),
            HOTKEY_SAVE_REPLAY => Some(ShortcutId::SaveReplay),
            _ => None,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn shortcut_hotkey_ids_round_trip() {
            for shortcut in ShortcutId::ALL {
                let (hotkey_id, _, _, _) = hotkey_definition(shortcut);
                assert_eq!(shortcut_from_hotkey_id(hotkey_id), Some(shortcut));
            }
            assert_eq!(shortcut_from_hotkey_id(99), None);
        }

        #[test]
        fn default_hotkeys_are_non_conflicting_alt_function_keys() {
            assert_eq!(
                hotkey_definition(ShortcutId::StartStopRecording),
                (1, MOD_ALT | MOD_NOREPEAT, u32::from(VK_F9.0), "Alt+F9")
            );
            assert_eq!(
                hotkey_definition(ShortcutId::PauseUnpauseRecording),
                (2, MOD_ALT | MOD_NOREPEAT, u32::from(VK_F8.0), "Alt+F8")
            );
            assert_eq!(
                hotkey_definition(ShortcutId::SaveReplay),
                (3, MOD_ALT | MOD_NOREPEAT, u32::from(VK_F10.0), "Alt+F10")
            );
        }
    }
}

#[cfg(windows)]
pub fn shortcut_hint_for_page(is_replay: bool) -> &'static str {
    if is_replay {
        "Global hotkeys: Alt+F9 (Start/Stop), Alt+F10 (Save replay)"
    } else {
        "Global hotkeys: Alt+F9 (Start/Stop), Alt+F8 (Pause/Unpause)"
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::shortcut_hint_for_page;

    #[test]
    fn shortcut_hints_match_the_active_page() {
        assert_eq!(
            shortcut_hint_for_page(false),
            "Global hotkeys: Alt+F9 (Start/Stop), Alt+F8 (Pause/Unpause)"
        );
        assert_eq!(
            shortcut_hint_for_page(true),
            "Global hotkeys: Alt+F9 (Start/Stop), Alt+F10 (Save replay)"
        );
    }
}
