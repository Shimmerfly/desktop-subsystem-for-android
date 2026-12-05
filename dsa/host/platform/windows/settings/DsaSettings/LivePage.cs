using System.Windows;
using System.Windows.Controls;
using System.Windows.Threading;
using Dsa.Settings.Core;

namespace Dsa.Settings;

/// <summary>Keeps a page of live numbers current while it is seen (<see cref="LiveRefresh"/>),
/// driven by the page's own events: it is loaded or unloaded, it is shown or hidden, and its
/// window is shown, hidden, minimised or restored.</summary>
internal static class LivePage
{
    private sealed class Timer : IRefreshTimer
    {
        public DispatcherTimer Inner { get; } = new(DispatcherPriority.Background) { Interval = LiveRefresh.Interval };

        public bool IsEnabled => Inner.IsEnabled;

        public void Start() => Inner.Start();

        public void Stop() => Inner.Stop();
    }

    public static void Attach(Page page, Func<Task> refresh)
    {
        var compaction = new PollCompaction(PollCompaction.EveryLive);
        var timer = new Timer();
        var live = new LiveRefresh(timer, refresh);
        timer.Inner.Tick += async (_, _) =>
        {
            await live.Tick();
            if (compaction.Polled())
            {
                WorkingSetTrim.Polled(page.Dispatcher);
            }
        };

        Window? window = null;
        var loaded = false;

        async void Update()
        {
            await live.Seen(loaded && page.IsVisible, window?.IsVisible ?? false,
                window?.WindowState == WindowState.Minimized);
        }

        EventHandler stateChanged = (_, _) => Update();
        DependencyPropertyChangedEventHandler visibleChanged = (_, _) => Update();
        page.IsVisibleChanged += visibleChanged;
        page.Loaded += (_, _) =>
        {
            loaded = true;
            window = Window.GetWindow(page);
            if (window is not null)
            {
                window.StateChanged += stateChanged;
                window.IsVisibleChanged += visibleChanged;
            }
            Update();
        };
        page.Unloaded += (_, _) =>
        {
            loaded = false;
            if (window is not null)
            {
                window.StateChanged -= stateChanged;
                window.IsVisibleChanged -= visibleChanged;
            }
            window = null;
            Update();
        };
    }
}
