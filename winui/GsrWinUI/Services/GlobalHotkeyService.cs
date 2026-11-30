using System.Runtime.InteropServices;

namespace GsrWinUI.Services;

internal enum GlobalHotkeyAction
{
    StartStop,
    PauseResume,
    SaveReplay,
}

internal sealed class GlobalHotkeyService : IDisposable
{
    private const uint WmHotkey = 0x0312;
    private const uint ModAlt = 0x0001;
    private const uint ModNoRepeat = 0x4000;
    private const uint VkF8 = 0x77;
    private const uint VkF9 = 0x78;
    private const uint VkF10 = 0x79;
    private const int ErrorHotkeyAlreadyRegistered = 1409;

    private const int StartStopId = 1;
    private const int PauseResumeId = 2;
    private const int SaveReplayId = 3;

    private readonly List<int> _registeredIds = [];
    private readonly List<string> _warnings = [];
    private Win32MessageWindow? _window;
    private bool _initialized;
    private bool _disposed;

    public event EventHandler<GlobalHotkeyAction>? HotkeyPressed;

    public IReadOnlyList<string> Warnings => _warnings;
    public int RegisteredCount => _registeredIds.Count;

    public bool Initialize(out string? warning)
    {
        warning = null;
        if (_initialized)
        {
            return _registeredIds.Count != 0;
        }

        try
        {
            _window = new Win32MessageWindow("GsrWinUI.Hotkeys", HandleWindowMessage);
            RegisterHotkey(StartStopId, VkF9, "Alt+F9");
            RegisterHotkey(PauseResumeId, VkF8, "Alt+F8");
            RegisterHotkey(SaveReplayId, VkF10, "Alt+F10");
            _initialized = true;

            if (_warnings.Count != 0)
            {
                warning = string.Join(" ", _warnings);
            }

            DiagnosticsLog.Write($"Global hotkeys initialized: {_registeredIds.Count}/3 registered.");
            foreach (var hotkeyWarning in _warnings)
            {
                DiagnosticsLog.Write(hotkeyWarning);
            }

            return _registeredIds.Count != 0;
        }
        catch (Exception exception)
        {
            warning = $"Global hotkeys could not be initialized: {exception.Message}";
            DiagnosticsLog.Write(warning);
            Dispose();
            return false;
        }
    }

    private void RegisterHotkey(int id, uint virtualKey, string label)
    {
        if (_window is null)
        {
            return;
        }

        if (RegisterHotKey(_window.Handle, id, ModAlt | ModNoRepeat, virtualKey))
        {
            _registeredIds.Add(id);
            return;
        }

        var error = Marshal.GetLastWin32Error();
        var reason = error == ErrorHotkeyAlreadyRegistered
            ? "it is already registered by another application"
            : $"Win32 error {error}";
        _warnings.Add($"Global hotkey {label} is unavailable because {reason}.");
    }

    private IntPtr? HandleWindowMessage(uint message, IntPtr wParam, IntPtr lParam)
    {
        if (message != WmHotkey)
        {
            return null;
        }

        var action = wParam.ToInt32() switch
        {
            StartStopId => GlobalHotkeyAction.StartStop,
            PauseResumeId => GlobalHotkeyAction.PauseResume,
            SaveReplayId => GlobalHotkeyAction.SaveReplay,
            _ => (GlobalHotkeyAction?)null,
        };
        if (action.HasValue)
        {
            HotkeyPressed?.Invoke(this, action.Value);
        }

        return IntPtr.Zero;
    }

    public void Dispose()
    {
        if (_disposed)
        {
            return;
        }

        _disposed = true;
        if (_window is not null)
        {
            foreach (var id in _registeredIds)
            {
                UnregisterHotKey(_window.Handle, id);
            }
        }

        _registeredIds.Clear();
        _window?.Dispose();
        _window = null;
    }

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool RegisterHotKey(IntPtr windowHandle, int id, uint modifiers, uint virtualKey);

    [DllImport("user32.dll")]
    private static extern bool UnregisterHotKey(IntPtr windowHandle, int id);
}
