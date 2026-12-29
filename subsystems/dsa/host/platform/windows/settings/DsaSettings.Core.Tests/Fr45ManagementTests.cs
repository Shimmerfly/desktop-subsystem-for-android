using System.Globalization;
using System.Xml.Linq;
using Xunit;

namespace Dsa.Settings.Core.Tests;

/// <summary>Advanced > Management: the install mode, the allowlist of signing certificates, and
/// the locks on every setting the organization's policy decides, which say "Managed by your
/// organization" and send nothing. The settings follow a change of the policy when the status
/// watch says the settings changed, with no restart and no timer.</summary>
public class Fr45ManagementTests
{
    private const string Sha = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    private const string Open =
        "{\"render_gpu\":\"display\",\"version\":\"1.1.0\",\"root_elevation\":false,\"developer_mode\":false," +
        "\"install_policy\":\"open\",\"install_allowlist\":[],\"managed\":[]," +
        "\"alternative_stores_allowed\":true,\"google_play_allowed\":true}";

    private const string Managed =
        "{\"render_gpu\":\"display\",\"version\":\"1.1.0\",\"root_elevation\":true,\"developer_mode\":true," +
        "\"install_policy\":\"no-sideload\",\"install_allowlist\":[\"" + Sha + " com.example.notes\"]," +
        "\"managed\":[\"install-policy\",\"install-allowlist\",\"root-elevation\",\"root-approval\",\"developer-mode\"," +
        "\"alternative-stores\",\"google-play\"]," +
        "\"alternative_stores_allowed\":false,\"google_play_allowed\":false}";

    private const string Stores =
        "{\"stores\":[{\"id\":\"fdroid\",\"name\":\"F-Droid\",\"package\":\"org.fdroid.fdroid\"," +
        "\"homepage\":\"https://f-droid.org/\",\"installed\":false,\"version\":\"\"}]}";

    public Fr45ManagementTests()
    {
        CultureInfo.CurrentCulture = CultureInfo.InvariantCulture;
    }

    private static FakeCli Cli(string settings) => new FakeCli()
        .Answer("settings --json", settings)
        .Answer("stores status --json", Stores)
        .Fail("gpus --json", "dsa: no GPU list");

    private static string Policy(string mode, params string[] allowlist) => Open
        .Replace("\"install_policy\":\"open\"", $"\"install_policy\":\"{mode}\"")
        .Replace("\"install_allowlist\":[]",
            "\"install_allowlist\":[" + string.Join(",", allowlist.Select(e => $"\"{e}\"")) + "]");

    [Fact]
    public async Task Fr45_ManagedSettingsAreLockedAndSayManagedByYourOrganization()
    {
        var cli = Cli(Managed);
        var vm = new SettingsViewModel(new DsaService(cli), new KeyText()) { IsAdministrator = true };
        await vm.LoadAsync();
        Assert.Equal("Managed_ByOrganization", vm.ManagedText);

        // Each setting the organization decides is locked, even for an administrator.
        Assert.True(vm.InstallPolicyManaged);
        Assert.False(vm.CanChangeInstallPolicy);
        Assert.True(vm.InstallAllowlistManaged);
        Assert.False(vm.CanEditAllowlist);
        Assert.All(vm.AllowlistRows, row => Assert.False(row.CanRemove));
        Assert.True(vm.RootElevationManaged);
        Assert.False(vm.CanChangeRootElevation);
        // A locked switch offers no Change as administrator either.
        Assert.False(vm.RootElevationNeedsAdministrator);
        Assert.True(vm.RootApprovalManaged);
        Assert.False(vm.CanChangeRootApproval);
        Assert.True(vm.DeveloperModeManaged);
        Assert.False(vm.CanChangeDeveloperMode);
        Assert.True(vm.AlternativeStoresLocked);
        Assert.All(vm.Foundations.Concat(vm.AltStores), store => Assert.False(store.CanInstall));
        Assert.True(vm.GooglePlayLocked);
        Assert.False(vm.CanInstallGapps);

        // Nothing is sent for a locked setting.
        await vm.SetInstallPolicyAsync("open");
        await vm.AddAllowlistEntryAsync(Sha, "");
        await vm.RemoveAllowlistEntryAsync(Sha + " com.example.notes");
        await vm.SetDeveloperModeAsync(false);
        await vm.InstallStoreAsync("fdroid");
        await vm.InstallGappsAsync();
        Assert.DoesNotContain(cli.Calls, call => call.StartsWith("settings set", StringComparison.Ordinal));
        Assert.DoesNotContain(cli.Calls, call => call.StartsWith("stores install", StringComparison.Ordinal));
        Assert.DoesNotContain(cli.Calls, call => call.StartsWith("gapps install", StringComparison.Ordinal));
    }

