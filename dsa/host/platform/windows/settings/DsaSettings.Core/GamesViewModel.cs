using System.Globalization;

namespace Dsa.Settings.Core;

/// <summary>An app as the Games page lists it: its package, name, a line that says whether it
/// is a game or an app the user added, whether it keeps its focus, whether the user may take it
/// off the list, and its icon.</summary>
public sealed record GameAppRow(
    string Package, string Label, string Detail, bool Game, bool KeepFocus, bool Removable, byte[]? Icon);

/// <summary>An installed app that Add app offers, with whether the user picked it.</summary>
public sealed record GamePickRow(string Package, string Label, string Detail, bool Picked, byte[]? Icon);

/// <summary>The Games page. Its sections are, in this order, the game controllers, the keyboard
/// to touch maps, and last "Game convenience" (<see cref="Sections"/>). Game convenience holds
/// "Keep game focus": the installed games and the apps the user added, each with a switch, games
/// first, off for every app until the user turns it on. "Add app" opens a picker of the other
/// installed apps, searchable by name and package, and adds the ones picked; an added app stays
/// until the user removes it, and a game cannot be removed. An app with the switch on stays
/// focused inside Android while the user works in another window, so a game that pauses when it
/// loses the focus keeps running; keys still go only to the window the user is in. "Select all"
/// turns every app of the list on, and pressed again (every app on) turns every one off. What
/// the list holds is the service's (<c>dsa games</c>); the page only shows it, and follows it
/// as apps are installed and uninstalled. Reading the list never starts Android.</summary>
public sealed partial class GamesViewModel : ObservableObject
{
    /// <summary>The sections of the page, top to bottom.</summary>
    public enum Section
    {
        Controllers,
        KeyMaps,
        Convenience,
    }

    /// <summary>The order the page shows its sections in: game convenience last.</summary>
    public static readonly IReadOnlyList<Section> Sections =
        new[] { Section.Controllers, Section.KeyMaps, Section.Convenience };

    private readonly DsaService _service;
    private readonly ITextSource _text;
    private readonly ILogStream? _stream;
    private IReadOnlyList<GameApp>? _apps;
    private IReadOnlyList<GameApp>? _addable;
    private readonly HashSet<string> _picked = new(StringComparer.Ordinal);
    private string _pickerSearch = "";
    private string? _error;
    private bool _busy;

    public GamesViewModel(DsaService service, ITextSource text, ILogStream? stream = null)
    {
        _service = service;
        _text = text;
        _stream = stream;
    }

    public bool IsBusy => _busy;
    public bool IsIdle => !_busy;
    public string Error => _error ?? "";
    public bool HasError => _error is not null;
    public bool Loaded => _apps is not null;
    public bool HasNone => _apps is { Count: 0 };
    public bool HasApps => _apps is { Count: > 0 };

    /// <summary>Whether every app keeps its focus, so Select all turns every app off.</summary>
    public bool AllOn => _apps is { Count: > 0 } apps && apps.All(a => a.KeepFocus);

    public IReadOnlyList<GameAppRow> Apps => (_apps ?? Array.Empty<GameApp>())
        .Select(a => new GameAppRow(
            a.Package,
            a.Label.Length > 0 ? a.Label : a.Package,
            a.Game
                ? string.Format(CultureInfo.CurrentCulture, _text.Get("Games_GameDetail"), a.Package)
                : string.Format(CultureInfo.CurrentCulture, _text.Get("Games_AddedDetail"), a.Package),
            a.Game,
            a.KeepFocus,
            a.Removable,
            a.IconPng.Length > 0 ? a.IconPng : null))
        .ToList();

    /// <summary>Whether the Add app picker is open.</summary>
    public bool PickerOpen => _addable is not null;

    /// <summary>What the user typed in the picker: matched against an app's name and
    /// package.</summary>
    public string PickerSearch
    {
        get => _pickerSearch;
        set
        {
            if (_pickerSearch == value)
            {
                return;
            }
            _pickerSearch = value ?? "";
            Changed();
            ChangedPicker();
        }
    }

    /// <summary>The installed apps not on the list that match the search, by name.</summary>
    public IReadOnlyList<GamePickRow> PickerApps
    {
        get
        {
            var query = _pickerSearch.Trim();
            return (_addable ?? Array.Empty<GameApp>())
                .Where(a => query.Length == 0
                    || a.Label.Contains(query, StringComparison.CurrentCultureIgnoreCase)
                    || a.Package.Contains(query, StringComparison.OrdinalIgnoreCase))
                .Select(a => new GamePickRow(
                    a.Package,
                    a.Label.Length > 0 ? a.Label : a.Package,
                    a.Package,
                    _picked.Contains(a.Package),
                    a.IconPng.Length > 0 ? a.IconPng : null))
                .ToList();
        }
    }

    /// <summary>Whether every installed app is on the list already.</summary>
    public bool PickerHasNone => _addable is { Count: 0 };

    /// <summary>Whether the picker has apps, but none matches the search.</summary>
    public bool PickerHasNoMatches => _addable is { Count: > 0 } && PickerApps.Count == 0;

    /// <summary>Whether any app is picked, so Add has something to add.</summary>
    public bool CanAddPicked => _picked.Count > 0 && !_busy;

