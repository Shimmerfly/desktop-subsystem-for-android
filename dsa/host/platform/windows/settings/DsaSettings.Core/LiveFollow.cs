namespace Dsa.Settings.Core;

/// <summary>Keeps a page of live numbers current while someone can see it, through one follow
/// that runs as long as the page is loaded and its window is shown and not minimised, and not
/// at all otherwise: for the memory page, one <c>dsa memory --watch</c> process
/// (<see cref="MemoryWatch"/>). The page's own events say when it is seen
/// (<see cref="Seen"/>): the follow starts the moment the page becomes seen and is cancelled,
/// ending its process, the moment it is not. Nothing here runs a timer or starts a process for
/// a refresh.</summary>
public sealed class LiveFollow
{
    private readonly Func<CancellationToken, Task> _follow;
    private CancellationTokenSource? _running;

    public LiveFollow(Func<CancellationToken, Task> follow)
    {
        _follow = follow;
    }

    /// <summary>Whether the follow runs.</summary>
    public bool Running => _running is not null;

    /// <summary>The follow that runs now, or the last one, for a test to wait on.</summary>
    public Task Following { get; private set; } = Task.CompletedTask;

    /// <summary>The page's loaded state or its window's visibility or state changed.</summary>
    public void Seen(bool loaded, bool windowVisible, bool windowMinimized)
    {
        if (PagePolling.ShouldPoll(loaded, windowVisible, windowMinimized))
        {
            if (_running is null)
            {
                var running = new CancellationTokenSource();
                _running = running;
                Following = RunAsync(running);
            }
        }
        else if (_running is { } running)
        {
            _running = null;
            running.Cancel();
        }
    }

    private async Task RunAsync(CancellationTokenSource running)
    {
        try
        {
            await _follow(running.Token).ConfigureAwait(true);
        }
        catch (OperationCanceledException) when (running.IsCancellationRequested)
        {
        }
        finally
        {
            // A follow that ended on its own starts again the next time the page is seen.
            if (_running == running)
            {
                _running = null;
            }
            running.Dispose();
        }
    }
}