    [Fact]
    public async Task Fr45_the_organization_lock_is_shown_before_the_microg_exclusion()
    {
        // The policy forbids the stores, microG and Google Play while Google Play is installed
        // and microG would be blocked by it: every row and the Google Play item name the
        // organization, not each other.
        var microgBlocked =
            "{\"stores\":[{\"id\":\"microg\",\"role\":\"foundation\",\"name\":\"microG\",\"package\":\"com.google.android.gms\"," +
            "\"homepage\":\"https://microg.org/\",\"installed\":false,\"version\":\"\",\"blocked_by\":\"google_play\"}]}";
        var gapps =
            "{\"package\":null,\"installed\":false,\"android\":null,\"restart_needed\":false," +
            "\"blocked_by\":\"microg\",\"terms_url\":\"https://policies.google.com/terms\"," +
            "\"registration_url\":\"https://www.google.com/android/uncertified/\"}";
        var cli = Cli(Managed)
            .Answer("stores status --json", microgBlocked)
            .Answer("gapps status --json", gapps);
        var vm = new SettingsViewModel(new DsaService(cli), new KeyText());
        await vm.LoadAsync();
        var microg = vm.Foundations.Single();
        Assert.Equal("Managed_ByOrganization", microg.Status);
        Assert.False(microg.CanInstall);
        Assert.Equal("organization", vm.GappsBlock);
        Assert.False(vm.GappsBlocked);
        Assert.Equal("", vm.GappsBlockedText);
        Assert.False(vm.CanInstallGapps);
        await vm.InstallStoreAsync("microg");
        await vm.InstallGappsAsync();
        Assert.DoesNotContain("stores install microg --json", cli.Calls);
        Assert.DoesNotContain("gapps install --json", cli.Calls);

        // The policy lifts: the exclusion shows again, and a list read while the policy held
        // that still names the organization no longer blocks.
        var stale =
            "{\"stores\":[{\"id\":\"fdroid\",\"name\":\"F-Droid\",\"package\":\"org.fdroid.fdroid\"," +
            "\"homepage\":\"https://f-droid.org/\",\"installed\":false,\"version\":\"\",\"blocked_by\":\"organization\"}," +
            "{\"id\":\"microg\",\"role\":\"foundation\",\"name\":\"microG\",\"package\":\"com.google.android.gms\"," +
            "\"homepage\":\"https://microg.org/\",\"installed\":false,\"version\":\"\",\"blocked_by\":\"google_play\"}]}";
        cli = Cli(Open)
            .Answer("stores status --json", stale)
            .Answer("gapps status --json", gapps);
        vm = new SettingsViewModel(new DsaService(cli), new KeyText());
        await vm.LoadAsync();
        Assert.True(vm.AltStores[0].CanInstall);
        Assert.Equal("AltStore_BlockedByGooglePlay", vm.Foundations[0].Status);
        Assert.False(vm.Foundations[0].CanInstall);
        Assert.Equal("microg", vm.GappsBlock);
        Assert.True(vm.GappsBlocked);
        Assert.Equal("Gapps_BlockedByMicrog", vm.GappsBlockedText);
    }

