using System.Globalization;

namespace Dsa.Settings.Core;

/// <summary>A controller as the Games page shows it. It stays the same object while the
/// controller stays connected, so its live values change in place and the card the user is
/// looking at is not drawn again.</summary>
public sealed class GamepadRow : ObservableObject
{
    private string _detail = "";
    private string _battery = "";
    private string _values = "";
    private bool _android;
    private bool _rumble;

    public GamepadRow(string key, string name)
    {
        Key = key;
        Name = name;
    }

    public string Key { get; }
    public string Name { get; }

    /// <summary>How it is connected: its interface and link.</summary>
    public string Detail { get => _detail; private set => Set(ref _detail, value); }

    /// <summary>Its battery, or empty when it does not say.</summary>
    public string Battery { get => _battery; private set => Set(ref _battery, value); }

    public bool HasBattery => _battery.Length > 0;

    /// <summary>Its buttons, sticks and triggers now, for the input test.</summary>
    public string Values { get => _values; private set => Set(ref _values, value); }

    /// <summary>Whether the user gives it to Android.</summary>
    public bool Android { get => _android; private set => Set(ref _android, value); }

    /// <summary>Whether it can vibrate, which the test offers.</summary>
    public bool Rumble { get => _rumble; private set => Set(ref _rumble, value); }

    private void Set<T>(ref T field, T value, [System.Runtime.CompilerServices.CallerMemberName] string? name = null)
    {
        if (EqualityComparer<T>.Default.Equals(field, value))
        {
            return;
        }
        field = value;
        Changed(name);
        if (name == nameof(Battery))
        {
            Changed(nameof(HasBattery));
        }
    }

    internal void Update(Gamepad pad, ITextSource text)
    {
        var link = text.Get(pad.Link switch
        {
            "wired" => "GamesControllerLink_Wired",
            "wireless" => "GamesControllerLink_Wireless",
            "bluetooth" => "GamesControllerLink_Bluetooth",
            _ => "GamesControllerLink_Unknown",
        });
        Detail = pad.Interface.Length > 0
            ? string.Format(CultureInfo.CurrentCulture, text.Get("GamesController_Detail"), pad.Interface, link)
            : link;
        Battery = pad.Battery is { } percent
            ? string.Format(CultureInfo.CurrentCulture, text.Get("GamesController_Battery"), percent)
            : "";
        var held = pad.Input.Held.Count > 0
            ? string.Join(" ", pad.Input.Held)
            : text.Get("GamesControllerTest_NoButtons");
        Values = string.Format(CultureInfo.CurrentCulture, text.Get("GamesControllerTest_Values"), held,
            pad.Input.LeftX, pad.Input.LeftY, pad.Input.RightX, pad.Input.RightY,
            pad.Input.LeftTrigger, pad.Input.RightTrigger);
        Android = pad.Android;
        Rumble = pad.Rumble;
    }
}

/// <summary>An app's key map as the Games page lists it.</summary>
public sealed record KeyMapRow(string Package, string Label, string Detail, bool On, byte[]? Icon);

/// <summary>The Games page's other two parts: "Game controllers", every controller Windows sees
/// with whether Android has it, its battery and a live input test; and "Keyboard to touch
/// mapping", every app's key map with its switch, export, import and delete. The maps are
/// made on the game's window itself.</summary>
public sealed partial class GamesViewModel
{
    private readonly List<GamepadRow> _controllers = new();
    private bool _controllersWatched;
    private bool _controllersRead;
    private IReadOnlyList<KeyMapEntry>? _keyMaps;
    private string? _keyMapNotice;

    public IReadOnlyList<GamepadRow> Controllers => _controllers.ToList();
    public bool HasControllers => _controllers.Count > 0;
    public bool HasNoControllers => _controllersRead && _controllersWatched && _controllers.Count == 0;
    public bool ControllersUnwatched => _controllersRead && !_controllersWatched;

    public IReadOnlyList<KeyMapRow> KeyMaps => (_keyMaps ?? Array.Empty<KeyMapEntry>())
        .Select(m => new KeyMapRow(
            m.Package,
            m.Label.Length > 0 ? m.Label : m.Package,
            string.Format(CultureInfo.CurrentCulture, _text.Get("GamesKeyMap_Detail"), m.Controls.Count,
                string.Join(", ", m.Controls.Select(ControlLabel))),
            m.On,
            m.IconPng.Length > 0 ? m.IconPng : null))
        .ToList();

    /// <summary>How a control is named in its map's line: its key, or for a mouse view, which
    /// takes no key, what it is with the shortcut that turns it on and its sensitivity. A
    /// control the left button works says it does so only while the mouse view is on.</summary>
    private string ControlLabel(KeyMapControl control) => control.Kind == "mouse-view"
        ? string.Format(CultureInfo.CurrentCulture, _text.Get("GamesKeyMap_MouseView"), control.Label,
            control.Sensitivity.ToString("0.##", CultureInfo.CurrentCulture))
        : control.MouseButton == LeftButton
            ? string.Format(CultureInfo.CurrentCulture, _text.Get("GamesKeyMap_LeftButton"), control.Label)
            : control.Label;

    /// <summary>The left mouse button, as a key map names it.</summary>
    private const ulong LeftButton = 1;

