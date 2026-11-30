namespace GsrWinUI.Models;

public sealed class ConfigData
{
    public string RecordAreaOption { get; set; } = string.Empty;
    public int RecordAreaWidth { get; set; }
    public int RecordAreaHeight { get; set; }
    public int VideoWidth { get; set; }
    public int VideoHeight { get; set; }
    public int Fps { get; set; } = 60;
    public int VideoBitrate { get; set; } = 15000;
    public bool MergeAudioTracks { get; set; } = true;
    public bool RecordAppAudioInverted { get; set; }
    public bool ChangeVideoResolution { get; set; }
    public List<string> AudioInput { get; } = [];
    public string ColorRange { get; set; } = string.Empty;
    public string Quality { get; set; } = string.Empty;
    public string Codec { get; set; } = string.Empty;
    public string AudioCodec { get; set; } = string.Empty;
    public string FramerateMode { get; set; } = string.Empty;
    public bool AdvancedView { get; set; }
    public bool Overclock { get; set; }
    public bool ShowRecordingStartedNotifications { get; set; }
    public bool ShowRecordingStoppedNotifications { get; set; }
    public bool ShowRecordingSavedNotifications { get; set; } = true;
    public bool RecordCursor { get; set; } = true;
    public bool HideWindowWhenRecording { get; set; }
    public bool SoftwareEncodingWarningShown { get; set; }
    public bool HevcAmdBugWarningShown { get; set; }
    public bool Av1AmdBugWarningShown { get; set; }
    public bool RestorePortalSession { get; set; } = true;
    public bool UseNewUi { get; set; }
    public int InstalledGsrGlobalHotkeysVersion { get; set; }

    public string StreamingService { get; set; } = string.Empty;
    public string YoutubeStreamKey { get; set; } = string.Empty;
    public string TwitchStreamKey { get; set; } = string.Empty;
    public string CustomStreamUrl { get; set; } = string.Empty;
    public string CustomStreamContainer { get; set; } = string.Empty;
    public string StreamingStartStopHotkey { get; set; } = "0 0";

    public string RecordSaveDirectory { get; set; } = string.Empty;
    public string RecordContainer { get; set; } = string.Empty;
    public string RecordStartStopHotkey { get; set; } = "0 0";
    public string RecordPauseUnpauseHotkey { get; set; } = "0 0";

    public string ReplaySaveDirectory { get; set; } = string.Empty;
    public string ReplayContainer { get; set; } = string.Empty;
    public int ReplayTime { get; set; } = 30;
    public string ReplayStartStopHotkey { get; set; } = "0 0";
    public string ReplaySaveHotkey { get; set; } = "0 0";

    public List<string> PreservedLines { get; } = [];
}
