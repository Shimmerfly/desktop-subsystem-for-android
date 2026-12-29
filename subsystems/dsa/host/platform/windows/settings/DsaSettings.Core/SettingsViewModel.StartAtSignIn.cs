namespace Dsa.Settings.Core;

/// <summary>The General page's switch that says whether Android starts when the user signs
/// in. The tray's check item and <c>dsa settings set start-at-sign-in</c> change the same
/// setting.</summary>
public sealed partial class SettingsViewModel
{
    /// <summary>Whether Android starts when the user signs in. On by default; off, the window
    /// manager and the tray still start, and Android starts when an app opens, from [Start] or
    /// from <c>dsa start</c>.</summary>
    public bool StartAtSignIn => _settings?.StartAtSignIn ?? true;

    /// <summary>Whether the first setup is to be shown by itself now, as the settings read last
    /// say.</summary>
    public bool FirstSetupDue => _settings?.FirstSetupDue ?? false;

    public Task SetStartAtSignInAsync(bool on) =>
        on == StartAtSignIn && Loaded
            ? Task.CompletedTask
            : ChangeAsync(() => _service.SetStartAtSignInAsync(on));
}
