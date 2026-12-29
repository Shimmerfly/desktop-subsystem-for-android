using System.Diagnostics;
using System.Text;

namespace Dsa.Settings.Core;

/// <summary>What one run of the dsa command printed.</summary>
public sealed record CliResult(int ExitCode, string Output, string Error);

/// <summary>Runs the dsa command. The app never speaks the local API itself: dsa does, and
/// prints its answer as JSON.</summary>
public interface IDsaCli
{
    Task<CliResult> RunAsync(IReadOnlyList<string> args, CancellationToken cancel = default);
}

/// <summary>Runs dsa.exe as a hidden child process.</summary>
public sealed class ProcessDsaCli : IDsaCli, ILogStream, IGuideWork
{
    public async Task FollowAsync(IReadOnlyList<string> args, Action<string> line, CancellationToken stop)
    {
        var start = new ProcessStartInfo(_path)
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardInput = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            StandardOutputEncoding = Encoding.UTF8,
            StandardErrorEncoding = Encoding.UTF8,
        };
        start.SetArguments(args);
        using var process = new Process { StartInfo = start };
        try
        {
            process.Start();
        }
        catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException)
        {
            throw new DsaException(Problem.CliMissing, $"{_path}: {e.Message}");
        }
        var error = process.StandardError.ReadToEndAsync(CancellationToken.None);
        // The end of its input tells dsa to stop, which it also gets when this app ends meanwhile.
        using (stop.Register(() =>
               {
                   try
                   {
                       process.StandardInput.Close();
                   }
                   catch (IOException)
                   {
                       // It has ended.
                   }
               }))
        {
            while (await process.StandardOutput.ReadLineAsync(CancellationToken.None).ConfigureAwait(true) is { } said)
            {
                line(said);
            }
        }
        await process.WaitForExitAsync(CancellationToken.None).ConfigureAwait(true);
        var detail = (await error.ConfigureAwait(true)).Trim();
        if (process.ExitCode != 0)
        {
            detail = detail.StartsWith("dsa: ", StringComparison.Ordinal) ? detail[5..] : detail;
            throw new DsaException(
                detail.Contains("cannot reach the DSA service", StringComparison.Ordinal)
                    ? Problem.ServiceUnreachable
                    : Problem.Refused,
                detail.Length > 0 ? detail : $"dsa ended with code {process.ExitCode}");
        }
    }

    /// <summary>Runs dsa with <paramref name="args"/> and gives each line it prints as it comes,
    /// until it ends or <paramref name="cancel"/> stops it, which ends the process.</summary>
    public async IAsyncEnumerable<string> LinesAsync(
        IReadOnlyList<string> args,
        [System.Runtime.CompilerServices.EnumeratorCancellation] CancellationToken cancel)
    {
        var start = new ProcessStartInfo(_path)
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            StandardOutputEncoding = Encoding.UTF8,
            StandardErrorEncoding = Encoding.UTF8,
        };
        start.SetArguments(args);
        using var process = new Process { StartInfo = start };
        try
        {
            process.Start();
        }
        catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException)
        {
            throw new DsaException(Problem.CliMissing, $"{_path}: {e.Message}");
        }
        var error = process.StandardError.ReadToEndAsync(CancellationToken.None);
        using var stop = cancel.Register(() =>
        {
            try
            {
                process.Kill();
            }
            catch (InvalidOperationException)
            {
            }
        });
        while (!cancel.IsCancellationRequested)
        {
            string? line;
            try
            {
                line = await process.StandardOutput.ReadLineAsync(cancel).ConfigureAwait(true);
            }
            catch (OperationCanceledException)
            {
                yield break;
            }
            if (line is null)
            {
                break;
            }
            yield return line;
        }
        if (cancel.IsCancellationRequested)
        {
            yield break;
        }
        await process.WaitForExitAsync(CancellationToken.None).ConfigureAwait(true);
        if (process.ExitCode != 0)
        {
            var detail = (await error.ConfigureAwait(true)).Trim();
            if (detail.StartsWith("dsa: ", StringComparison.Ordinal))
            {
                detail = detail[5..];
            }
            var problem = detail.Contains("cannot reach the DSA service", StringComparison.Ordinal)
                ? Problem.ServiceUnreachable
                : Problem.Refused;
            throw new DsaException(problem, detail.Length > 0 ? detail : $"dsa ended with code {process.ExitCode}");
        }
    }

    private readonly string _path;

    public ProcessDsaCli(string path)
    {
        _path = path;
    }

    /// <summary>Where dsa.exe is: DSA_CLI when it is set, then the program folder above the
    /// settings app's own folder (where the installer puts both), then the PATH.</summary>
    public static string Locate(string appFolder)
    {
        var fromEnvironment = Environment.GetEnvironmentVariable("DSA_CLI");
        if (!string.IsNullOrEmpty(fromEnvironment))
        {
            return fromEnvironment;
        }
        foreach (var candidate in new[]
                 {
                     Path.Combine(appFolder, "..", "dsa.exe"),
                     Path.Combine(appFolder, "dsa.exe"),
                 })
        {
            if (File.Exists(candidate))
            {
                return Path.GetFullPath(candidate);
            }
        }
        return "dsa.exe";
    }

    public async Task<CliResult> RunAsync(IReadOnlyList<string> args, CancellationToken cancel = default)
    {
        ForegroundHandoff.AllowIfOpeningWindow(args);
        var start = new ProcessStartInfo(_path)
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            StandardOutputEncoding = Encoding.UTF8,
            StandardErrorEncoding = Encoding.UTF8,
        };
        start.SetArguments(args);
        using var process = new Process { StartInfo = start };
        try
        {
            process.Start();
        }
        catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException)
        {
            throw new DsaException(Problem.CliMissing, $"{_path}: {e.Message}");
        }
        var output = process.StandardOutput.ReadToEndAsync(cancel);
        var error = process.StandardError.ReadToEndAsync(cancel);
        await process.WaitForExitAsync(cancel).ConfigureAwait(true);
        return new CliResult(process.ExitCode, (await output.ConfigureAwait(true)).Trim(),
            (await error.ConfigureAwait(true)).Trim());
    }
}

/// <summary>What kind of thing went wrong, so the page can say it in the user's language.
/// The detail is what dsa said, in English, for a bug report.</summary>
public enum Problem
{
    /// <summary>dsa.exe could not be started.</summary>
    CliMissing,
    /// <summary>dsa could not reach the DSA service.</summary>
    ServiceUnreachable,
    /// <summary>The service refused or failed the request; the detail says why.</summary>
    Refused,
    /// <summary>dsa printed something that is not the expected JSON.</summary>
    Unreadable,
}

public sealed class DsaException : Exception
{
    public Problem Problem { get; }

    public DsaException(Problem problem, string detail) : base(detail)
    {
        Problem = problem;
    }
}
