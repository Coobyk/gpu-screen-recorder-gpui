using System.Diagnostics;
using System.Text;
using System.Text.Json;
using System.Text.RegularExpressions;
using GsrWinUI.Models;

namespace GsrWinUI.Services;

public sealed class RecorderHostService : IDisposable
{
    private static readonly Regex ExitEventRegex = new(
        "^event exit code=(-?\\d+) success=(true|false)(?: error=(\"(?:\\\\.|[^\"\\\\])*\"))?$",
        RegexOptions.Compiled | RegexOptions.CultureInvariant);

    private static readonly Regex CommandErrorRegex = new(
        "^event command-error command=(\"(?:\\\\.|[^\"\\\\])*\") error=(\"(?:\\\\.|[^\"\\\\])*\")$",
        RegexOptions.Compiled | RegexOptions.CultureInvariant);

    private static readonly Regex ReplaySaveCompletedRegex = new(
        "^event replay-save-completed path=(\"(?:\\\\.|[^\"\\\\])*\")$",
        RegexOptions.Compiled | RegexOptions.CultureInvariant);

    private static readonly Regex ReplaySaveFailedRegex = new(
        "^event replay-save-failed error=(\"(?:\\\\.|[^\"\\\\])*\")$",
        RegexOptions.Compiled | RegexOptions.CultureInvariant);

    private const int MaxStdinArguments = 512;

    private readonly SemaphoreSlim _stdinLock = new(1, 1);
    private readonly object _processLock = new();
    private Process? _process;
    private Task? _stdoutTask;
    private Task? _stderrTask;
    private readonly StringBuilder _stderr = new();
    private bool _sawExitEvent;
    private bool _disposed;

    public event EventHandler<RecorderHostEvent>? EventReceived;

    public bool IsProcessRunning
    {
        get
        {
            lock (_processLock)
            {
                return _process is not null && IsRunning(_process);
            }
        }
    }

    public async Task<HostInfo> QueryInfoAsync(string hostPath, CancellationToken cancellationToken = default)
    {
        var startInfo = new ProcessStartInfo
        {
            FileName = hostPath,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            UseShellExecute = false,
            CreateNoWindow = true,
        };
        startInfo.ArgumentList.Add("--info");

        using var process = Process.Start(startInfo) ?? throw new InvalidOperationException("Failed to start gsr-recorder-host.");
        var stdoutTask = process.StandardOutput.ReadToEndAsync(cancellationToken);
        var stderrTask = process.StandardError.ReadToEndAsync(cancellationToken);
        await process.WaitForExitAsync(cancellationToken);
        var stdout = await stdoutTask;
        var stderr = await stderrTask;

        if (process.ExitCode != 0)
        {
            throw new InvalidOperationException(
                string.IsNullOrWhiteSpace(stderr)
                    ? $"gsr-recorder-host --info exited with code {process.ExitCode}."
                    : $"gsr-recorder-host --info failed: {stderr.Trim()}");
        }

        return ParseInfoJson(stdout);
    }

    public async Task StartAsync(string hostPath, IReadOnlyList<string> recorderArguments)
    {
        ThrowIfDisposed();
        ValidateInitializationArguments(recorderArguments);
        if (IsProcessRunning)
        {
            throw new InvalidOperationException("A recorder process is already running.");
        }

        CleanupProcessReferences();
        var startInfo = new ProcessStartInfo
        {
            FileName = hostPath,
            RedirectStandardInput = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            UseShellExecute = false,
            CreateNoWindow = true,
            StandardInputEncoding = new UTF8Encoding(false),
            StandardOutputEncoding = Encoding.UTF8,
            StandardErrorEncoding = Encoding.UTF8,
        };
        startInfo.ArgumentList.Add("run");
        startInfo.ArgumentList.Add("--stdin-args");

        var process = Process.Start(startInfo) ?? throw new InvalidOperationException("Failed to start gsr-recorder-host.");
        lock (_stderr)
        {
            _stderr.Clear();
        }
        _sawExitEvent = false;
        lock (_processLock)
        {
            _process = process;
        }

        _stdoutTask = Task.Run(() => ReadStandardOutputAsync(process));
        _stderrTask = Task.Run(() => ReadStandardErrorAsync(process));

        try
        {
            await WriteInitializationFrameAsync(process, recorderArguments);
        }
        catch
        {
            // The host cannot have started capture unless the complete frame was
            // written. Closing the pipe makes the incomplete initialization fail
            // immediately without putting recorder arguments on a command line.
            CleanupProcessReferences();
            throw;
        }
    }

