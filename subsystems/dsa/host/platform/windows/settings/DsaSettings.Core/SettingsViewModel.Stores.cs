using System.Globalization;

namespace Dsa.Settings.Core;

/// <summary>One row of microG's section or the alternative stores' below it: its plain name, one line on
/// where it stands (or why it cannot be installed now), and which of its buttons work.</summary>
public sealed record AltStoreRow(
    string Id,
    string Name,
    string Package,
    string Status,
    bool CanInstall,
    bool CanOpen,
    bool IsInstalling,
    bool IsInstalled);

/// <summary>The alternative stores section of the Advanced page, under Google Play: a button
/// for each store that installs it, or opens it once it is installed. A store is removed from
/// the app list like any other app.</summary>
public sealed partial class SettingsViewModel
{
    private IReadOnlyList<AltStoreInfo> _stores = DsaService.DefaultStores;
    private string? _installingStore;
    private readonly Dictionary<string, string> _storeErrors = new();

    /// <summary>microG's row: it is no store but stands in for the Google services apps are
    /// built on, so it has a section of its own above the stores.</summary>
    public IReadOnlyList<AltStoreRow> Foundations => _stores.Where(s => s.IsFoundation).Select(Row).ToList();

    /// <summary>The stores' rows, in the order the service lists them.</summary>
    public IReadOnlyList<AltStoreRow> AltStores => _stores.Where(s => !s.IsFoundation).Select(Row).ToList();

    private AltStoreRow Row(AltStoreInfo store)
    {
        var installing = _installingStore == store.Id;
        string status;
        if (installing)
        {
            status = _text.Get("AltStore_Installing");
        }
        else if (_storeErrors.TryGetValue(store.Id, out var error))
        {
            status = string.Format(CultureInfo.CurrentCulture, _text.Get("AltStore_Failed"), error);
        }
        else if (StoreBlock(store) == "organization" && !store.Installed)
        {
            status = _text.Get("Managed_ByOrganization");
        }
        else if (StoreBlock(store) == "google_play" && !store.Installed)
        {
            status = _text.Get("AltStore_BlockedByGooglePlay");
        }
        else if (store.RestartNeeded)
        {
            status = _text.Get(store.Installed ? "AltStore_InstalledPending" : "AltStore_RemovedPending");
        }
        else if (store.Installed)
        {
            status = store.Version.Length > 0
                ? string.Format(CultureInfo.CurrentCulture, _text.Get("AltStore_InstalledVersion"), store.Version)
                : _text.Get("AltStore_Installed");
        }
        else
        {
            status = _text.Get("AltStore_NotInstalled");
        }
        return new AltStoreRow(store.Id, store.Name, store.Package, status,
            CanInstall: !_busy && !store.Installed && StoreBlock(store).Length == 0,
            CanOpen: !_busy && store.Installed && !store.RestartNeeded,
            IsInstalling: installing,
            IsInstalled: store.Installed);
    }

    /// <summary>What stands in the way of installing <paramref name="store"/>, in the order
    /// every host checks it: the organization's policy (<c>organization</c>), then Google Play
    /// for microG (<c>google_play</c>); empty when nothing does. The policy is taken from the
    /// settings, which follow its changes as they come; a store list read before a change may
    /// still name the organization.</summary>
    private string StoreBlock(AltStoreInfo store) =>
        !AlternativeStoresAllowed ? "organization"
        : store.BlockedBy == "organization" ? ""
        : store.BlockedBy;

    /// <summary>Reads where the stores stand. A service that cannot say leaves every store
    /// offered for install.</summary>
    private async Task LoadStoresAsync()
    {
        try
        {
            _stores = await _service.StoresAsync().ConfigureAwait(true);
        }
        catch (DsaException)
        {
            _stores = DsaService.DefaultStores;
        }
        ChangedAll();
    }

    public async Task InstallStoreAsync(string id)
    {
        if (_busy || _stores.FirstOrDefault(s => s.Id == id) is not { } store || StoreBlock(store).Length > 0)
        {
            return;
        }
        _busy = true;
        _installingStore = id;
        _storeErrors.Remove(id);
        ChangedAll();
        try
        {
            _stores = await _service.InstallStoreAsync(id).ConfigureAwait(true);
        }
        catch (Exception e)
        {
            // The row says why, and the store stays offered for install.
            _storeErrors[id] = Format.Problem(_text, e);
        }
        finally
        {
            _busy = false;
            _installingStore = null;
            ChangedAll();
        }
        if (id == "microg")
        {
            // microG and Google Play take the same package names: the Google Play item now
            // says why it cannot be installed.
            await LoadGappsAsync().ConfigureAwait(true);
        }
    }

    public async Task OpenStoreAsync(string id)
    {
        if (_stores.FirstOrDefault(s => s.Id == id) is not { Installed: true } store)
        {
            return;
        }
        _storeErrors.Remove(id);
        try
        {
            await _service.OpenStoreAsync(store.Package).ConfigureAwait(true);
        }
        catch (Exception e)
        {
            _storeErrors[id] = Format.Problem(_text, e);
        }
        ChangedAll();
    }
}
