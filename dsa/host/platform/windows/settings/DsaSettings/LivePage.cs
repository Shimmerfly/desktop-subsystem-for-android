using System.Windows;
using System.Windows.Controls;
using Dsa.Settings.Core;

namespace Dsa.Settings;

/// <summary>Keeps a page of live numbers current while it is seen (<see cref="LiveFollow"/>),
/// driven by the page's own events: it is loaded or unloaded, it is shown or hidden, and its
/// window is shown, hidden, minimised or restored.</summary>
internal static class LivePage
{
    /// <summary>Runs <paramref name="follow"/> while <paramref name="page"/> is seen. The follow
    /// calls the action it is handed for each report it shows, which compacts the heap once a
    /// minute of reports.</summary>
    public static void Attach(Page page, Func<Action, CancellationToken, Task> follow)
    {
        var compaction = new PollCompaction(PollCompaction.EveryLive);
        void Shown()
        {
            if (compaction.Polled())
            {
                WorkingSetTrim.Polled(page.Dispatcher);
            }
        }
        var live = new LiveFollow(cancel => follow(Shown, cancel));

        Window? window = null;
        var loaded = false;

        void Update() => live.Seen(loaded && page.IsVisible, window?.IsVisible ?? false,
            window?.WindowState == WindowState.Minimized);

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
