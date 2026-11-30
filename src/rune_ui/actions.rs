use std::time::{Duration, Instant};

use rune::Tx;

use super::state::{DialogState, GsrState, Page, ProcessExit, RecorderControl};
use crate::events::ShortcutId;
use crate::gsr::RunMode;

impl GsrState {
    pub fn on_shortcut(&mut self, id: ShortcutId, tx: &mut Tx) {
        match id {
            ShortcutId::StartStopRecording => match self.page {
                Page::Record => self.toggle_recording(tx),
                Page::Replay => self.toggle_replay(tx),
                Page::Stream => self.toggle_streaming(tx),
                Page::Common => {}
            },
            ShortcutId::PauseUnpauseRecording => {
                if self.page == Page::Record {
                    self.toggle_pause();
                }
            }
            ShortcutId::SaveReplay => {
                if self.page == Page::Replay {
                    self.save_replay();
                }
            }
        }
    }

    pub fn capture_start_blocked(&self) -> bool {
        if !self.capture_active() {
            return false;
        }
        self.notify(
            "GPU Screen Recorder",
            "Stop the active capture first.",
            true,
        );
        true
    }

    pub fn toggle_recording(&mut self, tx: &mut Tx) {
        if self.recording {
            let exit = ProcessExit::from_status(self.recorder.as_mut().and_then(|r| r.stop()));
            self.finish_recording(exit);
            return;
        }
        self.start_recording(tx);
    }

    pub fn start_recording(&mut self, tx: &mut Tx) {
        self.start_recording_with(tx, RecorderControl::spawn);
    }

    pub fn start_recording_with(
        &mut self,
        tx: &mut Tx,
        spawn: impl FnOnce(&[String]) -> std::io::Result<RecorderControl>,
    ) {
        if self.capture_start_blocked() {
            return;
        }
        self.save_config();
        let (args, filename) = match self.build_recorder_args(RunMode::Recording) {
            Ok(result) => result,
            Err(message) => {
                self.notify("GPU Screen Recorder", message, true);
                return;
            }
        };
        match spawn(&args) {
            Ok(recorder) => self.recorder = Some(recorder),
            Err(err) => {
                self.notify(
                    "GPU Screen Recorder",
                    format!("Failed to start recording: {err}"),
                    true,
                );
                return;
            }
        }
        self.current_filename = filename;
        self.recording = true;
        self.paused = false;
        self.record_start = Some(Instant::now());
        self.paused_offset = Duration::ZERO;
        self.record_timer = "00:00:00".into();
        self.hide_window_for_capture(tx);
        if self.show_started_notifications {
            self.notify("GPU Screen Recorder", "Started recording", false);
        }
        self.sync_tray();
    }

    pub fn finish_recording(&mut self, exit: ProcessExit) {
        self.recorder = None;
        self.recording = false;
        self.paused = false;
        self.record_start = None;
        self.paused_offset = Duration::ZERO;
        self.record_timer = "00:00:00".into();
        self.prev_exit_status = exit.code;

        if exit.code == 10 {
            self.notify("GPU Screen Recorder", "You need to have pkexec installed and have a polkit agent running to record your monitor", true);
        } else if exit.code == 50 {
            self.notify(
                "GPU Screen Recorder",
                "Desktop portal capture failed.",
                true,
            );
        } else if exit.code != 60 && !exit.success {
            self.notify(
                "GPU Screen Recorder",
                exit.failure_message("Failed to save video."),
                true,
            );
        } else if exit.success && exit.code == 0 && self.show_saved_notifications {
            self.notify(
                "GPU Screen Recorder",
                format!("The recording was saved to {}", self.current_filename),
                false,
            );
        }
        self.sync_tray();
    }

    pub fn toggle_pause(&mut self) {
        if !self.recording {
            return;
        }
        let Some(recorder) = self.recorder.as_mut() else {
            return;
        };
        recorder.toggle_pause();
        self.paused = !self.paused;
        if self.paused {
            self.pause_started = Some(Instant::now());
        } else if let Some(started) = self.pause_started.take() {
            self.paused_offset += started.elapsed();
        }
        self.sync_tray();
    }

    pub fn toggle_replay(&mut self, tx: &mut Tx) {
        if self.replaying {
            let exit = ProcessExit::from_status(self.recorder.as_mut().and_then(|r| r.stop()));
            self.finish_replay(exit);
            return;
        }
        self.start_replay(tx);
    }

