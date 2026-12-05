using System.Text.Json;

namespace Dsa.Settings.Core;

/// <summary>One app of the Games page, as <c>dsa games</c> lists it: whether Android calls it a
/// game, whether the user added it (only an added app can be taken off the list), and whether it
/// keeps its focus while its window is not the active one.</summary>
public sealed record GameApp(
    string Package, string Label, bool Game, bool Added, bool Removable, bool KeepFocus, byte[] IconPng);

/// <summary>The Games page's list: <c>dsa games</c>, which reads the apps the service keeps and
/// never starts Android. What the list holds (the installed games and the apps the user added)
/// and its order (games first) are the service's.</summary>
public sealed partial class DsaService
{
    /// <summary>The arguments that print the list again each time the installed apps change
    /// it.</summary>
    public static readonly IReadOnlyList<string> GamesWatchArgs = new[] { "games", "watch", "--json" };

    /// <summary>Reads what <c>dsa games ... --json</c> prints: <c>apps</c>, each with its
    /// <c>package</c>, <c>label</c>, <c>game</c>, <c>added</c>, <c>removable</c>,
    /// <c>keep_focus</c> and <c>icon_png</c>.</summary>
    public static IReadOnlyList<GameApp> ReadGames(JsonElement json) => Items(json, "apps")
        .Where(a => a.ValueKind == JsonValueKind.Object)
        .Select(a => new GameApp(String(a, "package"), String(a, "label"), Bool(a, "game"), Bool(a, "added"),
            Bool(a, "removable"), Bool(a, "keep_focus"), Base64(a, "icon_png")))
        .Where(a => a.Package.Length > 0)
        .ToList();

    /// <summary>One line of <c>dsa games watch --json</c>; null for a line that is not the
    /// list.</summary>
    public static IReadOnlyList<GameApp>? ParseGamesLine(string line)
    {
        try
        {
            using var document = JsonDocument.Parse(line);
            return document.RootElement.ValueKind == JsonValueKind.Object &&
                document.RootElement.TryGetProperty("apps", out _)
                ? ReadGames(document.RootElement)
                : null;
        }
        catch (JsonException)
        {
            return null;
        }
    }

    /// <summary>The installed games and the apps the user added, games first, with whether each
    /// keeps its focus.</summary>
    public async Task<IReadOnlyList<GameApp>> GamesAsync() =>
        ReadGames(await RunJsonAsync("games", "list").ConfigureAwait(true));

    /// <summary>Turns keep game focus on or off for <paramref name="package"/>.</summary>
    public async Task<IReadOnlyList<GameApp>> SetKeepFocusAsync(string package, bool on) =>
        ReadGames(await RunJsonAsync("games", "keep-focus", on ? "on" : "off", package).ConfigureAwait(true));

    /// <summary>Select all: turns keep game focus on for every app of the list, or off for every
    /// one when every one is on already.</summary>
    public async Task<IReadOnlyList<GameApp>> SelectAllGamesAsync() =>
        ReadGames(await RunJsonAsync("games", "select-all").ConfigureAwait(true));

    /// <summary>The installed apps that are not on the list, which Add app offers.</summary>
    public async Task<IReadOnlyList<GameApp>> AddableGamesAsync() =>
        ReadGames(await RunJsonAsync("games", "addable").ConfigureAwait(true));

    /// <summary>Puts <paramref name="packages"/> on the list, and returns the list then.</summary>
    public async Task<IReadOnlyList<GameApp>> AddGamesAsync(IReadOnlyList<string> packages) =>
        ReadGames(await RunJsonAsync(new[] { "games", "add" }.Concat(packages).ToArray()).ConfigureAwait(true));

    /// <summary>Takes <paramref name="package"/> off the list, and returns the list then.</summary>
    public async Task<IReadOnlyList<GameApp>> RemoveGameAsync(string package) =>
        ReadGames(await RunJsonAsync("games", "remove", package).ConfigureAwait(true));
}
