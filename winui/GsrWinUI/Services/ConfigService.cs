using System.Diagnostics;
using System.Text;
using GsrWinUI.Models;

namespace GsrWinUI.Services;

public sealed class ConfigService
{
    private bool _existingConfigUnreadable;

    public string ConfigPath => Path.Combine(ConfigDirectory, "config");

    public bool ExistingConfigUnreadable => _existingConfigUnreadable;

    public string ConfigDirectory
    {
        get
        {
            var baseDirectory = Environment.GetEnvironmentVariable("XDG_CONFIG_HOME");
            if (string.IsNullOrWhiteSpace(baseDirectory))
            {
                baseDirectory = Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData);
            }
            if (string.IsNullOrWhiteSpace(baseDirectory))
            {
                baseDirectory = Path.Combine(
                    Environment.GetFolderPath(Environment.SpecialFolder.UserProfile),
                    "AppData",
                    "Roaming");
            }

            return Path.Combine(baseDirectory, "gpu-screen-recorder");
        }
    }

    public (ConfigData Config, bool IsFresh, string? LoadError) Load()
    {
        _existingConfigUnreadable = false;
        var config = new ConfigData();
        string content;
        try
        {
            content = File.ReadAllText(ConfigPath);
        }
        catch (FileNotFoundException)
        {
            return (config, true, null);
        }
        catch (DirectoryNotFoundException)
        {
            return (config, true, null);
        }
        catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
        {
            // An existing but unreadable file is not a fresh install. Returning
            // defaults is unavoidable for this session, but Save refuses to
            // replace that file so an automatic save cannot destroy user data.
            _existingConfigUnreadable = true;
            Debug.WriteLine($"Unable to read existing configuration at {ConfigPath}: {exception.Message}");
            return (config, false, exception.Message);
        }

        var knownKeys = CreateKnownKeys();
        foreach (var rawLine in content.Replace("\r\n", "\n").Split('\n'))
        {
            var line = rawLine.TrimEnd('\r');
            if (line.Length == 0)
            {
                continue;
            }

            var separator = line.IndexOf(' ');
            if (separator <= 0)
            {
                config.PreservedLines.Add(line);
                continue;
            }

            var key = line[..separator];
            var value = separator == line.Length - 1 ? string.Empty : line[(separator + 1)..];
            if (knownKeys.TryGetValue(key, out var apply))
            {
                if (value.Length != 0)
                {
                    apply(config, value);
                }
            }
            else
            {
                config.PreservedLines.Add(line);
            }
        }

        return (config, false, null);
    }

    public void Save(ConfigData config)
    {
        if (_existingConfigUnreadable)
        {
            throw new InvalidOperationException(
                "The existing configuration file could not be read. It was left unchanged; repair, back up, or remove it and restart the application before saving settings.");
        }

        Directory.CreateDirectory(ConfigDirectory);
        var tempPath = Path.Combine(
            ConfigDirectory,
            $"config.tmp.{Environment.ProcessId}.{Guid.NewGuid():N}");
        try
        {
            var bytes = new UTF8Encoding(false).GetBytes(Serialize(config));
            using (var stream = new FileStream(tempPath, FileMode.CreateNew, FileAccess.Write, FileShare.None))
            {
                stream.Write(bytes);
                stream.Flush(flushToDisk: true);
            }

            if (File.Exists(ConfigPath))
            {
                try
                {
                    File.Copy(ConfigPath, ConfigPath + ".bak", overwrite: true);
                }
                catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
                {
                    // A backup is valuable but must not prevent the atomic save
                    // when the existing file itself is readable and writable.
                    Debug.WriteLine($"Unable to update configuration backup at {ConfigPath}.bak: {exception.Message}");
                }
                File.Move(tempPath, ConfigPath, overwrite: true);
            }
            else
            {
                File.Move(tempPath, ConfigPath);
            }
        }
        catch
        {
            try
            {
                if (File.Exists(tempPath))
                {
                    File.Delete(tempPath);
                }
            }
            catch (IOException)
            {
            }
            catch (UnauthorizedAccessException)
            {
            }
            throw;
        }
    }

    private static Dictionary<string, Action<ConfigData, string>> CreateKnownKeys()
    {
        return new Dictionary<string, Action<ConfigData, string>>(StringComparer.Ordinal)
        {
            ["main.record_area_option"] = (c, v) => c.RecordAreaOption = v,
            ["main.record_area_width"] = (c, v) => c.RecordAreaWidth = ParseInt(v),
            ["main.record_area_height"] = (c, v) => c.RecordAreaHeight = ParseInt(v),
            ["main.video_width"] = (c, v) => c.VideoWidth = ParseInt(v),
            ["main.video_height"] = (c, v) => c.VideoHeight = ParseInt(v),
            ["main.fps"] = (c, v) => c.Fps = ParseInt(v),
            ["main.video_bitrate"] = (c, v) => c.VideoBitrate = ParseInt(v),
            ["main.merge_audio_tracks"] = (c, v) => c.MergeAudioTracks = ParseBool(v),
            ["main.record_app_audio_inverted"] = (c, v) => c.RecordAppAudioInverted = ParseBool(v),
            ["main.change_video_resolution"] = (c, v) => c.ChangeVideoResolution = ParseBool(v),
            ["main.audio_input"] = (c, v) => c.AudioInput.Add(v),
            ["main.color_range"] = (c, v) => c.ColorRange = v,
            ["main.quality"] = (c, v) => c.Quality = v,
            ["main.codec"] = (c, v) => c.Codec = v,
            ["main.audio_codec"] = (c, v) => c.AudioCodec = v,
            ["main.framerate_mode"] = (c, v) => c.FramerateMode = v,
            ["main.advanced_view"] = (c, v) => c.AdvancedView = ParseBool(v),
            ["main.overclock"] = (c, v) => c.Overclock = ParseBool(v),
            ["main.show_recording_started_notifications"] = (c, v) => c.ShowRecordingStartedNotifications = ParseBool(v),
            ["main.show_recording_stopped_notifications"] = (c, v) => c.ShowRecordingStoppedNotifications = ParseBool(v),
            ["main.show_recording_saved_notifications"] = (c, v) => c.ShowRecordingSavedNotifications = ParseBool(v),
            ["main.record_cursor"] = (c, v) => c.RecordCursor = ParseBool(v),
            ["main.hide_window_when_recording"] = (c, v) => c.HideWindowWhenRecording = ParseBool(v),
            ["main.software_encoding_warning_shown"] = (c, v) => c.SoftwareEncodingWarningShown = ParseBool(v),
            ["main.hevc_amd_bug_warning_shown"] = (c, v) => c.HevcAmdBugWarningShown = ParseBool(v),
            ["main.av1_amd_bug_warning_shown"] = (c, v) => c.Av1AmdBugWarningShown = ParseBool(v),
            ["main.restore_portal_session"] = (c, v) => c.RestorePortalSession = ParseBool(v),
            ["main.use_new_ui"] = (c, v) => c.UseNewUi = ParseBool(v),
            ["main.installed_gsr_global_hotkeys_version"] = (c, v) => c.InstalledGsrGlobalHotkeysVersion = ParseInt(v),
            ["streaming.service"] = (c, v) => c.StreamingService = v,
            ["streaming.youtube.key"] = (c, v) => c.YoutubeStreamKey = v,
            ["streaming.twitch.key"] = (c, v) => c.TwitchStreamKey = v,
            ["streaming.custom.url"] = (c, v) => c.CustomStreamUrl = v,
            ["streaming.custom.container"] = (c, v) => c.CustomStreamContainer = v,
            ["streaming.start_stop_recording_hotkey"] = (c, v) => c.StreamingStartStopHotkey = NormalizeHotkey(v),
            ["record.save_directory"] = (c, v) => c.RecordSaveDirectory = v,
            ["record.container"] = (c, v) => c.RecordContainer = v,
            ["record.start_stop_recording_hotkey"] = (c, v) => c.RecordStartStopHotkey = NormalizeHotkey(v),
            ["record.pause_unpause_recording_hotkey"] = (c, v) => c.RecordPauseUnpauseHotkey = NormalizeHotkey(v),
            ["replay.save_directory"] = (c, v) => c.ReplaySaveDirectory = v,
            ["replay.container"] = (c, v) => c.ReplayContainer = v,
            ["replay.time"] = (c, v) => c.ReplayTime = ParseInt(v),
            ["replay.start_stop_recording_hotkey"] = (c, v) => c.ReplayStartStopHotkey = NormalizeHotkey(v),
            ["replay.save_recording_hotkey"] = (c, v) => c.ReplaySaveHotkey = NormalizeHotkey(v),
        };
    }

    private static string Serialize(ConfigData config)
    {
        var output = new StringBuilder(2048);
        void Push(string key, object value)
        {
            output.Append(key).Append(' ').Append(value).Append('\n');
        }

        Push("main.record_area_option", config.RecordAreaOption);
        Push("main.record_area_width", config.RecordAreaWidth);
        Push("main.record_area_height", config.RecordAreaHeight);
        Push("main.video_width", config.VideoWidth);
        Push("main.video_height", config.VideoHeight);
        Push("main.fps", config.Fps);
        Push("main.video_bitrate", config.VideoBitrate);
        Push("main.merge_audio_tracks", Bool(config.MergeAudioTracks));
        Push("main.record_app_audio_inverted", Bool(config.RecordAppAudioInverted));
        Push("main.change_video_resolution", Bool(config.ChangeVideoResolution));
        foreach (var input in config.AudioInput)
        {
            Push("main.audio_input", input);
        }
        Push("main.color_range", config.ColorRange);
        Push("main.quality", config.Quality);
        Push("main.codec", config.Codec);
        Push("main.audio_codec", config.AudioCodec);
        Push("main.framerate_mode", config.FramerateMode);
        Push("main.advanced_view", Bool(config.AdvancedView));
        Push("main.overclock", Bool(config.Overclock));
        Push("main.show_recording_started_notifications", Bool(config.ShowRecordingStartedNotifications));
        Push("main.show_recording_stopped_notifications", Bool(config.ShowRecordingStoppedNotifications));
        Push("main.show_recording_saved_notifications", Bool(config.ShowRecordingSavedNotifications));
        Push("main.record_cursor", Bool(config.RecordCursor));
        Push("main.hide_window_when_recording", Bool(config.HideWindowWhenRecording));
        Push("main.software_encoding_warning_shown", Bool(config.SoftwareEncodingWarningShown));
        Push("main.hevc_amd_bug_warning_shown", Bool(config.HevcAmdBugWarningShown));
        Push("main.av1_amd_bug_warning_shown", Bool(config.Av1AmdBugWarningShown));
        Push("main.restore_portal_session", Bool(config.RestorePortalSession));
        Push("main.use_new_ui", Bool(config.UseNewUi));
        Push("main.installed_gsr_global_hotkeys_version", config.InstalledGsrGlobalHotkeysVersion);

        Push("streaming.service", config.StreamingService);
        Push("streaming.youtube.key", config.YoutubeStreamKey);
        Push("streaming.twitch.key", config.TwitchStreamKey);
        Push("streaming.custom.url", config.CustomStreamUrl);
        Push("streaming.custom.container", config.CustomStreamContainer);
        Push("streaming.start_stop_recording_hotkey", config.StreamingStartStopHotkey);

        Push("record.save_directory", config.RecordSaveDirectory);
        Push("record.container", config.RecordContainer);
        Push("record.start_stop_recording_hotkey", config.RecordStartStopHotkey);
        Push("record.pause_unpause_recording_hotkey", config.RecordPauseUnpauseHotkey);

        Push("replay.save_directory", config.ReplaySaveDirectory);
        Push("replay.container", config.ReplayContainer);
        Push("replay.time", config.ReplayTime);
        Push("replay.start_stop_recording_hotkey", config.ReplayStartStopHotkey);
        Push("replay.save_recording_hotkey", config.ReplaySaveHotkey);

        foreach (var line in config.PreservedLines.Where(line => !string.IsNullOrWhiteSpace(line)))
        {
            output.Append(line).Append('\n');
        }

        return output.ToString();
    }

    private static int ParseInt(string value) => int.TryParse(value.Trim(), out var result) ? result : 0;
    private static bool ParseBool(string value) => value == "true";
    private static string Bool(bool value) => value ? "true" : "false";

    private static string NormalizeHotkey(string value)
    {
        var parts = value.Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries);
        var keysym = parts.Length > 0 && long.TryParse(parts[0], out var parsedKeysym) ? parsedKeysym : 0;
        var modifiers = parts.Length > 1 && uint.TryParse(parts[1], out var parsedModifiers) ? parsedModifiers : 0;
        return $"{keysym} {modifiers}";
    }
}