    [Fact]
    public async Task Fr45_an_older_service_leaves_every_setting_to_the_user()
    {
        var vm = new SettingsViewModel(new DsaService(Cli("{\"render_gpu\":\"display\",\"version\":\"1.0.0\"}")), new KeyText())
        {
            IsAdministrator = true,
        };
        await vm.LoadAsync();
        Assert.Equal("open", vm.InstallPolicy);
        Assert.True(vm.InstallPolicyOpen);
        Assert.Empty(vm.AllowlistRows);
        Assert.True(vm.HasNoAllowlist);
        Assert.True(vm.CanChangeInstallPolicy);
        Assert.True(vm.CanEditAllowlist);
        Assert.True(vm.CanChangeRootElevation);
        Assert.True(vm.CanChangeDeveloperMode);
        Assert.False(vm.AlternativeStoresLocked);
        Assert.False(vm.GooglePlayLocked);
        Assert.All(vm.Foundations.Concat(vm.AltStores), store => Assert.True(store.CanInstall));
    }

    [Fact]
    public async Task Fr45_the_install_mode_and_the_allowlist_change_through_dsa_settings()
    {
        var entry = Sha + " com.example.notes";
        var cli = Cli(Open)
            .Answer("settings set install-policy no-sideload --json", Policy("no-sideload"))
            .Answer($"settings set install-allowlist-add {entry} --json", Policy("no-sideload", entry))
            .Answer($"settings set install-allowlist-remove {entry} --json", Policy("no-sideload"));
        var vm = new SettingsViewModel(new DsaService(cli), new KeyText());
        await vm.LoadAsync();
        Assert.Equal(new[] { "open", "no-sideload", "allowlist" }, vm.InstallPolicyChoices.Select(c => c.Value));
        Assert.All(vm.InstallPolicyChoices, c => Assert.NotEqual(c.Label, c.Description));

        await vm.SetInstallPolicyAsync("no-sideload");
        Assert.False(vm.HasManagementError, vm.ManagementError);
        Assert.True(vm.InstallPolicyNoSideload);
        Assert.Equal(1, vm.InstallPolicyIndex);

        // The SHA-256 is sent as 64 lower-case hex digits, whether typed with colons or not.
        var withColons = string.Join(":", Enumerable.Range(0, 32).Select(i => Sha.Substring(i * 2, 2).ToUpperInvariant()));
        Assert.True(await vm.AddAllowlistEntryAsync(withColons, " com.example.notes "));
        Assert.Contains($"settings set install-allowlist-add {entry} --json", cli.Calls);
        var row = Assert.Single(vm.AllowlistRows);
        Assert.Equal("com.example.notes", row.Label);
        Assert.Equal(Sha, row.Sha256);
        Assert.True(row.CanRemove);

        await vm.RemoveAllowlistEntryAsync(entry);
        Assert.Contains($"settings set install-allowlist-remove {entry} --json", cli.Calls);
        Assert.Empty(vm.AllowlistRows);
    }

    [Theory]
    [InlineData("")]
    [InlineData("0123")]
    [InlineData(Sha + "00")]
    [InlineData("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdeg")]
    public async Task Fr45_a_sha256_that_is_not_64_hex_digits_is_not_sent(string typed)
    {
        var cli = Cli(Open);
        var vm = new SettingsViewModel(new DsaService(cli), new KeyText());
        await vm.LoadAsync();
        Assert.False(await vm.AddAllowlistEntryAsync(typed, "com.example.notes"));
        Assert.True(vm.HasAllowlistInputProblem);
        Assert.Equal("Allowlist_BadSha256", vm.AllowlistInputProblem);
        Assert.DoesNotContain(cli.Calls, call => call.StartsWith("settings set", StringComparison.Ordinal));
    }

