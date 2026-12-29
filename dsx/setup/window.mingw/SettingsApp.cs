namespace Dsx.Setup
{
    using System;
    using System.Diagnostics;
    using System.IO;
    using System.Security.Principal;

    /// <summary>
    /// The settings app of what was installed, which opens as setup ends, so that nobody is left to look for
    /// it. It opens for a person who installed it for the first time and looked on, and as that person.
    /// </summary>
    internal static class SettingsApp
    {
        /// <summary>
        /// Whether it opens. <paramref name="full"/>: setup showed all its screens, so it is neither a silent
        /// installation nor a deployment. <paramref name="installed"/>: it installed, and did not repair or
        /// remove. <paramref name="updated"/>: a version was there before. <paramref name="restarts"/>: the
        /// computer has to restart first. <paramref name="person"/>: see <see cref="IsPerson"/>.
        /// </summary>
        internal static bool Opens(bool full, bool installed, bool updated, bool restarts, bool person) =>
            full && installed && !updated && !restarts && person;

        /// <summary>Whether setup runs for somebody at a desktop, and not for the system, as the tools that
        /// administrators deploy programs with run it.</summary>
        internal static bool IsPerson()
        {
            using (var identity = WindowsIdentity.GetCurrent())
            {
                return Environment.UserInteractive && !identity.IsSystem;
            }
        }

        /// <summary>
        /// Opens the program <paramref name="app"/>. Setup's window runs without an administrator's rights,
        /// and so does what it starts, unless somebody ran setup as an administrator, who may even be another
        /// user. Then Windows' own shell is asked: it runs as whoever is at the desktop, with that user's
        /// ordinary rights.
        /// </summary>
        internal static void Open(string app)
        {
            var start = IsElevated()
                ? new ProcessStartInfo(
                    Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows), "explorer.exe"),
                    "\"" + app + "\"")
                : new ProcessStartInfo(app);
            start.UseShellExecute = false;
            start.WorkingDirectory = Path.GetDirectoryName(app);
            Process.Start(start)?.Dispose();
        }

        private static bool IsElevated()
        {
            using (var identity = WindowsIdentity.GetCurrent())
            {
                return new WindowsPrincipal(identity).IsInRole(WindowsBuiltInRole.Administrator);
            }
        }
    }
}
