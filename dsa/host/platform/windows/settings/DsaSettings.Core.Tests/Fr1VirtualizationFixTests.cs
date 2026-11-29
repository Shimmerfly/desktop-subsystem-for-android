using System.Text.Json;
using Xunit;

namespace Dsa.Settings.Core.Tests;

/// <summary>[Fix and restart] on the General page: it shows only for a cause the service read
/// as off that software can change, shows what changes before anything changes, runs the helper
/// through the administrator prompt with the arguments the service's core gave, and asks to
/// restart only when a restart is what is left.</summary>
public class Fr1VirtualizationFixTests
{
    /// <summary>#1065: the boot configuration alone kept the hypervisor off.</summary>
    private const string Reason =
        "this computer could not run Android (a problem with the host, not with Android's image): " +
        "HcsCreateComputeSystem failed (HRESULT 0x80370102) [virtualization: firmware=on, platform_feature=on, hypervisor_launch=off, hypervisor_running=no]";

    private const string PlanCall = "virtualization plan hypervisor_launch_off --lang ko --json";

    private static readonly string[] Arguments = { "virtualization", "fix", "hypervisor_launch_off" };

    /// <summary>What <c>dsa virtualization plan --json</c> prints for #1065, words shortened.</summary>
    private static string Plan(string[]? arguments) => JsonSerializer.Serialize(new
    {
        causes = arguments is null ? Array.Empty<string>() : new[] { "hypervisor_launch_off" },
        arguments,
        button = "고치고 다시 시작",
        confirm = new { title = "confirm title", text = "only this: hypervisorlaunchtype Auto", action = "바꾸기" },
        restart = new { title = "restart title", question = "restart now?", now = "지금 다시 시작", later = "나중에" },
        outcomes = new object[]
        {
            new { name = "changed", exit_code = 0, text = "changed text", ask_restart = true },
            new { name = "nothing_to_change", exit_code = 20, text = "nothing text", ask_restart = true },
            new { name = "partly_changed", exit_code = 21, text = "partly text", ask_restart = true },
            new { name = "failed", exit_code = 22, text = "failed text", ask_restart = false },
            new { name = "not_administrator", exit_code = 23, text = "not admin text", ask_restart = false },
            new { name = "unsupported", exit_code = 24, text = "unsupported text", ask_restart = false },
        },
        declined = "declined text",
    });

    private static string Status(string[]? causes, string[]? fixes) => JsonSerializer.Serialize(new
    {
        state = "Stopped",
        last_reason = Reason,
        virtualization_causes = causes,
        virtualization_fixes = fixes,
    });

    private static async Task<(GeneralViewModel Vm, FakeCli Cli)> General(string status, string? plan = null)
    {
        var cli = new FakeCli().Answer("status --json", status);
        if (plan is not null)
        {
            cli.Answer(PlanCall, plan);
        }
        var vm = new GeneralViewModel(new DsaService(cli), new KeyText()) { LanguageTag = "ko" };
        await vm.RefreshAsync();
        return (vm, cli);
    }

    private static Task<(GeneralViewModel Vm, FakeCli Cli)> Issue1065() =>
        General(Status(new[] { "hypervisor_launch_off" }, new[] { "hypervisor_launch_off" }), Plan(Arguments));

    [Fact]
    public async Task Fr1_the_button_shows_only_for_a_fixable_cause_read_as_off()
    {
        var (vm, cli) = await Issue1065();
        Assert.True(vm.HasVirtualizationFix);
        Assert.Equal("고치고 다시 시작", vm.VirtualizationFixButtonText);
        Assert.Contains(PlanCall, cli.Calls);

        // Nothing read: the three causes are named, and nothing is offered or asked for.
        var all = new[] { "firmware_virtualization_off", "vm_platform_feature_off", "hypervisor_launch_off" };
        foreach (var fixes in new string[]?[] { Array.Empty<string>(), null })
        {
            (vm, cli) = await General(Status(all, fixes), Plan(Arguments));
            Assert.False(vm.HasVirtualizationFix);
            Assert.DoesNotContain(cli.Calls, call => call.StartsWith("virtualization", StringComparison.Ordinal));
        }

        // The firmware alone: only the instructions.
        (vm, cli) = await General(Status(new[] { "firmware_virtualization_off" }, Array.Empty<string>()), Plan(Arguments));
        Assert.False(vm.HasVirtualizationFix);
        Assert.DoesNotContain(cli.Calls, call => call.StartsWith("virtualization", StringComparison.Ordinal));

        // A plan with nothing to run, or one that cannot be read: no button.
        (vm, _) = await General(Status(new[] { "hypervisor_launch_off" }, new[] { "hypervisor_launch_off" }), Plan(null));
        Assert.False(vm.HasVirtualizationFix);
        (vm, _) = await General(Status(new[] { "hypervisor_launch_off" }, new[] { "hypervisor_launch_off" }));
        Assert.False(vm.HasVirtualizationFix);
    }

