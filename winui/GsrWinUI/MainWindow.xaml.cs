using System.Diagnostics;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using GsrWinUI.Services;
using GsrWinUI.ViewModels;

namespace GsrWinUI;

public sealed partial class MainWindow : Window
{
    private readonly MainViewModel _viewModel;
    private readonly DispatcherQueue _dispatcherQueue;
    private bool _closingCleanupStarted;
    private bool _closingCleanupComplete;
    private bool _closedCleanupDone;

    public MainWindow()
    {
        InitializeComponent();
        _dispatcherQueue = DispatcherQueue.GetForCurrentThread();

        ExtendsContentIntoTitleBar = true;
        SetTitleBar(AppTitleBar);
        AppWindow.SetIcon("Assets/AppIcon.ico");

        var hostService = new RecorderHostService();
        _viewModel = new MainViewModel(
            hostService,
            new RecorderHostLocator(),
            new ConfigService(),
            new FolderPickerService(this));
        _viewModel.HideMainWindowRequested += (_, _) => MinimizeWindow();
        _viewModel.RestoreMainWindowRequested += (_, _) => RestoreWindow();

        RootFrame.Navigate(typeof(MainPage), _viewModel);
        AppWindow.Closing += MainWindow_Closing;
        Closed += MainWindow_Closed;
        _ = _viewModel.InitializeAsync();
    }

    private void MinimizeWindow()
    {
        if (AppWindow.Presenter is OverlappedPresenter presenter)
        {
            presenter.Minimize();
        }
    }

    private void RestoreWindow()
    {
        if (AppWindow.Presenter is OverlappedPresenter presenter)
        {
            presenter.Restore();
        }
    }

    private void MainWindow_Closing(AppWindow sender, AppWindowClosingEventArgs args)
    {
        if (_closingCleanupComplete || !_viewModel.IsCaptureActive)
        {
            return;
        }

        // Keep the close asynchronous instead of blocking the UI thread here.
        // Cancellation holds the window open while StopAsync waits for container
        // finalization; when cleanup completes CloseAfterCleanupAsync re-enters
        // Close without cancelling it. No fixed-deadline process kill is used.
        args.Cancel = true;
        if (_closingCleanupStarted)
        {
            return;
        }

        _closingCleanupStarted = true;
        _ = CloseAfterCleanupAsync();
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
            // This path covers closes that did not go through the cancellable
            // capture-active path above. Closing stdin is non-blocking and asks
            // the host to finish a controlled shutdown even if the UI process is
            // already going away.
            _viewModel.ShutdownNonBlocking();
        }
        _viewModel.Dispose();
    }
}
