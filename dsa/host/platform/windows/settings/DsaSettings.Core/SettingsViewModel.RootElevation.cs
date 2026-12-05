using System.Globalization;

namespace Dsa.Settings.Core;

/// <summary>Root access: whether apps in Android may ask for root through an administrator's
/// approval. The computer's setting, so only an administrator changes it, and it applies from
/// the next start of Android. Each app's level is on the Apps page.</summary>
public sealed partial class SettingsViewModel
{
    private bool? _rootElevationAtStart;

    /// <summary>Whether apps in Android may ask for root. Off by default.</summary>
    public bool RootElevation => _settings?.RootElevation ?? false;

    /// <summary>The switch moves only for an administrator: it applies to every user of this
    /// PC. It never moves while the organization's policy decides it.</summary>
    public bool CanChangeRootElevation => Loaded && !_busy && _administrator && !RootElevationManaged;

    /// <summary>Whether the switch can be changed only by running dsa as an administrator, so
    /// the page says why it does not move and offers Change as administrator.</summary>
    public bool RootElevationNeedsAdministrator => Loaded && !_busy && !_administrator && !RootElevationManaged;

    /// <summary>Whether the switch differs from what it was when the app first read it. The
    /// change applies from the next start of Android, which the page says.</summary>
    public bool RootElevationRestartNeeded =>
        Loaded && _rootElevationAtStart is { } before && before != RootElevation;

    /// <summary>Where each request and its result is recorded: the service log.</summary>
    public string RootElevationLog => HasLogDir
        ? string.Format(CultureInfo.CurrentCulture, _text.Get("RootElevation_LogAt"), LogDir)
        : _text.Get("RootElevation_LogUnknown");

    private void NoteRootElevation(SettingsInfo settings) =>
        _rootElevationAtStart ??= settings.RootElevation;

    public Task SetRootElevationAsync(bool on) =>
        on == RootElevation && Loaded ? Task.CompletedTask : ChangeAsync(() => _service.SetRootElevationAsync(on));

    /// <summary>The two ways an account's root requests are approved, in the order the page
    /// and the dialog show them: "admin" first, the default.</summary>
    public static readonly IReadOnlyList<string> RootApprovals = ["admin", "owner"];

    /// <summary>The choices of the approval mode, with their words.</summary>
    public IReadOnlyList<GpuChoice> RootApprovalChoices =>
    [
        new GpuChoice(_text.Get("RootApproval_Admin"), "admin"),
        new GpuChoice(_text.Get("RootApproval_Owner"), "owner"),
    ];

    /// <summary>How this account's root requests are approved: "admin" unless it switched.</summary>
    public string RootApproval => _settings?.RootApproval ?? "admin";

    /// <summary>The chosen mode's place among <see cref="RootApprovals"/>.</summary>
    public int RootApprovalIndex => RootApproval == "owner" ? 1 : 0;

    /// <summary>The mode is this account's own, so any user changes it while root elevation is
    /// on; switching to "owner" waits for an administrator's approval.</summary>
    public bool CanChangeRootApproval => Loaded && !_busy && RootElevation && !RootApprovalManaged;

    /// <summary>Switches this account's approval mode to the one at <paramref name="index"/>.</summary>
    public Task SetRootApprovalAsync(int index)
    {
        if (index < 0 || index >= RootApprovals.Count || RootApprovals[index] == RootApproval)
        {
            return Task.CompletedTask;
        }
        var mode = RootApprovals[index];
        return ChangeAsync(() => _service.SetRootApprovalAsync(mode));
    }

    /// <summary>Turns root elevation on with the mode chosen in the dialog, as an app that runs
    /// as an administrator does it: one run of dsa.</summary>
    public Task TurnRootElevationOnAsync(string mode, string account) =>
        ChangeAsync(() => _service.TurnRootElevationOnAsync(mode, account));
}
