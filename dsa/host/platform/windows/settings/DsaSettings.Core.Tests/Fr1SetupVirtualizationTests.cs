using System.Xml.Linq;
using Dsa.Setup;
using Xunit;
using SetupText = Dsa.Setup.Text;

namespace Dsa.Settings.Core.Tests;

/// <summary>Setup and virtualization being off: setup does not stop, offers to turn on only what
/// it read as off (or will check before changing), changes nothing in an unattended installation
/// without DSA_ENABLE_VIRTUALIZATION, and recommends a restart without making one.</summary>
[Collection(nameof(SetupLanguage))]
public class Fr1SetupVirtualizationTests
{
    private static readonly XNamespace Wix = "http://wixtoolset.org/schemas/v4/wxs";

    private static VirtualizationReading Reading(bool? feature, bool? launchOff, bool? running = false,
        bool? firmware = true, bool restartPending = false) => new()
    {
        FeatureOn = feature,
        LaunchOff = launchOff,
        HypervisorRunning = running,
        FirmwareOn = firmware,
        RestartPending = restartPending,
    };

    [Fact]
    public void Fr1_setup_offers_only_what_it_read_as_off_or_will_check()
    {
        const string feature = VirtualizationOffer.FeatureCause;
        const string launch = VirtualizationOffer.LaunchCause;
        // Virtual Machine Platform off (a clean Windows 11).
        Assert.Equal(new[] { feature }, VirtualizationOffer.Causes(Reading(false, null)));
        // #1065, with setup started as an administrator: the boot configuration read as Off.
        Assert.Equal(new[] { launch }, VirtualizationOffer.Causes(Reading(true, true)));
        // #1065 as setup usually runs, unable to read the boot configuration: nothing else
        // explains the hypervisor not running, so setup says it will check it.
        Assert.Equal(new[] { launch }, VirtualizationOffer.Causes(Reading(true, null)));
        Assert.Equal(new[] { feature, launch }, VirtualizationOffer.Causes(Reading(false, true)));

        // Nothing to offer: the hypervisor runs, the boot configuration reads as not Off, the
        // firmware reads off (software cannot change it), a restart is pending, or nothing read.
        Assert.Empty(VirtualizationOffer.Causes(Reading(true, null, running: true)));
        Assert.Empty(VirtualizationOffer.Causes(Reading(true, false)));
        Assert.Empty(VirtualizationOffer.Causes(Reading(true, null, firmware: false)));
        Assert.Empty(VirtualizationOffer.Causes(Reading(true, null, restartPending: true)));
        Assert.Empty(VirtualizationOffer.Causes(Reading(null, null, running: null, firmware: null)));
        // The feature read as off and the boot configuration not read: only the feature, since
        // the feature alone explains it.
        Assert.False(VirtualizationOffer.LaunchSuspected(Reading(false, null)));
    }

    [Fact]
    public void Fr1_a_quiet_install_changes_nothing_without_the_property()
    {
        var offered = new[] { VirtualizationOffer.FeatureCause, VirtualizationOffer.LaunchCause };
        // Quiet or passive: nothing is asked, so nothing is agreed, whatever was found.
        foreach (var commandLine in new[] { null, "", " ", "0" })
        {
            Assert.Equal("0", VirtualizationOffer.PropertyValue(false, commandLine, offered, agreed: false));
            Assert.Equal("0", VirtualizationOffer.PropertyValue(false, commandLine, offered, agreed: true));
            Assert.False(VirtualizationOffer.IsYes(commandLine));
        }
        // DSA_ENABLE_VIRTUALIZATION=1 on the command line says yes, quiet or not.
        Assert.Equal("1", VirtualizationOffer.PropertyValue(false, "1", Array.Empty<string>(), agreed: false));
        Assert.Equal("hypervisor_launch_off",
            VirtualizationOffer.PropertyValue(false, " hypervisor_launch_off ", Array.Empty<string>(), agreed: false));
        Assert.Equal("1", VirtualizationOffer.PropertyValue(true, "1", offered, agreed: false));

        // On the screens: only a yes to the question turns anything on, and only what it named.
        Assert.Equal("0", VirtualizationOffer.PropertyValue(true, "0", offered, agreed: false));
        Assert.Equal("vm_platform_feature_off,hypervisor_launch_off",
            VirtualizationOffer.PropertyValue(true, "0", offered, agreed: true));
        Assert.Equal("0", VirtualizationOffer.PropertyValue(true, null, Array.Empty<string>(), agreed: true));
    }

