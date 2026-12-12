using System.Globalization;
using Xunit;

namespace Dsa.Settings.Core.Tests;

/// <summary>Opening the Games page hung the settings app: the page's first read of the list
/// never returned to the window's dispatcher, one core ran at 100% and the app's memory grew by
/// about 130 MB a second. The overload that kept the list a run brought passed its async lambda
/// to a method of the same name, C# chose that same overload again, and the call looped without
/// end, each turn keeping the closure of the turn before. These tests read and change a list of
/// the shape a real PC prints (many apps, each with its icon) and hold that each call finishes,
/// leaves the page idle, and allocates in proportion to what it reads.</summary>
[Collection(nameof(AllocationMeasured))]
public class GamesPageHangTests
{
    /// <summary>How long a call may take before the test calls it hung. A call that works
    /// finishes in milliseconds; the hung one never does.</summary>
    private static readonly TimeSpan Hung = TimeSpan.FromSeconds(30);

    private const int Apps = 120;

    public GamesPageHangTests()
    {
        CultureInfo.CurrentCulture = CultureInfo.InvariantCulture;
    }

    /// <summary>An icon of about the size an app's launcher icon has as a PNG: the signature,
    /// then data. Each app gets its own bytes, as each app has its own icon.</summary>
    private static string Icon(int app)
    {
        var bytes = new byte[5600];
        new byte[] { 0x89, (byte)'P', (byte)'N', (byte)'G', 0x0D, 0x0A, 0x1A, 0x0A }.CopyTo(bytes, 0);
        for (var i = 8; i < bytes.Length; i++)
        {
            bytes[i] = (byte)(i * 31 + app);
        }
        return Convert.ToBase64String(bytes);
    }

    private static string App(int i, bool keepFocus)
    {
        var game = i % 3 != 0;
        return "{\"package\":\"com.example.app" + i + "\",\"label\":\"App " + i + "\",\"game\":" +
            (game ? "true" : "false") + ",\"added\":" + (game ? "false" : "true") + ",\"removable\":" +
            (game ? "false" : "true") + ",\"keep_focus\":" + (keepFocus ? "true" : "false") +
            ",\"icon_png\":\"" + Icon(i) + "\"}";
    }

    /// <summary>The list as <c>dsa games ... --json</c> prints it, about 900,000 characters for
    /// 120 apps, as on the PC the hang was measured on.</summary>
    private static string List(int count, bool keepFocus) =>
        "{\"apps\":[" + string.Join(",", Enumerable.Range(0, count).Select(i => App(i, keepFocus))) + "]}";

    /// <summary>Runs <paramref name="call"/> on a thread of its own, so a call that never returns
    /// fails the test instead of stopping the run, and returns what it allocated. .NET Framework
    /// counts allocations for the whole app domain, not one thread, so these tests run alone
    /// (<see cref="AllocationMeasured"/>) and nothing else allocates meanwhile.</summary>
    private static async Task<long> Finishes(Func<Task> call)
    {
        AppDomain.MonitoringIsEnabled = true;
        var run = Task.Run(async () =>
        {
            var before = AppDomain.CurrentDomain.MonitoringTotalAllocatedMemorySize;
            await call();
            return AppDomain.CurrentDomain.MonitoringTotalAllocatedMemorySize - before;
        });
        return await run.WaitAsync(Hung);
    }

    /// <summary>What a read of <paramref name="json"/> may allocate: the JSON's UTF-8 copy, the
    /// decoded icons, the parsed records and the strings, many times over, but nothing that grows
    /// without end.</summary>
    private static long Bound(string json) => 16L * json.Length * sizeof(char);

    [Fact]
    public async Task Fr44_opening_the_games_page_reads_the_list_and_returns()
    {
        var list = List(Apps, keepFocus: false);
        Assert.True(list.Length > 900_000);
        var cli = new FakeCli().Answer("games list --json", list);
        var vm = new GamesViewModel(new DsaService(cli), new KeyText());
        var told = new List<string?>();
        vm.PropertyChanged += (_, e) => told.Add(e.PropertyName);

        var allocated = await Finishes(vm.RefreshAsync);

        Assert.True(vm.IsIdle);
        Assert.False(vm.IsBusy);
        Assert.False(vm.HasError);
        Assert.Equal(Apps, vm.Apps.Count);
        Assert.All(vm.Apps, a => Assert.NotNull(a.Icon));
        Assert.Equal(new[] { "games list --json" }, cli.Calls);
        // The page is told twice, once as the read starts and once as it ends; nothing rebuilds
        // the page again and again.
        Assert.Equal(new string?[] { "", "" }, told);
        Assert.True(allocated < Bound(list), $"reading the list allocated {allocated} bytes");
    }

    [Fact]
    public async Task Fr44_each_change_to_the_list_returns_and_leaves_the_page_idle()
    {
        var off = List(Apps, keepFocus: false);
        var on = List(Apps, keepFocus: true);
        var cli = new FakeCli()
            .Answer("games list --json", off)
            .Answer("games keep-focus on com.example.app1 --json", off)
            .Answer("games select-all --json", on)
            .Answer("games remove com.example.app0 --json", List(Apps - 1, keepFocus: true));
        var vm = new GamesViewModel(new DsaService(cli), new KeyText());

        await Finishes(vm.RefreshAsync);
        Assert.True(Bound(off) > await Finishes(() => vm.SetKeepFocusAsync("com.example.app1", true)));
        Assert.True(vm.IsIdle);
        Assert.True(Bound(on) > await Finishes(vm.SelectAllAsync));
        Assert.True(vm.IsIdle);
        Assert.True(vm.AllOn);
        Assert.True(Bound(on) > await Finishes(() => vm.RemoveAsync("com.example.app0")));
        Assert.True(vm.IsIdle);
        Assert.False(vm.HasError);
        Assert.Equal(Apps - 1, vm.Apps.Count);
        Assert.Equal(new[]
        {
            "games list --json",
            "games keep-focus on com.example.app1 --json",
            "games select-all --json",
            "games remove com.example.app0 --json",
        }, cli.Calls);
    }

    [Fact]
    public async Task Fr44_a_watched_list_of_every_app_is_taken_once_and_returns()
    {
        var list = List(Apps, keepFocus: false);
        var cli = new FakeCli().Answer("games list --json", List(Apps - 1, keepFocus: false));
        var vm = new GamesViewModel(new DsaService(cli), new KeyText());
        await Finishes(vm.RefreshAsync);
        var told = new List<string?>();
        vm.PropertyChanged += (_, e) => told.Add(e.PropertyName);

        // One line of dsa games watch, after an app was installed.
        var watched = DsaService.ParseGamesLine(list);
        Assert.NotNull(watched);
        await Finishes(() => vm.ApplyWatchedAsync(watched!));

        Assert.True(vm.IsIdle);
        Assert.Equal(Apps, vm.Apps.Count);
        Assert.Equal(new string?[] { "" }, told);
        // Taking a watched list reads nothing more.
        Assert.Equal(new[] { "games list --json" }, cli.Calls);
    }
}

/// <summary>Tests that measure what a call allocates. They run after the others and one at a
/// time, because .NET Framework counts the allocations of every thread in the app domain.</summary>
[CollectionDefinition(nameof(AllocationMeasured), DisableParallelization = true)]
public sealed class AllocationMeasured
{
}
