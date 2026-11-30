using System.Diagnostics;
using System.Runtime.InteropServices;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media.Imaging;
using GsrWinUI.Services;
using GsrWinUI.ViewModels;

namespace GsrWinUI;

public sealed partial class MainWindow : Window
{
    private const int SwHide = 0;
    private const int SwShow = 5;
    private const int SwRestore = 9;

    private readonly MainViewModel _viewModel;
    private readonly DispatcherQueue _dispatcherQueue;
    private readonly TrayIconService _trayIconService;
    private readonly GlobalHotkeyService _hotkeyService;
    private readonly ToastNotificationService _toastService;
    private readonly IntPtr _windowHandle;
    private bool _windowHidden;
    private bool _trayAvailable;
    private bool _closingCleanupStarted;
    private bool _closingCleanupComplete;
    private bool _closedCleanupDone;

    public MainWindow()
    {
        InitializeComponent();
        _dispatcherQueue = DispatcherQueue.GetForCurrentThread();
        _windowHandle = WinRT.Interop.WindowNative.GetWindowHandle(this);

        ExtendsContentIntoTitleBar = true;
        SetTitleBar(AppTitleBar);

        var appIconPath = Path.Combine(AppContext.BaseDirectory, "Assets", "AppIcon.ico");
        if (File.Exists(appIconPath))
        {
            AppWindow.SetIcon(appIconPath);
        }

        var titleIconPath = Path.Combine(AppContext.BaseDirectory, "Assets", "AppIcon.png");
        if (File.Exists(titleIconPath))
        {
            AppTitleBar.IconSource = new ImageIconSource
            {
                ImageSource = new BitmapImage(new Uri(titleIconPath)),
            };
        }

        var hostService = new RecorderHostService();
        _viewModel = new MainViewModel(
            hostService,
            new RecorderHostLocator(),
            new ConfigService(),
            new FolderPickerService(this));
        _viewModel.HideMainWindowRequested += (_, _) => HideWindowToTray();
        _viewModel.RestoreMainWindowRequested += (_, _) => RestoreWindow();

        _toastService = new ToastNotificationService();
        _toastService.NotificationInvoked += (_, _) => _dispatcherQueue.TryEnqueue(() => RestoreWindow());
        _toastService.Initialize();
        if (!string.IsNullOrWhiteSpace(_toastService.InitializationWarning))
        {
            Debug.WriteLine(_toastService.InitializationWarning);
        }

        _viewModel.ToastNotificationRequested += (_, args) => _toastService.Show(args.Title, args.Body);

        _trayIconService = new TrayIconService(_viewModel, () => _windowHidden || IsIconic(_windowHandle));
        _trayIconService.ToggleWindowRequested += (_, _) => ToggleWindowVisibility();
        _trayIconService.ExitRequested += (_, _) => BeginExit();
        _trayAvailable = _trayIconService.Initialize(out var trayWarning);
        _viewModel.PropertyChanged += (_, _) => _trayIconService.UpdateState();
        _viewModel.ToggleRecordingCommand.CanExecuteChanged += (_, _) => _trayIconService.UpdateState();
        _viewModel.ToggleReplayCommand.CanExecuteChanged += (_, _) => _trayIconService.UpdateState();
        _viewModel.ToggleStreamingCommand.CanExecuteChanged += (_, _) => _trayIconService.UpdateState();
        _viewModel.PauseResumeCommand.CanExecuteChanged += (_, _) => _trayIconService.UpdateState();
        _viewModel.SaveReplayCommand.CanExecuteChanged += (_, _) => _trayIconService.UpdateState();

        _hotkeyService = new GlobalHotkeyService();
        _hotkeyService.HotkeyPressed += (_, action) => _dispatcherQueue.TryEnqueue(() => HandleGlobalHotkey(action));
        _hotkeyService.Initialize(out var hotkeyWarning);

        var integrationWarnings = new List<string>();
        if (!string.IsNullOrWhiteSpace(trayWarning))
        {
            integrationWarnings.Add(trayWarning);
        }
        if (!string.IsNullOrWhiteSpace(hotkeyWarning))
        {
            integrationWarnings.Add(hotkeyWarning);
        }
        if (integrationWarnings.Count != 0)
        {
            _viewModel.ReportShellIntegrationWarning(string.Join(" ", integrationWarnings));
        }

        RootFrame.Navigate(typeof(MainPage), _viewModel);
        AppWindow.Closing += MainWindow_Closing;
        Closed += MainWindow_Closed;
        DiagnosticsLog.Write($"Main window initialized. Tray available: {_trayAvailable}. Hotkeys registered: {_hotkeyService.RegisteredCount}/3. Toasts available: {_toastService.IsAvailable}.");
        _ = _viewModel.InitializeAsync();
    }

