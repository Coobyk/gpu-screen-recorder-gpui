namespace GsrWinUI.Services;

public sealed class RecorderHostLocator
{
    private const string HostFileName = "gsr-recorder-host.exe";

    public string? Locate(out IReadOnlyList<string> searchedPaths)
    {
        var candidates = CandidatePaths().ToList();
        searchedPaths = candidates;
        return candidates.FirstOrDefault(File.Exists);
    }

    public IEnumerable<string> CandidatePaths()
    {
        var explicitOverride = Environment.GetEnvironmentVariable("GSR_RECORDER_HOST")
            ?? Environment.GetEnvironmentVariable("GSR_RECORDER_HOST_PATH");
        if (!string.IsNullOrWhiteSpace(explicitOverride))
        {
            yield return Environment.ExpandEnvironmentVariables(explicitOverride);
        }

        var baseDirectory = AppContext.BaseDirectory;
        yield return Path.Combine(baseDirectory, HostFileName);
        yield return Path.Combine(baseDirectory, "backend", HostFileName);

        var directory = new DirectoryInfo(baseDirectory);
        for (var depth = 0; directory is not null && depth < 10; depth++, directory = directory.Parent)
        {
            if (!File.Exists(Path.Combine(directory.FullName, "Cargo.toml")))
            {
                continue;
            }

            yield return Path.Combine(directory.FullName, "target", "debug", HostFileName);
            yield return Path.Combine(directory.FullName, "target", "release", HostFileName);
            yield return Path.Combine(directory.FullName, "target", "x86_64-pc-windows-msvc", "debug", HostFileName);
            yield return Path.Combine(directory.FullName, "target", "x86_64-pc-windows-msvc", "release", HostFileName);
            yield break;
        }
    }

    public string MissingHostMessage(IEnumerable<string> searchedPaths)
    {
        return "gsr-recorder-host.exe was not found. Place it beside GsrWinUI.exe or in a backend subdirectory, " +
               "set GSR_RECORDER_HOST to its full path, or build the repository's debug host. Searched:" +
               Environment.NewLine +
               string.Join(Environment.NewLine, searchedPaths.Distinct().Select(path => $"• {path}"));
    }
}
