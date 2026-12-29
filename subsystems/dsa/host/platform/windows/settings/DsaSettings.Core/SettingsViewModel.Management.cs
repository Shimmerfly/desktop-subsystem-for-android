using System.Globalization;
using System.Text.RegularExpressions;

namespace Dsa.Settings.Core;

/// <summary>One choice of the install mode: its value, its name and the one line that says
/// what it lets through.</summary>
public sealed record InstallPolicyChoice(string Value, string Label, string Description);

/// <summary>One entry of the install allowlist: the entry as the service keeps it, the
/// certificate's SHA-256, and the package it is limited to (empty for every app the certificate
/// signs). <see cref="Label"/> names the row for a screen reader and on screen.</summary>
public sealed record AllowlistRow(string Entry, string Sha256, string Package, string Label, string Detail, bool CanRemove);

/// <summary>Advanced > Management: which apps this computer lets Android install, the allowlist
/// of signing certificates, and the locks on every setting the organization's policy decides.
/// What the policy decides is the service's to say (<c>managed</c> in <c>dsa settings
/// --json</c>); the page shows it locked with "Managed by your organization" and never sends a
/// change of it.</summary>
public sealed partial class SettingsViewModel
{
    private string? _managementError;
    private bool _awaitingApproval;

    /// <summary>The setting names the organization's policy can decide, as <c>dsa settings
    /// set</c> and the service know them.</summary>
    public static class ManagedNames
    {
        public const string InstallPolicy = "install-policy";
        public const string InstallAllowlist = "install-allowlist";
        public const string RootElevation = "root-elevation";
        public const string RootApproval = "root-approval";
        public const string DeveloperMode = "developer-mode";
        public const string AlternativeStores = "alternative-stores";
        public const string GooglePlay = "google-play";
    }

    /// <summary>The install modes, from the freest to the strictest, in the order the page
    /// shows them.</summary>
    public static readonly IReadOnlyList<string> InstallPolicies = ["open", "no-sideload", "allowlist"];

    /// <summary>Whether the organization's policy decides <paramref name="name"/> on this
    /// computer, so its control is locked.</summary>
    public bool IsManaged(string name) => _settings?.ManagedSettings.Contains(name) ?? false;

    /// <summary>The words every locked setting shows beside its lock.</summary>
    public string ManagedText => _text.Get("Managed_ByOrganization");

    public bool InstallPolicyManaged => IsManaged(ManagedNames.InstallPolicy);
    public bool InstallAllowlistManaged => IsManaged(ManagedNames.InstallAllowlist);
    public bool RootElevationManaged => IsManaged(ManagedNames.RootElevation);
    public bool RootApprovalManaged => IsManaged(ManagedNames.RootApproval);
    /// <summary>Developer mode, and with it adb: auto-connect and the port.</summary>
    public bool DeveloperModeManaged => IsManaged(ManagedNames.DeveloperMode);

    /// <summary>Whether the organization lets the alternative stores (and microG) be installed.
    /// A service from before the policy says nothing: allowed.</summary>
    public bool AlternativeStoresAllowed => _settings?.AlternativeStoresAllowed ?? true;

    /// <summary>Whether the organization lets Google Play be installed.</summary>
    public bool GooglePlayAllowed => _settings?.GooglePlayAllowed ?? true;

    /// <summary>The stores' install buttons are locked by the organization's policy.</summary>
    public bool AlternativeStoresLocked => Loaded && !AlternativeStoresAllowed;

    /// <summary>Google Play's install button is locked by the organization's policy.</summary>
    public bool GooglePlayLocked => Loaded && !GooglePlayAllowed;

    /// <summary>Developer mode's switch, and adb's switch and port under it, move only while the
    /// organization's policy leaves developer mode to the user.</summary>
    public bool CanChangeDeveloperMode => CanChange && !DeveloperModeManaged;

    /// <summary>The install mode: "open" unless the service says another.</summary>
    public string InstallPolicy => _settings?.InstallPolicy ?? "open";

    public int InstallPolicyIndex => Math.Max(0, IndexOf(InstallPolicies, InstallPolicy));

    public bool InstallPolicyOpen => InstallPolicy == "open";
    public bool InstallPolicyNoSideload => InstallPolicy == "no-sideload";
    public bool InstallPolicyAllowlist => InstallPolicy == "allowlist";