    [Fact]
    public async Task Fr45_a_refused_change_shows_what_dsa_said_and_keeps_the_mode()
    {
        var cli = Cli(Policy("allowlist")).Fail("settings set install-policy open --json",
            "dsa: loosening the app install policy needs one approval of the computer's administrators, and it was not given: cancelled");
        var vm = new SettingsViewModel(new DsaService(cli), new KeyText());
        await vm.LoadAsync();
        await vm.SetInstallPolicyAsync("open");
        Assert.True(vm.HasManagementError);
        Assert.Contains("it was not given: cancelled", vm.ManagementError);
        Assert.False(vm.HasError);
        Assert.True(vm.InstallPolicyAllowlist);
        Assert.False(vm.IsAwaitingApproval);
    }

    [Fact]
    public async Task Fr45_locks_follow_the_policy_without_a_restart()
    {
        var cli = Cli(Open);
        var vm = new SettingsViewModel(new DsaService(cli), new KeyText()) { IsAdministrator = true };
        await vm.LoadAsync();
        Assert.False(vm.InstallPolicyManaged);

        // The organization's policy changes; the status watch says the settings changed.
        cli.Answer("settings --json", Managed);
        var changed = new List<string?>();
        vm.PropertyChanged += (_, e) => changed.Add(e.PropertyName);
        await vm.FollowSettingsAsync();
        Assert.True(vm.InstallPolicyManaged);
        Assert.Equal("no-sideload", vm.InstallPolicy);
        Assert.False(vm.CanChangeRootElevation);
        Assert.False(vm.CanChangeDeveloperMode);
        Assert.True(vm.AlternativeStoresLocked);
        Assert.Contains(nameof(SettingsViewModel.InstallPolicyManaged), changed);
        Assert.Contains(nameof(SettingsViewModel.AltStores), changed);
        Assert.Contains(nameof(SettingsViewModel.Foundations), changed);
        // Only what the policy moves is raised, so a value being typed on a page is kept.
        Assert.DoesNotContain(string.Empty, changed);

        // Nothing changed: nothing is raised.
        changed.Clear();
        await vm.FollowSettingsAsync();
        Assert.Empty(changed);

        // The pages read the settings again when the watch says so, and only then.
        foreach (var page in new[] { "AdvancedPage.xaml.cs", "NetworkPage.xaml.cs" })
        {
            var code = File.ReadAllText(SettingsSources.File("DsaSettings", "Pages", page));
            Assert.Contains("StatusFollow.Attach(this", code);
            Assert.Contains("StatusNewsKind.Settings ? ViewModel.FollowSettingsAsync()", code);
        }
    }

    private static readonly XNamespace Wpf = "http://schemas.microsoft.com/winfx/2006/xaml/presentation";
    private static readonly XNamespace Ui = "http://schemas.lepo.co/wpfui/2022/xaml";
    private static readonly XNamespace X = "http://schemas.microsoft.com/winfx/2006/xaml";

    private static XDocument Page(string name) =>
        XDocument.Load(SettingsSources.File("DsaSettings", "Pages", name));

    [Theory]
    [InlineData("AdvancedPage.xaml", "InstallPolicyManaged")]
    [InlineData("AdvancedPage.xaml", "InstallAllowlistManaged")]
    [InlineData("AdvancedPage.xaml", "RootElevationManaged")]
    [InlineData("AdvancedPage.xaml", "RootApprovalManaged")]
    [InlineData("AdvancedPage.xaml", "AlternativeStoresLocked")]
    [InlineData("AdvancedPage.xaml", "GooglePlayLocked")]
    [InlineData("NetworkPage.xaml", "DeveloperModeManaged")]
    public void Fr45_every_managed_setting_shows_a_lock_and_says_managed_by_your_organization(string page, string locked)
    {
        var shown = Page(page).Descendants(Wpf + "StackPanel")
            .Where(p => ((string?)p.Attribute("Visibility") ?? "").StartsWith("{Binding " + locked + ",", StringComparison.Ordinal))
            .ToList();
        Assert.NotEmpty(shown);
        Assert.All(shown, panel =>
        {
            Assert.Contains(panel.Descendants(Ui + "SymbolIcon"), i => (string?)i.Attribute("Symbol") == "LockClosed24");
            Assert.Contains(panel.Descendants(Wpf + "TextBlock"), t => (string?)t.Attribute("Text") == "{l:Text Managed_ByOrganization}");
        });
    }