    pub fn start_replay(&mut self, tx: &mut Tx) {
        if self.capture_start_blocked() {
            return;
        }
        self.save_config();
        let args = match self.build_recorder_args(RunMode::Replay) {
            Ok((args, _)) => args,
            Err(message) => {
                self.notify("GPU Screen Recorder", message, true);
                return;
            }
        };
        match RecorderControl::spawn(&args) {
            Ok(recorder) => self.recorder = Some(recorder),
            Err(err) => {
                self.notify(
                    "GPU Screen Recorder",
                    format!("Failed to start replay: {err}"),
                    true,
                );
                return;
            }
        }
        self.replaying = true;
        self.record_start = Some(Instant::now());
        self.replay_timer = "00:00:00".into();
        self.hide_window_for_capture(tx);
        if self.show_started_notifications {
            self.notify("GPU Screen Recorder", "Started replay", false);
        }
        self.sync_tray();
    }

    pub fn finish_replay(&mut self, exit: ProcessExit) {
        self.recorder = None;
        self.replaying = false;
        self.record_start = None;
        self.replay_timer = "00:00:00".into();
        self.prev_exit_status = exit.code;

        if exit.code == 10 {
            self.notify("GPU Screen Recorder", "You need to have pkexec installed and have a polkit agent running to record your monitor", true);
        } else if exit.code == 50 {
            self.notify(
                "GPU Screen Recorder",
                "Desktop portal capture failed.",
                true,
            );
        } else if exit.code != 60 && !exit.success {
            self.notify(
                "GPU Screen Recorder",
                exit.failure_message("Failed to start replay."),
                true,
            );
        } else if exit.success && exit.code == 0 && self.show_stopped_notifications {
            self.notify("GPU Screen Recorder", "Stopped replay", false);
        }
        self.sync_tray();
    }

    pub fn save_replay(&mut self) {
        let Some(recorder) = self.recorder.as_mut() else {
            return;
        };
        recorder.save_replay();
        if self.show_saved_notifications {
            self.notify("GPU Screen Recorder", "Saving replay…", false);
        }
    }

    pub fn open_stream_page(&mut self) {
        if self.audio_tracks().len() > 1 && self.split_audio {
            self.dialog = Some(DialogState {
                title: "GPU Screen Recorder".into(),
                message: "Streaming doesn't work with more than 1 audio track. Please remove all audio tracks or only use 1 audio track or select to merge audio tracks.".into(),
            });
            return;
        }
        self.set_page(Page::Stream);
    }

    pub fn toggle_streaming(&mut self, tx: &mut Tx) {
        if self.streaming {
            let exit = ProcessExit::from_status(self.recorder.as_mut().and_then(|r| r.stop()));
            self.finish_streaming(exit);
            return;
        }
        self.start_streaming(tx);
    }

    pub fn start_streaming(&mut self, tx: &mut Tx) {
        if self.capture_start_blocked() {
            return;
        }
        self.save_config();
        let args = match self.build_recorder_args(RunMode::Streaming) {
            Ok((args, _)) => args,
            Err(message) => {
                self.notify("GPU Screen Recorder", message, true);
                return;
            }
        };
        match RecorderControl::spawn(&args) {
            Ok(recorder) => self.recorder = Some(recorder),
            Err(err) => {
                self.notify(
                    "GPU Screen Recorder",
                    format!("Failed to stream video: {err}"),
                    true,
                );
                return;
            }
        }
        self.streaming = true;
        self.record_start = Some(Instant::now());
        self.stream_timer = "00:00:00".into();
        self.hide_window_for_capture(tx);
        if self.show_started_notifications {
            self.notify("GPU Screen Recorder", "Started streaming", false);
        }
        self.sync_tray();
    }

    pub fn finish_streaming(&mut self, exit: ProcessExit) {
        self.recorder = None;
        self.streaming = false;
        self.record_start = None;
        self.stream_timer = "00:00:00".into();
        self.prev_exit_status = exit.code;

        if exit.code == 10 {
            self.notify("GPU Screen Recorder", "You need to have pkexec installed and have a polkit agent running to record your monitor", true);
        } else if exit.code == 50 {
            self.notify(
                "GPU Screen Recorder",
                "Desktop portal capture failed.",
                true,
            );
        } else if exit.code != 60 && !exit.success {
            self.notify(
                "GPU Screen Recorder",
                exit.failure_message("Failed to stream video."),
                true,
            );
        } else if exit.success && exit.code == 0 && self.show_stopped_notifications {
            self.notify("GPU Screen Recorder", "Stopped streaming", false);
        }
        self.sync_tray();
    }
}
