using System.Windows;
using System.Windows.Controls;
using System.Windows.Threading;
using Dsa.Settings.Core;

namespace Dsa.Settings;

/// <summary>Follows the DSA service for the pages through one <c>dsa status --watch</c>
/// process (<see cref="StatusWatch"/>), which says the status at once and again at each change,
/// and when settings or the Android versions change. Pages are told what it says; none starts
/// a <c>dsa</c> process to look, and nothing runs on a timer. The process runs only while a page
/// that follows it is loaded and its window is shown and not minimised
/// (<see cref="PagePolling"/>): a minimised settings window follows nothing.</summary>
internal static class StatusFollow
{
    // One count for the whole app: every page's news fills it together.
    private static readonly PollCompaction Compaction = new();

    private sealed class Follower
    {
        public required Page Page { get; init; }
        public required Action<StatusNews> Told { get; init; }
        public bool Loaded { get; set; }
        public Window? Window { get; set; }
    }

    private static readonly List<Follower> Followers = new();
    private static CancellationTokenSource? _running;

    /// <summary>The last status the watch said, for a page loaded after it.</summary>
    private static StatusNews? _status;

    /// <summary>Tells <paramref name="told"/> what the watch says while <paramref name="page"/>
    /// is loaded and its window shown: first the status the watch said last, if any.</summary>
    public static void Attach(Page page, Action<StatusNews> told)
    {
        var follower = new Follower { Page = page, Told = told };
        EventHandler stateChanged = (_, _) => Update();
        DependencyPropertyChangedEventHandler visibleChanged = (_, _) => Update();
        page.Loaded += (_, _) =>
        {
            follower.Loaded = true;
            follower.Window = Window.GetWindow(page);
            if (follower.Window is not null)
            {
                follower.Window.StateChanged += stateChanged;
                follower.Window.IsVisibleChanged += visibleChanged;
            }
            Followers.Add(follower);
            if (_status is not null && _running is not null)
            {
                told(_status);
            }
            Update();
        };
        page.Unloaded += (_, _) =>
        {
            follower.Loaded = false;
            if (follower.Window is not null)
            {
                follower.Window.StateChanged -= stateChanged;
                follower.Window.IsVisibleChanged -= visibleChanged;
            }
            Followers.Remove(follower);
            follower.Window = null;
            Update();
        };
    }

    /// <summary>A handler that runs <paramref name="work"/> for the news it is given, and lets
    /// news that comes while the last run of it is still going pass, so a slow answer never
    /// piles runs up behind the watch.</summary>
    public static Action<StatusNews> Once(Func<StatusNews, Task> work)
    {
        var flight = new SingleFlight();
        return news =>
        {
            if (!flight.Running)
            {
                _ = flight.RunAsync(() => work(news));
            }
        };
    }

    private static bool Wanted() => Followers.Any(f => PagePolling.ShouldPoll(f.Loaded,
        f.Window?.IsVisible ?? false, f.Window?.WindowState == WindowState.Minimized));

    private static void Update()
    {
        if (Wanted())
        {
            if (_running is null)
            {
                Start();
            }
        }
        else if (_running is { } running)
        {
            // Ends the dsa process.
            running.Cancel();
            _running = null;
            _status = null;
        }
    }

    private static async void Start()
    {
        var running = new CancellationTokenSource();
        _running = running;
        await StatusWatch.FollowAsync(App.Cli, Tell, running.Token);
        // Ended on its own (dsa missing or ended from outside): it starts again the next time a
        // page or the window changes, not on a timer.
        if (_running == running)
        {
            _running = null;
        }
    }

    private static void Tell(StatusNews news)
    {
        if (news.Kind == StatusNewsKind.Status)
        {
            _status = news;
        }
        foreach (var follower in Followers.Where(f => f.Loaded).ToList())
        {
            follower.Told(news);
        }
        if (Compaction.Polled())
        {
            WorkingSetTrim.Polled(Dispatcher.CurrentDispatcher);
        }
    }
}
