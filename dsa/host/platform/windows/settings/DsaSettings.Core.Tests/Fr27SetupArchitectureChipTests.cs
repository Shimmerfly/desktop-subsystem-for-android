using Xunit;
using SetupText = Dsa.Setup.Text;

namespace Dsa.Settings.Core.Tests;

/// <summary>The setup screen's architecture chip names the package the bundle carries. The setup
/// program is x64 in both bundles (ARM64 Windows emulates it), so the chip cannot come from the
/// running process: the ARM64 setup once showed "x64".</summary>
public class Fr27SetupArchitectureChipTests
{
    /// <summary>The file at <paramref name="relative"/> under the repository's dsa folder.</summary>
    private static string DsaFile(string relative)
    {
        // The tests run from dsa/target/settings/..., outside the source tree.
        for (var dir = new DirectoryInfo(AppContext.BaseDirectory); dir is not null; dir = dir.Parent)
        {
            foreach (var root in new[] { dir.FullName, Path.Combine(dir.FullName, "dsa") })
            {
                var path = Path.Combine(root, relative);
                if (File.Exists(path))
                {
                    return path;
                }
            }
        }
        throw new FileNotFoundException(relative + " was not found above " + AppContext.BaseDirectory);
    }

    private static string SetupFile(string name) =>
        File.ReadAllText(DsaFile(Path.Combine("host", "platform", "windows", "installer", "setup-ui", name)));

    [Theory]
    [InlineData("arm64", "ARM64")]
    [InlineData("ARM64", "ARM64")]
    [InlineData("x64", "x64")]
    public void Fr27_setup_architecture_chip_names_the_package_it_carries(string package, string chip)
    {
        Assert.Equal(chip, SetupText.Architecture(package));
    }

    [Fact]
    public void Fr27_setup_window_takes_the_chip_from_the_bundle_variable()
    {
        Assert.Contains("Text.Architecture(this.app.PackageArchitecture)", SetupFile("MainWindow.xaml.cs"));
        Assert.Contains("this.PackageArchitecture = this.ReadVariable(\"PackageArchitecture\")", SetupFile("SetupApplication.cs"));
    }
}