    private static void ValidateInitializationArguments(IReadOnlyList<string> recorderArguments)
    {
        if (recorderArguments.Count > MaxStdinArguments)
        {
            throw new InvalidOperationException($"Too many recorder arguments were generated; the host accepts at most {MaxStdinArguments}.");
        }

        for (var index = 0; index < recorderArguments.Count; index++)
        {
            if (recorderArguments[index].Contains('\n', StringComparison.Ordinal))
            {
                throw new InvalidOperationException($"Recorder argument {index + 1} contains a line feed, which cannot be represented in the host initialization protocol.");
            }
        }
    }

    private async Task WriteInitializationFrameAsync(Process process, IReadOnlyList<string> recorderArguments)
    {
        await _stdinLock.WaitAsync();
        try
        {
            await process.StandardInput.WriteLineAsync($"args {recorderArguments.Count.ToString(System.Globalization.CultureInfo.InvariantCulture)}");
            foreach (var argument in recorderArguments)
            {
                await process.StandardInput.WriteLineAsync(argument);
            }
            await process.StandardInput.FlushAsync();
        }
        finally
        {
            _stdinLock.Release();
        }
    }

    public async Task SendCommandAsync(string command)
    {
        ThrowIfDisposed();
        Process? process;
        lock (_processLock)
        {
            process = _process;
        }

        if (process is null || process.HasExited)
        {
            throw new InvalidOperationException("The recorder is not running.");
        }

        await _stdinLock.WaitAsync();
        try
        {
            await process.StandardInput.WriteLineAsync(command);
            await process.StandardInput.FlushAsync();
        }
        finally
        {
            _stdinLock.Release();
        }
    }

    public async Task StopAsync()
    {
        Process? process;
        Task? stdoutTask;
        Task? stderrTask;
        lock (_processLock)
        {
            process = _process;
            stdoutTask = _stdoutTask;
            stderrTask = _stderrTask;
        }

        if (process is null)
        {
            return;
        }

        if (IsRunning(process))
        {
            try
            {
                await SendCommandAsync("stop");
            }
            catch (IOException)
            {
            }
            catch (InvalidOperationException)
            {
            }

            // Closing stdin is both a compatibility-safe shutdown signal and a
            // backstop if the stop line could not be written. The host treats
            // EOF as a controlled stop request and still finalizes its output.
            CloseStandardInput(process);

            // Finalizing MP4/MOV output can legitimately take longer than any
            // fixed timeout. Never kill the host here: a timeout kill can make
            // the recorded file unreadable. This wait is asynchronous, so the
            // UI thread remains responsive while the backend finishes.
            await process.WaitForExitAsync();
        }

        // Process exit can win the race with stdout parsing. Await the reader so
        // the real exit/replay events are delivered before StopAsync completes.
        if (stdoutTask is not null)
        {
            await stdoutTask;
        }
        if (stderrTask is not null)
        {
            await stderrTask;
        }
    }

    public async Task ShutdownAsync()
    {
        try
        {
            await StopAsync();
        }
        finally
        {
            CleanupProcessReferences();
        }
    }

    /// <summary>
    /// Last-resort, non-blocking shutdown used when the window is already being
    /// closed. Closing stdin asks the host to perform the same controlled stop
    /// and finalization as an explicit stop command. No fixed-deadline kill is
    /// used because that can destroy the output being finalized.
    /// </summary>
    public void CloseForShutdown()
    {
        CleanupProcessReferences();
    }

    private static bool IsRunning(Process process)
    {
        try
        {
            return !process.HasExited;
        }
        catch (InvalidOperationException)
        {
            return false;
        }
    }

    private static void CloseStandardInput(Process process)
    {
        try
        {
            process.StandardInput.Close();
        }
        catch (IOException)
        {
        }
        catch (InvalidOperationException)
        {
        }
    }

