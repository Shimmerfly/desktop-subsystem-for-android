using System.Text.Json;

namespace Dsa.Settings.Core;

/// <summary>What one line of <c>dsa status --watch</c> says.</summary>
public enum StatusNewsKind
{
    /// <summary>The status as it is: when a watch begins, and at each change.</summary>
    Status,
    /// <summary>Settings were saved, or where adb auto-connect stands moved.</summary>
    Settings,
    /// <summary>What <c>dsa android version</c> answers changed.</summary>
    AndroidVersions,
    /// <summary>The service cannot be reached until it starts listening again.</summary>
    Unreachable,
}

/// <summary>One line of <c>dsa status --watch</c>: its kind, the status for a status, and why
/// for a service that cannot be reached.</summary>
public sealed record StatusNews(StatusNewsKind Kind, StatusInfo? Status = null, string? Reason = null);

/// <summary>Follows the DSA service through one <c>dsa status --watch</c> process: it prints a
/// line when its watch begins and at each change, and waits for the service between watches,
/// so the app starts no process for a refresh and runs no timer to look.</summary>
public static class StatusWatch
{
    public static readonly IReadOnlyList<string> Arguments = new[] { "status", "--watch" };

    /// <summary>The news in <paramref name="line"/>, or null for a line that is not one.</summary>
    public static StatusNews? Read(string line)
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
            return kind.GetString() switch
            {
                "status" => new StatusNews(StatusNewsKind.Status, DsaService.ReadStatus(json)),
                "settings" => new StatusNews(StatusNewsKind.Settings),
                "android_versions" => new StatusNews(StatusNewsKind.AndroidVersions),
                "unreachable" => new StatusNews(StatusNewsKind.Unreachable, Reason:
                    json.TryGetProperty("reason", out var reason) && reason.ValueKind == JsonValueKind.String
                        ? reason.GetString()
                        : null),
                _ => null,
            };
        }
        catch (JsonException)
        {
            return null;
        }
    }

    /// <summary>Runs <c>dsa status --watch</c> through <paramref name="stream"/> and hands each
    /// line's news to <paramref name="news"/> until <paramref name="cancel"/> ends the process.
    /// A process that ends on its own (dsa missing, or ended from outside) is said as the
    /// service being out of reach; it is started again when the window is shown again.</summary>
    public static async Task FollowAsync(ILogStream stream, Action<StatusNews> news, CancellationToken cancel)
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
            news(new StatusNews(StatusNewsKind.Unreachable, Reason: e.Message));
            return;
        }
        if (!cancel.IsCancellationRequested)
        {
            news(new StatusNews(StatusNewsKind.Unreachable, Reason: "dsa status --watch ended"));
        }
    }
}

/// <summary>The statuses the status watch has said, for a page whose own watch ended (as it
/// does when the service restarts) and starts again on the next status, not on a timer.
/// The page tells it every news (<see cref="Tell"/>).</summary>
public sealed class StatusTurns
{
    private readonly object _lock = new();
    private long _count;
    private TaskCompletionSource<bool>? _next;

    /// <summary>How many statuses have been said so far.</summary>
    public long Count
    {
        get
        {
            lock (_lock)
            {
                return _count;
            }
        }
    }

    /// <summary>Takes one line's news: a status wakes the watches waiting for one.</summary>
    public void Tell(StatusNews news)
    {
        if (news.Kind != StatusNewsKind.Status)
        {
            return;
        }
        TaskCompletionSource<bool>? next;
        lock (_lock)
        {
            _count++;
            next = _next;
            _next = null;
        }
        next?.TrySetResult(true);
    }

    /// <summary>Returns once a status has been said since <paramref name="seen"/> statuses
    /// (at once when one has), or throws when <paramref name="cancel"/> ends the wait.</summary>
    public async Task AfterAsync(long seen, CancellationToken cancel)
    {
        while (true)
        {
            Task next;
            lock (_lock)
            {
                if (_count != seen)
                {
                    return;
                }
                _next ??= new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
                next = _next.Task;
            }
            await next.WaitAsync(cancel).ConfigureAwait(true);
        }
    }
}
