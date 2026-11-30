using Microsoft.Windows.AppNotifications;

namespace GsrWinUI.Services;

public sealed class ToastNotificationRequestedEventArgs : EventArgs
{
    public required string Title { get; init; }
    public required string Body { get; init; }
}

internal sealed class ToastNotificationService : IDisposable
{
    private AppNotificationManager? _manager;
    private bool _initialized;
    private bool _initializationAttempted;
    private bool _disposed;

    public event EventHandler? NotificationInvoked;

    public string? InitializationWarning { get; private set; }
    public bool IsAvailable => _initialized;

    public void Initialize()
    {
        if (_initializationAttempted)
        {
            return;
        }

        _initializationAttempted = true;
        try
        {
            if (!AppNotificationManager.IsSupported())
            {
                InitializationWarning = "Windows App SDK app notifications are not supported for this unpackaged process.";
                DiagnosticsLog.Write(InitializationWarning);
                return;
            }

            _manager = AppNotificationManager.Default;
            _manager.NotificationInvoked += OnNotificationInvoked;

            var iconPath = Path.Combine(AppContext.BaseDirectory, "Assets", "AppIcon.ico");
            if (File.Exists(iconPath))
            {
                _manager.Register("GPU Screen Recorder", new Uri(iconPath));
            }
            else
            {
                _manager.Register();
            }

            _initialized = true;
            DiagnosticsLog.Write("Toast notifications initialized with Windows App SDK AppNotificationManager.");
        }
        catch (Exception exception)
        {
            InitializationWarning = $"Toast notifications could not be initialized: {exception.Message}";
            DiagnosticsLog.Write(InitializationWarning);
            if (_manager is not null)
            {
                _manager.NotificationInvoked -= OnNotificationInvoked;
            }
            _manager = null;
            _initialized = false;
        }
    }

    public bool Show(string title, string body)
    {
        if (!_initialized || _manager is null || _disposed)
        {
            return false;
        }

        try
        {
            var bodyElement = string.IsNullOrWhiteSpace(body)
                ? string.Empty
                : $"<text>{XmlEscape(body)}</text>";
            var payload =
                "<toast launch=\"action=show\">" +
                "<visual><binding template=\"ToastGeneric\">" +
                $"<text>{XmlEscape(title)}</text>" +
                bodyElement +
                "</binding></visual>" +
                "</toast>";
            _manager.Show(new AppNotification(payload));
            DiagnosticsLog.Write($"Toast notification shown: {title}");
            return true;
        }
        catch (Exception exception)
        {
            DiagnosticsLog.Write($"Toast notification failed: {exception.Message}");
            return false;
        }
    }

    private void OnNotificationInvoked(AppNotificationManager sender, AppNotificationActivatedEventArgs args)
    {
        NotificationInvoked?.Invoke(this, EventArgs.Empty);
    }

    private static string XmlEscape(string value)
    {
        return value
            .Replace("&", "&amp;", StringComparison.Ordinal)
            .Replace("<", "&lt;", StringComparison.Ordinal)
            .Replace(">", "&gt;", StringComparison.Ordinal)
            .Replace("\"", "&quot;", StringComparison.Ordinal)
            .Replace("'", "&apos;", StringComparison.Ordinal);
    }

    public void Dispose()
    {
        if (_disposed)
        {
            return;
        }

        _disposed = true;
        if (_manager is not null)
        {
            _manager.NotificationInvoked -= OnNotificationInvoked;
        }

        if (_initialized)
        {
            try
            {
                _manager?.Unregister();
                DiagnosticsLog.Write("Toast notifications unregistered.");
            }
            catch (Exception exception)
            {
                DiagnosticsLog.Write($"Toast notification unregistration failed: {exception.Message}");
            }
        }

        _initialized = false;
        _manager = null;
    }
}
