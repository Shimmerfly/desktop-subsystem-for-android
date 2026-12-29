namespace Dsa.Setup
{
    using System;
    using System.Diagnostics;
    using System.IO;
    using System.Windows;
    using System.Windows.Controls;
    using Dsx.Setup;
    using Microsoft.Win32;
    using WixToolset.BootstrapperApplicationApi;

    /// <summary>What DSA's setup does that no other subsystem's does: the folders the user may
    /// choose, the Android the package brings, .NET Framework 4.8.1 for the ARM64 package, and the
    /// window manager started at the end.</summary>
    internal sealed class DsaSubsystem : Subsystem
    {
        internal const string InstallFolderVariable = "InstallFolder";
        internal const string DataFolderVariable = "DataFolder";
        internal const string UserDataFolderVariable = "UserDataFolder";

        /// <summary>The newest Android major the release supports, or null when not known.</summary>
        private string androidMajor;

        /// <summary>Whether this is a preset setup (a17, a16) that fixes the computer to
        /// androidMajor, rather than the default one that follows the newest Android.</summary>
        private bool androidPinned;

        /// <summary>Whether the package carries an Android image (else the service downloads one).</summary>
        private bool bundledImage;

        internal override string ProgramFolder => this.GetFolder(InstallFolderVariable);

        internal override string DataLocation => string.Format(Text.LocationData, this.GetFolder(DataFolderVariable));

        internal override string InstallText => this.bundledImage ? Text.InstallTextBundledImage : Text.InstallText;

        internal override void Started()
        {
            // UserDataFolder=... from the command line follows the same rules as the Options
            // screen: a folder in this user's own profile becomes the variable form, so other
            // users never share it.
            var userFolder = this.Setup.ReadVariable(UserDataFolderVariable);
            if (!string.IsNullOrWhiteSpace(userFolder))
            {
                var normalized = UserDataFolder.Normalize(userFolder);
                if (normalized == null)
                {
                    this.Setup.Log("UserDataFolder is not a full path or a user's folder, so it is ignored: " + userFolder);
                    this.Setup.Engine.SetVariableString(UserDataFolderVariable, string.Empty, false);
                }
                else
                {
                    this.Setup.Engine.SetVariableString(UserDataFolderVariable, normalized, false);
                }
            }

            this.androidMajor = this.Setup.ReadVariable("AndroidMajor");
            this.androidPinned = this.Setup.ReadVariable("AndroidPinned") == "1";
            this.bundledImage = this.Setup.ReadVariable("BundledImage") == "1";
        }

        internal override UIElement OwnChip(MainWindow window)
        {
            if (string.IsNullOrEmpty(this.androidMajor))
            {
                return null;
            }

            return new Border
            {
                Style = (Style)window.FindResource("Chip"),
                Child = new TextBlock
                {
                    Name = "AndroidChip",
                    Style = (Style)window.FindResource("Caption"),
                    TextWrapping = TextWrapping.NoWrap,
                    Text = string.Format(this.androidPinned ? Text.AndroidChipPinned : Text.AndroidChip, this.androidMajor),
                },
            };
        }

        internal override IOptionsPage OptionsPage(MainWindow window) => new FoldersPage(window, this);

        internal override string SettingsProgram => Path.Combine(this.InstalledFolder, "DsaSettings.exe");

        /// <summary>The program folder, or where it is by default when the engine cannot say.</summary>
        private string InstalledFolder => string.IsNullOrEmpty(this.ProgramFolder)
            ? Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "DSA")
            : this.ProgramFolder;

        internal override string SuccessText(LaunchAction action) =>
            action == LaunchAction.Uninstall ? Text.SuccessUninstallText
            : action == LaunchAction.Repair || this.bundledImage ? Text.SuccessInstallTextBundledImage
            : Text.SuccessInstallText;

        internal override Refusal Refuses() => this.NetFrameworkMissing()
            ? new Refusal
            {
                Header = Text.NetFrameworkHeader,
                Before = Text.NetFrameworkBefore,
                Link = Text.NetFrameworkLink,
                After = Text.NetFrameworkAfter,
                Url = NetFrameworkCheck.DownloadUrl,
            }
            : null;

        /// <summary>Starts the window manager for the user who installed.</summary>
        internal override void Installed()
        {
            try
            {
                var installFolder = this.InstalledFolder;
                var exePath = Path.Combine(installFolder, "dsa-wm.exe");
                if (File.Exists(exePath))
                {
                    var startInfo = new ProcessStartInfo
                    {
                        FileName = exePath,
                        UseShellExecute = true,
                        WorkingDirectory = installFolder,
                    };
                    Process.Start(startInfo);
                }
            }
            catch (Exception e)
            {
                this.Setup.Log("could not launch the window manager: " + e.Message);
            }
        }

        internal string GetFolder(string variable)
        {
            try
            {
                return this.Setup.Engine.FormatString(this.Setup.Engine.GetVariableString(variable));
            }
            catch (Exception)
            {
                return string.Empty;
            }
        }

        internal void SetFolder(string variable, string path)
        {
            this.Setup.Engine.SetVariableString(variable, path, false);
        }

        /// <summary>
        /// Whether this is the ARM64 package on an ARM64 PC without .NET Framework 4.8.1, which
        /// the settings app and the APK Installer of this package need to start. Checked once,
        /// before anything is detected, planned or changed. The registry is read only when the
        /// rule applies (never for the x64 package), and once.
        /// </summary>
        private bool NetFrameworkMissing()
        {
            var action = this.Setup.RequestedAction.ToString();
            if (NetFrameworkCheck.Exempt(action))
            {
                return false;
            }

            var package = this.Setup.PackageArchitecture;
            if (!string.Equals(package, NetFrameworkCheck.PackageArm64, StringComparison.OrdinalIgnoreCase))
            {
                return false;
            }

            // The machine's own processor, from the engine's built-in variable: setup runs as an
            // x64 program, which ARM64 Windows emulates, so its own process would say x64.
            long? machine = null;
            try
            {
                machine = this.Setup.Engine.GetVariableNumeric("NativeMachine");
            }
            catch (Exception e)
            {
                this.Setup.Log("could not read the machine's processor: " + e.Message);
            }

            if (!NetFrameworkCheck.Applies(machine, package))
            {
                return false;
            }

            int? release = null;
            try
            {
                // The 64-bit view is the machine's native one, which x64 and ARM64 programs share
                // on ARM64 Windows.
                using (var root = RegistryKey.OpenBaseKey(RegistryHive.LocalMachine, RegistryView.Registry64))
                using (var key = root.OpenSubKey(NetFrameworkCheck.Key))
                {
                    if (key?.GetValue(NetFrameworkCheck.ValueName) is int value)
                    {
                        release = value;
                    }
                }
            }
            catch (Exception e)
            {
                this.Setup.Log("could not read the .NET Framework version: " + e.Message);
            }

            var found = release.HasValue ? release.Value.ToString(System.Globalization.CultureInfo.InvariantCulture) : "none";
            if (!NetFrameworkCheck.Stops(machine, package, release))
            {
                this.Setup.Log(".NET Framework Release " + found + " is 4.8.1 or later, as the ARM64 package needs");
                return false;
            }

            this.Setup.Log("stopped before changing anything: this ARM64 package needs .NET Framework 4.8.1 or later (Release " +
                     NetFrameworkCheck.Release481 + " or higher under HKLM\\" + NetFrameworkCheck.Key + "), and this PC has Release " +
                     found + ". Get it through Windows Update or from " + NetFrameworkCheck.DownloadUrl + ", then run setup again.");
            return true;
        }
    }
}
