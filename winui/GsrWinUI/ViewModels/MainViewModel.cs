using System.Collections.ObjectModel;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using GsrWinUI.Models;
using GsrWinUI.Services;

namespace GsrWinUI.ViewModels;

public sealed class MainViewModel : ObservableObject, IDisposable
{
    private readonly RecorderHostService _hostService;
    private readonly RecorderHostLocator _hostLocator;
    private readonly ConfigService _configService;
    private readonly FolderPickerService _folderPickerService;
    private readonly DispatcherQueue _dispatcherQueue;
    private readonly DispatcherTimer _elapsedTimer;
    private readonly ConfigData _configData;
    private readonly List<string> _configuredAudioInputs;

    private HostInfo? _hostInfo;
    private bool _initialized;
    private bool _audioRowsInitialized;
    private bool _isBackendLoading;
    private bool _isBackendReady;
    private bool _supportsAppAudio;
    private bool _h264Available;
    private bool _hevcAvailable;
    private bool _h264SoftwareAvailable;
    private string _backendError = string.Empty;
    private string _backendSummary = string.Empty;
    private string _hostPath = string.Empty;
    private string _configPath = string.Empty;
    private MonitorInfo? _selectedMonitor;
    private string _selectedQuality = "very_high";
    private string _selectedCodec = "auto";
    private string _selectedColorRange = "limited";
    private string _selectedFramerateMode = "auto";
    private double _fps = 60;
    private double _videoBitrate = 15000;
    private double _videoWidth = 1920;
    private double _videoHeight = 1080;
    private bool _changeVideoResolution;
    private bool _splitAudioTracks;
    private bool _invertApplicationAudio;
    private bool _recordCursor = true;
    private bool _hideWindowWhenRecording;
    private bool _showStartedNotifications;
    private bool _showStoppedNotifications;
    private bool _showSavedNotifications = true;
    private string _recordDirectory = string.Empty;
    private string _replayDirectory = string.Empty;
    private string _recordContainer = "mp4";
    private string _replayContainer = "mp4";
    private double _replaySeconds = 30;
    private string _selectedStreamService = "twitch";
    private string _twitchKey = string.Empty;
    private string _youtubeKey = string.Empty;
    private string _customStreamUrl = string.Empty;
    private CaptureRunMode? _activeMode;
    private string _selectedPage = "capture";
    private bool _isPaused;
    private string _captureStatusText = "Ready";
    private string _elapsedTime = "00:00:00";
    private string _currentOutput = string.Empty;
    private string _captureMessage = string.Empty;
    private InfoBarSeverity _captureMessageSeverity = InfoBarSeverity.Informational;
    private string _validationMessage = string.Empty;
    private DateTimeOffset _captureStartedAt;
    private DateTimeOffset? _pauseStartedAt;
    private TimeSpan _pausedAccumulated;
    private bool _windowHidden;
    private bool _disposed;

    public MainViewModel(
        RecorderHostService hostService,
        RecorderHostLocator hostLocator,
        ConfigService configService,
        FolderPickerService folderPickerService)
    {
        _hostService = hostService;
        _hostLocator = hostLocator;
        _configService = configService;
        _folderPickerService = folderPickerService;
        _dispatcherQueue = DispatcherQueue.GetForCurrentThread();
        _elapsedTimer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(500) };
        _elapsedTimer.Tick += (_, _) => UpdateElapsedTime();

        (_configData, var isFresh, var configLoadError) = _configService.Load();
        ConfigIsFresh = isFresh;
        _configuredAudioInputs = [.. _configData.AudioInput];
        ConfigPath = _configService.ConfigPath;

        Monitors = [];
        AudioDevices = [];
        ApplicationAudio = [];
        AudioRows = [];

        RemoveAudioRowCommand = new RelayCommand(parameter =>
        {
            if (parameter is AudioSourceRowViewModel row)
            {
                AudioRows.Remove(row);
            }
        });

        RefreshBackendCommand = new AsyncRelayCommand(RefreshBackendAsync, () => !IsBackendLoading, allowConcurrentExecution: false);
        SaveSettingsCommand = new RelayCommand(() => SaveSettingsWithFeedback());
        BrowseRecordDirectoryCommand = new AsyncRelayCommand(BrowseRecordDirectoryAsync, () => !IsCaptureActive);
        BrowseReplayDirectoryCommand = new AsyncRelayCommand(BrowseReplayDirectoryAsync, () => !IsCaptureActive);
        ToggleRecordingCommand = new AsyncRelayCommand(() => ToggleCaptureAsync(CaptureRunMode.Recording), () => CanToggleCapture(CaptureRunMode.Recording));
        ToggleReplayCommand = new AsyncRelayCommand(() => ToggleCaptureAsync(CaptureRunMode.Replay), () => CanToggleCapture(CaptureRunMode.Replay));
        ToggleStreamingCommand = new AsyncRelayCommand(() => ToggleCaptureAsync(CaptureRunMode.Streaming), () => CanToggleCapture(CaptureRunMode.Streaming));
        PauseResumeCommand = new AsyncRelayCommand(PauseResumeAsync, () => IsRecording);
        SaveReplayCommand = new AsyncRelayCommand(SaveReplayAsync, () => IsReplaying);
        AddAudioDeviceCommand = new RelayCommand(AddAudioDeviceRow, () => !IsCaptureActive);
        AddAudioApplicationCommand = new RelayCommand(AddAudioApplicationRow, () => !IsCaptureActive && SupportsAppAudio);
        AddCustomAudioApplicationCommand = new RelayCommand(AddCustomAudioApplicationRow, () => !IsCaptureActive && SupportsAppAudio);

