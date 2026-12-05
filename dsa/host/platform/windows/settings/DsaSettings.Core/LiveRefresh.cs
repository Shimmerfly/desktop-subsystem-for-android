namespace Dsa.Settings.Core;

/// <summary>A timer the window's thread runs, which <see cref="LiveRefresh"/> starts and
/// stops.</summary>
public interface IRefreshTimer
{
    bool IsEnabled { get; }

    void Start();

    void Stop();
}

/// <summary>Keeps a page of live numbers current while someone can see it, the way Task Manager
/// does: once a second (its normal update speed) while the page is loaded and its window is
/// shown and not minimised, and not at all otherwise. Nothing tells the app when a VM's memory
/// changes, so a page that shows it reads it again at that rate. The page's own events say
/// when it is seen (<see cref="Seen"/>): the timer starts and the page is read at once when it
/// becomes seen, and the timer stops the moment it is not.</summary>
public sealed class LiveRefresh
{
    /// <summary>Task Manager's normal update speed.</summary>
    public static readonly TimeSpan Interval = TimeSpan.FromSeconds(1);

    private readonly IRefreshTimer _timer;
    private readonly Func<Task> _refresh;
    private readonly SingleFlight _flight = new();

    public LiveRefresh(IRefreshTimer timer, Func<Task> refresh)
    {
        _timer = timer;
        _refresh = refresh;
    }

    /// <summary>Whether the timer runs.</summary>
    public bool Running => _timer.IsEnabled;

    /// <summary>The page's loaded state or its window's visibility or state changed.</summary>
    public Task Seen(bool loaded, bool windowVisible, bool windowMinimized)
    {
        if (PagePolling.ShouldPoll(loaded, windowVisible, windowMinimized))
        {
            if (!_timer.IsEnabled)
            {
                _timer.Start();
                return _flight.RunAsync(_refresh);
            }
        }
        else
        {
            _timer.Stop();
        }
        return Task.CompletedTask;
    }

    /// <summary>The timer's tick. A read still running from the last tick is joined, not
    /// started again, so a slow read never piles up behind the timer.</summary>
    public Task Tick() => _timer.IsEnabled ? _flight.RunAsync(_refresh) : Task.CompletedTask;
}
