//! CLI host around the native Windows recorder backend.
//!
//! A WinUI 3 frontend can spawn this executable and control it through lines on
//! stdin instead of embedding Rust code through FFI. stdout is reserved for the
//! machine-readable protocol; diagnostics go to stderr.

#[cfg(windows)]
#[allow(dead_code)]
#[path = "../gsr.rs"]
mod gsr;
#[cfg(windows)]
#[allow(dead_code)]
#[path = "../windows_backend/mod.rs"]
mod windows_backend;

use std::fmt::Write as _;

const USAGE: &str = "\
Usage:
  gsr-recorder-host --info
  gsr-recorder-host run -- <recorder args...>
  gsr-recorder-host run --stdin-args
  gsr-recorder-host --help

Modes:
  --info          Print one JSON object describing backend capabilities.
  run --          Start the native Windows recorder with the arguments after `--`.
                  This remains supported for compatibility and tests.
  run --stdin-args
                  Read recorder arguments privately from stdin before starting.
                  The process command line contains no recorder arguments.

Private initialization frame for run --stdin-args:
  args <count>
  <argument 1>
  ...
  <argument count>

  The header is exact lowercase text followed by a decimal argument count.
  Each argument is one raw UTF-8 line: spaces, quotes and non-ASCII text are
  data, not shell syntax. Line-feed characters cannot be represented inside an
  argument. EOF or malformed input before the frame is complete is rejected
  before the recorder is spawned. Initialization errors never echo arguments.

stdin commands in run mode after initialization (one per line):
  pause        Toggle pause/resume. Emits `event paused` or `event resumed`.
  save-replay  Request a replay save. Emits `event replay-save-requested`.
  stop         Stop recording, finalize output, emit `event exit`, then exit.

stdout events in run mode:
  event started
  event paused
  event resumed
  event replay-save-requested
  event replay-save-completed path=<json-string>
  event replay-save-failed error=<json-string>
  event command-error command=<json-string> error=<json-string>
  event exit code=<n> success=<true|false> [error=<json-string>]

EOF on stdin requests the same controlled shutdown as `stop`: the host stops
capture, waits for output finalization and in-flight replay saves, emits the
completion events, and then exits. Closing the frontend stdin pipe is therefore
safe, but an explicit `stop` is still the preferred shutdown command.
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostCommand {
    Pause,
    SaveReplay,
    Stop,
}

fn parse_command(line: &str) -> Result<Option<HostCommand>, String> {
    let command = line.trim();
    if command.is_empty() {
        return Ok(None);
    }

    match command {
        "pause" => Ok(Some(HostCommand::Pause)),
        "save-replay" => Ok(Some(HostCommand::SaveReplay)),
        "stop" => Ok(Some(HostCommand::Stop)),
        _ => Err(format!("unknown command '{command}'")),
    }
}

const MAX_STDIN_ARGS: usize = 512;

/// Removes one text-line terminator while leaving all argument data intact.
/// A carriage return is only part of the terminator when it directly precedes
/// the line feed; otherwise it is argument content.
fn strip_line_ending(line: &str) -> &str {
    if let Some(without_lf) = line.strip_suffix('\n') {
        without_lf.strip_suffix('\r').unwrap_or(without_lf)
    } else {
        line
    }
}

/// Parses the private `args <count>` initialization frame. `next_line` returns
/// `None` on EOF. Error messages deliberately never include frame content:
/// recorder arguments can contain stream keys.
fn parse_args_frame<F>(next_line: &mut F) -> Result<Vec<String>, String>
where
    F: FnMut() -> Option<String>,
{
    let header_line =
        next_line().ok_or_else(|| "stdin closed before the initialization frame".to_owned())?;
    let header = strip_line_ending(&header_line);
    let Some(count_text) = header.strip_prefix("args ") else {
        return Err("malformed initialization header; expected 'args <count>'".to_owned());
    };
    if count_text.is_empty() || !count_text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("malformed initialization argument count".to_owned());
    }
    let count = count_text
        .parse::<usize>()
        .map_err(|_| "malformed initialization argument count".to_owned())?;
    if count > MAX_STDIN_ARGS {
        return Err(format!(
            "initialization frame declares more than {MAX_STDIN_ARGS} arguments"
        ));
    }

    let mut args = Vec::with_capacity(count);
    for index in 0..count {
        let line = next_line().ok_or_else(|| {
            format!(
                "stdin closed before initialization argument {} of {count}",
                index + 1
            )
        })?;
        args.push(strip_line_ending(&line).to_owned());
    }
    Ok(args)
}

