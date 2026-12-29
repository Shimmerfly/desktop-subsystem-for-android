using System.IO;
using System.Diagnostics;
using Dsa.Settings.Core;
using MessageBox = Wpf.Ui.Controls.MessageBox;
using MessageBoxResult = Wpf.Ui.Controls.MessageBoxResult;

namespace Dsa.Settings;

/// <summary>What the app does on this machine itself: opening folders, asking the user, and
/// restarting the user's window manager. None of it changes a setting.</summary>
internal static class Shell
{
    /// <summary>This user's DSA logs: the window manager's and the app windows'.</summary>
    public static string UserLogFolder => Dsa.Settings.Core.StoragePaths.UserLogs;

    /// <summary>Opens an https page in the default browser. Those that call it give only https
    /// addresses; anything else is left alone.</summary>
    public static void OpenWebPage(string url)
    {
        if (!url.StartsWith("https://", System.StringComparison.OrdinalIgnoreCase))
        {
            return;
        }
        try
        {
            System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo(url) { UseShellExecute = true });
        }
        catch (System.ComponentModel.Win32Exception)
        {
            // No program opens web pages on this computer, so nothing opens.
        }
    }

    /// <summary>The service's and Android's logs: the folder the service reports, or the
    /// machine's DSA folder's when it has not answered.</summary>
    public static string ServiceLogFolder(string? reported) =>
        Dsa.Settings.Core.StoragePaths.MachineLogs(reported, App.DataFolder);

    public static string LicenseFolder => Path.Combine(App.InstallFolder, "licenses");

    public static async void OpenFolder(string path)
    {
        if (!string.IsNullOrEmpty(path) && Directory.Exists(path))
        {
            try
            {
                Process.Start(new ProcessStartInfo("explorer.exe") { Arguments = CommandLine.Join(new[] { path }), UseShellExecute = false });
                return;
            }
            catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException)
            {
                await Tell(App.Text.Get("FolderMissingTitle"), $"{path}\n{e.Message}");
                return;
            }
        }
        await Tell(App.Text.Get("FolderMissingTitle"), string.Format(App.Text.Get("FolderMissingBody"), path));
    }

    public static async Task Tell(string title, string message)
    {
        var box = new MessageBox
        {
            Title = title,
            Content = new System.Windows.Controls.TextBlock { Text = message, TextWrapping = System.Windows.TextWrapping.Wrap },
            CloseButtonText = App.Text.Get("OkButton"),
        };
        await box.ShowDialogAsync();
    }

    /// <summary>Asks a question with two answers; true for <paramref name="yes"/>, false for
    /// <paramref name="no"/> or the dialog closed.</summary>
    public static async Task<bool> Ask(string title, string message, string yes, string no)
    {
        var box = new MessageBox
        {
            Title = title,
            Content = new System.Windows.Controls.TextBlock { Text = message, TextWrapping = System.Windows.TextWrapping.Wrap },
            PrimaryButtonText = yes,
            CloseButtonText = no,
        };
        return await box.ShowDialogAsync() == MessageBoxResult.Primary;
    }

    public static async Task<bool> Confirm(string title, string message, string action)
    {
        var box = new MessageBox
        {
            Title = title,
            Content = new System.Windows.Controls.TextBlock { Text = message, TextWrapping = System.Windows.TextWrapping.Wrap },
            PrimaryButtonText = action,
            CloseButtonText = App.Text.Get("CancelButton"),
        };
        return await box.ShowDialogAsync() == MessageBoxResult.Primary;
    }

    /// <summary>Asks which approval mode root requests use, before root elevation is turned on:
    /// an administrator (the default) or only the account's owner, one line each saying what
    /// it asks. Returns "admin" or "owner", or null when cancelled.</summary>
    public static async Task<string?> ChooseRootApproval()
    {
        System.Windows.Controls.RadioButton Choice(string title, string line, bool chosen)
        {
            var words = new System.Windows.Controls.StackPanel();
            words.Children.Add(new System.Windows.Controls.TextBlock
            {
                Text = title,
                FontWeight = System.Windows.FontWeights.SemiBold,
                TextWrapping = System.Windows.TextWrapping.Wrap,
            });
            words.Children.Add(new System.Windows.Controls.TextBlock
            {
                Text = line,
                Opacity = 0.8,
                TextWrapping = System.Windows.TextWrapping.Wrap,
            });
            var button = new System.Windows.Controls.RadioButton
            {
                Content = words,
                GroupName = "RootApproval",
                IsChecked = chosen,
                Margin = new System.Windows.Thickness(0, 8, 0, 0),
            };
            System.Windows.Automation.AutomationProperties.SetName(button, title);
            System.Windows.Automation.AutomationProperties.SetHelpText(button, line);
            return button;
        }
        var admin = Choice(App.Text.Get("RootApproval_Admin"), App.Text.Get("RootApprovalDialog.AdminLine"), true);
        var owner = Choice(App.Text.Get("RootApproval_Owner"), App.Text.Get("RootApprovalDialog.OwnerLine"), false);
        var content = new System.Windows.Controls.StackPanel();
        content.Children.Add(new System.Windows.Controls.TextBlock
        {
            Text = App.Text.Get("RootApprovalDialog.Message"),
            TextWrapping = System.Windows.TextWrapping.Wrap,
        });
        content.Children.Add(admin);
        content.Children.Add(owner);
        var box = new MessageBox
        {
            Title = App.Text.Get("RootApprovalDialog.Title"),
            Content = content,
            PrimaryButtonText = App.Text.Get("RootApprovalDialog.TurnOn"),
            CloseButtonText = App.Text.Get("CancelButton"),
        };
        if (await box.ShowDialogAsync() != MessageBoxResult.Primary)
        {
            return null;
        }
        return owner.IsChecked == true ? "owner" : "admin";
    }

    /// <summary>This user's SID, which names the account whose approval mode an elevated dsa
    /// sets: the elevated run may be another administrator's account.</summary>
    public static string CurrentUserSid()
    {
        using var identity = System.Security.Principal.WindowsIdentity.GetCurrent();
        return identity.User?.Value ?? string.Empty;
    }

    /// <summary>Whether this app runs as an administrator (elevated).</summary>
    public static bool IsAdministrator()
    {
        using var identity = System.Security.Principal.WindowsIdentity.GetCurrent();
        return new System.Security.Principal.WindowsPrincipal(identity)
            .IsInRole(System.Security.Principal.WindowsBuiltInRole.Administrator);
    }

    /// <summary>Runs the dsa command with <paramref name="args"/> as an administrator: Windows
    /// asks the user to allow it. Returns an error to show, or null.</summary>
    public static async Task<string?> RunDsaElevated(params string[] args)
    {
        var start = new ProcessStartInfo(ProcessDsaCliPath)
        {
            UseShellExecute = true,
            Verb = "runas",
            WindowStyle = ProcessWindowStyle.Hidden,
        };
        start.SetArguments(args);
        try
        {
            using var process = Process.Start(start);
            if (process is null)
            {
                return App.Text.Get("Problem_CliMissing");
            }
            await process.WaitForExitAsync();
            return process.ExitCode == 0
                ? null
                : string.Format(App.Text.Get("ElevatedFailed"), process.ExitCode);
        }
        catch (System.ComponentModel.Win32Exception e) when (e.NativeErrorCode == 1223)
        {
            // The user declined the prompt.
            return App.Text.Get("ElevationDeclined");
        }
        catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException)
        {
            return e.Message;
        }
    }

    /// <summary>Runs the dsa command with <paramref name="args"/> as an administrator, as
    /// <see cref="RunDsaElevated"/> does, and says how it ended with its exit code, which a run
    /// through the administrator prompt has in place of output.</summary>
    public static async Task<Dsa.Settings.Core.ElevatedRun> RunDsaElevatedForExitCode(IReadOnlyList<string> args)
    {
        var start = new ProcessStartInfo(ProcessDsaCliPath)
        {
            UseShellExecute = true,
            Verb = "runas",
            WindowStyle = ProcessWindowStyle.Hidden,
        };
        start.SetArguments(args);
        try
        {
            using var process = Process.Start(start);
            if (process is null)
            {
                return new Dsa.Settings.Core.ElevatedRun(null, false, App.Text.Get("Problem_CliMissing"));
            }
            await process.WaitForExitAsync();
            return new Dsa.Settings.Core.ElevatedRun(process.ExitCode, false, null);
        }
        catch (System.ComponentModel.Win32Exception e) when (e.NativeErrorCode == 1223)
        {
            // The user declined the prompt.
            return new Dsa.Settings.Core.ElevatedRun(null, true, null);
        }
        catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException)
        {
            return new Dsa.Settings.Core.ElevatedRun(null, false, e.Message);
        }
    }

    /// <summary>Restarts the computer now, as Start's Restart does: programs with unsaved work
    /// may still ask, and Windows waits for them. Returns why it could not, or null.</summary>
    public static string? RestartComputer()
    {
        try
        {
            var shutdown = Path.Combine(Environment.SystemDirectory, "shutdown.exe");
            using var process = Process.Start(new ProcessStartInfo(shutdown)
            {
                Arguments = "/r /t 0",
                UseShellExecute = false,
                CreateNoWindow = true,
            });
            return process is null ? shutdown : null;
        }
        catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException)
        {
            return e.Message;
        }
    }

    private static string ProcessDsaCliPath => Dsa.Settings.Core.ProcessDsaCli.Locate(AppContext.BaseDirectory);

    /// <summary>Ends this user's window manager in this session and starts it again, so it
    /// chooses its render GPU anew. Returns an error to show, or null.</summary>
    public static async Task<string?> RestartWindowManager()
    {
        var program = Path.Combine(App.InstallFolder, "dsa-wm.exe");
        if (!File.Exists(program))
        {
            return string.Format(App.Text.Get("FolderMissingBody"), program);
        }
        var session = Process.GetCurrentProcess().SessionId;
        try
        {
            foreach (var running in Process.GetProcessesByName("dsa-wm"))
            {
                using (running)
                {
                    if (running.SessionId != session)
                    {
                        continue;
                    }
                    running.Kill();
                    await running.WaitForExitAsync().WaitAsync(TimeSpan.FromSeconds(10));
                }
            }
            Process.Start(new ProcessStartInfo(program) { UseShellExecute = false, WorkingDirectory = App.InstallFolder });
            return null;
        }
        catch (Exception e)
        {
            return e.Message;
        }
    }

    /// <summary>Plays the boot animation in a window of its own, through the installed app
    /// window program, without starting Android. The program ends when the user closes the
    /// window; nothing here waits for it. Returns why it could not, or null.</summary>
    public static string? PlayBootAnimation()
    {
        var program = Dsa.Settings.Core.BootAnimationPreview.ProgramPath(App.InstallFolder);
        if (!File.Exists(program))
        {
            return string.Format(App.Text.Get("FolderMissingBody"), program);
        }
        try
        {
            var start = new ProcessStartInfo(program) { UseShellExecute = false, WorkingDirectory = App.InstallFolder };
            start.SetArguments(Dsa.Settings.Core.BootAnimationPreview.Arguments);
            Process.Start(start)?.Dispose();
            return null;
        }
        catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException)
        {
            return program + ": " + e.Message;
        }
    }

    /// <summary>The APK Installer, installed beside the settings app in the same folder.</summary>
    public static string ApkInstallerPath => Path.Combine(AppContext.BaseDirectory, "DsaApkInstaller.exe");

    /// <summary>Opens the APK at <paramref name="apk"/> in the APK Installer, its own program
    /// with its own window and taskbar entry. Returns why it could not, or null.</summary>
    public static string? OpenApkInstaller(string apk)
    {
        try
        {
            Process.Start(new ProcessStartInfo(ApkInstallerPath) { Arguments = CommandLine.Join(new[] { "--install-apk", apk }), UseShellExecute = false });
            return null;
        }
        catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException)
        {
            return ApkInstallerPath + ": " + e.Message;
        }
    }
}
