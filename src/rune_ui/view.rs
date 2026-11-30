use rune::{Cx, El, FileDialogOptions, ScrollSpec, col, row, text};
use rune_kit::{
    Button, ButtonVariant, Checkbox, Dialog, Field, Kit, NumberField, Select, SelectAppearance,
    TextInput,
};

use super::state::{AudioRowKind, DialogState, GsrState, Page, SelectKey};

pub fn view(s: &GsrState, cx: &mut Cx<GsrState>) -> El {
    let kit = Kit::neutral(cx.system_dark());
    let mut overlays = Vec::new();
    let window = if let Some((title, message)) = &s.startup_error {
        startup_error(&kit, title, message)
    } else {
        app_window(s, &kit, &mut overlays)
    };

    if let Some(dialog) = &s.dialog {
        Dialog::new("gsr-message", dialog.title.clone())
            .open(true)
            .description(dialog.message.clone())
            .fit()
            .child(
                row().key("dialog-actions").w_full().justify_end().child(
                    Button::new("OK")
                        .variant(ButtonVariant::Submit)
                        .on_press(|s: &mut GsrState| s.dialog = None)
                        .build(&kit),
                ),
            )
            .on_close(|s: &mut GsrState| s.dialog = None)
            .build(&kit, &mut overlays);
    }

    rune_kit::root(window, overlays)
}

fn startup_error(k: &Kit, title: &str, message: &str) -> El {
    col()
        .key("startup-error")
        .w_full()
        .h_full()
        .padding(24.0)
        .gap(16.0)
        .fill(k.c.bg_base)
        .child(
            text(title)
                .key("title")
                .font(k.ty.body_medium)
                .color(k.c.text_base),
        )
        .child(
            text(message)
                .key("message")
                .wrap()
                .font(k.ty.ui.lh(20.0))
                .color(k.c.text_muted),
        )
        .child(
            row()
                .key("actions")
                .grow(1.0)
                .items_end()
                .justify_end()
                .child(
                    Button::new("OK")
                        .variant(ButtonVariant::Submit)
                        .on_press_tx(|_: &mut GsrState, tx| tx.quit())
                        .build(k),
                ),
        )
}

fn app_window(s: &GsrState, k: &Kit, overlays: &mut Vec<El>) -> El {
    let content = col()
        .key("content")
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .scroll(ScrollSpec::default())
        .padding(18.0)
        .gap(14.0)
        .items_stretch();

    let content = match s.page {
        Page::Common => common_page(s, k, overlays, content),
        Page::Record => record_page(s, k, overlays, content),
        Page::Replay => replay_page(s, k, overlays, content),
        Page::Stream => stream_page(s, k, overlays, content),
    };

    col()
        .key("window")
        .role("window")
        .w_full()
        .h_full()
        .fill(k.c.bg_base)
        .child(header(s, k))
        .child(content)
}

fn header(s: &GsrState, k: &Kit) -> El {
    let back = if s.page == Page::Common {
        Button::new("GPU Screen Recorder")
            .variant(ButtonVariant::Ghost)
            .disabled(true)
            .build(k)
    } else {
        Button::new("← Back")
            .variant(ButtonVariant::Ghost)
            .on_press(|s: &mut GsrState| s.set_page(Page::Common))
            .build(k)
    };
    let status = if s.recording {
        if s.paused {
            format!("Paused {}", s.record_timer)
        } else {
            format!("Recording {}", s.record_timer)
        }
    } else if s.replaying {
        format!("Replaying {}", s.replay_timer)
    } else if s.streaming {
        format!("Streaming {}", s.stream_timer)
    } else {
        "Idle".to_owned()
    };
    row()
        .key("header")
        .h(48.0)
        .w_full()
        .px(12.0)
        .center_y()
        .justify_between()
        .fill(k.c.layer_01)
        .child(back.key("back"))
        .child(
            text(status)
                .key("status")
                .font(k.ty.ui_medium)
                .color(k.c.text_muted),
        )
}

fn common_page(s: &GsrState, k: &Kit, overlays: &mut Vec<El>, root: El) -> El {
    root.child(
        col()
            .key("common-actions")
            .gap(10.0)
            .items_stretch()
            .child(big_action(
                k,
                "record-button",
                "Record",
                "page-record",
                |s| s.set_page(Page::Record),
            ))
            .child(big_action(
                k,
                "replay-button",
                "Replay",
                "page-replay",
                |s| s.set_page(Page::Replay),
            ))
            .child(big_action(
                k,
                "stream-button",
                "Stream",
                "page-stream",
                |s| s.open_stream_page(),
            )),
    )
    .child(shared_settings(s, k, overlays, "common"))
}