fn json_string(value: &str) -> String {
    let mut output = String::with_capacity(value.len() + 2);
    output.push('"');
    for ch in value.chars() {
        match ch {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\u{08}' => output.push_str("\\b"),
            '\u{0c}' => output.push_str("\\f"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            ch if ch <= '\u{1f}' => {
                write!(output, "\\u{:04x}", ch as u32).expect("writing to String cannot fail");
            }
            ch => output.push(ch),
        }
    }
    output.push('"');
    output
}

#[cfg(windows)]
fn push_json_string_array(output: &mut String, values: &[String]) {
    output.push('[');
    for (index, value) in values.iter().enumerate() {
        if index != 0 {
            output.push(',');
        }
        output.push_str(&json_string(value));
    }
    output.push(']');
}

#[cfg(windows)]
fn display_server_name(display_server: gsr::DisplayServer) -> &'static str {
    match display_server {
        gsr::DisplayServer::X11 => "x11",
        gsr::DisplayServer::Wayland => "wayland",
        gsr::DisplayServer::Windows => "windows",
        gsr::DisplayServer::Unknown => "unknown",
    }
}

#[cfg(windows)]
fn probe_status_name(status: gsr::GsrInfoExitStatus) -> &'static str {
    match status {
        gsr::GsrInfoExitStatus::Ok => "ok",
        gsr::GsrInfoExitStatus::FailedToRunCommand => "failed_to_run_command",
        gsr::GsrInfoExitStatus::OpenGlFailed => "opengl_failed",
        gsr::GsrInfoExitStatus::NoDrmCard => "no_drm_card",
    }
}

#[cfg(windows)]
fn backend_info_json() -> String {
    let (info, status) = gsr::get_gpu_screen_recorder_info();
    let audio_devices = gsr::list_audio_devices();
    let application_audio = gsr::list_application_audio();

    let mut output = String::new();
    output.push_str("{\"backend\":\"windows-native\"");
    output.push_str(",\"supported\":true");
    output.push_str(",\"probe_status\":");
    output.push_str(&json_string(probe_status_name(status)));
    output.push_str(",\"display_server\":");
    output.push_str(&json_string(display_server_name(
        info.system_info.display_server,
    )));
    output.push_str(",\"supports_app_audio\":");
    output.push_str(if info.system_info.supports_app_audio {
        "true"
    } else {
        "false"
    });
    output.push_str(",\"gpu\":{\"vendor\":");
    output.push_str(&json_string(info.gpu_info.vendor.name()));
    output.push('}');

    let codecs = &info.supported_video_codecs;
    output.push_str(",\"video_codecs\":{");
    write!(
        output,
        "\"h264\":{},\"h264_software\":{},\"hevc\":{},\"hevc_hdr\":{},\"hevc_10bit\":{},\"av1\":{},\"av1_hdr\":{},\"av1_10bit\":{},\"vp8\":{},\"vp9\":{}",
        codecs.h264,
        codecs.h264_software,
        codecs.hevc,
        codecs.hevc_hdr,
        codecs.hevc_10bit,
        codecs.av1,
        codecs.av1_hdr,
        codecs.av1_10bit,
        codecs.vp8,
        codecs.vp9
    )
    .expect("writing to String cannot fail");
    output.push('}');

    let capture = &info.supported_capture_options;
    output.push_str(",\"capture_options\":{");
    write!(
        output,
        "\"window\":{},\"focused\":{},\"portal\":{}",
        capture.window, capture.focused, capture.portal
    )
    .expect("writing to String cannot fail");
    output.push('}');

    output.push_str(",\"monitors\":[");
    for (index, monitor) in capture.monitors.iter().enumerate() {
        if index != 0 {
            output.push(',');
        }
        write!(
            output,
            "{{\"name\":{},\"width\":{},\"height\":{}}}",
            json_string(&monitor.name),
            monitor.width,
            monitor.height
        )
        .expect("writing to String cannot fail");
    }
    output.push(']');

    output.push_str(",\"audio_devices\":[");
    for (index, device) in audio_devices.iter().enumerate() {
        if index != 0 {
            output.push(',');
        }
        write!(
            output,
            "{{\"id\":{},\"description\":{}}}",
            json_string(&device.name),
            json_string(&device.description)
        )
        .expect("writing to String cannot fail");
    }
    output.push(']');

    output.push_str(",\"application_audio\":");
    push_json_string_array(&mut output, &application_audio);

    output.push_str(",\"containers\":[");
    for (index, container) in gsr::SUPPORTED_CONTAINERS.iter().enumerate() {
        if index != 0 {
            output.push(',');
        }
        output.push_str(&json_string(container.name));
    }
    output.push(']');

    output.push('}');
    output
}

