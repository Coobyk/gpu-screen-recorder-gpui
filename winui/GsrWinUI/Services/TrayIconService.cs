using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Windows.Input;
using GsrWinUI.ViewModels;

namespace GsrWinUI.Services;

internal sealed class TrayIconService : IDisposable
{
    private const int TrayIconId = 1;
    private const uint TrayCallbackMessage = 0x8000 + 1;
    private const uint NimAdd = 0x00000000;
    private const uint NimModify = 0x00000001;
    private const uint NimDelete = 0x00000002;
    private const uint NimSetVersion = 0x00000004;
    private const uint NifMessage = 0x00000001;
    private const uint NifIcon = 0x00000002;
    private const uint NifTip = 0x00000004;
    private const uint NifShowTip = 0x00000080;
    private const uint NotifyIconVersion4 = 4;
    private const uint WmContextMenu = 0x007B;
    private const uint WmLButtonUp = 0x0202;
    private const uint WmLButtonDoubleClick = 0x0203;
    private const uint WmRButtonUp = 0x0205;
    private const uint NinSelect = 0x0400;
    private const uint NinKeySelect = 0x0401;
    private const uint MfString = 0x00000000;
    private const uint MfGrayed = 0x00000001;
    private const uint MfDisabled = 0x00000002;
    private const uint MfChecked = 0x00000008;
    private const uint MfSeparator = 0x00000800;
    private const uint MfByPosition = 0x00000400;
    private const uint TpmRightButton = 0x0002;
    private const uint TpmBottomAlign = 0x0020;
    private const uint TpmNonNotify = 0x0080;
    private const uint TpmReturnCommand = 0x0100;
    private const uint ImageIcon = 1;
    private const uint LrLoadFromFile = 0x00000010;
    private const int SmCxSmIcon = 49;
    private const int SmCySmIcon = 50;

    private const int CommandToggleWindow = 100;
    private const int CommandHideWhenRecording = 101;
    private const int CommandToggleRecording = 110;
    private const int CommandPauseResume = 111;
    private const int CommandToggleReplay = 120;
    private const int CommandSaveReplay = 121;
    private const int CommandToggleStreaming = 130;
    private const int CommandExit = 199;

    private readonly MainViewModel _viewModel;
    private readonly Func<bool> _isWindowHidden;
    private Win32MessageWindow? _window;
    private IntPtr _menu;
    private IntPtr _icon;
    private bool _ownsIcon;
    private uint _taskbarCreatedMessage;
    private bool _initialized;
    private bool _disposed;

    public TrayIconService(MainViewModel viewModel, Func<bool> isWindowHidden)
    {
        _viewModel = viewModel;
        _isWindowHidden = isWindowHidden;
    }

    public event EventHandler? ToggleWindowRequested;
    public event EventHandler? ExitRequested;

    public bool Initialize(out string? warning)
    {
        warning = null;
        if (_initialized)
        {
            return true;
        }

        try
        {
            _taskbarCreatedMessage = RegisterWindowMessageW("TaskbarCreated");
            _window = new Win32MessageWindow("GsrWinUI.Tray", HandleWindowMessage, messageOnly: false);
            _menu = CreatePopupMenu();
            if (_menu == IntPtr.Zero)
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "Failed to create the tray context menu.");
            }

