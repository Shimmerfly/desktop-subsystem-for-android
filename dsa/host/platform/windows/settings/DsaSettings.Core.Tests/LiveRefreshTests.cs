using Xunit;

namespace Dsa.Settings.Core.Tests;

public class LiveRefreshTests
{
    [Fact]
    public async Task Nfr3_the_memory_page_is_read_at_a_ui_rate_only_while_it_is_seen()
    {
        Assert.Equal(TimeSpan.FromSeconds(1), LiveRefresh.Interval);
        var timer = new FakeTimer();
        var reads = 0;
        var live = new LiveRefresh(timer, () =>
        {
            reads++;
            return Task.CompletedTask;
        });

        // Loaded but its window not shown yet: nothing.
        await live.Seen(loaded: true, windowVisible: false, windowMinimized: false);
        Assert.False(timer.IsEnabled);
        Assert.Equal(0, reads);

        // Seen: read at once, and the timer runs.
        await live.Seen(loaded: true, windowVisible: true, windowMinimized: false);
        Assert.True(timer.IsEnabled);
        Assert.Equal(1, reads);
        await live.Tick();
        await live.Tick();
        Assert.Equal(3, reads);

        // Another event while seen neither reads again nor starts a second timer.
        await live.Seen(loaded: true, windowVisible: true, windowMinimized: false);
        Assert.Equal(3, reads);
        Assert.Equal(1, timer.Starts);

        // Minimised, hidden, left: the timer stops at once and a late tick reads nothing.
        await live.Seen(loaded: true, windowVisible: true, windowMinimized: true);
        Assert.False(timer.IsEnabled);
        await live.Tick();
        Assert.Equal(3, reads);

        await live.Seen(loaded: true, windowVisible: true, windowMinimized: false);
        Assert.Equal(4, reads);
        await live.Seen(loaded: true, windowVisible: false, windowMinimized: false);
        Assert.False(timer.IsEnabled);
        await live.Seen(loaded: true, windowVisible: true, windowMinimized: false);
        await live.Seen(loaded: false, windowVisible: true, windowMinimized: false);
        Assert.False(timer.IsEnabled);
        Assert.Equal(5, reads);
    }

    [Fact]
    public async Task Nfr3_a_slow_read_of_the_memory_page_is_joined_not_piled_up()
    {
        var timer = new FakeTimer();
        var reads = 0;
        var slow = new TaskCompletionSource();
        var live = new LiveRefresh(timer, () =>
        {
            reads++;
            return slow.Task;
        });
        var first = live.Seen(loaded: true, windowVisible: true, windowMinimized: false);
        var tick = live.Tick();
        Assert.Equal(1, reads);
        slow.SetResult();
        await Task.WhenAll(first, tick);
    }

    [Fact]
    public void Nfr3_the_memory_page_is_kept_live_by_its_own_visibility_events()
    {
        var windows = File.ReadAllText(Find("DsaSettings", "Pages", "MemoryPage.xaml.cs"));
        Assert.Contains("LivePage.Attach(this, ViewModel.RefreshAsync)", windows);
        var page = File.ReadAllText(Find("DsaSettings", "LivePage.cs"));
        Assert.Contains("page.IsVisibleChanged +=", page);
        Assert.Contains("window.StateChanged +=", page);
        Assert.Contains("window.IsVisibleChanged +=", page);
        Assert.Contains("page.Unloaded +=", page);
        // A minute of reads between compactions, not twelve seconds.
        Assert.Contains("new PollCompaction(PollCompaction.EveryLive)", page);
        var compaction = new PollCompaction(PollCompaction.EveryLive);
        for (var i = 1; i < PollCompaction.EveryLive; i++)
        {
            Assert.False(compaction.Polled());
        }
        Assert.True(compaction.Polled());
    }

    private static string Find(params string[] parts) => UiLanguageTests.Settings(parts);

    private sealed class FakeTimer : IRefreshTimer
    {
        public bool IsEnabled { get; private set; }

        public int Starts { get; private set; }

        public void Start()
        {
            IsEnabled = true;
            Starts++;
        }

        public void Stop() => IsEnabled = false;
    }
}