#[cfg(windows)]
fn emit_exit(exit: &gsr::RecorderExit) {
    print!(
        "event exit code={} success={}",
        exit.code,
        if exit.success { "true" } else { "false" }
    );
    if let Some(error) = &exit.error_message {
        print!(" error={}", json_string(error));
    }
    println!();
}

#[cfg(windows)]
fn stdin_command_sender(
    sender: std::sync::mpsc::SyncSender<String>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("gsr-host-stdin".to_owned())
        .spawn(move || {
            use std::io::BufRead as _;

            let stdin = std::io::stdin();
            let mut stdin = stdin.lock();
            let mut line = String::new();
            loop {
                line.clear();
                match stdin.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        if sender.send(line.clone()).is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        eprintln!("warning: failed to read stdin command: {err}");
                        break;
                    }
                }
            }
        })
}

#[cfg(windows)]
fn start_stdin_command_reader() -> std::io::Result<std::sync::mpsc::Receiver<String>> {
    let (command_tx, command_rx) = std::sync::mpsc::sync_channel::<String>(64);
    stdin_command_sender(command_tx).map(|_| command_rx)
}

#[cfg(windows)]
#[derive(Debug, PartialEq, Eq)]
enum PolledInput {
    Line(String),
    Empty,
    EndOfInput,
}

#[cfg(windows)]
fn poll_stdin_command(receiver: &std::sync::mpsc::Receiver<String>) -> PolledInput {
    use std::sync::mpsc::TryRecvError;

    match receiver.try_recv() {
        Ok(line) => PolledInput::Line(line),
        Err(TryRecvError::Empty) => PolledInput::Empty,
        Err(TryRecvError::Disconnected) => PolledInput::EndOfInput,
    }
}

#[cfg(windows)]
fn emit_error_exit(code: i32, error: String) {
    emit_exit(&gsr::RecorderExit {
        code,
        success: false,
        error_message: Some(error),
    });
}

#[cfg(windows)]
fn emit_replay_events(recorder: &windows_backend::WindowsRecorder) {
    for event in recorder.drain_replay_events() {
        match event {
            windows_backend::types::ReplayEvent::Completed { path } => {
                println!(
                    "event replay-save-completed path={}",
                    json_string(&path.to_string_lossy())
                );
            }
            windows_backend::types::ReplayEvent::Failed { error } => {
                println!("event replay-save-failed error={}", json_string(&error));
            }
        }
    }
}