    [Fact]
    public async Task Fr1_nothing_changes_without_confirmation()
    {
        var (vm, _) = await Issue1065();
        var ui = new FakeUi { Confirm = false };
        await vm.FixVirtualizationAsync(ui);
        Assert.Equal(new[] { "confirm: confirm title | only this: hypervisorlaunchtype Auto | 바꾸기" }, ui.Steps);
        Assert.Null(ui.Ran);
        Assert.False(ui.Restarted);
    }

    [Fact]
    public async Task Fr1_the_helper_gets_the_planned_arguments_and_a_change_asks_to_restart()
    {
        var (vm, _) = await Issue1065();
        var ui = new FakeUi { Confirm = true, Run = new ElevatedRun(0, false, null), Restart = true };
        await vm.FixVirtualizationAsync(ui);
        Assert.Equal(Arguments, ui.Ran);
        Assert.Equal(new[]
        {
            "confirm: confirm title | only this: hypervisorlaunchtype Auto | 바꾸기",
            "run: virtualization fix hypervisor_launch_off",
            "restart?: restart title | changed text\n\nrestart now? | 지금 다시 시작 | 나중에",
        }, ui.Steps);
        Assert.True(ui.Restarted);

        // Later: nothing restarts.
        ui = new FakeUi { Confirm = true, Run = new ElevatedRun(0, false, null), Restart = false };
        await vm.FixVirtualizationAsync(ui);
        Assert.False(ui.Restarted);

        // Nothing needed changing: a restart may still be what is left.
        ui = new FakeUi { Confirm = true, Run = new ElevatedRun(20, false, null), Restart = false };
        await vm.FixVirtualizationAsync(ui);
        Assert.Contains("restart?: restart title | nothing text\n\nrestart now? | 지금 다시 시작 | 나중에", ui.Steps);
    }

    [Theory]
    [InlineData(22, "failed text")]
    [InlineData(23, "not admin text")]
    // dsa refusing its command line, or a code no plan names: a failure.
    [InlineData(2, "failed text")]
    [InlineData(1, "failed text")]
    public async Task Fr1_a_failed_change_says_so_and_does_not_ask_to_restart(int exitCode, string told)
    {
        var (vm, _) = await Issue1065();
        var ui = new FakeUi { Confirm = true, Run = new ElevatedRun(exitCode, false, null), Restart = true };
        await vm.FixVirtualizationAsync(ui);
        Assert.Equal($"tell: 고치고 다시 시작 | {told}", ui.Steps.Last());
        Assert.DoesNotContain(ui.Steps, step => step.StartsWith("restart?", StringComparison.Ordinal));
        Assert.False(ui.Restarted);
    }

    [Fact]
    public async Task Fr1_a_declined_administrator_prompt_changes_nothing()
    {
        var (vm, _) = await Issue1065();
        var ui = new FakeUi { Confirm = true, Run = new ElevatedRun(null, true, null), Restart = true };
        await vm.FixVirtualizationAsync(ui);
        Assert.Equal("tell: 고치고 다시 시작 | declined text", ui.Steps.Last());
        Assert.False(ui.Restarted);
        // The button stays for another try.
        Assert.True(vm.HasVirtualizationFix);
    }

    /// <summary>Answers [Fix and restart]'s questions as told, and records each step.</summary>
    private sealed class FakeUi : IVirtualizationFixUi
    {
        public bool Confirm { get; init; }
        public ElevatedRun Run { get; init; } = new(null, false, "no run expected");
        public bool Restart { get; init; }
        public List<string> Steps { get; } = new();
        public IReadOnlyList<string>? Ran { get; private set; }
        public bool Restarted { get; private set; }

        public Task<bool> ConfirmAsync(string title, string text, string action)
        {
            Steps.Add($"confirm: {title} | {text} | {action}");
            return Task.FromResult(Confirm);
        }

        public Task<ElevatedRun> RunElevatedAsync(IReadOnlyList<string> args)
        {
            Ran = args.ToList();
            Steps.Add("run: " + string.Join(" ", args));
            return Task.FromResult(Run);
        }

        public Task TellAsync(string title, string text)
        {
            Steps.Add($"tell: {title} | {text}");
            return Task.CompletedTask;
        }

        public Task<bool> AskRestartAsync(string title, string text, string now, string later)
        {
            Steps.Add($"restart?: {title} | {text} | {now} | {later}");
            return Task.FromResult(Restart);
        }

        public string? RestartComputer()
        {
            Restarted = true;
            return null;
        }
    }
}
