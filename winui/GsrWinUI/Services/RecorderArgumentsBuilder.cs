using GsrWinUI.Models;
using GsrWinUI.ViewModels;

namespace GsrWinUI.Services;

public sealed class CaptureArgumentInput
{
    public required CaptureRunMode Mode { get; set; }
    public required string Target { get; set; }
    public required string Container { get; set; }
    public required string Codec { get; set; }
    public required string Quality { get; set; }
    public required string ColorRange { get; set; }
    public required string FramerateMode { get; set; }
    public required int Fps { get; set; }
    public required int VideoBitrate { get; set; }
    public required int VideoWidth { get; set; }
    public required int VideoHeight { get; set; }
    public required bool ChangeVideoResolution { get; set; }
    public required bool RecordCursor { get; set; }
    public required bool RestorePortalSession { get; set; }
    public required bool Overclock { get; set; }
    public required bool MergeAudioTracks { get; set; }
    public required bool InvertApplicationAudio { get; set; }
    public required IReadOnlyList<(AudioSourceInputKind Kind, string Name)> AudioSources { get; set; }
    public required string SaveDirectory { get; set; }
    public required int ReplaySeconds { get; set; }
    public required string StreamService { get; set; }
    public required string TwitchKey { get; set; }
    public required string YoutubeKey { get; set; }
    public required string CustomStreamUrl { get; set; }
    public required VideoCodecSupport CodecSupport { get; set; }
}

public sealed class CaptureArgumentResult
{
    public List<string> Arguments { get; } = [];
    public List<string> Errors { get; } = [];
    public string Output { get; private set; } = string.Empty;
    public string? RecordingFileName { get; private set; }

    public bool Success => Errors.Count == 0;

    public void SetOutput(string output, string? recordingFileName = null)
    {
        Output = output;
        RecordingFileName = recordingFileName;
    }
}

public static class RecorderArgumentsBuilder
{
    private static readonly HashSet<string> Containers = new(StringComparer.Ordinal)
    {
        "mp4", "mov", "flv", "matroska", "mkv",
    };