#[cfg(windows)]
fn run_recorder(args: &[String], command_rx: std::sync::mpsc::Receiver<String>) -> i32 {
    use std::time::Duration;

    let mut recorder = match windows_backend::WindowsRecorder::spawn(args) {
        Ok(recorder) => recorder,
        Err(err) => {
            emit_error_exit(1, err.to_string());
            return 1;
        }
    };
    println!("event started");

    let mut paused = false;
    loop {
        let mut stop_requested = false;
        loop {
            let line = match poll_stdin_command(&command_rx) {
                PolledInput::Line(line) => line,
                PolledInput::Empty => break,
                PolledInput::EndOfInput => {
                    eprintln!("info: stdin closed; stopping recorder");
                    stop_requested = true;
                    break;
                }
            };

            match parse_command(&line) {
                Ok(Some(HostCommand::Pause)) => {
                    recorder.toggle_pause();
                    paused = !paused;
                    println!("event {}", if paused { "paused" } else { "resumed" });
                }
                Ok(Some(HostCommand::SaveReplay)) => {
                    recorder.save_replay();
                    println!("event replay-save-requested");
                }
                Ok(Some(HostCommand::Stop)) => {
                    stop_requested = true;
                    break;
                }
                Ok(None) => {}
                Err(err) => {
                    println!(
                        "event command-error command={} error={}",
                        json_string(line.trim()),
                        json_string(&err)
                    );
                }
            }
        }

        emit_replay_events(&recorder);

        if stop_requested {
            let exit = recorder.stop().unwrap_or_else(|| gsr::RecorderExit {
                code: 1,
                success: false,
                error_message: Some("recorder stop did not produce an exit status".to_owned()),
            });
            emit_replay_events(&recorder);
            emit_exit(&exit);
            return exit.code;
        }

        if let Some(exit) = recorder.try_wait() {
            emit_replay_events(&recorder);
            emit_exit(&exit);
            return exit.code;
        }

        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(windows)]
fn run_with_legacy_args(args: &[String]) -> i32 {
    match start_stdin_command_reader() {
        Ok(command_rx) => run_recorder(args, command_rx),
        Err(err) => {
            emit_error_exit(1, format!("failed to start stdin command reader: {err}"));
            1
        }
    }
}

#[cfg(windows)]
fn run_with_stdin_args() -> i32 {
    let command_rx = match start_stdin_command_reader() {
        Ok(command_rx) => command_rx,
        Err(err) => {
            emit_error_exit(1, format!("failed to start stdin command reader: {err}"));
            return 1;
        }
    };

    let args = {
        let mut next_line = || command_rx.recv().ok();
        parse_args_frame(&mut next_line)
    };
    let args = match args {
        Ok(args) => args,
        Err(err) => {
            emit_error_exit(2, err);
            return 2;
        }
    };

    run_recorder(&args, command_rx)
}

#[cfg(windows)]
fn real_main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [flag] if flag == "--info" => {
            println!("{}", backend_info_json());
            0
        }
        [flag] if flag == "--help" || flag == "-h" => {
            print!("{USAGE}");
            0
        }
        [command, separator, rest @ ..] if command == "run" && separator == "--" => {
            run_with_legacy_args(rest)
        }
        [command, flag] if command == "run" && flag == "--stdin-args" => run_with_stdin_args(),
        _ => {
            eprint!("{USAGE}");
            2
        }
    }
}

#[cfg(not(windows))]
fn real_main() -> i32 {
    eprintln!("error: gsr-recorder-host is only supported on Windows");
    2
}