    [Theory]
    [MemberData(nameof(Fr17SetupLanguageTests.Languages), MemberType = typeof(Fr17SetupLanguageTests))]
    public void Fr1_setup_names_only_what_it_found_in_every_language(string tag)
    {
        var before = SetupText.Language;
        try
        {
            SetupText.Language = UiLanguage.FromTag(tag)!;
            var featureOnly = VirtualizationOffer.Question(Reading(false, null), new[] { VirtualizationOffer.FeatureCause });
            Assert.Contains(SetupText.VirtualizationFeatureOff, featureOnly);
            Assert.DoesNotContain("hypervisorlaunchtype", featureOnly);
            Assert.EndsWith(SetupText.VirtualizationAsk, featureOnly);

            var read = VirtualizationOffer.Question(Reading(true, true), new[] { VirtualizationOffer.LaunchCause });
            Assert.Contains(SetupText.VirtualizationLaunchOff, read);
            Assert.DoesNotContain(SetupText.VirtualizationFeatureOff, read);

            var unread = VirtualizationOffer.Question(Reading(true, null), new[] { VirtualizationOffer.LaunchCause });
            Assert.Contains(SetupText.VirtualizationLaunchUnread, unread);
            Assert.Contains("hypervisorlaunchtype Off", SetupText.VirtualizationLaunchUnread);
            Assert.Contains("Auto", SetupText.VirtualizationLaunchUnread);
            Assert.DoesNotContain(SetupText.VirtualizationLaunchOff, unread);
        }
        finally
        {
            SetupText.Language = before;
        }
    }

    private static XDocument Wxs(string file)
    {
        string[] relative = { Path.Combine("..", "installer", file), Path.Combine("host", "platform", "windows", "installer", file) };
        for (var dir = new DirectoryInfo(AppContext.BaseDirectory); dir is not null; dir = dir.Parent)
        {
            var found = relative.Select(r => Path.Combine(dir.FullName, r)).FirstOrDefault(File.Exists);
            if (found is not null)
            {
                return XDocument.Load(found);
            }
        }
        throw new FileNotFoundException(file + " was not found above " + AppContext.BaseDirectory);
    }

    [Fact]
    public void Fr1_the_package_does_not_stop_and_changes_virtualization_only_when_told()
    {
        var package = Wxs("dsa.wxs");
        var all = package.Descendants().ToList();
        // No hard stop on vmcompute.exe; the ARM64 package keeps its own condition.
        var launches = package.Descendants(Wix + "Launch").Select(l => (string?)l.Attribute("Condition") ?? "").ToList();
        Assert.DoesNotContain(launches, c => c.Contains("VMCOMPUTE", StringComparison.Ordinal));
        Assert.Contains(launches, c => c.Contains("NATIVEARCH", StringComparison.Ordinal));

        var property = all.Single(e => e.Name == Wix + "Property" && (string?)e.Attribute("Id") == VirtualizationOffer.Variable);
        Assert.Equal("yes", (string?)property.Attribute("Secure"));
        Assert.Null(property.Attribute("Value"));
        // A restart is recommended, never made.
        Assert.Equal("ReallySuppress",
            (string?)all.Single(e => e.Name == Wix + "Property" && (string?)e.Attribute("Id") == "REBOOT").Attribute("Value"));

        // A commit action, so a cancelled or failed installation turns nothing on; the deferred
        // twin runs only where Windows Installer runs no commit action (rollback disabled).
        const string told = "DSA_ENABLE_VIRTUALIZATION AND DSA_ENABLE_VIRTUALIZATION <> \"0\"";
        foreach (var (id, execute) in new[] { ("EnableVirtualization", "commit"), ("EnableVirtualizationNow", "deferred") })
        {
            var action = all.Single(e => e.Name == Wix + "CustomAction" && (string?)e.Attribute("Id") == id);
            Assert.Equal(execute, (string?)action.Attribute("Execute"));
            Assert.Equal("no", (string?)action.Attribute("Impersonate"));
            // It never fails the installation.
            Assert.Equal("ignore", (string?)action.Attribute("Return"));
            Assert.Equal("DsaExe", (string?)action.Attribute("FileRef"));
            Assert.Contains("virtualization fix --from-setup", (string?)action.Attribute("ExeCommand"));

            var run = all.Single(e => e.Name == Wix + "Custom" && (string?)e.Attribute("Action") == id);
            Assert.StartsWith(told, (string?)run.Attribute("Condition"));
        }
        var reboot = package.Descendants(Wix + "ScheduleReboot").Single();
        Assert.StartsWith(told, (string?)reboot.Attribute("Condition"));

        // setup.exe passes what the screens decided; without it the value is "0".
        var bundle = Wxs("bundle.wxs");
        var variable = bundle.Descendants(Wix + "Variable").Single(v => (string?)v.Attribute("Name") == VirtualizationOffer.Variable);
        Assert.Equal(VirtualizationOffer.No, (string?)variable.Attribute("Value"));
        Assert.Contains(bundle.Descendants(Wix + "MsiProperty"), p =>
            (string?)p.Attribute("Name") == VirtualizationOffer.Variable
            && (string?)p.Attribute("Value") == "[" + VirtualizationOffer.Variable + "]");
    }
}