    public static CaptureArgumentResult Build(CaptureArgumentInput input)
    {
        var result = new CaptureArgumentResult();

        if (string.IsNullOrWhiteSpace(input.Target))
        {
            result.Errors.Add("Select a monitor before starting capture.");
        }

        if (input.Fps is < 1 or > 500)
        {
            result.Errors.Add("Frame rate must be between 1 and 500 FPS.");
        }

        if (input.VideoBitrate is < 1 or > 500_000)
        {
            result.Errors.Add("Video bitrate must be between 1 and 500000 kbps.");
        }

        if (input.ChangeVideoResolution &&
            (input.VideoWidth is < 5 or > 10_000 || input.VideoHeight is < 5 or > 10_000))
        {
            result.Errors.Add("Scaled video width and height must each be between 5 and 10000 pixels.");
        }

        if (input.Mode == CaptureRunMode.Replay && input.ReplaySeconds is < 5 or > 1200)
        {
            result.Errors.Add("Replay length must be between 5 and 1200 seconds.");
        }

        if (!string.IsNullOrWhiteSpace(input.FramerateMode) &&
            input.FramerateMode is not ("auto" or "cfr"))
        {
            result.Errors.Add("The native Windows backend supports only Auto and Constant frame-rate modes; Variable frame rate is not available.");
        }

        var container = string.IsNullOrWhiteSpace(input.Container) ? "mp4" : input.Container;
        if (!Containers.Contains(container))
        {
            result.Errors.Add($"Container '{container}' is not supported by the native Windows backend. Use MP4, MOV, Matroska (MKV), or FLV.");
        }

        var selectedCodec = string.IsNullOrWhiteSpace(input.Codec) ? "auto" : input.Codec;
        if (selectedCodec is not ("auto" or "h264" or "hevc" or "h264_software"))
        {
            result.Errors.Add($"Video codec '{selectedCodec}' is not supported by the native Windows backend. Use Auto, H.264, HEVC, or H.264 software encoding.");
        }

        if (selectedCodec == "h264" && !input.CodecSupport.H264)
        {
            result.Errors.Add("Hardware H.264 encoding was reported as unavailable by the backend. Select Auto or H.264 software encoding.");
        }
        else if (selectedCodec == "hevc" && !input.CodecSupport.Hevc)
        {
            result.Errors.Add("Hardware HEVC encoding was reported as unavailable by the backend. Select H.264 or Auto.");
        }
        else if (selectedCodec == "h264_software" && !input.CodecSupport.H264Software)
        {
            result.Errors.Add("The H.264 software encoder was reported as unavailable by the backend.");
        }

        var encoder = "gpu";
        var effectiveCodec = selectedCodec;
        if (selectedCodec == "h264_software" ||
            (selectedCodec == "auto" && input.CodecSupport.HasNoHardwareCodec))
        {
            effectiveCodec = "h264";
            encoder = "cpu";
        }

        var tracks = BuildAudioTracks(input, result.Errors);
        ValidateAudioTrackCombinations(tracks, result.Errors);
        var splitAudio = !input.MergeAudioTracks;

        if ((container == "mp4" || container == "mov") && splitAudio && tracks.Count > 1)
        {
            result.Errors.Add($"Cannot use {container.ToUpperInvariant()} on Windows with multiple output audio tracks. Merge audio tracks or use Matroska (MKV).");
        }

        if (container == "flv")
        {
            if (effectiveCodec.StartsWith("hevc", StringComparison.Ordinal))
            {
                result.Errors.Add("Cannot use FLV on Windows with HEVC video. FLV supports only H.264; select H.264/Auto or choose MP4, MOV, or Matroska.");
            }

            if (splitAudio && tracks.Count > 1)
            {
                result.Errors.Add("Cannot use FLV on Windows with multiple output audio tracks. Merge audio tracks, remove extra tracks, or use Matroska (MKV).");
            }
        }

        if (input.Mode == CaptureRunMode.Streaming)
        {
            if (effectiveCodec is not ("auto" or "h264"))
            {
                result.Errors.Add("RTMP streaming on Windows supports only H.264 video. Select H.264 or Auto.");
            }

            if (splitAudio && tracks.Count > 1)
            {
                result.Errors.Add("RTMP streaming supports only one audio track. Merge audio tracks or remove extra audio tracks.");
            }

            container = "flv";
        }

        var output = string.Empty;
        string? recordingFileName = null;
        switch (input.Mode)
        {
            case CaptureRunMode.Recording:
            {
                if (string.IsNullOrWhiteSpace(input.SaveDirectory))
                {
                    result.Errors.Add("Choose a recording save directory.");
                    break;
                }

                try
                {
                    Directory.CreateDirectory(input.SaveDirectory);
                }
                catch (Exception exception) when (exception is IOException or UnauthorizedAccessException or ArgumentException or NotSupportedException)
                {
                    result.Errors.Add($"Failed to create recording directory '{input.SaveDirectory}': {exception.Message}");
                    break;
                }

                var extension = ContainerExtension(container);
                recordingFileName = Path.Combine(
                    input.SaveDirectory,
                    $"Video_{DateTime.UtcNow:yyyy-MM-dd_HH-mm-ss}.{extension}");
                output = recordingFileName;
                break;
            }
            case CaptureRunMode.Replay:
            {
                if (string.IsNullOrWhiteSpace(input.SaveDirectory))
                {
                    result.Errors.Add("Choose a replay save directory.");
                    break;
                }

                try
                {
                    Directory.CreateDirectory(input.SaveDirectory);
                }
                catch (Exception exception) when (exception is IOException or UnauthorizedAccessException or ArgumentException or NotSupportedException)
                {
                    result.Errors.Add($"Failed to create replay directory '{input.SaveDirectory}': {exception.Message}");
                    break;
                }

                output = input.SaveDirectory;
                break;
            }
            case CaptureRunMode.Streaming:
            {
                output = BuildStreamingOutput(input, result.Errors);
                break;
            }
        }

        if (string.IsNullOrWhiteSpace(output))
        {
            result.Errors.Add("No recorder output could be constructed.");
        }

        if (!result.Success)
        {
            return result;
        }

        result.SetOutput(output, recordingFileName);
        var args = result.Arguments;
        Add(args, "-w", input.Target);
        Add(args, "-c", container);
        Add(args, "-k", effectiveCodec);
        Add(args, "-ac", "aac");
        Add(args, "-f", input.Fps.ToString());
        Add(args, "-cursor", YesNo(input.RecordCursor));
        Add(args, "-restore-portal-session", YesNo(input.RestorePortalSession));
        Add(args, "-cr", string.IsNullOrWhiteSpace(input.ColorRange) ? "limited" : input.ColorRange);

        if (input.Mode == CaptureRunMode.Replay)
        {
            Add(args, "-r", input.ReplaySeconds.ToString());
        }

        Add(args, "-encoder", encoder);
        Add(args, "-o", output);

        if (input.Quality == "custom")
        {
            Add(args, "-bm", "cbr");
            Add(args, "-q", input.VideoBitrate.ToString());
        }
        else
        {
            Add(args, "-q", string.IsNullOrWhiteSpace(input.Quality) ? "very_high" : input.Quality);
        }

        if (input.Overclock)
        {
            Add(args, "-oc", "yes");
        }

        if (input.FramerateMode == "cfr")
        {
            Add(args, "-fm", "cfr");
        }

        foreach (var track in tracks)
        {
            Add(args, "-a", track);
        }

        if (input.ChangeVideoResolution)
        {
            Add(args, "-s", $"{input.VideoWidth}x{input.VideoHeight}");
        }

        return result;
    }