fn main() {
    std::process::exit(real_main());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_string_escapes_required_characters() {
        assert_eq!(json_string("plain"), "\"plain\"");
        assert_eq!(json_string("quote\"slash\\"), "\"quote\\\"slash\\\\\"");
        assert_eq!(
            json_string("line\ncarriage\rtab\tback\u{08}form\u{0c}"),
            "\"line\\ncarriage\\rtab\\tback\\bform\\f\""
        );
        assert_eq!(
            json_string("control\u{01}\u{1f}"),
            "\"control\\u0001\\u001f\""
        );
        assert_eq!(json_string("unicode é ☃"), "\"unicode é ☃\"");
    }

    #[test]
    fn parse_command_accepts_protocol_commands_and_blank_lines() {
        assert_eq!(parse_command("pause\n"), Ok(Some(HostCommand::Pause)));
        assert_eq!(
            parse_command(" save-replay \r\n"),
            Ok(Some(HostCommand::SaveReplay))
        );
        assert_eq!(parse_command("stop"), Ok(Some(HostCommand::Stop)));
        assert_eq!(parse_command(""), Ok(None));
        assert_eq!(parse_command("  \r\n"), Ok(None));
    }

    #[test]
    fn parse_command_rejects_unknown_commands() {
        assert_eq!(
            parse_command("pause now"),
            Err("unknown command 'pause now'".to_owned())
        );
        assert!(parse_command("STOP").is_err());
    }

    #[test]
    fn strip_line_ending_removes_only_the_line_terminator() {
        assert_eq!(strip_line_ending("plain\n"), "plain");
        assert_eq!(strip_line_ending("windows\r\n"), "windows");
        assert_eq!(strip_line_ending("unterminated"), "unterminated");
        assert_eq!(
            strip_line_ending("trailing spaces  \r\n"),
            "trailing spaces  "
        );
        assert_eq!(strip_line_ending("carriage\r"), "carriage\r");
    }

    #[test]
    fn args_frame_preserves_spaces_unicode_quotes_and_empty_arguments() {
        use std::collections::VecDeque;

        let mut lines = VecDeque::from([
            "args 6\r\n".to_owned(),
            "-w\n".to_owned(),
            "screen capture\n".to_owned(),
            "-o\r\n".to_owned(),
            "rtmp://example.invalid/live/key with spaces/unicode é/\"quotes\"  \r\n".to_owned(),
            "-a\n".to_owned(),
            "\n".to_owned(),
            "stop\n".to_owned(),
        ]);
        let parsed = parse_args_frame(&mut || lines.pop_front()).unwrap();
        assert_eq!(
            parsed,
            vec![
                "-w".to_owned(),
                "screen capture".to_owned(),
                "-o".to_owned(),
                "rtmp://example.invalid/live/key with spaces/unicode é/\"quotes\"  ".to_owned(),
                "-a".to_owned(),
                String::new(),
            ]
        );
        assert_eq!(lines.pop_front().as_deref(), Some("stop\n"));
    }

    #[test]
    fn args_frame_accepts_zero_arguments_and_unterminated_final_line() {
        use std::collections::VecDeque;

        let mut empty = VecDeque::from(["args 0\n".to_owned()]);
        assert_eq!(
            parse_args_frame(&mut || empty.pop_front()).unwrap(),
            Vec::<String>::new()
        );

        let mut unterminated = VecDeque::from(["args 1\n".to_owned(), "value".to_owned()]);
        assert_eq!(
            parse_args_frame(&mut || unterminated.pop_front()).unwrap(),
            vec!["value".to_owned()]
        );
    }

    #[test]
    fn args_frame_rejects_malformed_headers_and_counts() {
        use std::collections::VecDeque;

        for header in [
            "arguments 1\n",
            "args\n",
            "args \n",
            "args one\n",
            "args 1 extra\n",
            "Args 1\n",
        ] {
            let mut lines = VecDeque::from([header.to_owned()]);
            assert!(
                parse_args_frame(&mut || lines.pop_front()).is_err(),
                "header {header:?} must be rejected"
            );
        }

        let mut too_many = VecDeque::from([format!("args {}\n", MAX_STDIN_ARGS + 1)]);
        assert!(
            parse_args_frame(&mut || too_many.pop_front())
                .unwrap_err()
                .contains("more than")
        );
    }

    #[test]
    fn args_frame_rejects_eof_before_completion_without_echoing_secrets() {
        use std::collections::VecDeque;

        let secret = "rtmp://example.invalid/live/secret-stream-key";
        let mut lines = VecDeque::from([
            "args 4\n".to_owned(),
            "-o\n".to_owned(),
            format!("{secret}\n"),
        ]);
        let error = parse_args_frame(&mut || lines.pop_front()).unwrap_err();
        assert!(error.contains("stdin closed"), "{error}");
        assert!(!error.contains(secret), "error leaked a secret: {error}");

        let mut no_header = VecDeque::new();
        assert_eq!(
            parse_args_frame(&mut || no_header.pop_front()).unwrap_err(),
            "stdin closed before the initialization frame"
        );
    }

    #[cfg(windows)]
    #[test]
    fn stdin_channel_disconnect_is_polled_as_controlled_end_of_input() {
        let (sender, receiver) = std::sync::mpsc::sync_channel::<String>(1);
        assert_eq!(poll_stdin_command(&receiver), PolledInput::Empty);
        sender.send("stop\n".to_owned()).unwrap();
        drop(sender);
        assert_eq!(
            poll_stdin_command(&receiver),
            PolledInput::Line("stop\n".to_owned())
        );
        assert_eq!(poll_stdin_command(&receiver), PolledInput::EndOfInput);
    }
}
