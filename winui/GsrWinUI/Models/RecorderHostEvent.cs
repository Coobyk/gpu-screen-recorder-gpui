namespace GsrWinUI.Models;

public enum RecorderHostEventKind
{
    Started,
    Paused,
    Resumed,
    ReplaySaveRequested,
    ReplaySaveCompleted,
    ReplaySaveFailed,
    CommandError,
    Exit,
}

public sealed class RecorderHostEvent
{
    public required RecorderHostEventKind Kind { get; init; }
    public int ExitCode { get; init; }
    public bool Success { get; init; }
    public string? ErrorMessage { get; init; }
    public string? Command { get; init; }
    public string? OutputPath { get; init; }
}
