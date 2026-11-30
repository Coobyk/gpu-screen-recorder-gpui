using System.Diagnostics;

namespace GsrWinUI.Services;

internal static class DiagnosticsLog
{
    private static readonly object Sync = new();
    private static readonly bool Enabled = string.Equals(
        Environment.GetEnvironmentVariable("GSRWINUI_DIAGNOSTICS"),
        "1",
        StringComparison.Ordinal);

    public static void Write(string message)
    {
        Debug.WriteLine(message);
        if (!Enabled)
        {
            return;
        }

        try
        {
            var directory = Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
                "GsrWinUI");
            Directory.CreateDirectory(directory);
            var path = Path.Combine(directory, "diagnostics.log");
            lock (Sync)
            {
                File.AppendAllText(path, $"{DateTimeOffset.Now:O} {message}{Environment.NewLine}");
            }
        }
        catch (IOException)
        {
        }
        catch (UnauthorizedAccessException)
        {
        }
    }
}
