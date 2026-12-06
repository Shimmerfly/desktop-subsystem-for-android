using System.Globalization;
using Xunit;

namespace Dsa.Settings.Core.Tests;

/// <summary>A stream that gives the lines it was given, then ends.</summary>
internal sealed class ListedStream : ILogStream
{
    private readonly string[] _lines;
    public List<string> Asked { get; } = new();

    public ListedStream(params string[] lines)
    {
        _lines = lines;
    }

    public async IAsyncEnumerable<string> LinesAsync(
        IReadOnlyList<string> args,
        [System.Runtime.CompilerServices.EnumeratorCancellation] CancellationToken cancel)
    {
        Asked.Add(string.Join(" ", args));
        foreach (var line in _lines)
        {
            await Task.Yield();
            yield return line;
        }
    }
}

public class GamesControlsTests
{
    private static string Pad(string key, bool android, string held = "", int leftX = 0, string battery = "null") =>
        "{\"key\":\"" + key + "\",\"name\":\"Xbox Controller 1\",\"interface\":\"XInput\",\"link\":\"bluetooth\"," +
        "\"battery_percent\":" + battery + ",\"rumble\":true,\"android\":" + (android ? "true" : "false") +
        ",\"pad_id\":0,\"state\":{\"buttons\":1,\"held\":[" + held + "],\"left_x\":" + leftX +
        ",\"left_y\":-5,\"right_x\":0,\"right_y\":0,\"left_trigger\":255,\"right_trigger\":0}}";

    private static string Pads(bool watched, params string[] pads) =>
        "{\"watched\":" + (watched ? "true" : "false") + ",\"controllers\":[" + string.Join(",", pads) + "]}";

    private static string Map(string package, bool on) =>
        "{\"package\":\"" + package + "\",\"label\":\"Chess\",\"icon_png\":\"\",\"on\":" + (on ? "true" : "false") +
        ",\"controls\":[{\"kind\":\"tap\",\"label\":\"Space\"},{\"kind\":\"joystick\",\"label\":\"WASD\"}]}";

    private static string Maps(params string[] maps) => "{\"maps\":[" + string.Join(",", maps) + "]}";

    public GamesControlsTests()
    {
        CultureInfo.CurrentCulture = CultureInfo.InvariantCulture;
    }

    private static FakeCli Cli() => new FakeCli()
        .Answer("gamepads list --json", Pads(true, Pad("xinput:0", true, "\"A\"", 1200, "60")))
        .Answer("keymap list --json", Maps(Map("com.example.chess", false)));

    [Fact]
    public async Task Fr44_the_page_lists_the_controllers_connected_to_android_by_default_with_their_state()
    {
        var vm = new GamesViewModel(new DsaService(Cli()), new KeyText());
        await vm.RefreshControlsAsync();
        Assert.False(vm.HasError);
        var pad = Assert.Single(vm.Controllers);
        Assert.Equal("xinput:0", pad.Key);
        Assert.True(pad.Android);
        Assert.True(pad.Rumble);
        Assert.True(pad.HasBattery);
        Assert.Contains("GamesControllerLink_Bluetooth", pad.Detail);
        // The test shows the values the controller reports.
        Assert.Contains("A", pad.Values);
        Assert.False(vm.HasNoControllers);
        Assert.False(vm.ControllersUnwatched);
    }

    [Fact]
    public async Task Fr44_a_controller_is_taken_away_from_android_and_given_back_from_the_page()
    {
        var cli = Cli()
            .Answer("gamepads android xinput:0 off --json", Pads(true, Pad("xinput:0", false)))
            .Answer("gamepads android xinput:0 on --json", Pads(true, Pad("xinput:0", true)));
        var vm = new GamesViewModel(new DsaService(cli), new KeyText());
        await vm.RefreshControlsAsync();
        var row = vm.Controllers[0];
        await vm.SetControllerAndroidAsync("xinput:0", false);
        Assert.False(row.Android);
        // The same row: the card the user looks at stays.
        Assert.Same(row, vm.Controllers[0]);
        await vm.SetControllerAndroidAsync("xinput:0", true);
        Assert.True(row.Android);
        Assert.Contains("gamepads android xinput:0 off --json", cli.Calls);
    }

