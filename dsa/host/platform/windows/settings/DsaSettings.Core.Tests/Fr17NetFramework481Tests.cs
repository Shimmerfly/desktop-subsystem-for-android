using System.Text.RegularExpressions;
using System.Xml.Linq;
using Dsa.Setup;
using Xunit;
using SetupText = Dsa.Setup.Text;

namespace Dsa.Settings.Core.Tests;

/// <summary>The ARM64 package's settings app and APK Installer are ARM64 .NET Framework programs,
/// which need .NET Framework 4.8.1. On an ARM64 PC without it, setup.exe and the MSI stop before
/// they change anything and say where to get it; the x64 package never stops for it. Setup is a
/// .NET Framework app, so its decision is compiled in here and its files are read.</summary>
[Collection(nameof(SetupLanguage))]
public class Fr17NetFramework481Tests
{
    private static readonly XNamespace Wix = "http://wixtoolset.org/schemas/v4/wxs";

    private const long Arm64 = NetFrameworkCheck.MachineArm64;
    private const long X64 = 0x8664;

    /// <summary>The 4.8 that Windows 11 21H2 on ARM64 has, and 4.8.1's values: 533320 on
    /// Windows 11 22H2 and later, 533325 on the others.</summary>
    private const int Release48 = 528449;

    private static string Find(params string[] path)
    {
        // The tests run from dsa/target/settings/..., outside the source tree, so each folder
        // above is tried both as the settings folder and as the repository's dsa folder.
        string[] relative =
        {
            Path.Combine(new[] { "..", "installer" }.Concat(path).ToArray()),
            Path.Combine(new[] { "host", "platform", "windows", "installer" }.Concat(path).ToArray()),
        };
        for (var dir = new DirectoryInfo(AppContext.BaseDirectory); dir is not null; dir = dir.Parent)
        {
            var found = relative.Select(r => Path.Combine(dir.FullName, r)).FirstOrDefault(File.Exists);
            if (found is not null)
            {
                return found;
            }
        }
        throw new FileNotFoundException(Path.Combine(path) + " was not found above " + AppContext.BaseDirectory);
    }
    [Fact]
    public void Fr17_arm64_setup_stops_without_net_framework_481()
    {
        // The ARM64 package on an ARM64 PC: no value, 4.8, or anything below 4.8.1 stops.
        Assert.True(NetFrameworkCheck.Stops(Arm64, "arm64", null));
        Assert.True(NetFrameworkCheck.Stops(Arm64, "arm64", Release48));
        Assert.True(NetFrameworkCheck.Stops(Arm64, "arm64", 528040));
        Assert.True(NetFrameworkCheck.Stops(Arm64, "arm64", NetFrameworkCheck.Release481 - 1));
        Assert.True(NetFrameworkCheck.Stops(Arm64, "arm64", 0));
        // 4.8.1 and later go on.
        Assert.False(NetFrameworkCheck.Stops(Arm64, "arm64", 533320));
        Assert.False(NetFrameworkCheck.Stops(Arm64, "arm64", 533325));
        Assert.False(NetFrameworkCheck.Stops(Arm64, "ARM64", 600000));

        // The x64 package never stops for it, on an x64 PC or emulated on an ARM64 one.
        Assert.False(NetFrameworkCheck.Stops(X64, "x64", null));
        Assert.False(NetFrameworkCheck.Stops(Arm64, "x64", null));
        Assert.False(NetFrameworkCheck.Stops(Arm64, "x64", Release48));
        Assert.False(NetFrameworkCheck.Applies(Arm64, "x64"));
        Assert.False(NetFrameworkCheck.Applies(X64, "x64"));
        // Not an ARM64 machine (the bundle refuses the ARM64 package there on its own), or a
        // machine the engine could not name, or no package architecture: nothing to stop.
        Assert.False(NetFrameworkCheck.Stops(X64, "arm64", null));
        Assert.False(NetFrameworkCheck.Stops(null, "arm64", null));
        Assert.False(NetFrameworkCheck.Stops(Arm64, null!, null));
        Assert.True(NetFrameworkCheck.Applies(Arm64, "arm64"));

        // Uninstalling always works; help and copying the package install nothing.
        foreach (var action in new[] { "Uninstall", "Help", "Layout" })
        {
            Assert.True(NetFrameworkCheck.Exempt(action), action);
        }
        foreach (var action in new[] { "Unknown", "Install", "Repair", "Modify", "Cache", "UpdateReplace", "UpdateReplaceEmbedded" })
        {
            Assert.False(NetFrameworkCheck.Exempt(action), action);
        }
    }

