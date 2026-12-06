using System.Globalization;
using Xunit;

namespace Dsa.Settings.Core.Tests;

/// <summary>The APK Installer checks the computer's install policy before anything is sent: an
/// app the policy refuses (<c>refused_by_policy</c> in <c>dsa apk-info --json</c>) cannot be
/// installed, and the window says the organization's policy blocked it, naming the app and
/// why.</summary>
public class Fr45ApkInstallerPolicyTests
{
    private const string Notes =
        "{\"package\":\"com.example.notes\",\"label\":\"Notes\",\"version_code\":42,\"version_name\":\"4.2\"," +
        "\"min_sdk\":26,\"min_android\":\"8.0\",\"target_sdk\":34,\"target_android\":\"14\",\"size\":3145728," +
        "\"permissions\":[],\"signer\":{\"scheme\":\"v2\",\"sha256\":\"AB:CD\"},\"abis\":[\"x86_64\"]," +
        "\"android\":\"{0}\",\"installed\":null,\"install\":{1},\"refused_by_policy\":{2}}";

    private const string ApkPath = @"C:\Users\me\Downloads\notes.apk";

    private const string Reason = "the install policy (no-sideload) lets only store apps and allowlisted signers in";

    private static readonly string[] X64 = { "x86_64", "x86" };

    public Fr45ApkInstallerPolicyTests()
    {
        CultureInfo.CurrentCulture = CultureInfo.InvariantCulture;
    }

    private static string Info(string android, string install, string? refused) =>
        Notes.Replace("{0}", android).Replace("{1}", install)
            .Replace("{2}", refused is null ? "null" : $"\"{refused}\"");

    [Fact]
    public async Task Fr45_ApkRefusedByPolicyCannotBeInstalled()
    {
        var dsa = new FakeRunner().Answer($"apk-info {ApkPath} --json", Info("running", "\"new\"", Reason));
        var vm = new ApkInstallViewModel(dsa, new ArgsText(), ApkPath, X64) { LaunchWhenReady = false };
        await vm.LoadAsync();
        Assert.Equal(ApkInstallPage.Details, vm.Page);
        Assert.Equal(Reason, vm.RefusedByPolicy);
        Assert.True(vm.IsBlocked);
        Assert.False(vm.CanInstall);
        Assert.Equal("ApkWindow_PolicyTitle", vm.SummaryTitle);
        Assert.Equal($"ApkWindow_SummaryPolicy Notes|{Reason}", vm.Summary);
        await vm.InstallAsync();
        Assert.DoesNotContain(dsa.Calls, c => c.StartsWith("install", StringComparison.Ordinal));
        Assert.DoesNotContain(dsa.Calls, c => c.StartsWith("start", StringComparison.Ordinal));
    }

    [Fact]
    public async Task Fr45_an_apk_the_policy_allows_installs_as_before()
    {
        var dsa = new FakeRunner().Answer($"apk-info {ApkPath} --json", Info("running", "\"new\"", null));
        var vm = new ApkInstallViewModel(dsa, new ArgsText(), ApkPath, X64);
        await vm.LoadAsync();
        Assert.Null(vm.RefusedByPolicy);
        Assert.False(vm.IsBlocked);
        Assert.True(vm.CanInstall);
    }

    [Fact]
    public async Task Fr45_an_apk_refused_once_android_is_up_is_shown_with_why_and_not_sent()
    {
        var dsa = new FakeRunner()
            .Answer($"apk-info {ApkPath} --json", Info("stopped", "null", null))
            .Answer($"apk-info {ApkPath} --json", Info("running", "\"new\"", Reason))
            .Answer("start --wait --json", "{\"state\":\"Active\"}");
        var vm = new ApkInstallViewModel(dsa, new ArgsText(), ApkPath, X64) { LaunchWhenReady = false };
        await vm.LoadAsync();
        Assert.True(vm.CanInstall);
        await vm.InstallAsync();
        Assert.Equal(ApkInstallPage.Details, vm.Page);
        Assert.True(vm.IsBlocked);
        Assert.Equal("ApkWindow_PolicyTitle", vm.SummaryTitle);
        Assert.DoesNotContain(dsa.Calls, c => c.StartsWith("install", StringComparison.Ordinal));
    }

    [Theory]
    [MemberData(nameof(StringTables.Files), MemberType = typeof(StringTables))]
    public void Fr45_the_installers_policy_strings_exist_in_every_language(string file)
    {
        var table = StringTables.Load(file);
        Assert.True(table.TryGetValue("ApkWindow_PolicyTitle", out var title) && title.Trim().Length > 0,
            $"{file} has no ApkWindow_PolicyTitle");
        Assert.True(table.TryGetValue("ApkWindow_SummaryPolicy", out var summary) && summary.Trim().Length > 0,
            $"{file} has no ApkWindow_SummaryPolicy");
        Assert.Equal(new[] { 0, 1 }, StringTables.Holes(summary!));
        if (file != "Strings.resx")
        {
            Assert.NotEqual(StringTables.Load("Strings.resx")["ApkWindow_PolicyTitle"], title);
        }
    }

    [Theory]
    [InlineData("Strings.resx", "Organization policy blocked this installation")]
    [InlineData("Strings.ko.resx", "조직 정책으로 설치가 막혔습니다")]
    public void Fr45_the_installers_title_says_the_agreed_words(string file, string blocked) =>
        Assert.Equal(blocked, StringTables.Load(file)["ApkWindow_PolicyTitle"]);
}