    /// <summary>The three modes with their words, in the order of <see cref="InstallPolicies"/>.</summary>
    public IReadOnlyList<InstallPolicyChoice> InstallPolicyChoices =>
    [
        new("open", _text.Get("InstallPolicy_Open"), _text.Get("InstallPolicy_OpenDescription")),
        new("no-sideload", _text.Get("InstallPolicy_NoSideload"), _text.Get("InstallPolicy_NoSideloadDescription")),
        new("allowlist", _text.Get("InstallPolicy_Allowlist"), _text.Get("InstallPolicy_AllowlistDescription")),
    ];

    public bool CanChangeInstallPolicy => CanChange && !InstallPolicyManaged;

    /// <summary>Entries are added and removed only while the organization's policy leaves the
    /// allowlist to the user.</summary>
    public bool CanEditAllowlist => CanChange && !InstallAllowlistManaged;

    /// <summary>The allowlist's rows, in the order the service keeps them.</summary>
    public IReadOnlyList<AllowlistRow> AllowlistRows =>
        (_settings?.Allowlist ?? Array.Empty<string>()).Select(AllowlistRowOf).ToList();

    public bool HasAllowlist => AllowlistRows.Count > 0;

    public bool HasNoAllowlist => Loaded && !HasAllowlist;

    private AllowlistRow AllowlistRowOf(string entry)
    {
        var parts = entry.Trim().Split(new[] { ' ' }, 2, StringSplitOptions.RemoveEmptyEntries).Select(part => part.Trim()).ToArray();
        var sha = parts.Length > 0 ? parts[0] : "";
        var package = parts.Length > 1 ? parts[1] : "";
        var label = package.Length > 0 ? package : _text.Get("Allowlist_EveryApp");
        var detail = string.Format(CultureInfo.CurrentCulture, _text.Get("Allowlist_Certificate"), sha);
        return new AllowlistRow(entry, sha, package, label, detail, CanEditAllowlist);
    }

    /// <summary>Why the last change on the Management section did not happen, in the user's
    /// language with what dsa said after it.</summary>
    public string ManagementError => _managementError ?? "";

    public bool HasManagementError => _managementError is not null;

    /// <summary>Whether a change that loosens the policy waits for an administrator's approval,
    /// which Windows asks for while dsa waits.</summary>
    public bool IsAwaitingApproval => _awaitingApproval;

    /// <summary>Why the SHA-256 typed for a new entry cannot be sent, or empty.</summary>
    public string AllowlistInputProblem { get; private set; } = "";

    public bool HasAllowlistInputProblem => AllowlistInputProblem.Length > 0;

    private static int IndexOf(IReadOnlyList<string> list, string value)
    {
        for (var i = 0; i < list.Count; i++)
        {
            if (list[i] == value)
            {
                return i;
            }
        }
        return -1;
    }

    /// <summary>Chooses the install mode <paramref name="mode"/>. A freer mode than the one in
    /// force waits for an administrator's approval; a refusal shows dsa's words.</summary>
    public Task SetInstallPolicyAsync(string mode)
    {
        var index = IndexOf(InstallPolicies, mode);
        if (index < 0 || !CanChangeInstallPolicy || (mode == InstallPolicy && Loaded))
        {
            ChangedAll();
            return Task.CompletedTask;
        }
        var loosens = index < InstallPolicyIndex;
        return ChangeManagementAsync(() => _service.SetInstallPolicyAsync(mode), loosens);
    }

    /// <summary>The certificate's SHA-256 as 64 lower-case hex digits, from what was typed:
    /// with or without the colons between bytes, in either case; null when it is not one.</summary>
    public static string? NormaliseSha256(string text)
    {
        var digits = (text ?? "").Trim().Replace(":", "", StringComparison.Ordinal);
        return Sha256Digits().IsMatch(digits) ? digits.ToLowerInvariant() : null;
    }

    private static readonly Regex Sha256DigitsPattern = new("^[0-9A-Fa-f]{64}$");
    private static Regex Sha256Digits() => Sha256DigitsPattern;

    /// <summary>Adds a certificate, optionally for one package, to the allowlist. A SHA-256 that
    /// is not 64 hex digits is not sent and the page says why. Adding waits for an
    /// administrator's approval. Returns whether the entry was added, so the page can empty its
    /// boxes.</summary>
    public async Task<bool> AddAllowlistEntryAsync(string sha256, string package)
    {
        if (!CanEditAllowlist)
        {
            return false;
        }
        var sha = NormaliseSha256(sha256);
        if (sha is null)
        {
            AllowlistInputProblem = _text.Get("Allowlist_BadSha256");
            ChangedAll();
            return false;
        }
        AllowlistInputProblem = "";
        var name = (package ?? "").Trim();
        var entry = name.Length > 0 ? $"{sha} {name}" : sha;
        await ChangeManagementAsync(() => _service.AddInstallAllowlistEntryAsync(entry), loosens: true).ConfigureAwait(true);
        return _managementError is null;
    }