            _icon = LoadApplicationIcon(_window.Handle, out _ownsIcon);
            var data = CreateNotifyIconData(NifMessage | NifIcon | NifTip | NifShowTip);
            if (!Shell_NotifyIconW(NimAdd, ref data))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "Shell_NotifyIcon failed while adding the tray icon.");
            }

            _initialized = true;
            data.uTimeoutOrVersion = NotifyIconVersion4;
            Shell_NotifyIconW(NimSetVersion, ref data);
            UpdateState();
            DiagnosticsLog.Write("Tray icon initialized.");
            return true;
        }
        catch (Exception exception)
        {
            warning = $"The system tray icon could not be initialized: {exception.Message}";
            DiagnosticsLog.Write(warning);
            DisposePartial();
            return false;
        }
    }

    public void UpdateState()
    {
        if (!_initialized || _disposed)
        {
            return;
        }

        var data = CreateNotifyIconData(NifIcon | NifTip | NifShowTip);
        if (!Shell_NotifyIconW(NimModify, ref data))
        {
            DiagnosticsLog.Write($"Failed to update tray icon state (Win32 error {Marshal.GetLastWin32Error()}).");
        }

        RebuildMenu();
    }

    private IntPtr? HandleWindowMessage(uint message, IntPtr wParam, IntPtr lParam)
    {
        if (_taskbarCreatedMessage != 0 && message == _taskbarCreatedMessage)
        {
            var data = CreateNotifyIconData(NifMessage | NifIcon | NifTip | NifShowTip);
            if (Shell_NotifyIconW(NimAdd, ref data))
            {
                data.uTimeoutOrVersion = NotifyIconVersion4;
                Shell_NotifyIconW(NimSetVersion, ref data);
                UpdateState();
            }
            return IntPtr.Zero;
        }

        if (message != TrayCallbackMessage)
        {
            return null;
        }

        var notification = unchecked((uint)lParam.ToInt32());
        switch (notification)
        {
            case WmLButtonUp:
            case WmLButtonDoubleClick:
            case NinSelect:
            case NinKeySelect:
                ToggleWindowRequested?.Invoke(this, EventArgs.Empty);
                return IntPtr.Zero;
            case WmRButtonUp:
            case WmContextMenu:
                ShowContextMenu();
                return IntPtr.Zero;
            default:
                return IntPtr.Zero;
        }
    }

    private void ShowContextMenu()
    {
        if (_window is null || _menu == IntPtr.Zero)
        {
            return;
        }

        RebuildMenu();
        if (!GetCursorPos(out var point))
        {
            return;
        }

        SetForegroundWindow(_window.Handle);
        var command = TrackPopupMenuEx(
            _menu,
            TpmRightButton | TpmBottomAlign | TpmNonNotify | TpmReturnCommand,
            point.X,
            point.Y,
            _window.Handle,
            IntPtr.Zero);
        if (command != 0)
        {
            HandleMenuCommand(command);
        }
    }

    private void RebuildMenu()
    {
        if (_menu == IntPtr.Zero)
        {
            return;
        }

        while (GetMenuItemCount(_menu) > 0)
        {
            DeleteMenu(_menu, 0, MfByPosition);
        }

        AppendMenuW(_menu, MfString, new UIntPtr((uint)CommandToggleWindow), _isWindowHidden() ? "Show window" : "Hide window");
        AppendMenuW(
            _menu,
            MfString | (_viewModel.HideWindowWhenRecording ? MfChecked : 0),
            new UIntPtr((uint)CommandHideWhenRecording),
            "Hide window when recording starts");
        AppendMenuW(_menu, MfSeparator, UIntPtr.Zero, string.Empty);

        switch (_viewModel.SelectedPage)
        {
            case "record":
                AppendCommand(
                    _viewModel.ToggleRecordingCommand,
                    CommandToggleRecording,
                    _viewModel.IsRecording ? "Stop recording" : "Start recording");
                AppendCommand(
                    _viewModel.PauseResumeCommand,
                    CommandPauseResume,
                    _viewModel.IsPaused ? "Unpause recording" : "Pause recording");
                break;
            case "replay":
                AppendCommand(
                    _viewModel.ToggleReplayCommand,
                    CommandToggleReplay,
                    _viewModel.IsReplaying ? "Stop replay" : "Start replay");
                AppendCommand(
                    _viewModel.SaveReplayCommand,
                    CommandSaveReplay,
                    "Save replay");
                break;
            case "stream":
                AppendCommand(
                    _viewModel.ToggleStreamingCommand,
                    CommandToggleStreaming,
                    _viewModel.IsStreaming ? "Stop streaming" : "Start streaming");
                break;
        }

        AppendMenuW(_menu, MfSeparator, UIntPtr.Zero, string.Empty);
        AppendMenuW(_menu, MfString, new UIntPtr((uint)CommandExit), "Exit");
    }

    private void AppendCommand(ICommand command, int id, string text)
    {
        var enabled = command.CanExecute(null);
        AppendMenuW(_menu, MfString | (enabled ? 0 : MfDisabled | MfGrayed), new UIntPtr((uint)id), text);
    }

    private void HandleMenuCommand(int command)
    {
        switch (command)
        {
            case CommandToggleWindow:
                ToggleWindowRequested?.Invoke(this, EventArgs.Empty);
                break;
            case CommandHideWhenRecording:
                _viewModel.HideWindowWhenRecording = !_viewModel.HideWindowWhenRecording;
                break;
            case CommandToggleRecording:
                ExecuteIfAllowed(_viewModel.ToggleRecordingCommand);
                break;
            case CommandPauseResume:
                ExecuteIfAllowed(_viewModel.PauseResumeCommand);
                break;
            case CommandToggleReplay:
                ExecuteIfAllowed(_viewModel.ToggleReplayCommand);
                break;
            case CommandSaveReplay:
                ExecuteIfAllowed(_viewModel.SaveReplayCommand);
                break;
            case CommandToggleStreaming:
                ExecuteIfAllowed(_viewModel.ToggleStreamingCommand);
                break;
            case CommandExit:
                ExitRequested?.Invoke(this, EventArgs.Empty);
                break;
        }

        UpdateState();
    }

    private static void ExecuteIfAllowed(ICommand command)
    {
        if (command.CanExecute(null))
        {
            command.Execute(null);
        }
    }

    private NOTIFYICONDATAW CreateNotifyIconData(uint flags)
    {
        return new NOTIFYICONDATAW
        {
            cbSize = (uint)Marshal.SizeOf<NOTIFYICONDATAW>(),
            hWnd = _window?.Handle ?? IntPtr.Zero,
            uID = TrayIconId,
            uFlags = flags,
            uCallbackMessage = TrayCallbackMessage,
            hIcon = _icon,
            szTip = CurrentTooltip(),
        };
    }

    private string CurrentTooltip()
    {
        var state = _viewModel.IsRecording
            ? _viewModel.IsPaused ? "Recording paused" : "Recording active"
            : _viewModel.IsReplaying
                ? "Replay active"
                : _viewModel.IsStreaming
                    ? "Streaming active"
                    : "Idle";
        var tooltip = $"GPU Screen Recorder — {state}";
        return tooltip.Length > 127 ? tooltip[..127] : tooltip;
    }

    private static IntPtr LoadApplicationIcon(IntPtr windowHandle, out bool ownsIcon)
    {
        ownsIcon = false;
        var iconPath = Path.Combine(AppContext.BaseDirectory, "Assets", "AppIcon.ico");
        if (File.Exists(iconPath))
        {
            var dpi = windowHandle != IntPtr.Zero ? GetDpiForWindow(windowHandle) : 96u;
            var width = GetSystemMetricsForDpi(SmCxSmIcon, dpi);
            var height = GetSystemMetricsForDpi(SmCySmIcon, dpi);
            var loaded = LoadImageW(
                IntPtr.Zero,
                iconPath,
                ImageIcon,
                width > 0 ? width : 16,
                height > 0 ? height : 16,
                LrLoadFromFile);
            if (loaded != IntPtr.Zero)
            {
                ownsIcon = true;
                return loaded;
            }
        }

        var processPath = Environment.ProcessPath;
        if (!string.IsNullOrWhiteSpace(processPath))
        {
            var extracted = ExtractIconExW(processPath, 0, out var largeIcon, out var smallIcon, 1);
            if (extracted > 0 && smallIcon != IntPtr.Zero)
            {
                if (largeIcon != IntPtr.Zero)
                {
                    DestroyIcon(largeIcon);
                }

                ownsIcon = true;
                return smallIcon;
            }

            if (extracted > 0 && largeIcon != IntPtr.Zero)
            {
                ownsIcon = true;
                return largeIcon;
            }
        }

        return LoadIconW(IntPtr.Zero, new IntPtr(32512));
    }

    private void DisposePartial()
    {
        if (_initialized && _window is not null)
        {
            var data = CreateNotifyIconData(0);
            Shell_NotifyIconW(NimDelete, ref data);
        }

        _initialized = false;
        if (_menu != IntPtr.Zero)
        {
            DestroyMenu(_menu);
            _menu = IntPtr.Zero;
        }

        if (_ownsIcon && _icon != IntPtr.Zero)
        {
            DestroyIcon(_icon);
        }
        _icon = IntPtr.Zero;
        _ownsIcon = false;

        _window?.Dispose();
        _window = null;
    }

    public void Dispose()
    {
        if (_disposed)
        {
            return;
        }

        _disposed = true;
        DisposePartial();
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct NOTIFYICONDATAW
    {
        public uint cbSize;
        public IntPtr hWnd;
        public uint uID;
        public uint uFlags;
        public uint uCallbackMessage;
        public IntPtr hIcon;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)]
        public string szTip;
        public uint dwState;
        public uint dwStateMask;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)]
        public string szInfo;
        public uint uTimeoutOrVersion;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 64)]
        public string szInfoTitle;
        public uint dwInfoFlags;
        public Guid guidItem;
        public IntPtr hBalloonIcon;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct POINT
    {
        public int X;
        public int Y;
    }

    [DllImport("shell32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool Shell_NotifyIconW(uint message, ref NOTIFYICONDATAW data);

    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    private static extern uint ExtractIconExW(string file, int iconIndex, out IntPtr largeIcon, out IntPtr smallIcon, uint icons);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern IntPtr LoadIconW(IntPtr instance, IntPtr iconName);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr LoadImageW(IntPtr instance, string name, uint type, int width, int height, uint load);

    [DllImport("user32.dll")]
    private static extern int GetSystemMetricsForDpi(int index, uint dpi);

    [DllImport("user32.dll")]
    private static extern uint GetDpiForWindow(IntPtr windowHandle);

    [DllImport("user32.dll")]
    private static extern bool DestroyIcon(IntPtr icon);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern IntPtr CreatePopupMenu();

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern bool AppendMenuW(IntPtr menu, uint flags, UIntPtr idNewItem, string newItem);

    [DllImport("user32.dll")]
    private static extern bool DeleteMenu(IntPtr menu, uint position, uint flags);

    [DllImport("user32.dll")]
    private static extern int GetMenuItemCount(IntPtr menu);

    [DllImport("user32.dll")]
    private static extern bool DestroyMenu(IntPtr menu);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern uint RegisterWindowMessageW(string message);

    [DllImport("user32.dll")]
    private static extern bool GetCursorPos(out POINT point);

    [DllImport("user32.dll")]
    private static extern bool SetForegroundWindow(IntPtr windowHandle);

    [DllImport("user32.dll")]
    private static extern int TrackPopupMenuEx(IntPtr menu, uint flags, int x, int y, IntPtr windowHandle, IntPtr templateParameters);
}
