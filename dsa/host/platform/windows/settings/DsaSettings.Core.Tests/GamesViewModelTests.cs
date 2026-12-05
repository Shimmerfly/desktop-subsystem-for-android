using System.Globalization;
using System.Xml.Linq;
using Xunit;

namespace Dsa.Settings.Core.Tests;

public class GamesViewModelTests
{
    private static string App(string package, string label, bool game, bool keepFocus, string icon = "") =>
        "{\"package\":\"" + package + "\",\"label\":\"" + label + "\",\"game\":" + (game ? "true" : "false") +
        ",\"added\":" + (game ? "false" : "true") + ",\"removable\":" + (game ? "false" : "true") +
        ",\"keep_focus\":" + (keepFocus ? "true" : "false") + ",\"icon_png\":\"" + icon + "\"}";

    /// <summary>An installed app that is not on the list, as <c>dsa games addable</c> prints it.</summary>
    private static string Offered(string package, string label) =>
        "{\"package\":\"" + package + "\",\"label\":\"" + label + "\",\"game\":false,\"added\":false," +
        "\"removable\":true,\"keep_focus\":false,\"icon_png\":\"iVBORw==\"}";

    private static string List(params string[] apps) => "{\"apps\":[" + string.Join(",", apps) + "]}";

    private static string Valley(bool on) => App("com.ustwo.monumentvalley", "Monument Valley", true, on, "iVBORw==");

    private static string Notes(bool on) => App("com.example.notes", "", false, on);

    private static GamesViewModel ViewModel(FakeCli cli) => new(new DsaService(cli), new KeyText());

    public GamesViewModelTests()
    {
        CultureInfo.CurrentCulture = CultureInfo.InvariantCulture;
    }

    [Fact]
    public async Task Fr44_the_list_shows_games_and_added_apps_with_keep_focus_off_by_default()
    {
        var cli = new FakeCli().Answer("games list --json", List(Valley(false), Notes(false)));
        var vm = ViewModel(cli);
        await vm.RefreshAsync();
        Assert.False(vm.HasError);
        Assert.False(vm.HasNone);
        Assert.True(vm.HasApps);
        Assert.Equal(2, vm.Apps.Count);
        // The service's order, games first.
        Assert.Equal("Monument Valley", vm.Apps[0].Label);
        Assert.True(vm.Apps[0].Game);
        Assert.Equal("Games_GameDetail", vm.Apps[0].Detail);
        Assert.Equal(new byte[] { 0x89, (byte)'P', (byte)'N', (byte)'G' }, vm.Apps[0].Icon);
        // An added app says so; one with no name shows its package, and no icon.
        Assert.Equal("com.example.notes", vm.Apps[1].Label);
        Assert.Equal("Games_AddedDetail", vm.Apps[1].Detail);
        Assert.Null(vm.Apps[1].Icon);
        Assert.All(vm.Apps, a => Assert.False(a.KeepFocus));
        Assert.False(vm.AllOn);
    }

    [Fact]
    public void Fr44_the_games_page_puts_game_convenience_last()
    {
        Assert.Equal(
            new[] { GamesViewModel.Section.Controllers, GamesViewModel.Section.KeyMaps, GamesViewModel.Section.Convenience },
            GamesViewModel.Sections);
        // The page draws its sections in that order.
        XNamespace wpf = "http://schemas.microsoft.com/winfx/2006/xaml/presentation";
        var headers = GamesPage().Descendants(wpf + "TextBlock")
            .Select(t => (string?)t.Attribute("Style") == "{StaticResource SectionHeader}" ? (string?)t.Attribute("Text") : null)
            .Where(text => text is not null)
            .ToList();
        Assert.Equal(new[]
        {
            "{l:Text GamesControllersHeader.Text}",
            "{l:Text GamesKeyMapHeader.Text}",
            "{l:Text GamesConvenienceHeader.Text}",
        }, headers);
    }