    [Fact]
    public async Task Fr44_the_input_test_follows_the_watched_controller_in_place()
    {
        var stream = new ListedStream(
            Pads(true, Pad("xinput:0", true, "\"B\"", -32768)),
            "not json",
            Pads(true, Pad("xinput:0", true, "\"Y\"", 32767)));
        var vm = new GamesViewModel(new DsaService(Cli()), new KeyText(), stream);
        await vm.RefreshControlsAsync();
        var row = vm.Controllers[0];
        using var stop = new CancellationTokenSource();
        var watch = vm.WatchControllersAsync(new StatusTurns(), stop.Token);
        // The stream ends after its lines and the watch waits to watch again.
        for (var i = 0; i < 100 && !row.Values.Contains("32767", StringComparison.Ordinal); i++)
        {
            await Task.Delay(10);
        }
        stop.Cancel();
        await watch;
        Assert.Same(row, vm.Controllers[0]);
        Assert.Contains("32767", row.Values);
        Assert.Contains("gamepads watch --json", stream.Asked);
    }

    [Fact]
    public async Task Fr44_nfr3_a_games_watch_that_ended_starts_again_only_on_a_status()
    {
        var stream = new ListedStream(Pads(true, Pad("xinput:0", true)));
        var vm = new GamesViewModel(new DsaService(Cli()), new KeyText(), stream);
        var turns = new StatusTurns();
        using var stop = new CancellationTokenSource();
        var controllers = vm.WatchControllersAsync(turns, stop.Token);
        var apps = vm.WatchAppsAsync(turns, stop.Token);
        static int Count(ListedStream stream, string args) => stream.Asked.Count(a => a == args);
        for (var i = 0; i < 100 && stream.Asked.Count < 2; i++)
        {
            await Task.Delay(10);
        }
        // Both watches ended with the stream; settings and an unreachable service start none.
        turns.Tell(new StatusNews(StatusNewsKind.Settings));
        turns.Tell(new StatusNews(StatusNewsKind.Unreachable, Reason: "away"));
        await Task.Delay(100);
        Assert.Equal(1, Count(stream, "gamepads watch --json"));
        Assert.Equal(1, Count(stream, "games watch --json"));
        // A status starts each once more.
        turns.Tell(new StatusNews(StatusNewsKind.Status));
        for (var i = 0; i < 100 && stream.Asked.Count < 4; i++)
        {
            await Task.Delay(10);
        }
        Assert.Equal(2, Count(stream, "gamepads watch --json"));
        Assert.Equal(2, Count(stream, "games watch --json"));
        stop.Cancel();
        await Task.WhenAll(controllers, apps);
    }

    [Fact]
    public async Task Fr44_with_no_window_manager_the_page_says_controllers_are_read_after_sign_in()
    {
        var cli = new FakeCli()
            .Answer("gamepads list --json", Pads(false))
            .Answer("keymap list --json", Maps());
        var vm = new GamesViewModel(new DsaService(cli), new KeyText());
        await vm.RefreshControlsAsync();
        Assert.True(vm.ControllersUnwatched);
        Assert.False(vm.HasNoControllers);
        Assert.True(vm.HasNoKeyMaps);
    }

    [Fact]
    public async Task Fr44_key_maps_are_off_by_default_turned_on_exported_imported_and_deleted()
    {
        var cli = Cli()
            .Answer("keymap on com.example.chess --json", Maps(Map("com.example.chess", true)))
            .Answer("keymap export com.example.chess C:\\maps\\chess.json --json", "{\"exported\":\"com.example.chess\"}")
            .Answer("keymap import C:\\maps\\chess.json --json", Maps(Map("com.example.chess", true)))
            .Answer("keymap delete com.example.chess --json", Maps());
        var vm = new GamesViewModel(new DsaService(cli), new KeyText());
        await vm.RefreshControlsAsync();
        var map = Assert.Single(vm.KeyMaps);
        Assert.False(map.On);
        Assert.Equal("Chess", map.Label);
        Assert.Contains("Space", map.Detail);
        await vm.SetKeyMapOnAsync("com.example.chess", true);
        Assert.True(vm.KeyMaps[0].On);
        await vm.ExportKeyMapAsync("com.example.chess", "C:\\maps\\chess.json");
        await vm.ImportKeyMapAsync("C:\\maps\\chess.json");
        Assert.False(vm.HasError);
        Assert.True(vm.KeyMaps[0].On);
        await vm.DeleteKeyMapAsync("com.example.chess");
        Assert.True(vm.HasNoKeyMaps);
    }

