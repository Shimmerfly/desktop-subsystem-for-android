namespace Dsa.Settings.Core;

/// <summary>How the About page plays the boot animation: it runs the installed app window
/// program, which shows the waiting window's animation on its own. That program draws and times
/// it with the same code as when an app opens, starts nothing and asks the service nothing, and
/// ends when the user closes the window, so the settings app does not wait for it or keep it.</summary>
public static class BootAnimationPreview
{
    /// <summary>The app window program, installed in DSA's folder beside the window
    /// manager.</summary>
    public const string ProgramName = "dsa-app-window.exe";

    /// <summary>The argument that makes it show only the boot animation.</summary>
    public const string Argument = "--boot-animation";

    /// <summary>Where the program is in DSA's install folder,
    /// <paramref name="installFolder"/>.</summary>
    public static string ProgramPath(string installFolder) => Path.Combine(installFolder, ProgramName);

    /// <summary>The arguments it is started with.</summary>
    public static IReadOnlyList<string> Arguments { get; } = new[] { Argument };
}
