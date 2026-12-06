using Xunit;

namespace Dsa.Settings.Core.Tests;

public class LiveFollowTests
{
    [Fact]
    public async Task Nfr3_the_memory_page_follows_one_watch_only_while_it_is_seen()
    {
        var starts = 0;
        var ended = 0;
        var live = new LiveFollow(async cancel =>
        {
            starts++;
            try
            {
                await Task.Delay(Timeout.Infinite, cancel);
            }
            finally
            {
                ended++;
            }
        });

        // Loaded but its window not shown yet: nothing runs.
        live.Seen(loaded: true, windowVisible: false, windowMinimized: false);
        Assert.False(live.Running);
        Assert.Equal(0, starts);

        // Seen: one follow starts at once.
        live.Seen(loaded: true, windowVisible: true, windowMinimized: false);
        Assert.True(live.Running);
        Assert.Equal(1, starts);

        // Another event while seen starts no second one.
        live.Seen(loaded: true, windowVisible: true, windowMinimized: false);
        Assert.Equal(1, starts);

        // Minimised: the follow (and with it the dsa process) ends at once.
        var first = live.Following;
        live.Seen(loaded: true, windowVisible: true, windowMinimized: true);
        Assert.False(live.Running);
        await first;
        Assert.Equal(1, ended);

        // Seen again, then hidden, then left: a new follow each time it is seen, none after.
        live.Seen(loaded: true, windowVisible: true, windowMinimized: false);
        Assert.Equal(2, starts);
        live.Seen(loaded: true, windowVisible: false, windowMinimized: false);
        await live.Following;
        live.Seen(loaded: true, windowVisible: true, windowMinimized: false);
        live.Seen(loaded: false, windowVisible: true, windowMinimized: false);
        await live.Following;
        Assert.False(live.Running);
        Assert.Equal(3, starts);
        Assert.Equal(3, ended);
    }

    [Fact]
    public async Task Nfr3_a_watch_that_ended_on_its_own_starts_again_when_the_page_is_seen_again()
    {
        var starts = 0;
        var live = new LiveFollow(_ =>
        {
            starts++;
            return Task.CompletedTask;
        });
        live.Seen(loaded: true, windowVisible: true, windowMinimized: false);
        await live.Following;
        Assert.False(live.Running);
        Assert.Equal(1, starts);
        live.Seen(loaded: true, windowVisible: true, windowMinimized: false);
        await live.Following;
        Assert.Equal(2, starts);
    }

    [Fact]
    public async Task Nfr3_the_memory_page_reads_each_line_of_one_dsa_memory_watch()
    {
        var stream = new FakeLogStream();
        stream.Output.Add("{\"event\":\"memory\",\"host\":[],\"guest\":null,\"memory_page_total_kb\":2048}");
        stream.Output.Add("not a line of the watch");
        stream.Output.Add("{\"event\":\"error\",\"reason\":\"the DSA service: no Android\"}");
        stream.Output.Add("{\"event\":\"unreachable\",\"reason\":\"the service is not listening\"}");
        var news = new List<MemoryNews>();
        await MemoryWatch.FollowAsync(stream, news.Add, CancellationToken.None);

        Assert.Equal(new[] { "memory --watch" }, stream.Calls);
        Assert.Equal(MemoryNewsKind.Memory, news[0].Kind);
        Assert.Equal(2048UL, news[0].Report!.PageTotalKb);
        Assert.Equal(new MemoryNews(MemoryNewsKind.Error, Reason: "the DSA service: no Android"), news[1]);
        Assert.Equal(new MemoryNews(MemoryNewsKind.Unreachable, Reason: "the service is not listening"), news[2]);
        // The process ended on its own, which is said too.
        Assert.Equal(new MemoryNews(MemoryNewsKind.Unreachable, Reason: "dsa memory --watch ended"), news[3]);
        Assert.Equal(4, news.Count);
    }

    [Fact]
    public void Nfr3_the_memory_page_is_kept_live_by_its_own_visibility_events()
    {
        var windows = File.ReadAllText(Find("DsaSettings", "Pages", "MemoryPage.xaml.cs"));
        Assert.Contains("LivePage.Attach(this, (shown, cancel) => ViewModel.FollowAsync(App.Cli, shown, cancel))", windows);
        var page = File.ReadAllText(Find("DsaSettings", "LivePage.cs"));
        Assert.Contains("page.IsVisibleChanged +=", page);
        Assert.Contains("window.StateChanged +=", page);
        Assert.Contains("window.IsVisibleChanged +=", page);
        Assert.Contains("page.Unloaded +=", page);
        Assert.DoesNotContain("DispatcherTimer", page);
        // A minute of reports between compactions, not twelve seconds.
        Assert.Contains("new PollCompaction(PollCompaction.EveryLive)", page);
        var compaction = new PollCompaction(PollCompaction.EveryLive);
        for (var i = 1; i < PollCompaction.EveryLive; i++)
        {
            Assert.False(compaction.Polled());
        }
        Assert.True(compaction.Polled());
    }

    private static string Find(params string[] parts) => UiLanguageTests.Settings(parts);
}
