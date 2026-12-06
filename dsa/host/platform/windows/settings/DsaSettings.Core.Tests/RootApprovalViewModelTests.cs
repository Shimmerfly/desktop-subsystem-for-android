using System.Globalization;
using Xunit;

namespace Dsa.Settings.Core.Tests;

/// <summary>Who approves this account's root requests: an administrator (the default) or only
/// the account's owner, chosen on the Advanced page and when root elevation is turned on.</summary>
public class RootApprovalViewModelTests
{
    private const string Off =
        "{\"render_gpu\":\"display\",\"version\":\"1.1.0\",\"root_elevation\":false}";

    private const string OnAdmin =
        "{\"render_gpu\":\"display\",\"version\":\"1.1.0\",\"root_elevation\":true,\"root_approval\":\"admin\"}";

    private const string OnOwner =
        "{\"render_gpu\":\"display\",\"version\":\"1.1.0\",\"root_elevation\":true,\"root_approval\":\"owner\"}";

    private const string Account = "S-1-5-21-1-2-3-1001";

    public RootApprovalViewModelTests()
    {
        CultureInfo.CurrentCulture = CultureInfo.InvariantCulture;
    }

    private static FakeCli Cli(string settings) => new FakeCli()
        .Answer("settings --json", settings)
        .Fail("gpus --json", "dsa: no GPU list");

    [Fact]
    public async Task Fr35_owner_mode_needs_one_admin_approval_and_is_the_accounts_own_choice()
    {
        var cli = Cli(OnAdmin)
            .Answer("settings set root-approval owner --json", OnOwner)
            .Answer("settings set root-approval admin --json", OnAdmin);
        var vm = new SettingsViewModel(new DsaService(cli), new KeyText());
        await vm.LoadAsync();
        // A service from before the mode, or an account that never chose: admin, first.
        Assert.Equal("admin", vm.RootApproval);
        Assert.Equal(0, vm.RootApprovalIndex);
        Assert.Equal(["RootApproval_Admin", "RootApproval_Owner"], vm.RootApprovalChoices.Select(c => c.Label));
        // Not an administrator, and still the account's own to change while the feature is on.
        Assert.True(vm.CanChangeRootApproval);

        // The service asks the administrator's approval for the switch; the page sends one
        // request and shows what the service keeps.
        await vm.SetRootApprovalAsync(1);
        Assert.False(vm.HasError, vm.Error);
        Assert.Equal("owner", vm.RootApproval);
        Assert.Equal(1, cli.Calls.Count(call => call == "settings set root-approval owner --json"));

        // Back to admin, and choosing what is chosen sends nothing.
        await vm.SetRootApprovalAsync(0);
        Assert.Equal("admin", vm.RootApproval);
        var calls = cli.Calls.Count;
        await vm.SetRootApprovalAsync(0);
        Assert.Equal(calls, cli.Calls.Count);
    }

    [Fact]
    public async Task Fr35_a_refused_switch_leaves_the_mode_as_the_service_keeps_it()
    {
        var cli = Cli(OnAdmin).Fail("settings set root-approval owner --json",
            "dsa: switching to owner-only approval of root requests needs one approval");
        var vm = new SettingsViewModel(new DsaService(cli), new KeyText());
        await vm.LoadAsync();
        await vm.SetRootApprovalAsync(1);
        Assert.True(vm.HasError);
        Assert.Equal("admin", vm.RootApproval);
    }

    [Fact]
    public async Task Fr35_the_mode_waits_for_root_elevation_to_be_on()
    {
        var vm = new SettingsViewModel(new DsaService(Cli(Off)), new KeyText());
        await vm.LoadAsync();
        Assert.False(vm.CanChangeRootApproval);
    }

    [Fact]
    public async Task Fr35_turning_root_elevation_on_saves_the_chosen_mode_in_the_same_run()
    {
        // One dsa run carries both, so the one administrator approval that turning the feature
        // on needs also gives the mode, for the account of the user at the settings app.
        Assert.Equal(
            ["settings", "set", "root-elevation", "on", "--root-approval", "owner", "--account", Account],
            DsaService.RootElevationOnArguments("owner", Account));

        var cli = Cli(Off).Answer(
            $"settings set root-elevation on --root-approval owner --account {Account} --json", OnOwner);
        var vm = new SettingsViewModel(new DsaService(cli), new KeyText()) { IsAdministrator = true };
        await vm.LoadAsync();
        await vm.TurnRootElevationOnAsync("owner", Account);
        Assert.False(vm.HasError, vm.Error);
        Assert.True(vm.RootElevation);
        Assert.Equal("owner", vm.RootApproval);
        Assert.Single(cli.Calls, call => call.StartsWith("settings set", StringComparison.Ordinal));
    }
}