fn big_action(
    k: &Kit,
    key: &'static str,
    label: &'static str,
    _accessible: &'static str,
    action: fn(&mut GsrState),
) -> El {
    Button::new(label)
        .variant(ButtonVariant::Outline)
        .control_size(rune_kit::ControlSize::ExtraLarge)
        .on_press(action)
        .build(k)
        .key(key)
        .w_full()
}

fn record_page(s: &GsrState, k: &Kit, overlays: &mut Vec<El>, root: El) -> El {
    let mut controls = col()
        .key("record-controls")
        .gap(10.0)
        .items_stretch()
        .child(select_field(
            s,
            k,
            overlays,
            SelectKey::RecordContainer,
            "record-container",
            "Container",
        ))
        .child(text_field(
            s,
            k,
            "record-dir",
            "Output directory",
            &s.record_dir,
            |s| &mut s.record_dir,
            browse_record_dir,
        ));
    if let Some(hint) = shortcut_hint(s, k, false) {
        controls = controls.child(hint);
    }
    if s.recording {
        controls = controls.child(
            row()
                .key("recording-actions")
                .gap(8.0)
                .child(
                    Button::new(if s.paused {
                        "Unpause recording"
                    } else {
                        "Pause recording"
                    })
                    .on_press(|s: &mut GsrState| s.toggle_pause())
                    .build(k),
                )
                .child(
                    Button::new("Stop recording")
                        .variant(ButtonVariant::Danger)
                        .on_press_tx(|s: &mut GsrState, tx| s.toggle_recording(tx))
                        .build(k),
                ),
        );
    } else {
        controls = controls.child(
            Button::new("Start recording")
                .variant(ButtonVariant::Submit)
                .on_press_tx(|s: &mut GsrState, tx| s.toggle_recording(tx))
                .build(k)
                .key("start-recording"),
        );
    }
    root.child(section(k, "record-section", "Recording", controls))
}

fn replay_page(s: &GsrState, k: &Kit, overlays: &mut Vec<El>, root: El) -> El {
    let mut controls = col()
        .key("replay-controls")
        .gap(10.0)
        .items_stretch()
        .child(select_field(
            s,
            k,
            overlays,
            SelectKey::ReplayContainer,
            "replay-container",
            "Container",
        ))
        .child(text_field(
            s,
            k,
            "replay-dir",
            "Replay directory",
            &s.replay_dir,
            |s| &mut s.replay_dir,
            browse_replay_dir,
        ))
        .child(number_field(
            s,
            k,
            "replay-time",
            "Replay time (seconds)",
            &s.replay_time,
            5.0,
            1200.0,
            |s| &mut s.replay_time,
        ))
        .child(
            row()
                .key("replay-actions")
                .gap(8.0)
                .child(
                    Button::new(if s.replaying {
                        "Stop replay"
                    } else {
                        "Start replay"
                    })
                    .variant(if s.replaying {
                        ButtonVariant::Danger
                    } else {
                        ButtonVariant::Submit
                    })
                    .on_press_tx(|s: &mut GsrState, tx| s.toggle_replay(tx))
                    .build(k),
                )
                .child(
                    Button::new("Save replay")
                        .disabled(!s.replaying)
                        .on_press(|s: &mut GsrState| s.save_replay())
                        .build(k),
                ),
        );
    if let Some(hint) = shortcut_hint(s, k, true) {
        controls = controls.child(hint);
    }
    root.child(section(k, "replay-section", "Replay", controls))
}