    private async Task ReadStandardOutputAsync(Process process)
    {
        try
        {
            while (await process.StandardOutput.ReadLineAsync() is { } line)
            {
                var recorderEvent = ParseEvent(line);
                if (recorderEvent is null)
                {
                    continue;
                }

                if (recorderEvent.Kind == RecorderHostEventKind.Exit)
                {
                    _sawExitEvent = true;
                }

                EventReceived?.Invoke(this, recorderEvent);
            }
        }
        catch (IOException)
        {
        }
        catch (ObjectDisposedException)
        {
        }

        if (!_sawExitEvent)
        {
            var exitCode = -1;
            try
            {
                if (process.HasExited)
                {
                    exitCode = process.ExitCode;
                }
            }
            catch (InvalidOperationException)
            {
            }

            EventReceived?.Invoke(this, new RecorderHostEvent
            {
                Kind = RecorderHostEventKind.Exit,
                ExitCode = exitCode,
                Success = false,
                ErrorMessage = StderrSummary("The recorder host ended without an exit event."),
            });
        }
    }

    private async Task ReadStandardErrorAsync(Process process)
    {
        var buffer = new char[1024];
        try
        {
            while (true)
            {
                var count = await process.StandardError.ReadAsync(buffer, 0, buffer.Length);
                if (count == 0)
                {
                    break;
                }

                lock (_stderr)
                {
                    if (_stderr.Length < 8192)
                    {
                        _stderr.Append(buffer, 0, Math.Min(count, 8192 - _stderr.Length));
                    }
                }
            }
        }
        catch (IOException)
        {
        }
        catch (ObjectDisposedException)
        {
        }
    }

    private string StderrSummary(string fallback)
    {
        lock (_stderr)
        {
            var stderr = _stderr.ToString().Trim();
            return string.IsNullOrWhiteSpace(stderr) ? fallback : stderr;
        }
    }

    private static RecorderHostEvent? ParseEvent(string line)
    {
        switch (line)
        {
            case "event started":
                return new RecorderHostEvent { Kind = RecorderHostEventKind.Started, Success = true };
            case "event paused":
                return new RecorderHostEvent { Kind = RecorderHostEventKind.Paused, Success = true };
            case "event resumed":
                return new RecorderHostEvent { Kind = RecorderHostEventKind.Resumed, Success = true };
            case "event replay-save-requested":
                return new RecorderHostEvent { Kind = RecorderHostEventKind.ReplaySaveRequested, Success = true };
        }

        var exitMatch = ExitEventRegex.Match(line);
        if (exitMatch.Success)
        {
            return new RecorderHostEvent
            {
                Kind = RecorderHostEventKind.Exit,
                ExitCode = int.Parse(exitMatch.Groups[1].Value),
                Success = exitMatch.Groups[2].Value == "true",
                ErrorMessage = exitMatch.Groups[3].Success ? DecodeJsonString(exitMatch.Groups[3].Value) : null,
            };
        }

        var commandErrorMatch = CommandErrorRegex.Match(line);
        if (commandErrorMatch.Success)
        {
            return new RecorderHostEvent
            {
                Kind = RecorderHostEventKind.CommandError,
                Command = DecodeJsonString(commandErrorMatch.Groups[1].Value),
                ErrorMessage = DecodeJsonString(commandErrorMatch.Groups[2].Value),
            };
        }

        var replayCompletedMatch = ReplaySaveCompletedRegex.Match(line);
        if (replayCompletedMatch.Success)
        {
            return new RecorderHostEvent
            {
                Kind = RecorderHostEventKind.ReplaySaveCompleted,
                Success = true,
                OutputPath = DecodeJsonString(replayCompletedMatch.Groups[1].Value),
            };
        }

        var replayFailedMatch = ReplaySaveFailedRegex.Match(line);
        if (replayFailedMatch.Success)
        {
            return new RecorderHostEvent
            {
                Kind = RecorderHostEventKind.ReplaySaveFailed,
                Success = false,
                ErrorMessage = DecodeJsonString(replayFailedMatch.Groups[1].Value),
            };
        }

        return null;
    }

    private static string? DecodeJsonString(string token)
    {
        try
        {
            using var document = JsonDocument.Parse(token);
            return document.RootElement.ValueKind == JsonValueKind.String
                ? document.RootElement.GetString()
                : token;
        }
        catch (JsonException)
        {
            return token;
        }
    }