    private static List<string> BuildAudioTracks(CaptureArgumentInput input, List<string> errors)
    {
        var sources = new List<string>();
        var applicationCount = 0;
        foreach (var source in input.AudioSources)
        {
            if (string.IsNullOrWhiteSpace(source.Name))
            {
                errors.Add("An audio source row is incomplete. Select a device/application or remove the row.");
                continue;
            }

            if (source.Kind == AudioSourceInputKind.Device)
            {
                sources.Add($"device:{source.Name}");
            }
            else
            {
                applicationCount++;
                sources.Add($"{(input.InvertApplicationAudio ? "app-inverse:" : "app:")}{source.Name}");
            }
        }

        if (input.InvertApplicationAudio && applicationCount == 0)
        {
            sources.Add("app-inverse:");
        }

        if (input.MergeAudioTracks)
        {
            return sources.Count == 0 ? [] : [string.Join('|', sources)];
        }

        return sources;
    }

    private static void ValidateAudioTrackCombinations(IReadOnlyList<string> tracks, List<string> errors)
    {
        for (var trackIndex = 0; trackIndex < tracks.Count; trackIndex++)
        {
            var sources = tracks[trackIndex].Split('|', StringSplitOptions.RemoveEmptyEntries);
            var inverseCount = sources.Count(source => source.StartsWith("app-inverse:", StringComparison.Ordinal));
            if (inverseCount > 1)
            {
                errors.Add($"Audio track {trackIndex + 1} contains multiple inverse application captures. Windows cannot union multiple process exclusions in one mixed track; split them into separate Matroska audio tracks or merge differently.");
            }

            if (inverseCount == 0)
            {
                continue;
            }

            var hasInvalidDevice = sources
                .Where(source => source.StartsWith("device:", StringComparison.Ordinal))
                .Select(source => source["device:".Length..].Trim().ToLowerInvariant())
                .Any(name => name != "default input" && !name.StartsWith("input:", StringComparison.Ordinal));
            if (hasInvalidDevice)
            {
                errors.Add($"Audio track {trackIndex + 1} mixes inverse system audio with an output or ambiguous device. Use Default input or an input:<id> microphone source when mixing inverse application audio.");
            }
        }
    }

    private static string BuildStreamingOutput(CaptureArgumentInput input, List<string> errors)
    {
        switch (input.StreamService)
        {
            case "twitch":
            {
                if (!ValidStreamKey(input.TwitchKey))
                {
                    errors.Add("Enter a Twitch stream key before streaming. The key must not be empty or contain whitespace.");
                    return string.Empty;
                }

                return $"rtmp://live.twitch.tv/app/{input.TwitchKey}";
            }
            case "youtube":
            {
                if (!ValidStreamKey(input.YoutubeKey))
                {
                    errors.Add("Enter a YouTube stream key before streaming. The key must not be empty or contain whitespace.");
                    return string.Empty;
                }

                return $"rtmp://a.rtmp.youtube.com/live2/{input.YoutubeKey}";
            }
            case "custom":
            {
                if (TryNormalizeWindowsRtmpUrl(input.CustomStreamUrl, out var normalized, out var error))
                {
                    return normalized;
                }

                errors.Add(error ?? "Custom streaming URL is invalid.");
                return string.Empty;
            }
            default:
                errors.Add("Select Twitch, YouTube, or a custom RTMP streaming service.");
                return string.Empty;
        }
    }

