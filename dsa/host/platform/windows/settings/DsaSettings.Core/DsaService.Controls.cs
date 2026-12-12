using System.Text.Json;

namespace Dsa.Settings.Core;

/// <summary>A controller's buttons, sticks and triggers at one moment, as <c>dsa gamepads</c>
/// reports them: the sticks from -32768 to 32767, the triggers from 0 to 255.</summary>
public sealed record GamepadInput(
    IReadOnlyList<string> Held, int LeftX, int LeftY, int RightX, int RightY, int LeftTrigger, int RightTrigger);

/// <summary>One controller Windows sees, whether Android has it or not.</summary>
/// <param name="Battery">The charge in percent, or null when the controller does not say.</param>
public sealed record Gamepad(
    string Key, string Name, string Interface, string Link, int? Battery, bool Rumble, bool Android, GamepadInput Input);

/// <summary>The controllers, and whether DSA's window manager reads them now.</summary>
public sealed record GamepadList(bool Watched, IReadOnlyList<Gamepad> Controllers);

/// <summary>One control of a key map, as the Games page names it.</summary>
/// <param name="Sensitivity">A mouse view's touch pixels for each count of the mouse; 0 for the
/// other kinds.</param>
/// <summary>One control of a key map: its kind, its label (its key, mouse button or shortcut),
/// a mouse view's sensitivity, and the mouse button that works it (1 is the left one, which
/// works it only while the mouse view is on; 0 for a key).</summary>
public sealed record KeyMapControl(string Kind, string Label, double Sensitivity = 0, ulong MouseButton = 0);

/// <summary>One app's keyboard to touch map.</summary>
public sealed record KeyMapEntry(string Package, string Label, byte[] IconPng, bool On, IReadOnlyList<KeyMapControl> Controls);

/// <summary>What an import gave: every map then, and how many of the file's controls were left
/// out because they had no key or mouse button and would do nothing.</summary>
public sealed record KeyMapImport(IReadOnlyList<KeyMapEntry> Maps, int LeftOut);

/// <summary>The Games page's controllers and key maps: <c>dsa gamepads</c> and
/// <c>dsa keymap</c>.</summary>
public sealed partial class DsaService
{
    /// <summary>The arguments that print the controllers again each time they change.</summary>
    public static readonly IReadOnlyList<string> GamepadsWatchArgs = new[] { "gamepads", "watch", "--json" };

    /// <summary>Reads what <c>dsa gamepads ... --json</c> prints: <c>watched</c> and
    /// <c>controllers</c>.</summary>
    public static GamepadList ReadGamepads(JsonElement json) => new(
        Bool(json, "watched"),
        Items(json, "controllers")
            .Where(c => c.ValueKind == JsonValueKind.Object)
            .Select(c =>
            {
                var state = c.TryGetProperty("state", out var s) && s.ValueKind == JsonValueKind.Object ? s : default;
                var input = state.ValueKind == JsonValueKind.Object
                    ? new GamepadInput(
                        OptionalStrings(state, "held") ?? Array.Empty<string>(),
                        Int(state, "left_x"), Int(state, "left_y"), Int(state, "right_x"), Int(state, "right_y"),
                        Int(state, "left_trigger"), Int(state, "right_trigger"))
                    : new GamepadInput(Array.Empty<string>(), 0, 0, 0, 0, 0, 0);
                int? battery = c.TryGetProperty("battery_percent", out var b) && b.ValueKind == JsonValueKind.Number &&
                    b.TryGetInt32(out var percent)
                    ? percent
                    : null;
                return new Gamepad(String(c, "key"), String(c, "name"), String(c, "interface"), String(c, "link"),
                    battery, Bool(c, "rumble"), Bool(c, "android"), input);
            })
            .Where(c => c.Key.Length > 0)
            .ToList());

    /// <summary>One line of <c>dsa gamepads watch --json</c>; null for a line that is not the
    /// list.</summary>
    public static GamepadList? ParseGamepadsLine(string line)
    {
        try
        {
            using var document = JsonDocument.Parse(line);
            return document.RootElement.ValueKind == JsonValueKind.Object
                ? ReadGamepads(document.RootElement)
                : null;
        }
        catch (JsonException)
        {
            return null;
        }
    }

    /// <summary>The controllers Windows sees.</summary>
    public async Task<GamepadList> GamepadsAsync() =>
        ReadGamepads(await RunJsonAsync("gamepads", "list").ConfigureAwait(true));

    /// <summary>Gives Android the controller of <paramref name="key"/>, or keeps it away.</summary>
    public async Task<GamepadList> SetGamepadAndroidAsync(string key, bool on) =>
        ReadGamepads(await RunJsonAsync("gamepads", "android", key, on ? "on" : "off").ConfigureAwait(true));

    /// <summary>Runs the controller's motors for a moment.</summary>
    public Task RumbleGamepadAsync(string key) => RunJsonAsync("gamepads", "rumble", key);

    /// <summary>Reads what <c>dsa keymap ... --json</c> prints: <c>maps</c>.</summary>
    public static IReadOnlyList<KeyMapEntry> ReadKeyMaps(JsonElement json) => Items(json, "maps")
        .Where(m => m.ValueKind == JsonValueKind.Object)
        .Select(m => new KeyMapEntry(String(m, "package"), String(m, "label"), Base64(m, "icon_png"), Bool(m, "on"),
            Items(m, "controls")
                .Where(c => c.ValueKind == JsonValueKind.Object)
                .Select(c => new KeyMapControl(String(c, "kind"), String(c, "label"),
                    c.TryGetProperty("sensitivity", out var s) && s.ValueKind == JsonValueKind.Number ? s.GetDouble() : 0,
                    Number(c, "mouse_button")))
                .ToList()))
        .Where(m => m.Package.Length > 0)
        .ToList();

    /// <summary>Every app's key map.</summary>
    public async Task<IReadOnlyList<KeyMapEntry>> KeyMapsAsync() =>
        ReadKeyMaps(await RunJsonAsync("keymap", "list").ConfigureAwait(true));

    /// <summary>Turns an app's key map on or off.</summary>
    public async Task<IReadOnlyList<KeyMapEntry>> SetKeyMapOnAsync(string package, bool on) =>
        ReadKeyMaps(await RunJsonAsync("keymap", on ? "on" : "off", package).ConfigureAwait(true));

    /// <summary>Removes an app's key map.</summary>
    public async Task<IReadOnlyList<KeyMapEntry>> DeleteKeyMapAsync(string package) =>
        ReadKeyMaps(await RunJsonAsync("keymap", "delete", package).ConfigureAwait(true));

    /// <summary>Writes an app's key map to <paramref name="file"/>.</summary>
    public Task ExportKeyMapAsync(string package, string file) => RunJsonAsync("keymap", "export", package, file);

    /// <summary>Reads a key map from <paramref name="file"/> for the app it names, and returns every
    /// map then, with how many controls it left out.</summary>
    public async Task<KeyMapImport> ImportKeyMapAsync(string file)
    {
        var json = await RunJsonAsync("keymap", "import", file).ConfigureAwait(true);
        return new KeyMapImport(ReadKeyMaps(json), Int(json, "left_out"));
    }
}