    [Fact]
    public async Task Fr44_add_app_offers_the_apps_not_listed_and_adds_the_ones_picked()
    {
        var cli = new FakeCli()
            .Answer("games list --json", List(Valley(false)))
            .Answer("games addable --json", List(Offered("com.example.notes", "Notes"), Offered("com.example.maps", "Maps")))
            .Answer("games add com.example.notes com.example.maps --json", List(Valley(false),
                App("com.example.maps", "Maps", false, false), App("com.example.notes", "Notes", false, false)));
        var vm = ViewModel(cli);
        await vm.RefreshAsync();
        Assert.False(vm.PickerOpen);
        await vm.OpenPickerAsync();
        Assert.True(vm.PickerOpen);
        Assert.False(vm.CanAddPicked);
        Assert.Equal(new[] { "com.example.notes", "com.example.maps" }, vm.PickerApps.Select(a => a.Package));
        Assert.All(vm.PickerApps, a => Assert.NotNull(a.Icon));
        // The search matches a name or a package.
        vm.PickerSearch = "map";
        Assert.Equal("Maps", Assert.Single(vm.PickerApps).Label);
        vm.SetPicked("com.example.maps", true);
        vm.PickerSearch = "zzz";
        Assert.True(vm.PickerHasNoMatches);
        vm.PickerSearch = "";
        vm.SetPicked("com.example.notes", true);
        Assert.True(vm.CanAddPicked);
        Assert.All(vm.PickerApps, a => Assert.True(a.Picked));
        await vm.AddPickedAsync();
        Assert.Contains("games add com.example.notes com.example.maps --json", cli.Calls);
        Assert.False(vm.PickerOpen);
        Assert.Equal(3, vm.Apps.Count);
        Assert.All(vm.Apps.Skip(1), a => Assert.True(a.Removable));
    }

    [Fact]
    public async Task Fr44_the_picker_says_when_every_app_is_listed_and_closes_without_adding()
    {
        var cli = new FakeCli()
            .Answer("games list --json", List(Valley(false)))
            .Answer("games addable --json", List());
        var vm = ViewModel(cli);
        await vm.RefreshAsync();
        await vm.OpenPickerAsync();
        Assert.True(vm.PickerHasNone);
        vm.ClosePicker();
        Assert.False(vm.PickerOpen);
        await vm.AddPickedAsync();
        Assert.DoesNotContain(cli.Calls, c => c.StartsWith("games add ", StringComparison.Ordinal));
    }

    [Fact]
    public async Task Fr44_an_added_app_can_be_removed_and_a_game_cannot()
    {
        var cli = new FakeCli()
            .Answer("games list --json", List(Valley(true), Notes(true)))
            .Answer("games remove com.example.notes --json", List(Valley(true)));
        var vm = ViewModel(cli);
        await vm.RefreshAsync();
        Assert.False(vm.Apps[0].Removable);
        Assert.True(vm.Apps[1].Removable);
        await vm.RemoveAsync("com.example.notes");
        Assert.Equal("com.ustwo.monumentvalley", Assert.Single(vm.Apps).Package);
    }

    [Fact]
    public async Task Fr44_a_switch_turns_keep_focus_on_and_off_for_its_app()
    {
        var cli = new FakeCli()
            .Answer("games list --json", List(Valley(false), Notes(false)))
            .Answer("games keep-focus on com.ustwo.monumentvalley --json", List(Valley(true), Notes(false)))
            .Answer("games keep-focus off com.ustwo.monumentvalley --json", List(Valley(false), Notes(false)));
        var vm = ViewModel(cli);
        await vm.RefreshAsync();
        await vm.SetKeepFocusAsync("com.ustwo.monumentvalley", true);
        Assert.True(vm.Apps[0].KeepFocus);
        Assert.False(vm.Apps[1].KeepFocus);
        await vm.SetKeepFocusAsync("com.ustwo.monumentvalley", false);
        Assert.False(vm.Apps[0].KeepFocus);
        Assert.Contains("games keep-focus off com.ustwo.monumentvalley --json", cli.Calls);
    }