    private static bool ValidStreamKey(string key)
    {
        return !string.IsNullOrWhiteSpace(key) && !key.Any(char.IsWhiteSpace);
    }

    public static bool TryNormalizeWindowsRtmpUrl(string raw, out string normalized, out string? error)
    {
        const string hint = "Enter rtmp://host/application/stream-key or host/application/stream-key.";
        normalized = string.Empty;
        error = null;

        var trimmed = raw.Trim();
        if (trimmed.Length == 0)
        {
            error = $"Custom streaming URL is empty. {hint}";
            return false;
        }

        if (trimmed.Any(char.IsWhiteSpace))
        {
            error = $"Custom streaming URL must not contain whitespace. {hint}";
            return false;
        }

        var target = trimmed;
        if (trimmed.StartsWith("rtmp://", StringComparison.OrdinalIgnoreCase))
        {
            target = trimmed["rtmp://".Length..];
        }
        else
        {
            var schemeEnd = trimmed.IndexOf("://", StringComparison.Ordinal);
            if (schemeEnd > 0)
            {
                error = $"Custom streaming URL scheme '{trimmed[..schemeEnd]}' is not supported on Windows; only rtmp:// is implemented. {hint}";
                return false;
            }
        }

        if (!ValidateRtmpTarget(target, out var reason))
        {
            error = $"Custom streaming URL {reason}. {hint}";
            return false;
        }

        normalized = $"rtmp://{target}";
        return true;
    }

    private static bool ValidateRtmpTarget(string target, out string reason)
    {
        reason = string.Empty;
        if (target.Length == 0)
        {
            reason = "is missing a host, application path, and stream key";
            return false;
        }

        var slash = target.IndexOf('/');
        if (slash < 0)
        {
            reason = "is missing an application path and stream key";
            return false;
        }

        var authority = target[..slash];
        var path = target[(slash + 1)..].Trim('/');
        if (authority.Length == 0)
        {
            reason = "is missing a host";
            return false;
        }

        if (!ValidRtmpAuthority(authority))
        {
            reason = "has an invalid host or port";
            return false;
        }

        // Mirror the Windows backend RTMP grammar: the first path segment is
        // the application and the entire remaining joined path is the stream
        // key. That deliberately permits slash-containing stream names/keys.
        var applicationEnd = path.IndexOf('/');
        if (applicationEnd <= 0 || applicationEnd == path.Length - 1)
        {
            reason = "must contain a non-empty application followed by a non-empty stream key";
            return false;
        }

        return true;
    }

    private static bool ValidRtmpAuthority(string authority)
    {
        if (authority.StartsWith('['))
        {
            var closing = authority.IndexOf(']');
            if (closing <= 1)
            {
                return false;
            }

            if (closing == authority.Length - 1)
            {
                return true;
            }

            return authority[(closing + 1)..] is { Length: > 1 } portPart &&
                   portPart.StartsWith(':') &&
                   ushort.TryParse(portPart[1..], out _);
        }

        var colonCount = authority.Count(character => character == ':');
        return colonCount switch
        {
            0 => authority.Length != 0,
            1 => ValidHostAndPort(authority),
            _ => false,
        };
    }

    private static bool ValidHostAndPort(string authority)
    {
        var colon = authority.LastIndexOf(':');
        return colon > 0 &&
               colon < authority.Length - 1 &&
               ushort.TryParse(authority[(colon + 1)..], out _);
    }

    private static string ContainerExtension(string container)
    {
        return container switch
        {
            "matroska" or "mkv" => "mkv",
            "flv" => "flv",
            "mov" => "mov",
            _ => "mp4",
        };
    }

    private static string YesNo(bool value) => value ? "yes" : "no";

    private static void Add(List<string> args, string flag, string value)
    {
        args.Add(flag);
        args.Add(value);
    }
}