        _hostService.EventReceived += OnHostEvent;
        ApplyConfigToViewModel();
        if (!string.IsNullOrWhiteSpace(configLoadError))
        {
            SetCaptureMessage(
                $"The existing settings file could not be read and will not be overwritten: {configLoadError}",
                InfoBarSeverity.Warning);
        }
    }

    public event EventHandler? HideMainWindowRequested;
    public event EventHandler? RestoreMainWindowRequested;
    public event EventHandler<ToastNotificationRequestedEventArgs>? ToastNotificationRequested;

    public ObservableCollection<MonitorInfo> Monitors { get; }
    public ObservableCollection<AudioDeviceInfo> AudioDevices { get; }
    public ObservableCollection<string> ApplicationAudio { get; }
    public ObservableCollection<AudioSourceRowViewModel> AudioRows { get; }

    public AsyncRelayCommand RefreshBackendCommand { get; }
    public RelayCommand SaveSettingsCommand { get; }
    public AsyncRelayCommand BrowseRecordDirectoryCommand { get; }
    public AsyncRelayCommand BrowseReplayDirectoryCommand { get; }
    public AsyncRelayCommand ToggleRecordingCommand { get; }
    public AsyncRelayCommand ToggleReplayCommand { get; }
    public AsyncRelayCommand ToggleStreamingCommand { get; }
    public AsyncRelayCommand PauseResumeCommand { get; }
    public AsyncRelayCommand SaveReplayCommand { get; }
    public RelayCommand AddAudioDeviceCommand { get; }
    public RelayCommand AddAudioApplicationCommand { get; }
    public RelayCommand AddCustomAudioApplicationCommand { get; }
    public RelayCommand RemoveAudioRowCommand { get; }

    public bool ConfigIsFresh { get; }

    public string SelectedPage
    {
        get => _selectedPage;
        set
        {
            var normalized = value switch
            {
                "record" or "replay" or "stream" => value,
                _ => "capture",
            };
            SetProperty(ref _selectedPage, normalized);
        }
    }

    public bool IsBackendLoading
    {
        get => _isBackendLoading;
        private set
        {
            if (SetProperty(ref _isBackendLoading, value))
            {
                NotifyCommandsChanged();
            }
        }
    }

    public bool IsBackendReady
    {
        get => _isBackendReady;
        private set
        {
            if (SetProperty(ref _isBackendReady, value))
            {
                NotifyCommandsChanged();
            }
        }
    }

    public bool SupportsAppAudio
    {
        get => _supportsAppAudio;
        private set
        {
            if (SetProperty(ref _supportsAppAudio, value))
            {
                NotifyCommandsChanged();
            }
        }
    }

    public bool H264Available
    {
        get => _h264Available;
        private set => SetProperty(ref _h264Available, value);
    }

    public bool HevcAvailable
    {
        get => _hevcAvailable;
        private set => SetProperty(ref _hevcAvailable, value);
    }

    public bool H264SoftwareAvailable
    {
        get => _h264SoftwareAvailable;
        private set => SetProperty(ref _h264SoftwareAvailable, value);
    }

    public string CodecAvailabilityText =>
        $"H.264 hardware: {(H264Available ? "available" : "not available")} • " +
        $"HEVC hardware: {(HevcAvailable ? "available" : "not available")} • " +
        $"H.264 software fallback: {(H264SoftwareAvailable ? "available" : "not available")}";

    public string BackendError
    {
        get => _backendError;
        private set
        {
            if (SetProperty(ref _backendError, value))
            {
                OnPropertyChanged(nameof(HasBackendError));
            }
        }
    }

    public bool HasBackendError => !string.IsNullOrWhiteSpace(BackendError);

    public string BackendSummary
    {
        get => _backendSummary;
        private set => SetProperty(ref _backendSummary, value);
    }

    public string HostPath
    {
        get => _hostPath;
        private set => SetProperty(ref _hostPath, value);
    }

    public string ConfigPath
    {
        get => _configPath;
        private set => SetProperty(ref _configPath, value);
    }

    public MonitorInfo? SelectedMonitor
    {
        get => _selectedMonitor;
        set => SetProperty(ref _selectedMonitor, value);
    }

    public string SelectedQuality
    {
        get => _selectedQuality;
        set
        {
            if (SetProperty(ref _selectedQuality, value))
            {
                OnPropertyChanged(nameof(IsCustomQuality));
            }
        }
    }

    public bool IsCustomQuality => SelectedQuality == "custom";

    public string SelectedCodec
    {
        get => _selectedCodec;
        set => SetProperty(ref _selectedCodec, value);
    }

    public string SelectedColorRange
    {
        get => _selectedColorRange;
        set => SetProperty(ref _selectedColorRange, value);
    }

    public string SelectedFramerateMode
    {
        get => _selectedFramerateMode;
        set => SetProperty(ref _selectedFramerateMode, value);
    }

    public double Fps
    {
        get => _fps;
        set => SetProperty(ref _fps, value);
    }

    public double VideoBitrate
    {
        get => _videoBitrate;
        set => SetProperty(ref _videoBitrate, value);
    }

    public double VideoWidth
    {
        get => _videoWidth;
        set => SetProperty(ref _videoWidth, value);
    }

    public double VideoHeight
    {
        get => _videoHeight;
        set => SetProperty(ref _videoHeight, value);
    }

    public bool ChangeVideoResolution
    {
        get => _changeVideoResolution;
        set => SetProperty(ref _changeVideoResolution, value);
    }

    public bool SplitAudioTracks
    {
        get => _splitAudioTracks;
        set => SetProperty(ref _splitAudioTracks, value);
    }

    public bool InvertApplicationAudio
    {
        get => _invertApplicationAudio;
        set => SetProperty(ref _invertApplicationAudio, value);
    }

    public bool RecordCursor
    {
        get => _recordCursor;
        set => SetProperty(ref _recordCursor, value);
    }

    public bool HideWindowWhenRecording
    {
        get => _hideWindowWhenRecording;
        set => SetProperty(ref _hideWindowWhenRecording, value);
    }

    public bool ShowStartedNotifications
    {
        get => _showStartedNotifications;
        set => SetProperty(ref _showStartedNotifications, value);
    }

    public bool ShowStoppedNotifications
    {
        get => _showStoppedNotifications;
        set => SetProperty(ref _showStoppedNotifications, value);
    }

    public bool ShowSavedNotifications
    {
        get => _showSavedNotifications;
        set => SetProperty(ref _showSavedNotifications, value);
    }

    public string RecordDirectory
    {
        get => _recordDirectory;
        set => SetProperty(ref _recordDirectory, value);
    }

    public string ReplayDirectory
    {
        get => _replayDirectory;
        set => SetProperty(ref _replayDirectory, value);
    }

    public string RecordContainer
    {
        get => _recordContainer;
        set => SetProperty(ref _recordContainer, value);
    }

    public string ReplayContainer
    {
        get => _replayContainer;
        set => SetProperty(ref _replayContainer, value);
    }

    public double ReplaySeconds
    {
        get => _replaySeconds;
        set => SetProperty(ref _replaySeconds, value);
    }

    public string SelectedStreamService
    {
        get => _selectedStreamService;
        set => SetProperty(ref _selectedStreamService, value);
    }

    public string TwitchKey
    {
        get => _twitchKey;
        set => SetProperty(ref _twitchKey, value);
    }

    public string YoutubeKey
    {
        get => _youtubeKey;
        set => SetProperty(ref _youtubeKey, value);
    }

    public string CustomStreamUrl
    {
        get => _customStreamUrl;
        set => SetProperty(ref _customStreamUrl, value);
    }

    public CaptureRunMode? ActiveMode
    {
        get => _activeMode;
        private set
        {
            if (SetProperty(ref _activeMode, value))
            {
                OnPropertyChanged(nameof(IsCaptureActive));
                OnPropertyChanged(nameof(IsRecording));
                OnPropertyChanged(nameof(IsReplaying));
                OnPropertyChanged(nameof(IsStreaming));
                OnPropertyChanged(nameof(RecordButtonText));
                OnPropertyChanged(nameof(ReplayButtonText));
                OnPropertyChanged(nameof(StreamButtonText));
                NotifyCommandsChanged();
            }
        }
    }

    public bool IsCaptureActive => ActiveMode.HasValue;
    public bool IsRecording => ActiveMode == CaptureRunMode.Recording;
    public bool IsReplaying => ActiveMode == CaptureRunMode.Replay;
    public bool IsStreaming => ActiveMode == CaptureRunMode.Streaming;

    public bool IsPaused
    {
        get => _isPaused;
        private set
        {
            if (SetProperty(ref _isPaused, value))
            {
                OnPropertyChanged(nameof(PauseButtonText));
            }
        }
    }

    public string CaptureStatusText
    {
        get => _captureStatusText;
        private set => SetProperty(ref _captureStatusText, value);
    }

    public string ElapsedTime
    {
        get => _elapsedTime;
        private set => SetProperty(ref _elapsedTime, value);
    }

    public string CurrentOutput
    {
        get => _currentOutput;
        private set => SetProperty(ref _currentOutput, value);
    }

    public string CaptureMessage
    {
        get => _captureMessage;
        private set
        {
            if (SetProperty(ref _captureMessage, value))
            {
                OnPropertyChanged(nameof(HasCaptureMessage));
            }
        }
    }

    public bool HasCaptureMessage => !string.IsNullOrWhiteSpace(CaptureMessage);

    public InfoBarSeverity CaptureMessageSeverity
    {
        get => _captureMessageSeverity;
        private set => SetProperty(ref _captureMessageSeverity, value);
    }

    public string ValidationMessage
    {
        get => _validationMessage;
        private set
        {
            if (SetProperty(ref _validationMessage, value))
            {
                OnPropertyChanged(nameof(HasValidationMessage));
            }
        }
    }

    public bool HasValidationMessage => !string.IsNullOrWhiteSpace(ValidationMessage);

    public string RecordButtonText => IsRecording ? "Stop recording" : "Start recording";
    public string ReplayButtonText => IsReplaying ? "Stop replay" : "Start replay";
    public string StreamButtonText => IsStreaming ? "Stop streaming" : "Start streaming";
    public string PauseButtonText => IsPaused ? "Resume" : "Pause";

    public async Task InitializeAsync()
    {
        if (_initialized)
        {
            return;
        }

        _initialized = true;
        await RefreshBackendAsync();
    }

    public void TriggerStartStopHotkey()
    {
        switch (SelectedPage)
        {
            case "record":
                ExecuteIfAllowed(ToggleRecordingCommand);
                break;
            case "replay":
                ExecuteIfAllowed(ToggleReplayCommand);
                break;
            case "stream":
                ExecuteIfAllowed(ToggleStreamingCommand);
                break;
        }
    }

    public void TriggerPauseResumeHotkey()
    {
        if (SelectedPage == "record")
        {
            ExecuteIfAllowed(PauseResumeCommand);
        }
    }

    public void TriggerSaveReplayHotkey()
    {
        if (SelectedPage == "replay")
        {
            ExecuteIfAllowed(SaveReplayCommand);
        }
    }

    public void ReportShellIntegrationWarning(string message)
    {
        if (!string.IsNullOrWhiteSpace(message))
        {
            SetCaptureMessage(message, InfoBarSeverity.Warning);
        }
    }

    private static void ExecuteIfAllowed(AsyncRelayCommand command)
    {
        if (command.CanExecute(null))
        {
            command.Execute(null);
        }
    }

    public async Task RefreshBackendAsync()
    {
        if (IsBackendLoading)
        {
            return;
        }

        IsBackendLoading = true;
        BackendError = string.Empty;
        try
        {
            var hostPath = _hostLocator.Locate(out var searchedPaths);
            if (hostPath is null)
            {
                IsBackendReady = false;
                HostPath = string.Empty;
                BackendSummary = string.Empty;
                BackendError = _hostLocator.MissingHostMessage(searchedPaths);
                return;
            }

            HostPath = hostPath;
            var info = await _hostService.QueryInfoAsync(hostPath);
            ApplyHostInfo(info);
        }
        catch (Exception exception) when (exception is IOException or InvalidOperationException or UnauthorizedAccessException or System.Text.Json.JsonException or System.ComponentModel.Win32Exception)
        {
            IsBackendReady = false;
            BackendSummary = string.Empty;
            BackendError = $"Unable to query the recorder backend: {exception.Message}";
        }
        finally
        {
            IsBackendLoading = false;
        }
    }

    public async Task ShutdownAsync()
    {
        SaveSettingsCore(out _);
        if (IsCaptureActive)
        {
            CaptureStatusText = "Stopping…";
        }
        await _hostService.ShutdownAsync();
    }

    public void ShutdownNonBlocking()
    {
        SaveSettingsCore(out _);
        _hostService.CloseForShutdown();
    }

    private void ApplyConfigToViewModel()
    {
        var defaultVideos = DefaultVideosDirectory();
        RecordDirectory = string.IsNullOrWhiteSpace(_configData.RecordSaveDirectory)
            ? defaultVideos
            : _configData.RecordSaveDirectory;
        ReplayDirectory = string.IsNullOrWhiteSpace(_configData.ReplaySaveDirectory)
            ? defaultVideos
            : _configData.ReplaySaveDirectory;

        SelectedQuality = NormalizeChoice(_configData.Quality, ["custom", "medium", "high", "very_high", "ultra"], "very_high");
        SelectedCodec = NormalizeChoice(_configData.Codec, ["auto", "h264", "hevc", "h264_software"], "auto");
        SelectedColorRange = NormalizeChoice(_configData.ColorRange, ["limited", "full"], "limited");
        SelectedFramerateMode = NormalizeChoice(_configData.FramerateMode, ["auto", "cfr"], "auto");
        Fps = PositiveOrDefault(_configData.Fps, 60);
        VideoBitrate = PositiveOrDefault(_configData.VideoBitrate, 15000);
        VideoWidth = PositiveOrDefault(_configData.VideoWidth, 1920);
        VideoHeight = PositiveOrDefault(_configData.VideoHeight, 1080);
        ChangeVideoResolution = _configData.ChangeVideoResolution;
        SplitAudioTracks = !_configData.MergeAudioTracks;
        InvertApplicationAudio = _configData.RecordAppAudioInverted;
        RecordCursor = _configData.RecordCursor;
        HideWindowWhenRecording = _configData.HideWindowWhenRecording;
        ShowStartedNotifications = _configData.ShowRecordingStartedNotifications;
        ShowStoppedNotifications = _configData.ShowRecordingStoppedNotifications;
        ShowSavedNotifications = _configData.ShowRecordingSavedNotifications;
        RecordContainer = NormalizeContainer(_configData.RecordContainer);
        ReplayContainer = NormalizeContainer(_configData.ReplayContainer);
        ReplaySeconds = Math.Clamp(_configData.ReplayTime, 5, 1200);
        SelectedStreamService = NormalizeChoice(_configData.StreamingService, ["twitch", "youtube", "custom"], "twitch");
        TwitchKey = _configData.TwitchStreamKey;
        YoutubeKey = _configData.YoutubeStreamKey;
        CustomStreamUrl = _configData.CustomStreamUrl;
    }

    private void ApplyHostInfo(HostInfo info)
    {
        _hostInfo = info;
        IsBackendReady = info.Supported;
        SupportsAppAudio = info.SupportsAppAudio;
        H264Available = info.VideoCodecs.H264;
        HevcAvailable = info.VideoCodecs.Hevc;
        H264SoftwareAvailable = info.VideoCodecs.H264Software;
        OnPropertyChanged(nameof(CodecAvailabilityText));

        var preferredMonitor = SelectedMonitor?.Name;
        if (string.IsNullOrWhiteSpace(preferredMonitor))
        {
            preferredMonitor = _configData.RecordAreaOption;
        }

        ReplaceCollection(Monitors, info.Monitors);
        SelectedMonitor = Monitors.FirstOrDefault(monitor => monitor.Name == preferredMonitor) ?? Monitors.FirstOrDefault();

        ReplaceCollection(AudioDevices, info.AudioDevices);
        ReplaceCollection(ApplicationAudio, info.ApplicationAudio);
        ReselectAudioRows();

        if (!_audioRowsInitialized)
        {
            ReconstructAudioRows();
        }

        if (info.VideoCodecs.HasNoHardwareCodec && SelectedCodec == "auto" && H264SoftwareAvailable)
        {
            SelectedCodec = "h264_software";
        }

        BackendSummary = $"{info.GpuVendor} GPU • {Monitors.Count} monitor(s) • {AudioDevices.Count} audio device(s) • " +
                         $"{ApplicationAudio.Count} application audio source(s) • probe {info.ProbeStatus}";
        BackendError = info.Supported
            ? string.Empty
            : "The recorder backend reported that Windows capture is unsupported on this system.";
    }

    private void ReconstructAudioRows()
    {
        _audioRowsInitialized = true;
        AudioRows.Clear();
        foreach (var entry in _configuredAudioInputs)
        {
            if (entry.StartsWith("device:", StringComparison.Ordinal))
            {
                var id = entry["device:".Length..];
                var row = CreateAudioRow(nameof(AudioSourceInputKind.Device));
                row.SelectedDevice = FindOrAddDevice(id);
                AudioRows.Add(row);
            }
            else if (entry.StartsWith("app:", StringComparison.Ordinal))
            {
                var application = entry["app:".Length..];
                if (ApplicationAudio.Contains(application))
                {
                    var row = CreateAudioRow(nameof(AudioSourceInputKind.Application));
                    row.SelectedApplication = application;
                    AudioRows.Add(row);
                }
                else
                {
                    var row = CreateAudioRow(nameof(AudioSourceInputKind.CustomApplication));
                    row.CustomApplication = application;
                    AudioRows.Add(row);
                }
            }
            else if (!string.IsNullOrWhiteSpace(entry))
            {
                var row = CreateAudioRow(nameof(AudioSourceInputKind.Device));
                row.SelectedDevice = FindOrAddDevice(entry);
                AudioRows.Add(row);
            }
        }

        if (AudioRows.Count == 0 && ConfigIsFresh)
        {
            AddAudioDeviceRow();
        }
    }

    private void ReselectAudioRows()
    {
        foreach (var row in AudioRows)
        {
            if (row.SelectedDevice is not null)
            {
                var id = row.SelectedDevice.Id;
                row.SelectedDevice = AudioDevices.FirstOrDefault(device => device.Id == id) ?? row.SelectedDevice;
            }

            if (!string.IsNullOrWhiteSpace(row.SelectedApplication) && !ApplicationAudio.Contains(row.SelectedApplication))
            {
                ApplicationAudio.Add(row.SelectedApplication);
            }
        }
    }

    private AudioDeviceInfo FindOrAddDevice(string id)
    {
        var existing = AudioDevices.FirstOrDefault(device => device.Id == id);
        if (existing is not null)
        {
            return existing;
        }

        var unavailable = new AudioDeviceInfo
        {
            Id = id,
            Description = $"{id} (currently unavailable)",
        };
        AudioDevices.Add(unavailable);
        return unavailable;
    }

    private AudioSourceRowViewModel CreateAudioRow(string kind)
    {
        return new AudioSourceRowViewModel(kind, AudioDevices, ApplicationAudio, RemoveAudioRowCommand);
    }

    private void AddAudioDeviceRow()
    {
        var row = CreateAudioRow(nameof(AudioSourceInputKind.Device));
        row.SelectedDevice = AudioDevices.FirstOrDefault(device => device.Id == "Default output") ?? AudioDevices.FirstOrDefault();
        AudioRows.Add(row);
    }

    private void AddAudioApplicationRow()
    {
        var row = CreateAudioRow(nameof(AudioSourceInputKind.Application));
        row.SelectedApplication = ApplicationAudio.FirstOrDefault();
        AudioRows.Add(row);
    }

    private void AddCustomAudioApplicationRow()
    {
        AudioRows.Add(CreateAudioRow(nameof(AudioSourceInputKind.CustomApplication)));
    }

    private bool CanToggleCapture(CaptureRunMode mode)
    {
        if (IsCaptureActive)
        {
            return ActiveMode == mode;
        }

        return IsBackendReady && !IsBackendLoading;
    }

    private async Task ToggleCaptureAsync(CaptureRunMode mode)
    {
        if (ActiveMode == mode)
        {
            await StopCaptureAsync();
            return;
        }

        await StartCaptureAsync(mode);
    }

    private async Task StartCaptureAsync(CaptureRunMode mode)
    {
        ValidationMessage = string.Empty;
        SetCaptureMessage(string.Empty);

        if (_hostInfo is null || string.IsNullOrWhiteSpace(HostPath))
        {
            ValidationMessage = "The recorder backend has not been queried successfully yet. Refresh the backend first.";
            return;
        }

        var input = CreateArgumentInput(mode);
        var incompleteAudioRows = AudioRows.Any(row => row.ToInput() is null);
        var build = RecorderArgumentsBuilder.Build(input);
        var errors = build.Errors.ToList();
        if (incompleteAudioRows)
        {
            errors.Insert(0, "An audio source row is incomplete. Select a device/application or remove the row.");
        }

        if (errors.Count != 0)
        {
            ValidationMessage = string.Join(Environment.NewLine, errors.Distinct());
            return;
        }

        SaveSettingsCore(out var configError);
        try
        {
            await _hostService.StartAsync(HostPath, build.Arguments);
        }
        catch (Exception exception) when (exception is IOException or InvalidOperationException or UnauthorizedAccessException or System.ComponentModel.Win32Exception)
        {
            ValidationMessage = $"Failed to start the recorder host: {exception.Message}";
            RequestToast("GPU Screen Recorder", $"Failed to start {ModeName(mode).ToLowerInvariant()}: {exception.Message}");
            return;
        }

        ActiveMode = mode;
        IsPaused = false;
        CurrentOutput = build.Output;
        CaptureStatusText = $"Starting {ModeName(mode).ToLowerInvariant()}…";
        CaptureMessage = configError is null
            ? string.Empty
            : $"Settings could not be saved: {configError}";
        CaptureMessageSeverity = InfoBarSeverity.Warning;
        _captureStartedAt = DateTimeOffset.Now;
        _pausedAccumulated = TimeSpan.Zero;
        _pauseStartedAt = null;
        ElapsedTime = "00:00:00";
        _elapsedTimer.Start();

        if (HideWindowWhenRecording)
        {
            _windowHidden = true;
            HideMainWindowRequested?.Invoke(this, EventArgs.Empty);
        }
    }

    private async Task StopCaptureAsync()
    {
        if (!IsCaptureActive)
        {
            return;
        }

        CaptureStatusText = "Stopping…";
        try
        {
            await _hostService.StopAsync();
        }
        catch (Exception exception) when (exception is IOException or InvalidOperationException or ObjectDisposedException or System.ComponentModel.Win32Exception)
        {
            SetCaptureMessage($"Failed to stop the recorder cleanly: {exception.Message}", InfoBarSeverity.Error);
            FinishCaptureState();
        }
    }

    private async Task PauseResumeAsync()
    {
        if (!IsRecording)
        {
            return;
        }

        try
        {
            await _hostService.SendCommandAsync("pause");
        }
        catch (Exception exception) when (exception is IOException or InvalidOperationException or ObjectDisposedException or System.ComponentModel.Win32Exception)
        {
            SetCaptureMessage($"Failed to send pause/resume: {exception.Message}", InfoBarSeverity.Error);
        }
    }

    private async Task SaveReplayAsync()
    {
        if (!IsReplaying)
        {
            return;
        }

        try
        {
            await _hostService.SendCommandAsync("save-replay");
        }
        catch (Exception exception) when (exception is IOException or InvalidOperationException or ObjectDisposedException or System.ComponentModel.Win32Exception)
        {
            SetCaptureMessage($"Failed to request replay save: {exception.Message}", InfoBarSeverity.Error);
        }
    }

    private CaptureArgumentInput CreateArgumentInput(CaptureRunMode mode)
    {
        var audioSources = AudioRows
            .Select(row => row.ToInput())
            .Where(input => input is not null)
            .Select(input => input!.Value)
            .ToList();

        return new CaptureArgumentInput
        {
            Mode = mode,
            Target = SelectedMonitor?.Name ?? string.Empty,
            Container = mode == CaptureRunMode.Replay ? ReplayContainer : RecordContainer,
            Codec = SelectedCodec,
            Quality = SelectedQuality,
            ColorRange = SelectedColorRange,
            FramerateMode = SelectedFramerateMode,
            Fps = NumberToInt(Fps, 60),
            VideoBitrate = NumberToInt(VideoBitrate, 15000),
            VideoWidth = NumberToInt(VideoWidth, 1920),
            VideoHeight = NumberToInt(VideoHeight, 1080),
            ChangeVideoResolution = ChangeVideoResolution,
            RecordCursor = RecordCursor,
            RestorePortalSession = _configData.RestorePortalSession,
            Overclock = _configData.Overclock,
            MergeAudioTracks = !SplitAudioTracks,
            InvertApplicationAudio = InvertApplicationAudio,
            AudioSources = audioSources,
            SaveDirectory = mode == CaptureRunMode.Replay ? ReplayDirectory : RecordDirectory,
            ReplaySeconds = NumberToInt(ReplaySeconds, 30),
            StreamService = SelectedStreamService,
            TwitchKey = TwitchKey,
            YoutubeKey = YoutubeKey,
            CustomStreamUrl = CustomStreamUrl,
            CodecSupport = _hostInfo?.VideoCodecs ?? new VideoCodecSupport(),
        };
    }

    private void OnHostEvent(object? sender, RecorderHostEvent recorderEvent)
    {
        _dispatcherQueue.TryEnqueue(() => HandleHostEvent(recorderEvent));
    }

    private void HandleHostEvent(RecorderHostEvent recorderEvent)
    {
        switch (recorderEvent.Kind)
        {
            case RecorderHostEventKind.Started:
                if (IsCaptureActive)
                {
                    CaptureStatusText = ActiveMode == CaptureRunMode.Recording && IsPaused
                        ? "Paused"
                        : $"{ModeName(ActiveMode!.Value)} active";
                    if (ShowStartedNotifications)
                    {
                        var message = $"Started {ModeName(ActiveMode!.Value).ToLowerInvariant()}.";
                        SetCaptureMessage(message, InfoBarSeverity.Success);
                        RequestToast("GPU Screen Recorder", message);
                    }
                }
                break;
            case RecorderHostEventKind.Paused:
                IsPaused = true;
                _pauseStartedAt ??= DateTimeOffset.Now;
                CaptureStatusText = "Paused";
                break;
            case RecorderHostEventKind.Resumed:
                if (_pauseStartedAt is { } pauseStarted)
                {
                    _pausedAccumulated += DateTimeOffset.Now - pauseStarted;
                    _pauseStartedAt = null;
                }
                IsPaused = false;
                CaptureStatusText = IsCaptureActive ? $"{ModeName(ActiveMode!.Value)} active" : "Ready";
                break;
            case RecorderHostEventKind.ReplaySaveRequested:
                SetCaptureMessage("Replay save requested. The backend is writing the replay file.", InfoBarSeverity.Informational);
                break;
            case RecorderHostEventKind.ReplaySaveCompleted:
                SetCaptureMessage($"Replay saved to {recorderEvent.OutputPath}.", InfoBarSeverity.Success);
                if (ShowSavedNotifications)
                {
                    RequestToast("GPU Screen Recorder", $"Replay saved to {recorderEvent.OutputPath}.");
                }
                break;
            case RecorderHostEventKind.ReplaySaveFailed:
                SetCaptureMessage($"Failed to save replay: {recorderEvent.ErrorMessage}", InfoBarSeverity.Error);
                RequestToast("GPU Screen Recorder", $"Failed to save replay: {recorderEvent.ErrorMessage}");
                break;
            case RecorderHostEventKind.CommandError:
                var commandError = $"Recorder command '{recorderEvent.Command}' failed: {recorderEvent.ErrorMessage}";
                SetCaptureMessage(commandError, InfoBarSeverity.Error);
                RequestToast("GPU Screen Recorder", commandError);
                break;
            case RecorderHostEventKind.Exit:
                HandleRecorderExit(recorderEvent);
                break;
        }
    }

    private void HandleRecorderExit(RecorderHostEvent recorderEvent)
    {
        var mode = ActiveMode;
        var output = CurrentOutput;
        FinishCaptureState();

        if (!recorderEvent.Success)
        {
            var action = mode switch
            {
                CaptureRunMode.Recording => "save the recording",
                CaptureRunMode.Replay => "run replay capture",
                CaptureRunMode.Streaming => "stream video",
                _ => "run capture",
            };
            var detail = string.IsNullOrWhiteSpace(recorderEvent.ErrorMessage)
                ? $"The recorder exited with code {recorderEvent.ExitCode}."
                : recorderEvent.ErrorMessage!;
            var failureMessage = $"Failed to {action}: {detail}";
            SetCaptureMessage(failureMessage, InfoBarSeverity.Error);
            RequestToast("GPU Screen Recorder", failureMessage);
            return;
        }

        if (mode == CaptureRunMode.Recording && ShowSavedNotifications)
        {
            var message = $"The recording was saved to {output}.";
            SetCaptureMessage(message, InfoBarSeverity.Success);
            RequestToast("GPU Screen Recorder", message);
        }
        else if (mode != null && ShowStoppedNotifications)
        {
            SetCaptureMessage($"Stopped {ModeName(mode.Value).ToLowerInvariant()}.", InfoBarSeverity.Success);
        }

        if (mode != null && ShowStoppedNotifications)
        {
            RequestToast("GPU Screen Recorder", $"Stopped {ModeName(mode.Value).ToLowerInvariant()}.");
        }
    }

    private void FinishCaptureState()
    {
        ActiveMode = null;
        IsPaused = false;
        CaptureStatusText = "Ready";
        ElapsedTime = "00:00:00";
        _elapsedTimer.Stop();
        _pauseStartedAt = null;
        _pausedAccumulated = TimeSpan.Zero;
        if (_windowHidden)
        {
            _windowHidden = false;
            RestoreMainWindowRequested?.Invoke(this, EventArgs.Empty);
        }
    }

    private void UpdateElapsedTime()
    {
        if (!IsCaptureActive)
        {
            return;
        }

        var elapsed = DateTimeOffset.Now - _captureStartedAt - _pausedAccumulated;
        if (_pauseStartedAt is { } pauseStarted)
        {
            elapsed -= DateTimeOffset.Now - pauseStarted;
        }

        if (elapsed < TimeSpan.Zero)
        {
            elapsed = TimeSpan.Zero;
        }

        var seconds = (long)elapsed.TotalSeconds;
        ElapsedTime = $"{seconds / 3600:00}:{seconds % 3600 / 60:00}:{seconds % 60:00}";
    }

    private async Task BrowseRecordDirectoryAsync()
    {
        var folder = await _folderPickerService.PickFolderAsync();
        if (!string.IsNullOrWhiteSpace(folder))
        {
            RecordDirectory = folder;
        }
    }

    private async Task BrowseReplayDirectoryAsync()
    {
        var folder = await _folderPickerService.PickFolderAsync();
        if (!string.IsNullOrWhiteSpace(folder))
        {
            ReplayDirectory = folder;
        }
    }

    private void SaveSettingsWithFeedback()
    {
        if (SaveSettingsCore(out var error))
        {
            SetCaptureMessage($"Settings saved to {ConfigPath}.", InfoBarSeverity.Success);
        }
        else
        {
            SetCaptureMessage($"Settings could not be saved: {error}", InfoBarSeverity.Error);
        }
    }

    private bool SaveSettingsCore(out string? error)
    {
        error = null;
        try
        {
            _configData.RecordAreaOption = SelectedMonitor?.Name ?? string.Empty;
            _configData.VideoWidth = NumberToInt(VideoWidth, 1920);
            _configData.VideoHeight = NumberToInt(VideoHeight, 1080);
            _configData.Fps = NumberToInt(Fps, 60);
            _configData.VideoBitrate = NumberToInt(VideoBitrate, 15000);
            _configData.MergeAudioTracks = !SplitAudioTracks;
            _configData.RecordAppAudioInverted = InvertApplicationAudio;
            _configData.ChangeVideoResolution = ChangeVideoResolution;
            _configData.ColorRange = SelectedColorRange;
            _configData.Quality = SelectedQuality;
            _configData.Codec = SelectedCodec;
            _configData.AudioCodec = "aac";
            _configData.FramerateMode = SelectedFramerateMode;
            _configData.ShowRecordingStartedNotifications = ShowStartedNotifications;
            _configData.ShowRecordingStoppedNotifications = ShowStoppedNotifications;
            _configData.ShowRecordingSavedNotifications = ShowSavedNotifications;
            _configData.RecordCursor = RecordCursor;
            _configData.HideWindowWhenRecording = HideWindowWhenRecording;

            _configData.AudioInput.Clear();
            foreach (var entry in AudioRows.Select(row => row.ToConfigValue()).Where(entry => entry is not null))
            {
                _configData.AudioInput.Add(entry!);
            }

            _configData.StreamingService = SelectedStreamService;
            _configData.YoutubeStreamKey = YoutubeKey;
            _configData.TwitchStreamKey = TwitchKey;
            _configData.CustomStreamUrl = CustomStreamUrl;
            _configData.CustomStreamContainer = "flv";
            _configData.RecordSaveDirectory = RecordDirectory;
            _configData.RecordContainer = RecordContainer;
            _configData.ReplaySaveDirectory = ReplayDirectory;
            _configData.ReplayContainer = ReplayContainer;
            _configData.ReplayTime = NumberToInt(ReplaySeconds, 30);

            _configService.Save(_configData);
            return true;
        }
        catch (Exception exception) when (exception is IOException or UnauthorizedAccessException or InvalidOperationException)
        {
            error = exception.Message;
            return false;
        }
    }

    private void RequestToast(string title, string body)
    {
        ToastNotificationRequested?.Invoke(this, new ToastNotificationRequestedEventArgs
        {
            Title = title,
            Body = body,
        });
    }

    private void SetCaptureMessage(string message, InfoBarSeverity severity = InfoBarSeverity.Informational)
    {
        CaptureMessageSeverity = severity;
        CaptureMessage = message;
    }

    private void NotifyCommandsChanged()
    {
        RefreshBackendCommand.RaiseCanExecuteChanged();
        BrowseRecordDirectoryCommand.RaiseCanExecuteChanged();
        BrowseReplayDirectoryCommand.RaiseCanExecuteChanged();
        ToggleRecordingCommand.RaiseCanExecuteChanged();
        ToggleReplayCommand.RaiseCanExecuteChanged();
        ToggleStreamingCommand.RaiseCanExecuteChanged();
        PauseResumeCommand.RaiseCanExecuteChanged();
        SaveReplayCommand.RaiseCanExecuteChanged();
        AddAudioDeviceCommand.RaiseCanExecuteChanged();
        AddAudioApplicationCommand.RaiseCanExecuteChanged();
        AddCustomAudioApplicationCommand.RaiseCanExecuteChanged();
    }

    private static void ReplaceCollection<T>(ObservableCollection<T> target, IEnumerable<T> values)
    {
        target.Clear();
        foreach (var value in values)
        {
            target.Add(value);
        }
    }

    private static string NormalizeChoice(string value, IReadOnlyCollection<string> allowed, string fallback)
    {
        return allowed.Contains(value, StringComparer.Ordinal) ? value : fallback;
    }

    private static string NormalizeContainer(string value)
    {
        if (value == "mkv")
        {
            return "matroska";
        }

        return NormalizeChoice(value, ["mp4", "mov", "flv", "matroska"], "mp4");
    }

    private static int PositiveOrDefault(int value, int fallback) => value > 0 ? value : fallback;

    private static int NumberToInt(double value, int fallback)
    {
        return double.IsNaN(value) || double.IsInfinity(value) ? fallback : (int)Math.Round(value);
    }

    private static string ModeName(CaptureRunMode mode)
    {
        return mode switch
        {
            CaptureRunMode.Recording => "Recording",
            CaptureRunMode.Replay => "Replay",
            CaptureRunMode.Streaming => "Streaming",
            _ => "Capture",
        };
    }

    private static string DefaultVideosDirectory()
    {
        var videos = Environment.GetFolderPath(Environment.SpecialFolder.MyVideos);
        if (!string.IsNullOrWhiteSpace(videos))
        {
            return videos;
        }

        return Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), "Videos");
    }

    public void Dispose()
    {
        if (_disposed)
        {
            return;
        }

        _disposed = true;
        _hostService.EventReceived -= OnHostEvent;
        _elapsedTimer.Stop();
        _hostService.Dispose();
    }
}