    /// <summary>Lets go of the list, the picker and their icons, for a page that is left: the page
    /// reads the list afresh each time it is shown. A run in progress keeps what it brings.</summary>
    public void Release()
    {
        if (_busy)
        {
            return;
        }
        _apps = null;
        ClosePickerState();
        ReleaseControls();
        ChangedAll();
    }

    private async Task Run(Func<Task> work)
    {
        if (_busy)
        {
            return;
        }
        _busy = true;
        ChangedAll();
        try
        {
            await work().ConfigureAwait(true);
            _error = null;
        }
        catch (Exception e)
        {
            _error = Format.Problem(_text, e);
        }
        finally
        {
            _busy = false;
        }
        ChangedAll();
    }

    /// <summary>Runs <paramref name="work"/> and keeps the list it brings. It has its own name,
    /// not a second <c>Run</c>: an async lambda that ends in a value converts to both
    /// <c>Func&lt;Task&gt;</c> and <c>Func&lt;Task&lt;T&gt;&gt;</c>, and C# picks the latter, so an
    /// overload that passed such a lambda to <c>Run</c> called itself. The JIT made that a tail
    /// call, a loop that never returned to the dispatcher and kept every closure it made
    /// alive, each one holding the one before.</summary>
    private Task RunList(Func<Task<IReadOnlyList<GameApp>>> work) =>
        Run(async () =>
        {
            _apps = await work().ConfigureAwait(true);
        });

    /// <summary>Reads the list and its switches.</summary>
    public Task RefreshAsync() => RunList(_service.GamesAsync);

    /// <summary>Turns keep game focus on or off for <paramref name="package"/>.</summary>
    public Task SetKeepFocusAsync(string package, bool on) => RunList(() => _service.SetKeepFocusAsync(package, on));

    /// <summary>Turns every app of the list on, or every one off when every one is on already.</summary>
    public Task SelectAllAsync() => RunList(_service.SelectAllGamesAsync);

    /// <summary>Takes an app the user added off the list. A game has no Remove.</summary>
    public Task RemoveAsync(string package) => RunList(() => _service.RemoveGameAsync(package));

    /// <summary>Add app: reads the installed apps that are not on the list and opens the picker
    /// with none picked.</summary>
    public Task OpenPickerAsync() => Run(async () =>
    {
        _picked.Clear();
        _pickerSearch = "";
        _addable = await _service.AddableGamesAsync().ConfigureAwait(true);
    });

    /// <summary>Picks or unpicks an app of the picker.</summary>
    public void SetPicked(string package, bool picked)
    {
        if (picked ? _picked.Add(package) : _picked.Remove(package))
        {
            ChangedPicker();
        }
    }

    /// <summary>Adds the apps picked to the list and closes the picker.</summary>
    public Task AddPickedAsync()
    {
        if (_picked.Count == 0)
        {
            return Task.CompletedTask;
        }
        // In the picker's order, so the request reads as the user saw it.
        var packages = (_addable ?? Array.Empty<GameApp>())
            .Select(a => a.Package)
            .Where(_picked.Contains)
            .ToList();
        return Run(async () =>
        {
            _apps = await _service.AddGamesAsync(packages).ConfigureAwait(true);
            ClosePickerState();
        });
    }

    /// <summary>Closes the picker without adding anything.</summary>
    public void ClosePicker()
    {
        ClosePickerState();
        ChangedPicker();
    }

    private void ClosePickerState()
    {
        _addable = null;
        _picked.Clear();
        _pickerSearch = "";
    }

    /// <summary>Takes the list as <c>dsa games watch</c> last printed it, after an app was
    /// installed or uninstalled. An open picker reads what it offers again, because an app
    /// installed or uninstalled changes that too.</summary>
    public async Task ApplyWatchedAsync(IReadOnlyList<GameApp> list)
    {
        if (_apps is null || _busy)
        {
            // Not shown, or a run will bring the list itself.
            return;
        }
        _apps = list;
        ChangedAll();
        if (PickerOpen)
        {
            try
            {
                _addable = await _service.AddableGamesAsync().ConfigureAwait(true);
                _picked.IntersectWith(_addable.Select(a => a.Package));
            }
            catch (DsaException)
            {
                // The picker keeps what it offers; Add tells the user if an app is gone.
            }
            ChangedPicker();
        }
    }

    /// <summary>Follows the list through <c>dsa games watch</c> until <paramref name="cancel"/>
    /// stops it. When the watch ends, as it does when the service restarts, it watches again
    /// once <paramref name="turns"/> says a status (the service listens again, or Android's
    /// state changed), not on a timer. The watch prints only when the installed apps change the
    /// list, so nothing is read while nothing changes. Does nothing without a stream.</summary>
    public async Task WatchAppsAsync(StatusTurns turns, CancellationToken cancel)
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
                await foreach (var line in _stream.LinesAsync(DsaService.GamesWatchArgs, cancel).ConfigureAwait(true))
                {
                    if (DsaService.ParseGamesLine(line) is { } list)
                    {
                        await ApplyWatchedAsync(list).ConfigureAwait(true);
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

    private void ChangedPicker()
    {
        Changed(nameof(PickerOpen));
        Changed(nameof(PickerSearch));
        Changed(nameof(PickerApps));
        Changed(nameof(PickerHasNone));
        Changed(nameof(PickerHasNoMatches));
        Changed(nameof(CanAddPicked));
    }
}