    [Fact]
    public async Task Fr44_an_import_that_left_out_controls_without_a_key_says_how_many()
    {
        var cli = Cli()
            .Answer("keymap import D:/maps/old.json --json",
                "{\"maps\":[" + Map("com.example.chess", true) + "],\"left_out\":2}")
            .Answer("keymap import D:/maps/chess.json --json",
                "{\"maps\":[" + Map("com.example.chess", true) + "],\"left_out\":0}");
        var vm = new GamesViewModel(new DsaService(cli), new KeyText());
        await vm.RefreshControlsAsync();
        Assert.False(vm.HasKeyMapNotice);
        await vm.ImportKeyMapAsync("D:/maps/old.json");
        Assert.False(vm.HasError);
        Assert.True(vm.HasKeyMapNotice);
        Assert.Equal("left out 2", vm.KeyMapNotice);
        Assert.True(vm.KeyMaps[0].On);
        // The next import that leaves out nothing takes the notice away.
        await vm.ImportKeyMapAsync("D:/maps/chess.json");
        Assert.False(vm.HasKeyMapNotice);
    }

    [Fact]
    public async Task Fr44_a_mouse_view_is_listed_with_its_shortcut_and_sensitivity()
    {
        var map = "{\"package\":\"com.example.shooter\",\"label\":\"Shooter\",\"icon_png\":\"\",\"on\":true," +
            "\"controls\":[{\"kind\":\"tap\",\"label\":\"Space\"}," +
            "{\"kind\":\"mouse-view\",\"label\":\"Ctrl+Shift+M\",\"sensitivity\":1.5}]}";
        var cli = new FakeCli()
            .Answer("gamepads list --json", Pads(true))
            .Answer("keymap list --json", Maps(map));
        var vm = new GamesViewModel(new DsaService(cli), new KeyText());
        await vm.RefreshControlsAsync();
        var row = Assert.Single(vm.KeyMaps);
        Assert.Equal("2 controls: Space, mouse view Ctrl+Shift+M x1.5", row.Detail);
    }

    [Fact]
    public async Task Fr44_a_left_button_control_says_it_works_with_the_mouse_view()
    {
        var map = "{\"package\":\"com.example.shooter\",\"label\":\"Shooter\",\"icon_png\":\"\",\"on\":true," +
            "\"controls\":[{\"kind\":\"repeat\",\"label\":\"LMB\",\"mouse_button\":1}," +
            "{\"kind\":\"tap\",\"label\":\"RMB\",\"mouse_button\":2}," +
            "{\"kind\":\"mouse-view\",\"label\":\"Ctrl+Shift+M\",\"sensitivity\":1}]}";
        var cli = new FakeCli()
            .Answer("gamepads list --json", Pads(true))
            .Answer("keymap list --json", Maps(map));
        var vm = new GamesViewModel(new DsaService(cli), new KeyText());
        await vm.RefreshControlsAsync();
        var row = Assert.Single(vm.KeyMaps);
        Assert.Equal("3 controls: LMB with the mouse view, RMB, mouse view Ctrl+Shift+M x1", row.Detail);
    }

    [Fact]
    public async Task Fr44_a_refused_import_shows_why()
    {
        var cli = Cli().Fail("keymap import C:\\bad.json --json", "dsa: this is not a DSA key map file");
        var vm = new GamesViewModel(new DsaService(cli), new KeyText());
        await vm.RefreshControlsAsync();
        await vm.ImportKeyMapAsync("C:\\bad.json");
        Assert.True(vm.HasError);
        Assert.Single(vm.KeyMaps);
    }
}
