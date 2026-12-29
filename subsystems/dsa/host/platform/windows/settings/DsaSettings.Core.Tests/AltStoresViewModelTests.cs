using System.Globalization;
using Xunit;

namespace Dsa.Settings.Core.Tests;

/// <summary>The alternative stores section under Google Play: a row for each store that says
/// whether it is installed, installs it through <c>dsa stores install</c>, opens it once it is
/// installed, and says why an install failed.</summary>
public class AltStoresViewModelTests
{
    private const string Settings =
        "{\"render_gpu\":\"display\",\"freeze\":false,\"program_updates\":true,\"image_updates\":true," +
        "\"program_updates_available\":true,\"image_updates_available\":false,\"version\":\"0.0.9\"}";

    private static string Stores(bool auroraInstalled, string microg = "\"installed\":false,\"version\":\"\",\"blocked_by\":null") =>
        "{\"stores\":[" +
        "{\"id\":\"onestore\",\"name\":\"ONE store\",\"package\":\"com.skt.skaf.A000Z00040\",\"homepage\":\"https://m.onestore.co.kr/\",\"installed\":false,\"version\":\"\"}," +
        "{\"id\":\"aurora\",\"name\":\"Aurora Store\",\"package\":\"com.aurora.store\",\"homepage\":\"https://auroraoss.com/\",\"installed\":" +
        (auroraInstalled ? "true" : "false") + ",\"version\":\"" + (auroraInstalled ? "4.8.4" : "") + "\"}," +
        "{\"id\":\"fdroid\",\"name\":\"F-Droid\",\"package\":\"org.fdroid.fdroid\",\"homepage\":\"https://f-droid.org/\",\"installed\":false,\"version\":\"\"}," +
        "{\"id\":\"microg\",\"role\":\"foundation\",\"name\":\"microG\",\"package\":\"com.google.android.gms\",\"homepage\":\"https://microg.org/\"," + microg + "}]}";

    private static string Gapps(bool installed, string? blockedBy) =>
        "{\"package\":" + (installed
            ? "{\"variant\":\"core\",\"version\":\"20261001\",\"android_version\":\"16.0\",\"sdk\":36,\"arch\":\"x86_64\",\"file\":\"f.zip\",\"source\":\"https://example.com/f.zip\",\"md5\":\"00\"}"
            : "null") +
        ",\"installed\":" + (installed ? "true" : "false") + ",\"android\":null,\"restart_needed\":false," +
        "\"blocked_by\":" + (blockedBy is null ? "null" : "\"" + blockedBy + "\"") +
        ",\"terms_url\":\"https://policies.google.com/terms\",\"registration_url\":\"https://www.google.com/android/uncertified/\"}";

    public AltStoresViewModelTests()
    {
        CultureInfo.CurrentCulture = CultureInfo.InvariantCulture;
    }

    private static FakeCli Cli() => new FakeCli()
        .Answer("settings --json", Settings)
        .Fail("gpus --json", "dsa: no GPU list")
        .Answer("stores status --json", Stores(false));

    [Fact]
    public async Task Fr43_each_store_has_a_row_that_offers_install_until_it_is_installed()
    {
        var cli = Cli().Answer("stores install aurora --json", Stores(true));
        var vm = new SettingsViewModel(new DsaService(cli), new KeyText());
        await vm.LoadAsync();
        Assert.Equal(new[] { "ONE store", "Aurora Store", "F-Droid" }, vm.AltStores.Select(r => r.Name));
        // microG is no store: it has its own section.
        Assert.Equal("microG", Assert.Single(vm.Foundations).Name);
        Assert.All(vm.Foundations.Concat(vm.AltStores), r =>
        {
            Assert.Equal("AltStore_NotInstalled", r.Status);
            Assert.True(r.CanInstall);
            Assert.False(r.CanOpen);
        });

        await vm.InstallStoreAsync("aurora");
        Assert.Contains("stores install aurora --json", cli.Calls);
        var aurora = vm.AltStores[1];
        Assert.Equal("AltStore_InstalledVersion", aurora.Status);
        Assert.True(aurora.IsInstalled);
        Assert.False(aurora.CanInstall);
        Assert.True(aurora.CanOpen);
        Assert.False(aurora.IsInstalling);

        await vm.OpenStoreAsync("aurora");
        Assert.Equal("launch com.aurora.store", cli.Calls[^1]);
    }

