using System.Globalization;

namespace Dsa.Settings.Core;

/// <summary>How a run of the dsa command as an administrator ended.</summary>
/// <param name="ExitCode">Its exit code, when it ran.</param>
/// <param name="Declined">Whether the administrator's approval was not given, so it never ran.</param>
/// <param name="Error">Why it could not be started, when it was not declined.</param>
public sealed record ElevatedRun(int? ExitCode, bool Declined, string? Error);

/// <summary>What [Fix and restart] asks of the screen and of Windows. The page answers with
/// dialogs, the administrator prompt and a restart; a test answers on its own.</summary>
public interface IVirtualizationFixUi
{
    /// <summary>Shows what will change and asks. True only when the user chose
    /// <paramref name="action"/>.</summary>
    Task<bool> ConfirmAsync(string title, string text, string action);

    /// <summary>Runs the dsa command with <paramref name="args"/> as an administrator: Windows
    /// asks the user to allow it.</summary>
    Task<ElevatedRun> RunElevatedAsync(IReadOnlyList<string> args);

    /// <summary>Tells the user something, with one button to close it.</summary>
    Task TellAsync(string title, string text);

    /// <summary>Asks whether to restart the computer now. True for <paramref name="now"/>.</summary>
    Task<bool> AskRestartAsync(string title, string text, string now, string later);

    /// <summary>Restarts the computer, letting programs ask to save their work. Returns why it
    /// could not, or null.</summary>
    string? RestartComputer();
}

/// <summary>[Fix and restart]: turning on what keeps the hypervisor off, for the causes the
/// service read as off that software can change. Which causes, the order, and every word come
/// from the service's core (<c>virtualization_fixes</c> in the status, then
/// <c>dsa virtualization plan</c>); the page only shows them. Nothing changes until the user has
/// seen what changes, chosen to change it, and approved Windows' administrator prompt.</summary>
public sealed partial class GeneralViewModel
{
    private VirtualizationFixPlan? _fixPlan;
    private string _fixPlanFor = "";
    private bool _fixing;

    /// <summary>The language the plan's words are asked in: the app's own.</summary>
    public string LanguageTag { get; set; } = UiLanguage.Resolve(CultureInfo.CurrentUICulture).Tag;

    /// <summary>Whether the bar shows [Fix and restart]: the service read a cause software can
    /// change as off, and the plan for it is loaded. Never for a cause it could not read, nor for
    /// the firmware alone.</summary>
    public bool HasVirtualizationFix =>
        !_fixing && HasLastReason && (_status?.VirtualizationFixes?.Count ?? 0) > 0 && _fixPlan is { CanFix: true };

    /// <summary>The button's label, in the app's language.</summary>
    public string VirtualizationFixButtonText => _fixPlan?.Button ?? "";

    /// <summary>Loads the plan when the causes the status offers change, and drops it when they
    /// are gone. A plan that cannot be loaded is asked for again at the next status.</summary>
    private async Task UpdateFixPlanAsync()
    {
        var fixes = _status?.VirtualizationFixes ?? Array.Empty<string>();
        var key = fixes.Count == 0 ? "" : LanguageTag + ":" + string.Join(",", fixes);
        if (key == _fixPlanFor)
        {
            return;
        }
        _fixPlanFor = key;
        _fixPlan = null;
        if (key.Length == 0)
        {
            return;
        }
        try
        {
            _fixPlan = await _service.VirtualizationFixPlanAsync(fixes, LanguageTag).ConfigureAwait(true);
        }
        catch (DsaException)
        {
            _fixPlanFor = "";
        }
    }

    /// <summary>[Fix and restart]: shows what will change and asks; on yes runs the helper
    /// through Windows' administrator prompt; then says how it went and, when a restart is what
    /// is left, asks whether to restart the computer now.</summary>
    public async Task FixVirtualizationAsync(IVirtualizationFixUi ui)
    {
        var plan = _fixPlan;
        if (_fixing || !HasVirtualizationFix || plan is not { CanFix: true })
        {
            return;
        }
        if (!await ui.ConfirmAsync(plan.ConfirmTitle, plan.ConfirmText, plan.ConfirmAction).ConfigureAwait(true))
        {
            return;
        }
        _fixing = true;
        ChangedAll();
        try
        {
            var run = await ui.RunElevatedAsync(plan.Arguments!).ConfigureAwait(true);
            if (run.Declined)
            {
                await ui.TellAsync(plan.Button, plan.Declined).ConfigureAwait(true);
                return;
            }
            if (run.ExitCode is not int code)
            {
                var failed = plan.OutcomeFor(-1).Text;
                await ui.TellAsync(plan.Button, run.Error is null ? failed : $"{failed} ({run.Error})").ConfigureAwait(true);
                return;
            }
            var outcome = plan.OutcomeFor(code);
            if (!outcome.AskRestart)
            {
                await ui.TellAsync(plan.Button, outcome.Text).ConfigureAwait(true);
                return;
            }
            var question = $"{outcome.Text}\n\n{plan.RestartQuestion}";
            if (await ui.AskRestartAsync(plan.RestartTitle, question, plan.RestartNow, plan.RestartLater).ConfigureAwait(true)
                && ui.RestartComputer() is { } problem)
            {
                await ui.TellAsync(plan.RestartTitle, problem).ConfigureAwait(true);
            }
        }
        finally
        {
            _fixing = false;
            ChangedAll();
        }
    }
}
