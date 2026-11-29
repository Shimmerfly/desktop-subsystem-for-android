using System.Text.Json;

namespace Dsa.Settings.Core;

/// <summary>How one run of the helper may end, and what the user is told then.</summary>
/// <param name="Name">The outcome's name, such as <c>changed</c>.</param>
/// <param name="ExitCode">The helper's exit code for it.</param>
/// <param name="Text">What the user is told, in the app's language.</param>
/// <param name="AskRestart">Whether the user is asked next to restart the computer now.</param>
public sealed record VirtualizationFixOutcome(string Name, int ExitCode, string Text, bool AskRestart);

/// <summary>[Fix and restart] in the app's language, as the service's core decides it
/// (<c>dsa virtualization plan --json</c>): the causes it changes, the helper's arguments, and
/// every text the app shows on the way. The app keeps none of these words itself.</summary>
public sealed record VirtualizationFixPlan(
    IReadOnlyList<string> Causes,
    IReadOnlyList<string>? Arguments,
    string Button,
    string ConfirmTitle,
    string ConfirmText,
    string ConfirmAction,
    string RestartTitle,
    string RestartQuestion,
    string RestartNow,
    string RestartLater,
    IReadOnlyList<VirtualizationFixOutcome> Outcomes,
    string Declined)
{
    /// <summary>Whether anything can be changed, and so whether the button shows.</summary>
    public bool CanFix => Arguments is { Count: > 0 } && Causes.Count > 0;

    /// <summary>The outcome the helper's exit code stands for. A code the plan does not name
    /// (dsa refusing its command line, a helper that crashed) is a failure.</summary>
    public VirtualizationFixOutcome OutcomeFor(int exitCode) =>
        Outcomes.FirstOrDefault(outcome => outcome.ExitCode == exitCode)
        ?? Outcomes.FirstOrDefault(outcome => outcome.Name == "failed")
        ?? new VirtualizationFixOutcome("failed", exitCode, "", false);
}

public sealed partial class DsaService
{
    /// <summary>[Fix and restart] for the causes <paramref name="causes"/> (as
    /// <c>virtualization_fixes</c> in the status names them), in the language
    /// <paramref name="language"/> (en, ko, ...). It changes nothing.</summary>
    public async Task<VirtualizationFixPlan> VirtualizationFixPlanAsync(IReadOnlyList<string> causes, string language)
    {
        var args = new List<string> { "virtualization", "plan" };
        args.AddRange(causes);
        args.Add("--lang");
        args.Add(language);
        return ReadVirtualizationFixPlan(await RunJsonAsync(args.ToArray()).ConfigureAwait(true));
    }

    private static VirtualizationFixPlan ReadVirtualizationFixPlan(JsonElement json)
    {
        var confirm = json.TryGetProperty("confirm", out var c) && c.ValueKind == JsonValueKind.Object ? c : default;
        var restart = json.TryGetProperty("restart", out var r) && r.ValueKind == JsonValueKind.Object ? r : default;
        string Text(JsonElement element, string name) =>
            element.ValueKind == JsonValueKind.Object ? String(element, name) : "";
        var outcomes = json.TryGetProperty("outcomes", out var o) && o.ValueKind == JsonValueKind.Array
            ? o.EnumerateArray()
                .Where(item => item.ValueKind == JsonValueKind.Object)
                .Select(item => new VirtualizationFixOutcome(
                    String(item, "name"),
                    item.TryGetProperty("exit_code", out var code) && code.ValueKind == JsonValueKind.Number
                        ? code.GetInt32()
                        : -1,
                    String(item, "text"),
                    Bool(item, "ask_restart")))
                .ToList()
            : new List<VirtualizationFixOutcome>();
        return new VirtualizationFixPlan(
            OptionalStrings(json, "causes") ?? Array.Empty<string>(),
            OptionalStrings(json, "arguments"),
            String(json, "button"),
            Text(confirm, "title"),
            Text(confirm, "text"),
            Text(confirm, "action"),
            Text(restart, "title"),
            Text(restart, "question"),
            Text(restart, "now"),
            Text(restart, "later"),
            outcomes,
            String(json, "declined"));
    }
}
