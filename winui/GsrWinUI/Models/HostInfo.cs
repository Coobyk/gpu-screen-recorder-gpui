namespace GsrWinUI.Models;

public sealed class HostInfo
{
    public string Backend { get; set; } = string.Empty;
    public bool Supported { get; set; }
    public string ProbeStatus { get; set; } = string.Empty;
    public string DisplayServer { get; set; } = string.Empty;
    public bool SupportsAppAudio { get; set; }
    public string GpuVendor { get; set; } = "Unknown";
    public VideoCodecSupport VideoCodecs { get; set; } = new();
    public List<MonitorInfo> Monitors { get; } = [];
    public List<AudioDeviceInfo> AudioDevices { get; } = [];
    public List<string> ApplicationAudio { get; } = [];
    public List<string> Containers { get; } = [];
}

public sealed class VideoCodecSupport
{
    public bool H264 { get; set; }
    public bool H264Software { get; set; }
    public bool Hevc { get; set; }
    public bool HevcHdr { get; set; }
    public bool Hevc10Bit { get; set; }
    public bool Av1 { get; set; }
    public bool Av1Hdr { get; set; }
    public bool Av110Bit { get; set; }
    public bool Vp8 { get; set; }
    public bool Vp9 { get; set; }

    public bool HasNoHardwareCodec => !H264 && !Hevc && !Av1 && !Vp8 && !Vp9;
}

public sealed class MonitorInfo
{
    public string Name { get; set; } = string.Empty;
    public int Width { get; set; }
    public int Height { get; set; }
    public string DisplayName => $"Monitor {Name} ({Width}x{Height})";
}

public sealed class AudioDeviceInfo
{
    public string Id { get; set; } = string.Empty;
    public string Description { get; set; } = string.Empty;
}

public enum CaptureRunMode
{
    Recording,
    Replay,
    Streaming,
}