fn stream_page(s: &GsrState, k: &Kit, overlays: &mut Vec<El>, root: El) -> El {
    let mut controls = col()
        .key("stream-controls")
        .gap(10.0)
        .items_stretch()
        .child(select_field(
            s,
            k,
            overlays,
            SelectKey::StreamService,
            "stream-service",
            "Service",
        ));
    match s.value_of(SelectKey::StreamService).as_str() {
        "twitch" => {
            controls = controls.child(secret_field(
                s,
                k,
                "twitch-key",
                "Twitch stream key",
                &s.twitch_key,
                s.reveal_twitch_key,
                |s| &mut s.twitch_key,
                |s| s.reveal_twitch_key = !s.reveal_twitch_key,
            ))
        }
        "youtube" => {
            controls = controls.child(secret_field(
                s,
                k,
                "youtube-key",
                "YouTube stream key",
                &s.youtube_key,
                s.reveal_youtube_key,
                |s| &mut s.youtube_key,
                |s| s.reveal_youtube_key = !s.reveal_youtube_key,
            ))
        }
        _ => {
            controls = controls.child(text_input_field(
                s,
                k,
                "custom-url",
                "Custom streaming URL",
                &s.custom_url,
                |s| &mut s.custom_url,
            ));
            if !s.on_windows() {
                controls = controls.child(select_field(
                    s,
                    k,
                    overlays,
                    SelectKey::CustomContainer,
                    "custom-container",
                    "Container",
                ));
            }
        }
    }
    if let Some(hint) = shortcut_hint(s, k, false) {
        controls = controls.child(hint);
    }
    controls = controls.child(
        Button::new(if s.streaming {
            "Stop streaming"
        } else {
            "Start streaming"
        })
        .variant(if s.streaming {
            ButtonVariant::Danger
        } else {
            ButtonVariant::Submit
        })
        .on_press_tx(|s: &mut GsrState, tx| s.toggle_streaming(tx))
        .build(k)
        .key("start-streaming"),
    );
    root.child(section(k, "stream-section", "Streaming", controls))
}

fn shortcut_hint(s: &GsrState, k: &Kit, is_replay: bool) -> Option<El> {
    if s.on_wayland() {
        return Some(
            text("Warning: your compositor does not support global hotkeys.")
                .key(if is_replay {
                    "hotkey-warning-replay"
                } else {
                    "hotkey-warning"
                })
                .wrap()
                .color(k.c.text_muted),
        );
    }
    if s.on_windows() {
        let hint = if is_replay {
            "Global hotkeys: Alt+F9 (Start/Stop), Alt+F10 (Save replay)"
        } else {
            "Global hotkeys: Alt+F9 (Start/Stop), Alt+F8 (Pause/Unpause)"
        };
        return Some(
            text(hint)
                .key(if is_replay {
                    "hotkey-hint-replay"
                } else {
                    "hotkey-hint"
                })
                .wrap()
                .color(k.c.text_muted),
        );
    }
    None
}