    [Theory]
    [InlineData("AdvancedPage.xaml", "RootElevationSwitch", "CanChangeRootElevation")]
    [InlineData("AdvancedPage.xaml", "RootApprovalBox", "CanChangeRootApproval")]
    [InlineData("AdvancedPage.xaml", "InstallPolicyOpenButton", "CanChangeInstallPolicy")]
    [InlineData("AdvancedPage.xaml", "InstallPolicyNoSideloadButton", "CanChangeInstallPolicy")]
    [InlineData("AdvancedPage.xaml", "InstallPolicyAllowlistButton", "CanChangeInstallPolicy")]
    [InlineData("AdvancedPage.xaml", "AllowlistShaEntry", "CanEditAllowlist")]
    [InlineData("AdvancedPage.xaml", "AllowlistPackageEntry", "CanEditAllowlist")]
    [InlineData("NetworkPage.xaml", "DeveloperModeSwitch", "CanChangeDeveloperMode")]
    [InlineData("NetworkPage.xaml", "AdbAutoConnectSwitch", "CanChangeDeveloperMode")]
    [InlineData("NetworkPage.xaml", "AdbPortBox", "CanChangeDeveloperMode")]
    public void Fr45_a_managed_settings_control_is_disabled(string page, string control, string enabled)
    {
        var element = Page(page).Descendants().Single(e => (string?)e.Attribute(X + "Name") == control);
        Assert.Equal("{Binding " + enabled + ", Mode=OneWay}", (string?)element.Attribute("IsEnabled"));
    }

    private static readonly string[] Keys =
    {
        "Managed_ByOrganization", "ManagementHeader.Text", "ManagementErrorBar.Title", "ManagementApprovalBar.Title",
        "ManagementApprovalBar.Message", "InstallPolicyCard.Header", "InstallPolicyCard.Description",
        "InstallPolicy_Open", "InstallPolicy_OpenDescription", "InstallPolicy_NoSideload",
        "InstallPolicy_NoSideloadDescription", "InstallPolicy_Allowlist", "InstallPolicy_AllowlistDescription",
        "AllowlistCard.Header", "AllowlistCard.Description", "AllowlistNone.Text", "Allowlist_EveryApp",
        "Allowlist_Certificate", "AllowlistRemoveButton.Content", "AllowlistAddCard.Header",
        "AllowlistAddCard.Description", "AllowlistShaEntry.Placeholder", "AllowlistShaEntry.Name",
        "AllowlistPackageEntry.Placeholder", "AllowlistPackageEntry.Name", "AllowlistAddButton.Content",
        "Allowlist_BadSha256",
    };

    [Theory]
    [MemberData(nameof(StringTables.Files), MemberType = typeof(StringTables))]
    public void Fr45_ManagementStringsExistInEveryLanguage(string file)
    {
        var table = StringTables.Load(file);
        foreach (var key in Keys)
        {
            Assert.True(table.TryGetValue(key, out var text) && text.Trim().Length > 0, $"{file} has no {key}");
        }
        Assert.Equal(new[] { 0 }, StringTables.Holes(table["Allowlist_Certificate"]));
        // A translation is the language's own words, not the English left in place.
        if (file != "Strings.resx")
        {
            var english = StringTables.Load("Strings.resx");
            Assert.NotEqual(english["Managed_ByOrganization"], table["Managed_ByOrganization"]);
        }
    }

    [Theory]
    [InlineData("Strings.resx", "Managed by your organization")]
    [InlineData("Strings.ko.resx", "조직에서 관리함")]
    public void Fr45_the_lock_says_the_agreed_words(string file, string managed) =>
        Assert.Equal(managed, StringTables.Load(file)["Managed_ByOrganization"]);
}