    /// <summary>Takes <paramref name="entry"/> off the allowlist. Removing needs no approval.</summary>
    public Task RemoveAllowlistEntryAsync(string entry)
    {
        if (!CanEditAllowlist || !(_settings?.Allowlist.Contains(entry) ?? false))
        {
            return Task.CompletedTask;
        }
        return ChangeManagementAsync(() => _service.RemoveInstallAllowlistEntryAsync(entry), loosens: false);
    }

    /// <summary>Runs a change of the Management section, keeping its refusal for the section's
    /// own notice bar rather than the page's.</summary>
    private async Task ChangeManagementAsync(Func<Task<SettingsInfo>> change, bool loosens)
    {
        _managementError = null;
        _awaitingApproval = loosens;
        try
        {
            await ChangeAsync(change).ConfigureAwait(true);
        }
        finally
        {
            _awaitingApproval = false;
        }
        if (_error is not null)
        {
            _managementError = _error;
            _error = null;
        }
        ChangedAll();
    }

    /// <summary>The properties the settings watch can move under a page: what the organization's
    /// policy decides and the values it forces, and where adb auto-connect stands.</summary>
    private static readonly string[] FollowedProperties =
    [
        nameof(InstallPolicy), nameof(InstallPolicyIndex), nameof(InstallPolicyOpen), nameof(InstallPolicyNoSideload),
        nameof(InstallPolicyAllowlist), nameof(InstallPolicyManaged), nameof(CanChangeInstallPolicy),
        nameof(InstallAllowlistManaged), nameof(CanEditAllowlist), nameof(AllowlistRows), nameof(HasAllowlist),
        nameof(HasNoAllowlist),
        nameof(RootElevation), nameof(RootElevationManaged), nameof(CanChangeRootElevation),
        nameof(RootElevationNeedsAdministrator), nameof(RootElevationRestartNeeded),
        nameof(RootApproval), nameof(RootApprovalIndex), nameof(RootApprovalManaged), nameof(CanChangeRootApproval),
        nameof(DeveloperMode), nameof(DeveloperModeManaged), nameof(CanChangeDeveloperMode),
        nameof(AdbAutoConnectState), nameof(AdbAutoConnectStateText),
        nameof(AlternativeStoresAllowed), nameof(AlternativeStoresLocked), nameof(Foundations), nameof(AltStores),
        nameof(GooglePlayAllowed), nameof(GooglePlayLocked), nameof(CanInstallGapps),
        nameof(GappsBlock), nameof(GappsBlocked), nameof(GappsBlockedText),
    ];

    /// <summary>Reads the settings again when the status watch says they changed: a save from
    /// another app or dsa, or the organization's policy changing on this computer. Only what the
    /// policy decides, the values it forces and where adb auto-connect stands are taken, so a
    /// value being typed on the page is kept.</summary>
    public async Task FollowSettingsAsync()
    {
        if (_busy || _settings is null)
        {
            return;
        }
        SettingsInfo now;
        try
        {
            now = await _service.SettingsAsync().ConfigureAwait(true);
        }
        catch (Exception)
        {
            // The page stays as last read; the next change the watch says reads again.
            return;
        }
        if (_busy || _settings is not { } before)
        {
            return;
        }
        var after = before with
        {
            InstallPolicy = now.InstallPolicy,
            InstallAllowlist = now.Allowlist,
            Managed = now.ManagedSettings,
            AlternativeStoresAllowed = now.AlternativeStoresAllowed,
            GooglePlayAllowed = now.GooglePlayAllowed,
            RootElevation = now.RootElevation,
            RootApproval = now.RootApproval,
            DeveloperMode = now.DeveloperMode,
            AdbAutoConnectState = now.AdbAutoConnectState,
        };
        if (SameFollowed(before, after))
        {
            return;
        }
        _settings = after;
        foreach (var name in FollowedProperties)
        {
            Changed(name);
        }
    }

    private static bool SameFollowed(SettingsInfo a, SettingsInfo b) =>
        a.InstallPolicy == b.InstallPolicy
        && a.Allowlist.SequenceEqual(b.Allowlist)
        && a.ManagedSettings.SequenceEqual(b.ManagedSettings)
        && a.AlternativeStoresAllowed == b.AlternativeStoresAllowed
        && a.GooglePlayAllowed == b.GooglePlayAllowed
        && a.RootElevation == b.RootElevation
        && a.RootApproval == b.RootApproval
        && a.DeveloperMode == b.DeveloperMode
        && a.AdbAutoConnectState == b.AdbAutoConnectState;
}