    private void HandleGlobalHotkey(GlobalHotkeyAction action)
    {
        switch (action)
        {
            case GlobalHotkeyAction.StartStop:
                _viewModel.TriggerStartStopHotkey();
                break;
            case GlobalHotkeyAction.PauseResume:
                _viewModel.TriggerPauseResumeHotkey();
                break;
            case GlobalHotkeyAction.SaveReplay:
                _viewModel.TriggerSaveReplayHotkey();
                break;
        }
    }

    private void ToggleWindowVisibility()
    {
        if (_windowHidden || IsIconic(_windowHandle))
        {
            RestoreWindow();
        }
        else
        {
            HideWindowToTray();
        }
    }

    private void HideWindowToTray()
    {
        if (_windowHidden)
        {
            return;
        }

        _windowHidden = true;
        ShowWindow(_windowHandle, SwHide);
        _trayIconService.UpdateState();
    }

    private void RestoreWindow()
    {
        if (!_windowHidden && !IsIconic(_windowHandle))
        {
            return;
        }

        _windowHidden = false;
        ShowWindow(_windowHandle, SwShow);
        ShowWindow(_windowHandle, SwRestore);
        if (AppWindow.Presenter is OverlappedPresenter presenter)
        {
            presenter.Restore();
        }

        Activate();
        SetForegroundWindow(_windowHandle);
        _trayIconService.UpdateState();
    }

    private void BeginExit()
    {
        if (_closingCleanupComplete || _closingCleanupStarted)
        {
            return;
        }

        _closingCleanupStarted = true;
        _ = CloseAfterCleanupAsync();
    }

    private void MainWindow_Closing(AppWindow sender, AppWindowClosingEventArgs args)
    {
        if (_closingCleanupComplete)
        {
            return;
        }

        args.Cancel = true;
        if (_closingCleanupStarted)
        {
            return;
        }

        if (_trayAvailable)
        {
            HideWindowToTray();
            return;
        }

        BeginExit();
    }

    private async Task CloseAfterCleanupAsync()
    {
        try
        {
            await _viewModel.ShutdownAsync();
        }
        catch (Exception exception) when (exception is IOException or InvalidOperationException or ObjectDisposedException or System.ComponentModel.Win32Exception)
        {
            Debug.WriteLine($"Recorder shutdown during window close failed: {exception.Message}");
        }
        finally
        {
            _closingCleanupComplete = true;
            _dispatcherQueue.TryEnqueue(() => Close());
        }
    }

    private void MainWindow_Closed(object sender, WindowEventArgs args)
    {
        if (_closedCleanupDone)
        {
            return;
        }

        _closedCleanupDone = true;
        if (!_closingCleanupComplete)
        {
            // This path covers closes that did not go through the controlled
            // Exit flow. Closing stdin is non-blocking and asks the host to
            // finish a controlled shutdown even if the UI process is already
            // going away.
            _viewModel.ShutdownNonBlocking();
        }

        _trayIconService.Dispose();
        _hotkeyService.Dispose();
        _toastService.Dispose();
        _viewModel.Dispose();
    }

    [DllImport("user32.dll")]
    private static extern bool ShowWindow(IntPtr windowHandle, int command);

    [DllImport("user32.dll")]
    private static extern bool SetForegroundWindow(IntPtr windowHandle);

    [DllImport("user32.dll")]
    private static extern bool IsIconic(IntPtr windowHandle);
}