fn shared_settings(s: &GsrState, k: &Kit, overlays: &mut Vec<El>, prefix: &'static str) -> El {
    let advanced = s.is_advanced();
    let area = s.value_of(SelectKey::RecordArea);
    let is_focused = area == "focused";
    let show_video_resolution = s.change_video_resolution && !is_focused;

    let mut capture = col()
        .key(format!("{prefix}-capture-fields"))
        .gap(10.0)
        .items_stretch()
        .child(select_field(
            s,
            k,
            overlays,
            SelectKey::RecordArea,
            "record-area",
            "Record area",
        ));

    if !is_focused {
        capture = capture
            .child(
                row()
                    .key(format!("{prefix}-area-size"))
                    .gap(8.0)
                    .child(number_field(
                        s,
                        k,
                        "area-width",
                        "Area width",
                        &s.area_width,
                        5.0,
                        10000.0,
                        |s| &mut s.area_width,
                    ))
                    .child(number_field(
                        s,
                        k,
                        "area-height",
                        "Area height",
                        &s.area_height,
                        5.0,
                        10000.0,
                        |s| &mut s.area_height,
                    )),
            )
            .child(
                check(s.change_video_resolution, "Change video resolution", |s| {
                    s.change_video_resolution = !s.change_video_resolution
                })
                .build(k)
                .key(format!("{prefix}-change-resolution")),
            );
    }

    if show_video_resolution {
        capture = capture.child(
            row()
                .key(format!("{prefix}-resolution"))
                .gap(8.0)
                .child(number_field(
                    s,
                    k,
                    "video-width",
                    "Video width",
                    &s.video_width,
                    5.0,
                    10000.0,
                    |s| &mut s.video_width,
                ))
                .child(number_field(
                    s,
                    k,
                    "video-height",
                    "Video height",
                    &s.video_height,
                    5.0,
                    10000.0,
                    |s| &mut s.video_height,
                )),
        );
    }

    if area == "portal" {
        capture = capture.child(
            check(s.restore_portal_session, "Restore portal session", |s| {
                s.restore_portal_session = !s.restore_portal_session
            })
            .build(k)
            .key(format!("{prefix}-portal")),
        );
    }

    let mut audio = col()
        .key(format!("{prefix}-audio-fields"))
        .gap(10.0)
        .items_stretch()
        .child(audio_settings(s, k, overlays, prefix));
    if advanced {
        audio = audio
            .child(
                check(
                    s.split_audio,
                    "Split each device/app audio into separate audio tracks",
                    |s| s.split_audio = !s.split_audio,
                )
                .build(k)
                .key(format!("{prefix}-split-audio")),
            )
            .child(select_field(
                s,
                k,
                overlays,
                SelectKey::AudioCodec,
                "audio-codec",
                "Audio codec",
            ));
    }
    if s.supports_app_audio() {
        audio = audio.child(
            check(
                s.invert_app_audio,
                "Record audio from all applications except the selected ones",
                |s| s.invert_app_audio = !s.invert_app_audio,
            )
            .build(k)
            .key(format!("{prefix}-invert-audio")),
        );
    }

    let mut video = col()
        .key(format!("{prefix}-video-fields"))
        .gap(10.0)
        .items_stretch()
        .child(select_field(
            s,
            k,
            overlays,
            SelectKey::Quality,
            "quality",
            "Video quality",
        ));
    if s.value_of(SelectKey::Quality) == "custom" {
        video = video.child(number_field(
            s,
            k,
            "video-bitrate",
            "Video bitrate (kbps)",
            &s.video_bitrate,
            1.0,
            500000.0,
            |s| &mut s.video_bitrate,
        ));
    }
    if advanced {
        video = video
            .child(select_field(
                s,
                k,
                overlays,
                SelectKey::Codec,
                "codec",
                "Video codec",
            ))
            .child(select_field(
                s,
                k,
                overlays,
                SelectKey::ColorRange,
                "color-range",
                "Color range",
            ));
    }
    video = video.child(number_field(
        s,
        k,
        "fps",
        "Frame rate",
        &s.fps,
        1.0,
        500.0,
        |s| &mut s.fps,
    ));
    if advanced && !s.on_windows() {
        video = video.child(select_field(
            s,
            k,
            overlays,
            SelectKey::FramerateMode,
            "framerate-mode",
            "Frame rate mode",
        ));
    }
    if advanced && s.gsr_info.gpu_info.vendor == crate::gsr::GpuVendor::Nvidia && s.on_x11() {
        video = video.child(
            row()
                .key(format!("{prefix}-overclock-row"))
                .gap(8.0)
                .center_y()
                .child(
                    check(
                        s.overclock,
                        "Overclock memory transfer rate to workaround NVIDIA driver performance bug",
                        |s| s.overclock = !s.overclock,
                    )
                    .build(k)
                    .key(format!("{prefix}-overclock")),
                )
                .child(
                    Button::new("?")
                        .on_press(|s: &mut GsrState| {
                            s.dialog = Some(DialogState {
                                title: "GPU Screen Recorder".into(),
                                message: "NVIDIA driver has a bug where it will downclock memory transfer rate when a program uses CUDA. To work around this, GPU Screen Recorder can overclock your GPU memory transfer rate to its normal optimal level. You also need to have \"Coolbits\" NVIDIA X setting set to \"12\" to enable overclocking. You can set coolbits by running \"sudo nvidia-xconfig --cool-bits=12\" and then rebooting.".into(),
                            });
                        })
                        .build(k)
                        .key(format!("{prefix}-overclock-help")),
                ),
        );
    }
    video = video.child(
        check(s.record_cursor, "Record cursor", |s| {
            s.record_cursor = !s.record_cursor
        })
        .build(k)
        .key(format!("{prefix}-cursor")),
    );

    let mut sections = col()
        .key(format!("{prefix}-sections"))
        .gap(14.0)
        .items_stretch()
        .child(section(
            k,
            format!("{prefix}-capture"),
            "Capture target",
            capture,
        ))
        .child(section(k, format!("{prefix}-audio"), "Audio", audio))
        .child(section(k, format!("{prefix}-video"), "Video", video));

    if advanced {
        let notifications = col()
            .key(format!("{prefix}-notification-fields"))
            .gap(6.0)
            .child(
                check(
                    s.show_started_notifications,
                    "Show recording/streaming/replay started notification",
                    |s| s.show_started_notifications = !s.show_started_notifications,
                )
                .build(k)
                .key(format!("{prefix}-notify-start")),
            )
            .child(
                check(
                    s.show_stopped_notifications,
                    "Show streaming/replay stopped notification",
                    |s| s.show_stopped_notifications = !s.show_stopped_notifications,
                )
                .build(k)
                .key(format!("{prefix}-notify-stop")),
            )
            .child(
                check(
                    s.show_saved_notifications,
                    "Show video saved notification",
                    |s| s.show_saved_notifications = !s.show_saved_notifications,
                )
                .build(k)
                .key(format!("{prefix}-notify-save")),
            )
            .child(
                check(
                    s.hide_window_when_recording,
                    "Hide window when recording starts",
                    |s| {
                        s.hide_window_when_recording = !s.hide_window_when_recording;
                        s.sync_tray();
                    },
                )
                .build(k)
                .key(format!("{prefix}-hide-recording")),
            );
        sections = sections.child(section(
            k,
            format!("{prefix}-notifications"),
            "Notifications",
            notifications,
        ));
    }

    col()
        .key(format!("{prefix}-settings"))
        .gap(14.0)
        .items_stretch()
        .child(select_field(
            s,
            k,
            overlays,
            SelectKey::View,
            "view",
            "View",
        ))
        .child(sections)
}
fn audio_settings(s: &GsrState, k: &Kit, overlays: &mut Vec<El>, prefix: &'static str) -> El {
    let mut rows_el = col()
        .key(format!("{prefix}-audio-rows"))
        .gap(8.0)
        .items_stretch();
    for audio_row in &s.audio_rows {
        let id = audio_row.id;
        let control = match &audio_row.kind {
            AudioRowKind::Device { .. } => select_field(
                s,
                k,
                overlays,
                SelectKey::AudioDevice(id),
                "audio-device",
                "Audio device",
            ),
            AudioRowKind::App { .. } => select_field(
                s,
                k,
                overlays,
                SelectKey::AudioApp(id),
                "audio-app",
                "Application audio",
            ),
            AudioRowKind::Custom { input } => TextInput::new(input)
                .placeholder("Application name")
                .width(None)
                .on_edit(move |s: &mut GsrState| {
                    let row = s.audio_row_mut(id).expect("audio row exists");
                    match &mut row.kind {
                        AudioRowKind::Custom { input } => input,
                        _ => unreachable!("custom audio row changed kind"),
                    }
                })
                .build(k),
        };
        rows_el = rows_el.child(
            row()
                .key(format!("audio-row-{id}"))
                .gap(8.0)
                .center_y()
                .child(control.grow(1.0))
                .child(
                    Button::new("Remove")
                        .variant(ButtonVariant::Ghost)
                        .on_press(move |s: &mut GsrState| s.remove_audio_row(id))
                        .build(k)
                        .key(format!("remove-audio-{id}")),
                ),
        );
    }
    col()
        .key(format!("{prefix}-audio-content"))
        .gap(10.0)
        .items_stretch()
        .child(rows_el)
        .child(
            row()
                .key(format!("{prefix}-add-audio"))
                .gap(8.0)
                .child(
                    Button::new("Add device")
                        .on_press(|s: &mut GsrState| {
                            s.audio_inputs = crate::gsr::list_audio_devices();
                            s.push_audio_row(AudioRowKind::Device { selected: 0 });
                        })
                        .build(k),
                )
                .child(
                    Button::new("Add application")
                        .disabled(!s.supports_app_audio())
                        .on_press(|s: &mut GsrState| {
                            s.application_audio = crate::gsr::list_application_audio();
                            s.push_audio_row(AudioRowKind::App { selected: 0 });
                        })
                        .build(k),
                )
                .child(
                    Button::new("Add custom")
                        .disabled(!s.supports_app_audio())
                        .on_press(|s: &mut GsrState| {
                            s.push_audio_row(AudioRowKind::Custom {
                                input: Box::new(rune::TextEdit::new("")),
                            });
                        })
                        .build(k),
                ),
        )
}

