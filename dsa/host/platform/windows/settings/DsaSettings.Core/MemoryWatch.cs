using System.Text.Json;

namespace Dsa.Settings.Core;

/// <summary>What one line of <c>dsa memory --watch</c> says.</summary>
public enum MemoryNewsKind
{
    /// <summary>The report, as it is when the watch begins and each time it changed.</summary>
    Memory,
    /// <summary>The service refused to give the report.</summary>
    Error,
    /// <summary>The service cannot be reached until it starts listening again.</summary>
    Unreachable,
}

/// <summary>One line of <c>dsa memory --watch</c>: its kind, the report for a report, and why
/// for an error or a service that cannot be reached.</summary>
public sealed record MemoryNews(MemoryNewsKind Kind, MemoryReport? Report = null, string? Reason = null);

/// <summary>Follows the memory of the user's Android through one <c>dsa memory --watch</c>
/// process: it reads the report once a second (Task Manager's normal update speed) over one
/// connection and prints a line only when the report changed, so the memory page starts no
/// process for a refresh. The page runs it while it is seen and ends it the moment it is not
/// (<see cref="LiveFollow"/>).</summary>
public static class MemoryWatch
{
    public static readonly IReadOnlyList<string> Arguments = new[] { "memory", "--watch" };

    /// <summary>The news in <paramref name="line"/>, or null for a line that is not one.</summary>
    public static MemoryNews? Read(string line)
    {
        try
        {
            using var document = JsonDocument.Parse(line);
            var json = document.RootElement;
            if (json.ValueKind != JsonValueKind.Object
                || !json.TryGetProperty("event", out var kind)
                || kind.ValueKind != JsonValueKind.String)
            {
                return null;
            }
            string? Reason() =>
                json.TryGetProperty("reason", out var reason) && reason.ValueKind == JsonValueKind.String
                    ? reason.GetString()
                    : null;
            return kind.GetString() switch
            {
                "memory" => new MemoryNews(MemoryNewsKind.Memory, DsaService.ReadMemory(json)),
                "error" => new MemoryNews(MemoryNewsKind.Error, Reason: Reason()),
                "unreachable" => new MemoryNews(MemoryNewsKind.Unreachable, Reason: Reason()),
                _ => null,
            };
        }
        catch (JsonException)
        {
            return null;
        }
    }

    /// <summary>Runs <c>dsa memory --watch</c> through <paramref name="stream"/> and hands each
    /// line's news to <paramref name="news"/> until <paramref name="cancel"/> ends the process.
    /// A process that ends on its own (dsa missing, or ended from outside) is said as the
    /// service being out of reach; it is started again when the page is seen again.</summary>
    public static async Task FollowAsync(ILogStream stream, Action<MemoryNews> news, CancellationToken cancel)
    {
        try
        {
            await foreach (var line in stream.LinesAsync(Arguments, cancel).ConfigureAwait(true))
            {
                if (Read(line) is { } said)
                {
                    news(said);
                }
            }
        }
        catch (DsaException e)
        {
            news(new MemoryNews(MemoryNewsKind.Unreachable, Reason: e.Message));
            return;
        }
        if (!cancel.IsCancellationRequested)
        {
            news(new MemoryNews(MemoryNewsKind.Unreachable, Reason: "dsa memory --watch ended"));
        }
    }
}