    [Fact]
    public async Task Fr44_select_all_turns_every_app_on_and_pressed_again_off()
    {
        var cli = new FakeCli()
            .Answer("games list --json", List(Valley(true), Notes(false)))
            .Answer("games select-all --json", List(Valley(true), Notes(true)));
        var vm = ViewModel(cli);
        await vm.RefreshAsync();
        Assert.False(vm.AllOn);
        await vm.SelectAllAsync();
        Assert.All(vm.Apps, a => Assert.True(a.KeepFocus));
        Assert.True(vm.AllOn);
        // Pressed again with every app on, dsa turns every app off.
        cli.Answer("games select-all --json", List(Valley(false), Notes(false)));
        await vm.SelectAllAsync();
        Assert.All(vm.Apps, a => Assert.False(a.KeepFocus));
        Assert.False(vm.AllOn);
        Assert.Equal(2, cli.Calls.Count(c => c == "games select-all --json"));
    }

    [Fact]
    public async Task Fr44_the_list_follows_the_apps_as_they_are_installed_and_uninstalled()
    {
        var cli = new FakeCli()
            .Answer("games list --json", List(Valley(false), Notes(false)))
            .Answer("games addable --json", List());
        var stream = new ListedStream("not json", List(Notes(true)));
        var vm = new GamesViewModel(new DsaService(cli), new KeyText(), stream);
        await vm.RefreshAsync();
        await vm.OpenPickerAsync();
        using var stop = new CancellationTokenSource();
        var watch = vm.WatchAppsAsync(TimeSpan.FromHours(1), stop.Token);
        // The stream ends after its lines and the watch waits to watch again.
        for (var i = 0; i < 100 && vm.Apps.Count != 1; i++)
        {
            await Task.Delay(10);
        }
        stop.Cancel();
        await watch;
        Assert.Equal("com.example.notes", Assert.Single(vm.Apps).Package);
        Assert.Contains("games watch --json", stream.Asked);
        // The open picker read what it offers again.
        Assert.Equal(2, cli.Calls.Count(c => c == "games addable --json"));
        Assert.Null(DsaService.ParseGamesLine("{\"event\":\"other\"}"));
    }

    [Fact]
    public async Task Fr44_the_page_says_when_the_list_is_empty_and_when_dsa_fails()
    {
        var cli = new FakeCli().Answer("games list --json", List());
        var vm = ViewModel(cli);
        await vm.RefreshAsync();
        Assert.True(vm.HasNone);
        Assert.False(vm.HasApps);
        Assert.False(vm.AllOn);

        var failing = ViewModel(new FakeCli().Fail("games list --json", "dsa: cannot reach the DSA service"));
        await failing.RefreshAsync();
        Assert.True(failing.HasError);
        Assert.Empty(failing.Apps);
    }

    [Fact]
    public async Task Nfr1_the_games_page_lets_go_of_its_list_and_picker_when_left()
    {
        var cli = new FakeCli()
            .Answer("games list --json", List(Valley(false)))
            .Answer("games addable --json", List(Offered("com.example.notes", "Notes")));
        var vm = ViewModel(cli);
        await vm.RefreshAsync();
        await vm.OpenPickerAsync();
        Assert.Single(vm.Apps);
        vm.Release();
        Assert.Empty(vm.Apps);
        Assert.False(vm.Loaded);
        Assert.False(vm.PickerOpen);
        Assert.Empty(vm.PickerApps);
        await vm.RefreshAsync();
        Assert.Single(vm.Apps);
    }

    private static XDocument GamesPage()
    {
        // The tests run from dsa/target/settings/..., outside the source tree, so each folder
        // above is tried both as the settings folder and as the repository's dsa folder.
        string[] relative = { Path.Combine("DsaSettings", "Pages", "GamesPage.xaml"),
            Path.Combine("host", "platform", "windows", "settings", "DsaSettings", "Pages", "GamesPage.xaml") };
        string? found = null;
        for (var dir = new DirectoryInfo(AppContext.BaseDirectory); dir is not null && found is null; dir = dir.Parent)
        {
            found = relative.Select(r => Path.Combine(dir.FullName, r)).FirstOrDefault(File.Exists);
        }
        Assert.True(found is not null, "GamesPage.xaml was not found above " + AppContext.BaseDirectory);
        return XDocument.Load(found!);
    }
}