    [Fact]
    public async Task Fr43_a_refused_install_says_why_and_keeps_install_offered()
    {
        var cli = Cli().Fail("stores install fdroid --json",
            "dsa: the file downloaded for F-Droid is signed by a certificate with SHA-256 00, so it was not installed");
        var vm = new SettingsViewModel(new DsaService(cli), new KeyText());
        await vm.LoadAsync();
        await vm.InstallStoreAsync("fdroid");
        var fdroid = vm.AltStores[2];
        Assert.Equal("AltStore_Failed", fdroid.Status);
        Assert.True(fdroid.CanInstall);
        Assert.False(fdroid.IsInstalled);
    }

    [Fact]
    public async Task Fr43_a_service_that_cannot_list_the_stores_still_offers_every_store()
    {
        var cli = new FakeCli().Answer("settings --json", Settings).Fail("gpus --json", "dsa: no GPU list");
        var vm = new SettingsViewModel(new DsaService(cli), new KeyText());
        await vm.LoadAsync();
        Assert.Equal(
            new[]
            {
                "onestore", "aurora", "fdroid", "epic", "appgallery", "taptap", "qooapp", "apkpure",
                "droidify", "neostore", "obtainium", "accrescent",
            },
            vm.AltStores.Select(r => r.Id));
        Assert.Equal(new[] { "microg" }, vm.Foundations.Select(r => r.Id));
    }

    [Fact]
    public async Task Fr43_microg_and_google_play_exclude_each_other()
    {
        // Google Play installed: microG's button is off and its row says why.
        var cli = Cli()
            .Answer("stores status --json", Stores(false, "\"installed\":false,\"version\":\"\",\"blocked_by\":\"google_play\""))
            .Answer("gapps status --json", Gapps(true, null));
        var vm = new SettingsViewModel(new DsaService(cli), new KeyText());
        await vm.LoadAsync();
        var microg = Assert.Single(vm.Foundations);
        Assert.Equal("microg", microg.Id);
        Assert.False(microg.CanInstall);
        Assert.Equal("AltStore_BlockedByGooglePlay", microg.Status);
        Assert.All(vm.AltStores, r => Assert.True(r.CanInstall));
        await vm.InstallStoreAsync("microg");
        Assert.DoesNotContain("stores install microg --json", cli.Calls);

        // microG installed: Google Play's Install is off and the section says why.
        var installed = "\"installed\":true,\"version\":\"0.3.18.252432\",\"blocked_by\":null";
        cli = Cli()
            .Answer("stores status --json", Stores(false))
            .Answer("stores install microg --json", Stores(false, installed))
            .Answer("gapps status --json", Gapps(false, null));
        vm = new SettingsViewModel(new DsaService(cli), new KeyText());
        await vm.LoadAsync();
        Assert.True(vm.Foundations[0].CanInstall);
        Assert.True(vm.CanInstallGapps);
        Assert.False(vm.GappsBlocked);
        // The install asks where Google Play stands again, which now names microG.
        cli.Answer("gapps status --json", Gapps(false, "microg"));
        await vm.InstallStoreAsync("microg");
        Assert.Contains("stores install microg --json", cli.Calls);
        Assert.Equal("AltStore_InstalledVersion", vm.Foundations[0].Status);
        Assert.True(vm.GappsBlocked);
        Assert.False(vm.CanInstallGapps);
        Assert.Equal("Gapps_BlockedByMicrog", vm.GappsBlockedText);
    }