fn select_field(
    s: &GsrState,
    k: &Kit,
    overlays: &mut Vec<El>,
    key: SelectKey,
    key_prefix: &'static str,
    label: &'static str,
) -> El {
    let options = s.options(key);
    let labels: Vec<String> = options.iter().map(|(label, _)| label.clone()).collect();
    let current = s.label_of(key);
    let element_key = match key {
        SelectKey::AudioDevice(id) => format!("{key_prefix}-{id}"),
        SelectKey::AudioApp(id) => format!("{key_prefix}-{id}"),
        _ => key_prefix.to_owned(),
    };
    let select = Select::new(element_key, &labels)
        .appearance(SelectAppearance::Field)
        .fill()
        .label(label)
        .current(if current.is_empty() {
            None
        } else {
            Some(current.as_str())
        })
        .open(s.open_select == Some(key))
        .on_toggle(move |s: &mut GsrState| {
            s.open_select = if s.open_select == Some(key) {
                None
            } else {
                Some(key)
            };
        })
        .on_close(move |s: &mut GsrState| {
            if s.open_select == Some(key) {
                s.open_select = None;
            }
        })
        .on_choose(move |s: &mut GsrState, choice, _| {
            if let Some(index) = s.options(key).iter().position(|(label, _)| label == choice) {
                s.set_index(key, index);
            }
            s.open_select = None;
        })
        .build(k, overlays);
    Field::new().label(label).control(select).build(k)
}

