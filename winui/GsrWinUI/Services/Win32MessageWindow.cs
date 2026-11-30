using System.ComponentModel;
using System.Runtime.InteropServices;

namespace GsrWinUI.Services;

internal sealed class Win32MessageWindow : IDisposable
{
    private static readonly IntPtr HwndMessage = new(-3);

    private readonly WndProcDelegate _wndProc;
    private readonly Func<uint, IntPtr, IntPtr, IntPtr?> _messageHandler;
    private readonly string _className;
    private readonly IntPtr _instanceHandle;
    private bool _disposed;

    public Win32MessageWindow(string classNamePrefix, Func<uint, IntPtr, IntPtr, IntPtr?> messageHandler, bool messageOnly = true)
    {
        _messageHandler = messageHandler;
        _className = $"{classNamePrefix}-{Guid.NewGuid():N}";
        _wndProc = WindowProcedure;
        _instanceHandle = GetModuleHandleW(null);

        var windowClass = new WNDCLASSW
        {
            lpfnWndProc = Marshal.GetFunctionPointerForDelegate(_wndProc),
            hInstance = _instanceHandle,
            lpszClassName = _className,
        };

        if (RegisterClassW(ref windowClass) == 0)
        {
            throw new Win32Exception(Marshal.GetLastWin32Error(), "Failed to register the hidden Win32 window class.");
        }

        const uint wsExToolWindow = 0x00000080;
        Handle = CreateWindowExW(
            messageOnly ? 0 : wsExToolWindow,
            _className,
            string.Empty,
            0,
            0,
            0,
            0,
            0,
            messageOnly ? HwndMessage : IntPtr.Zero,
            IntPtr.Zero,
            _instanceHandle,
            IntPtr.Zero);
        if (Handle == IntPtr.Zero)
        {
            var error = Marshal.GetLastWin32Error();
            UnregisterClassW(_className, _instanceHandle);
            throw new Win32Exception(error, "Failed to create the hidden Win32 message window.");
        }
    }

    public IntPtr Handle { get; private set; }

    private IntPtr WindowProcedure(IntPtr windowHandle, uint message, IntPtr wParam, IntPtr lParam)
    {
        try
        {
            var handled = _messageHandler(message, wParam, lParam);
            return handled ?? DefWindowProcW(windowHandle, message, wParam, lParam);
        }
        catch (Exception exception)
        {
            DiagnosticsLog.Write($"Hidden window message handler failed: {exception.Message}");
            return DefWindowProcW(windowHandle, message, wParam, lParam);
        }
    }

    public void Dispose()
    {
        if (_disposed)
        {
            return;
        }

        _disposed = true;
        if (Handle != IntPtr.Zero)
        {
            DestroyWindow(Handle);
            Handle = IntPtr.Zero;
        }

        UnregisterClassW(_className, _instanceHandle);
    }

    private delegate IntPtr WndProcDelegate(IntPtr windowHandle, uint message, IntPtr wParam, IntPtr lParam);

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct WNDCLASSW
    {
        public uint style;
        public IntPtr lpfnWndProc;
        public int cbClsExtra;
        public int cbWndExtra;
        public IntPtr hInstance;
        public IntPtr hIcon;
        public IntPtr hCursor;
        public IntPtr hbrBackground;
        public IntPtr lpszMenuName;
        [MarshalAs(UnmanagedType.LPWStr)]
        public string lpszClassName;
    }

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern ushort RegisterClassW(ref WNDCLASSW windowClass);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr CreateWindowExW(
        uint exStyle,
        string className,
        string windowName,
        uint style,
        int x,
        int y,
        int width,
        int height,
        IntPtr parent,
        IntPtr menu,
        IntPtr instance,
        IntPtr parameter);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool DestroyWindow(IntPtr windowHandle);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool UnregisterClassW(string className, IntPtr instance);

    [DllImport("user32.dll")]
    private static extern IntPtr DefWindowProcW(IntPtr windowHandle, uint message, IntPtr wParam, IntPtr lParam);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
    private static extern IntPtr GetModuleHandleW(string? moduleName);
}
