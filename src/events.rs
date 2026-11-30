//! Global shortcut identities shared by the application and the desktop portal.

/// The global shortcut ids registered with the desktop portal. These are the same
/// ids the Qt frontend uses, so an existing portal binding keeps working.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutId {
    StartStopRecording,
    PauseUnpauseRecording,
    SaveReplay,
}

impl ShortcutId {
    pub fn portal_id(self) -> &'static str {
        match self {
            ShortcutId::StartStopRecording => "gpu_screen_recorder_start_stop_recording",
            ShortcutId::PauseUnpauseRecording => "gpu_screen_recorder_pause_unpause_recording",
            ShortcutId::SaveReplay => "gpu_screen_recorder_save_replay",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            ShortcutId::StartStopRecording => "Start/stop recording, replay or streaming",
            ShortcutId::PauseUnpauseRecording => "Pause/unpause recording",
            ShortcutId::SaveReplay => "Save replay",
        }
    }
}