#[allow(clippy::too_many_arguments)]
fn number_field(
    s: &GsrState,
    k: &Kit,
    key: &'static str,
    label: &'static str,
    state: &rune_kit::NumberFieldState,
    min: f64,
    max: f64,
    lens: fn(&mut GsrState) -> &mut rune_kit::NumberFieldState,
) -> El {
    let _ = s;
    NumberField::new(state)
        .label(label)
        .range(min..=max)
        .integer()
        .width(None)
        .on_edit(lens)
        .build(k)
        .key(key)
}

fn check(checked: bool, label: &'static str, toggle: impl Fn(&mut GsrState) + 'static) -> Checkbox {
    Checkbox::new(checked).label(label).on_toggle(toggle)
}

fn text_input_field(
    _s: &GsrState,
    k: &Kit,
    key: &'static str,
    label: &'static str,
    edit: &rune::TextEdit,
    lens: fn(&mut GsrState) -> &mut rune::TextEdit,
) -> El {
    Field::new()
        .label(label)
        .control(
            TextInput::new(edit)
                .width(None)
                .on_edit(lens)
                .build(k)
                .key(key),
        )
        .build(k)
}

fn browse_record_dir(s: &mut GsrState, tx: &mut rune::Tx) {
    tx.open_folder(
        FileDialogOptions {
            title: "Select recording directory".into(),
            ..Default::default()
        },
        |s: &mut GsrState, result, _| {
            if let Ok(Some(path)) = result {
                s.record_dir
                    .replace_text(path.to_string_lossy().into_owned());
            }
        },
    );
    let _ = s;
}

fn browse_replay_dir(_s: &mut GsrState, tx: &mut rune::Tx) {
    tx.open_folder(
        FileDialogOptions {
            title: "Select replay directory".into(),
            ..Default::default()
        },
        |s: &mut GsrState, result, _| {
            if let Ok(Some(path)) = result {
                s.replay_dir
                    .replace_text(path.to_string_lossy().into_owned());
            }
        },
    );
}

fn text_field(
    s: &GsrState,
    k: &Kit,
    key: &'static str,
    label: &'static str,
    edit: &rune::TextEdit,
    lens: fn(&mut GsrState) -> &mut rune::TextEdit,
    browse: fn(&mut GsrState, &mut rune::Tx),
) -> El {
    row()
        .key(format!("{key}-row"))
        .gap(8.0)
        .center_y()
        .child(text_input_field(s, k, key, label, edit, lens).grow(1.0))
        .child(
            Button::new("Browse")
                .on_press_tx(browse)
                .build(k)
                .key(format!("{key}-browse")),
        )
}

#[allow(clippy::too_many_arguments)]
fn secret_field(
    _s: &GsrState,
    k: &Kit,
    key: &'static str,
    label: &'static str,
    edit: &rune::TextEdit,
    revealed: bool,
    lens: fn(&mut GsrState) -> &mut rune::TextEdit,
    toggle: fn(&mut GsrState),
) -> El {
    row()
        .key(format!("{key}-row"))
        .gap(8.0)
        .center_y()
        .child(
            Field::new()
                .label(label)
                .control(
                    TextInput::new(edit)
                        .secure()
                        .revealed(revealed)
                        .width(None)
                        .on_edit(lens)
                        .build(k)
                        .key(key),
                )
                .build(k)
                .grow(1.0),
        )
        .child(
            Button::new(if revealed { "Hide" } else { "Reveal" })
                .variant(ButtonVariant::Ghost)
                .on_press(toggle)
                .build(k)
                .key(format!("{key}-reveal")),
        )
}

fn section(k: &Kit, key: impl Into<String>, title: &'static str, body: El) -> El {
    col()
        .key(key)
        .w_full()
        .padding(12.0)
        .gap(10.0)
        .fill(k.c.layer_01)
        .radius(k.radius.lg)
        .border(1.0, k.c.border_weak)
        .child(
            text(title)
                .key("section-title")
                .font(k.ty.ui_medium)
                .color(k.c.text_base),
        )
        .child(body)
}