    [Fact]
    public async Task Fr43_microg_says_its_version_and_when_it_was_last_updated()
    {
        static string Microg(string updated) => Stores(false,
            "\"installed\":true,\"version\":\"0.3.20\",\"updated_unix_ms\":" + updated + ",\"blocked_by\":null");
        var cli = Cli().Answer("stores status --json", Microg("1798600000000"));
        var vm = new SettingsViewModel(new DsaService(cli), new KeyText());
        await vm.LoadAsync();
        Assert.Equal("AltStore_InstalledVersion\nAltStore_Updated", vm.Foundations[0].Status);
        // One from before this was recorded says its version alone.
        cli.Answer("stores status --json", Microg("0"));
        vm = new SettingsViewModel(new DsaService(cli), new KeyText());
        await vm.LoadAsync();
        Assert.Equal("AltStore_InstalledVersion", vm.Foundations[0].Status);
    }

    [Fact]
    public async Task Fr43_microg_waits_for_a_restart_and_is_removed_from_its_row()
    {
        static string Microg(string fields) => Stores(false, fields + ",\"blocked_by\":null");
        var cli = Cli()
            .Answer("stores status --json", Microg("\"installed\":true,\"version\":\"0.3.18\",\"restart_needed\":false,\"user_app\":true"))
            .Answer("stores install microg --json", Microg("\"installed\":true,\"version\":\"0.3.19\",\"restart_needed\":true,\"user_app\":false"))
            .Answer("stores remove microg --json", Microg("\"installed\":false,\"version\":\"\",\"restart_needed\":true,\"user_app\":false"))
            .Answer("gapps status --json", Gapps(false, "microg"));
        var vm = new SettingsViewModel(new DsaService(cli), new KeyText());
        await vm.LoadAsync();
        // An app of the user's goes on working, and Install makes it a part of the system.
        Assert.Equal("AltStore_UserApp", vm.Foundations[0].Status);
        Assert.True(vm.Foundations[0].CanInstall);
        Assert.True(vm.Foundations[0].CanOpen);

        await vm.InstallStoreAsync("microg");
        var waiting = vm.Foundations[0];
        Assert.Equal("AltStore_WaitsForRestart", waiting.Status);
        Assert.True(waiting.RestartNeeded);
        Assert.False(waiting.CanInstall);
        Assert.False(waiting.CanOpen);
        Assert.True(waiting.CanRemove);
        Assert.All(vm.AltStores, r => Assert.False(r.CanRemove));

        await vm.RemoveMicrogAsync();
        Assert.Contains("stores remove microg --json", cli.Calls);
        Assert.Equal("AltStore_RemovedAtRestart", vm.Foundations[0].Status);
        Assert.False(vm.Foundations[0].CanRemove);
    }

    private static readonly string[] Keys =
    {
        "Foundation_Header", "Foundation_Description", "AltStore_Updated", "MicrogRemoveCard.Header", "MicrogRemoveConfirm.Title",
        "MicrogRemoveConfirm.Body", "MicrogRemoveConfirm.AppBody",
        "AltStoresHeader.Text", "AltStoresCard.Description", "AltStore_NotInstalled", "AltStore_Installed",
        "AltStore_InstalledVersion", "AltStore_Installing", "AltStore_Failed", "AltStoreInstallButton.Content",
        "AltStoreOpenButton.Content", "AltStore_BlockedByGooglePlay", "Gapps_BlockedByMicrog",
        "AltStore_WaitsForRestart", "AltStore_RemovedAtRestart", "AltStore_UserApp",
    };

    [Theory]
    [MemberData(nameof(StringTables.Files), MemberType = typeof(StringTables))]
    public void Fr43_alternative_store_strings_exist_in_every_language(string file)
    {
        var table = StringTables.Load(file);
        foreach (var key in Keys)
        {
            Assert.True(table.TryGetValue(key, out var text) && text.Length > 0, $"{file} has no {key}");
        }
        Assert.Equal(new[] { 0 }, StringTables.Holes(table["AltStore_InstalledVersion"]));
        Assert.Equal(new[] { 0 }, StringTables.Holes(table["AltStore_Failed"]));
    }
}