    [Fact]
    public void Fr17_setup_reads_the_documented_value_and_names_the_download_page()
    {
        Assert.Equal(@"SOFTWARE\Microsoft\NET Framework Setup\NDP\v4\Full", NetFrameworkCheck.Key);
        Assert.Equal("Release", NetFrameworkCheck.ValueName);
        Assert.Equal(533320, NetFrameworkCheck.Release481);
        Assert.Equal("https://dotnet.microsoft.com/download/dotnet-framework/net481", NetFrameworkCheck.DownloadUrl);
        Assert.Equal(0xAA64L, NetFrameworkCheck.MachineArm64);
    }

    [Fact]
    public void Fr17_setup_stops_before_it_detects_plans_or_changes_anything()
    {
        var code = File.ReadAllText(Find("setup-ui", "SetupApplication.cs"));
        var run = code.IndexOf("protected override void Run()", StringComparison.Ordinal);
        Assert.True(run >= 0);
        var check = code.IndexOf("this.NetFrameworkMissing()", run, StringComparison.Ordinal);
        var detect = code.IndexOf("this.engine.Detect(", run, StringComparison.Ordinal);
        Assert.True(check > run && check < detect, "setup must decide before it detects");
        // The machine from the engine (setup is an emulated x64 program on ARM64), the package
        // from the bundle, the value from the native 64-bit view.
        Assert.Contains("GetVariableNumeric(\"NativeMachine\")", code);
        Assert.Contains("ReadVariable(\"PackageArchitecture\")", code);
        Assert.Contains("RegistryView.Registry64", code);
        // A stop ends with exit code 1603 (ERROR_INSTALL_FAILURE) and a log line.
        Assert.Contains("HresultInstallFailure = unchecked((int)0x80070643)", code);
        Assert.Contains("stopped before changing anything", code);

        // The page: the result screen with only Close, the link to the download page, and the
        // words told to a screen reader.
        var window = File.ReadAllText(Find("setup-ui", "MainWindow.xaml.cs"));
        var page = window[window.IndexOf("internal void ShowNetFrameworkNeeded()", StringComparison.Ordinal)..];
        page = page[..page.IndexOf("internal void ShowHelp()", StringComparison.Ordinal)];
        Assert.Contains("this.Show(Screen.Result, close: true);", page);
        Assert.Contains("SetupApplication.Open(NetFrameworkCheck.DownloadUrl)", page);
        Assert.Contains("Text.NetFrameworkBefore + Text.NetFrameworkLink + Text.NetFrameworkAfter", page);
        Assert.Contains("this.Announce(", page);

        // setup.exe knows which package it carries.
        var bundle = XDocument.Load(Find("bundle.wxs"));
        var variable = bundle.Descendants(Wix + "Variable").Single(v => (string?)v.Attribute("Name") == "PackageArchitecture");
        Assert.Equal("$(Arch)", (string?)variable.Attribute("Value"));
    }

    [Theory]
    [MemberData(nameof(Fr17SetupLanguageTests.Languages), MemberType = typeof(Fr17SetupLanguageTests))]
    public void Fr17_setup_says_where_to_get_net_framework_481_in_every_language(string tag)
    {
        var before = SetupText.Language;
        try
        {
            SetupText.Language = UiLanguage.FromTag(tag)!;
            Assert.Contains(".NET Framework 4.8.1", SetupText.NetFrameworkHeader);
            var sentence = SetupText.NetFrameworkBefore + SetupText.NetFrameworkLink + SetupText.NetFrameworkAfter;
            Assert.Contains(".NET Framework 4.8.1", sentence);
            Assert.Contains("Desktop Subsystem for Android", sentence);
            Assert.Contains("ARM64", sentence);
            // Windows Update by its name in the language, and the link to Microsoft's page.
            Assert.Contains("Windows", SetupText.NetFrameworkBefore);
            Assert.Contains("Microsoft", SetupText.NetFrameworkLink);
            Assert.Contains("4.8.1", SetupText.NetFrameworkLink);
            Assert.False(string.IsNullOrWhiteSpace(SetupText.NetFrameworkAfter));
        }
        finally
        {
            SetupText.Language = before;
        }
    }
}