    private static HostInfo ParseInfoJson(string json)
    {
        using var document = JsonDocument.Parse(json);
        var root = document.RootElement;
        var info = new HostInfo
        {
            Backend = GetString(root, "backend"),
            Supported = GetBoolean(root, "supported"),
            ProbeStatus = GetString(root, "probe_status"),
            DisplayServer = GetString(root, "display_server"),
            SupportsAppAudio = GetBoolean(root, "supports_app_audio"),
        };

        if (root.TryGetProperty("gpu", out var gpu) && gpu.ValueKind == JsonValueKind.Object)
        {
            info.GpuVendor = GetString(gpu, "vendor");
        }

        if (root.TryGetProperty("video_codecs", out var codecs) && codecs.ValueKind == JsonValueKind.Object)
        {
            info.VideoCodecs = new VideoCodecSupport
            {
                H264 = GetBoolean(codecs, "h264"),
                H264Software = GetBoolean(codecs, "h264_software"),
                Hevc = GetBoolean(codecs, "hevc"),
                HevcHdr = GetBoolean(codecs, "hevc_hdr"),
                Hevc10Bit = GetBoolean(codecs, "hevc_10bit"),
                Av1 = GetBoolean(codecs, "av1"),
                Av1Hdr = GetBoolean(codecs, "av1_hdr"),
                Av110Bit = GetBoolean(codecs, "av1_10bit"),
                Vp8 = GetBoolean(codecs, "vp8"),
                Vp9 = GetBoolean(codecs, "vp9"),
            };
        }

        if (root.TryGetProperty("monitors", out var monitors) && monitors.ValueKind == JsonValueKind.Array)
        {
            foreach (var monitor in monitors.EnumerateArray())
            {
                info.Monitors.Add(new MonitorInfo
                {
                    Name = GetString(monitor, "name"),
                    Width = GetInt32(monitor, "width"),
                    Height = GetInt32(monitor, "height"),
                });
            }
        }

        if (root.TryGetProperty("audio_devices", out var audioDevices) && audioDevices.ValueKind == JsonValueKind.Array)
        {
            foreach (var device in audioDevices.EnumerateArray())
            {
                info.AudioDevices.Add(new AudioDeviceInfo
                {
                    Id = GetString(device, "id"),
                    Description = GetString(device, "description"),
                });
            }
        }

        if (root.TryGetProperty("application_audio", out var applications) && applications.ValueKind == JsonValueKind.Array)
        {
            foreach (var application in applications.EnumerateArray())
            {
                if (application.ValueKind == JsonValueKind.String)
                {
                    var value = application.GetString();
                    if (!string.IsNullOrWhiteSpace(value))
                    {
                        info.ApplicationAudio.Add(value);
                    }
                }
            }
        }

        if (root.TryGetProperty("containers", out var containers) && containers.ValueKind == JsonValueKind.Array)
        {
            foreach (var container in containers.EnumerateArray())
            {
                if (container.ValueKind == JsonValueKind.String)
                {
                    var value = container.GetString();
                    if (!string.IsNullOrWhiteSpace(value))
                    {
                        info.Containers.Add(value);
                    }
                }
            }
        }

        return info;
    }

    private static string GetString(JsonElement element, string property)
    {
        return element.TryGetProperty(property, out var value) && value.ValueKind == JsonValueKind.String
            ? value.GetString() ?? string.Empty
            : string.Empty;
    }

    private static bool GetBoolean(JsonElement element, string property)
    {
        return element.TryGetProperty(property, out var value) && value.ValueKind == JsonValueKind.True;
    }

    private static int GetInt32(JsonElement element, string property)
    {
        return element.TryGetProperty(property, out var value) && value.ValueKind == JsonValueKind.Number && value.TryGetInt32(out var result)
            ? result
            : 0;
    }

    private void CleanupProcessReferences()
    {
        Process? process;
        lock (_processLock)
        {
            process = _process;
            _process = null;
            _stdoutTask = null;
            _stderrTask = null;
        }

        if (process is not null)
        {
            CloseStandardInput(process);
            process.Dispose();
        }
    }

    private void ThrowIfDisposed() => ObjectDisposedException.ThrowIf(_disposed, this);

    public void Dispose()
    {
        if (_disposed)
        {
            return;
        }

        _disposed = true;
        CleanupProcessReferences();
        _stdinLock.Dispose();
    }
}
