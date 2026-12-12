using System.Xml.Linq;
using Xunit;

namespace Dsa.Settings.Core.Tests;

/// <summary>A cancelled or failed installation leaves nothing behind: what changes the system
/// outside the package's own files either runs only once the installation can no longer roll
/// back, or has a rollback that undoes it.</summary>
public class Fr1SetupRollbackTests
{
    private static readonly XNamespace Wix = "http://wixtoolset.org/schemas/v4/wxs";

    private static string Find(string relative)
    {
        string[] candidates = { Path.Combine("..", relative), Path.Combine("host", "platform", "windows", relative) };
        for (var dir = new DirectoryInfo(AppContext.BaseDirectory); dir is not null; dir = dir.Parent)
        {
            var found = candidates.Select(r => Path.Combine(dir.FullName, r)).FirstOrDefault(File.Exists);
            if (found is not null)
            {
                return found;
            }
        }
        throw new FileNotFoundException(relative + " was not found above " + AppContext.BaseDirectory);
    }

    private static List<XElement> Package() => XDocument.Load(Find(Path.Combine("installer", "dsa.wxs"))).Descendants().ToList();

    private static XElement Action(List<XElement> all, string id) =>
        all.Single(e => e.Name == Wix + "CustomAction" && (string?)e.Attribute("Id") == id);

    private static XElement Scheduled(List<XElement> all, string id) =>
        all.Single(e => e.Name == Wix + "Custom" && (string?)e.Attribute("Action") == id);

    [Fact]
    public void Fr1_a_cancelled_installation_starts_no_window_manager_and_turns_nothing_on()
    {
        var all = Package();
        // Commit actions run only once the installation can no longer roll back.
        Assert.Equal("commit", (string?)Action(all, "StartWindowManagers").Attribute("Execute"));
        Assert.Equal("commit", (string?)Action(all, "EnableVirtualization").Attribute("Execute"));
        // With rollback disabled, Windows Installer runs no commit action; the deferred twins run
        // then, and only then.
        foreach (var (commit, now) in new[] { ("StartWindowManagers", "StartWindowManagersNow"), ("EnableVirtualization", "EnableVirtualizationNow") })
        {
            Assert.Equal("deferred", (string?)Action(all, now).Attribute("Execute"));
            Assert.Equal((string?)Action(all, commit).Attribute("ExeCommand"), (string?)Action(all, now).Attribute("ExeCommand"));
            Assert.EndsWith("AND NOT RollbackDisabled", (string?)Scheduled(all, commit).Attribute("Condition"));
            Assert.EndsWith("AND RollbackDisabled", (string?)Scheduled(all, now).Attribute("Condition"));
            Assert.Equal(commit, (string?)Scheduled(all, now).Attribute("After"));
            Assert.Equal(
                ((string?)Scheduled(all, commit).Attribute("Condition"))!.Replace(" AND NOT RollbackDisabled", ""),
                ((string?)Scheduled(all, now).Attribute("Condition"))!.Replace(" AND RollbackDisabled", ""));
        }
        // Where they run in the sequence stays as it was.
        Assert.Equal("RemoveExistingProducts", (string?)Scheduled(all, "StartWindowManagers").Attribute("After"));
        Assert.Equal("WriteRegistryValues", (string?)Scheduled(all, "EnableVirtualization").Attribute("After"));
    }

    [Fact]
    public void Fr1_a_cancelled_first_installation_removes_its_native_images_and_service_data()
    {
        var all = Package();
        const string firstInstall = "NOT Installed AND NOT WIX_UPGRADE_DETECTED";
        // NGen: the rollback is scheduled before each install, so it is in the rollback script
        // whenever the install ran.
        foreach (var (rollback, install, file) in new[]
        {
            ("NgenRollbackSettings", "NgenInstallSettings", "SettingsExe"),
            ("NgenRollbackApkInstaller", "NgenInstallApkInstaller", "ApkInstallerExe"),
        })
        {
            Assert.Equal("rollback", (string?)Action(all, rollback).Attribute("Execute"));
            Assert.Equal("ignore", (string?)Action(all, rollback).Attribute("Return"));
            var data = all.Single(e => e.Name == Wix + "SetProperty" && (string?)e.Attribute("Id") == rollback);
            Assert.Contains("uninstall \"[#" + file + "]\"", (string?)data.Attribute("Value"));
            Assert.Equal(rollback, (string?)Scheduled(all, install).Attribute("After"));
            Assert.Contains(firstInstall, (string?)Scheduled(all, rollback).Attribute("Condition"));
        }

        // The service's own files: removed after its start is rolled back (scheduled just before
        // StartServices, so they run after it in the rollback), from the package's own dsa-hostd.
        foreach (var (id, command) in new[]
        {
            ("RollbackUpdates", "remove-updates"),
            ("RollbackImages", "remove-images"),
            ("RollbackMachineData", "remove-machine-data"),
        })
        {
            var action = Action(all, id);
            Assert.Equal("rollback", (string?)action.Attribute("Execute"));
            Assert.Equal("StopProgramsHost", (string?)action.Attribute("BinaryRef"));
            Assert.StartsWith(command + " ", (string?)action.Attribute("ExeCommand"));
            Assert.StartsWith(firstInstall, (string?)Scheduled(all, id).Attribute("Condition"));
        }
        Assert.Equal("StartServices", (string?)Scheduled(all, "RollbackUpdates").Attribute("Before"));
        Assert.Equal("RollbackUpdates", (string?)Scheduled(all, "RollbackImages").Attribute("Before"));
        Assert.Equal("RollbackImages", (string?)Scheduled(all, "RollbackMachineData").Attribute("Before"));
    }
}