    public bool HasNoKeyMaps => _keyMaps is { Count: 0 };

    /// <summary>What the last import left out, said under the key maps; empty when it left
    /// out nothing.</summary>
    public string KeyMapNotice => _keyMapNotice ?? "";

    public bool HasKeyMapNotice => _keyMapNotice is not null;

    /// <summary>Takes the controllers as dsa last reported them. A controller already shown
    /// keeps its row; only the list's members change when one comes or goes.</summary>
    public void Apply(GamepadList list)
    {
        var membersChanged = _controllers.Count != list.Controllers.Count ||
            _controllers.Zip(list.Controllers).Any(pair => pair.First.Key != pair.Second.Key);
        if (membersChanged)
        {
            var kept = _controllers.ToDictionary(row => row.Key, StringComparer.Ordinal);
            _controllers.Clear();
            foreach (var pad in list.Controllers)
            {
                _controllers.Add(kept.TryGetValue(pad.Key, out var row) ? row : new GamepadRow(pad.Key, pad.Name));
            }
        }
        foreach (var (row, pad) in _controllers.Zip(list.Controllers))
        {
            row.Update(pad, _text);
        }
        var watchedChanged = _controllersWatched != list.Watched || !_controllersRead;
        _controllersWatched = list.Watched;
        _controllersRead = true;
        if (membersChanged || watchedChanged)
        {
            Changed(nameof(Controllers));
            Changed(nameof(HasControllers));
            Changed(nameof(HasNoControllers));
            Changed(nameof(ControllersUnwatched));
        }
    }

    /// <summary>Reads the controllers and the key maps.</summary>
    public Task RefreshControlsAsync() => RunControls(async () =>
    {
        Apply(await _service.GamepadsAsync().ConfigureAwait(true));
        _keyMaps = await _service.KeyMapsAsync().ConfigureAwait(true);
    });

    /// <summary>Gives Android a controller, or keeps it away.</summary>
    public Task SetControllerAndroidAsync(string key, bool on) =>
        RunControls(async () => Apply(await _service.SetGamepadAndroidAsync(key, on).ConfigureAwait(true)));

    /// <summary>Runs a controller's motors for a moment.</summary>
    public Task RumbleAsync(string key) => RunControls(() => _service.RumbleGamepadAsync(key));

    public Task SetKeyMapOnAsync(string package, bool on) =>
        RunControls(async () => _keyMaps = await _service.SetKeyMapOnAsync(package, on).ConfigureAwait(true));

    public Task DeleteKeyMapAsync(string package) =>
        RunControls(async () => _keyMaps = await _service.DeleteKeyMapAsync(package).ConfigureAwait(true));

    public Task ExportKeyMapAsync(string package, string file) =>
        RunControls(() => _service.ExportKeyMapAsync(package, file));

    /// <summary>Imports a key map file; when the file held controls with no key or mouse
    /// button, the page says how many were left out.</summary>
    public Task ImportKeyMapAsync(string file) => RunControls(async () =>
    {
        SetKeyMapNotice(null);
        var imported = await _service.ImportKeyMapAsync(file).ConfigureAwait(true);
        _keyMaps = imported.Maps;
        if (imported.LeftOut > 0)
        {
            SetKeyMapNotice(string.Format(CultureInfo.CurrentCulture, _text.Get("GamesKeyMap_LeftOut"),
                imported.LeftOut));
        }
    });

    private void SetKeyMapNotice(string? notice)
    {
        _keyMapNotice = notice;
        Changed(nameof(KeyMapNotice));
        Changed(nameof(HasKeyMapNotice));
    }

    private async Task RunControls(Func<Task> work)
    {
        try
        {
            await work().ConfigureAwait(true);
            _error = null;
        }
        catch (Exception e)
        {
            _error = Format.Problem(_text, e);
        }
        Changed(nameof(Error));
        Changed(nameof(HasError));
        Changed(nameof(KeyMaps));
        Changed(nameof(HasNoKeyMaps));
    }

    /// <summary>Follows the controllers through <c>dsa gamepads watch</c> until
    /// <paramref name="cancel"/> stops it. When the watch ends, as it does when the service
    /// restarts, it watches again once <paramref name="turns"/> says a status, not on a timer.
    /// Does nothing without a stream.</summary>
    public async Task WatchControllersAsync(StatusTurns turns, CancellationToken cancel)
    {
        if (_stream is null)
        {
            return;
        }
        while (!cancel.IsCancellationRequested)
        {
            var seen = turns.Count;
            try
            {
                await foreach (var line in _stream.LinesAsync(DsaService.GamepadsWatchArgs, cancel).ConfigureAwait(true))
                {
                    if (DsaService.ParseGamepadsLine(line) is { } list)
                    {
                        Apply(list);
                    }
                }
            }
            catch (OperationCanceledException)
            {
                return;
            }
            catch (DsaException)
            {
                // The service is away; the page keeps what it shows and watches again below.
            }
            try
            {
                await turns.AfterAsync(seen, cancel).ConfigureAwait(true);
            }
            catch (OperationCanceledException)
            {
                return;
            }
        }
    }

    /// <summary>Lets go of the controllers and maps, with the rest of the page.</summary>
    private void ReleaseControls()
    {
        _controllers.Clear();
        _controllersRead = false;
        _keyMaps = null;
    }
}
