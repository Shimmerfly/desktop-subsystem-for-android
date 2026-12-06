using System.ComponentModel;
using System.Globalization;
using System.Runtime.CompilerServices;

namespace Dsa.Settings.Core;

/// <summary>Looks up a text in the user's language. The app reads its .resw resources; the
/// tests give the key back.</summary>
public interface ITextSource
{
    string Get(string key);
}

public abstract class ObservableObject : INotifyPropertyChanged
{
    public event PropertyChangedEventHandler? PropertyChanged;

    protected void Changed([CallerMemberName] string? name = null) =>
        PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(name));

    protected void ChangedAll() => PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(string.Empty));
}

public static class Format
{
    /// <summary>A size in KiB as MB below 1 GB and as GB above, in the user's number format.</summary>
    public static string Size(ulong kb, CultureInfo? culture = null)
    {
        culture ??= CultureInfo.CurrentCulture;
        double mb = kb / 1024.0;
        return mb >= 1024
            ? string.Format(culture, "{0:0.00} GB", mb / 1024.0)
            : string.Format(culture, "{0:0.0} MB", mb);
    }

    /// <summary>What went wrong, in the user's language, with what dsa said after it.</summary>
    public static string Problem(ITextSource text, Exception error)
    {
        if (error is DsaException dsa)
        {
            var key = dsa.Problem switch
            {
                Core.Problem.CliMissing => "Problem_CliMissing",
                Core.Problem.ServiceUnreachable => "Problem_ServiceUnreachable",
                Core.Problem.Unreadable => "Problem_Unreadable",
                _ => "Problem_Refused",
            };
            return $"{text.Get(key)} ({dsa.Message})";
        }
        return $"{text.Get("Problem_Refused")} ({error.Message})";
    }
}

/// <summary>The General page: the state of Android, starting and stopping it, and the last
/// error.</summary>
public sealed partial class GeneralViewModel : ObservableObject
{
    private readonly DsaService _service;
    private readonly ITextSource _text;
    private StatusInfo? _status;
    private bool _busy;
    private string? _error;

    public GeneralViewModel(DsaService service, ITextSource text)
    {
        _service = service;
        _text = text;
    }

    public SessionState State => _status?.State ?? SessionState.Unknown;
    public string StateText => _text.Get($"State_{State}");
    /// <summary>Why Android last stopped, as a short sentence in the user's language.</summary>
    public string LastReason => !HasLastReason
        ? ""
        : StopReasonText.KeyFor(_status!.LastReason!) is var key && key == StopReasonText.Virtualization
            ? StopReasonText.VirtualizationText(_text, _status.VirtualizationCauses)
            : _text.Get(key);
    public bool HasLastReason => !string.IsNullOrEmpty(_status?.LastReason);
    /// <summary>The service's own words for it, shown only when the user asks for the details.
    /// A stop on request has none worth showing.</summary>
    public string LastReasonDetail => HasLastReasonDetail ? _status!.LastReason! : "";
    public bool HasLastReasonDetail => HasLastReason && StopReasonText.KeyFor(_status!.LastReason!) != StopReasonText.Requested;
    public string Problem => _status?.Problem ?? "";
    public bool HasProblem => !string.IsNullOrEmpty(_status?.Problem);
    /// <summary>The service's news about updates, in the user's language.</summary>
    public string UpdateNotice => HasUpdateNotice ? UpdateNoticeText.Localize(_text, _status!.UpdateNotice!) : "";
    public bool HasUpdateNotice => !string.IsNullOrEmpty(_status?.UpdateNotice);
    public bool IsBusy => _busy;
    public bool CanStart => StartButton == StartButtonKind.Start;

    /// <summary>The status card's first button. The service decides it from the state; while
    /// this app starts or restarts Android, the button stays locked with the label of what it
    /// does, as the state passes through stopping and starting.</summary>
    public StartButtonKind StartButton => _action switch
    {
        StartButtonKind.Start => StartButtonKind.Starting,
        StartButtonKind.Restart => StartButtonKind.Restarting,
        _ when _busy => StartButtonKind.None,
        _ => _status?.StartButton ?? StartButtonKind.None,
    };
    /// <summary>Whether the first button reads [Restart] rather than [Start].</summary>
    public bool IsRestart => StartButton is StartButtonKind.Restart or StartButtonKind.Restarting;
    public string StartButtonText => _text.Get(IsRestart ? "RestartButton.Content" : "StartButton.Content");
    /// <summary>Whether pressing the first button does something now.</summary>
    public bool CanPressStart => StartButton is StartButtonKind.Start or StartButtonKind.Restart;
    /// <summary>Whether the first button is locked while a start, a restart or a stop runs, and
    /// progress shows.</summary>
    public bool StartInProgress => StartButton is StartButtonKind.Starting or StartButtonKind.Restarting
        or StartButtonKind.Stopping;
    /// <summary>Whether progress shows beside the state.</summary>
    public bool ShowsProgress => _busy || StartInProgress;
    /// <summary>Whether pressing it first asks, since a restart closes every app window.</summary>
    public bool StartConfirms => StartButton == StartButtonKind.Restart;
    public bool CanStop => !_busy && State is SessionState.Starting or SessionState.Stalled or SessionState.Active
        or SessionState.Dozing or SessionState.Frozen;
    public string Error => _error ?? "";
    public bool HasError => _error is not null;

    private async Task RunAsync(Func<Task<StatusInfo>> action)
    {
        _busy = true;
        _error = null;
        ChangedAll();
        try
        {
            _status = await action().ConfigureAwait(true);
            await UpdateFixPlanAsync().ConfigureAwait(true);
        }
        catch (Exception e)
        {
            _error = Format.Problem(_text, e);
        }
        finally
        {
            _busy = false;
            ChangedAll();
        }
    }

    public Task RefreshAsync() => RunAsync(_service.StatusAsync);

    /// <summary>Whether an update of DSA is under way. Meanwhile a poll asks a running service
    /// only: setup stops the service, and starting it again would run the old version under
    /// setup.</summary>
    public Func<bool>? Updating { get; set; }

    /// <summary>Shows what the watch of the status said (<see cref="StatusWatch"/>): the status
    /// at once, or that the service cannot be reached. Nothing is asked: the watch says each
    /// change. Does nothing while a start or a stop is under way, which shows its own
    /// answer.</summary>
    public async Task FollowAsync(StatusNews news)
    {
        if (_busy)
        {
            return;
        }
        switch (news.Kind)
        {
            case StatusNewsKind.Status when news.Status is { } status:
                _status = status;
                _error = null;
                await UpdateFixPlanAsync().ConfigureAwait(true);
                break;
            case StatusNewsKind.Unreachable:
                _error = Format.Problem(_text,
                    new DsaException(Dsa.Settings.Core.Problem.ServiceUnreachable, news.Reason ?? ""));
                break;
            default:
                return;
        }
        if (!_busy)
        {
            ChangedAll();
        }
    }

    /// <summary>Reads the state again without marking the page busy. Does nothing while a start
    /// or a stop is under way.</summary>
    public async Task PollAsync()
    {
        if (_busy)
        {
            return;
        }
        try
        {
            var status = Updating?.Invoke() == true
                ? await _service.RunningStatusAsync().ConfigureAwait(true)
                : await _service.StatusAsync().ConfigureAwait(true);
            if (_busy)
            {
                return;
            }
            _status = status;
            _error = null;
            await UpdateFixPlanAsync().ConfigureAwait(true);
        }
        catch (Exception e)
        {
            _error = Format.Problem(_text, e);
        }
        ChangedAll();
    }

    public Task StartAsync() => PressAsync(StartButtonKind.Start, _service.StartAsync);
    public Task StopAsync() => RunAsync(_service.StopAsync);

    /// <summary>Restarts Android, as <c>dsa android restart</c> does. The page asks the user
    /// first, since its app windows close.</summary>
    public Task RestartAsync() => PressAsync(StartButtonKind.Restart, _service.RestartAsync);

    /// <summary>What the first button does when pressed: start a stopped Android or restart a
    /// running one. Nothing while it is locked.</summary>
    public Task PressStartAsync() => StartButton switch
    {
        StartButtonKind.Start => StartAsync(),
        StartButtonKind.Restart => RestartAsync(),
        _ => Task.CompletedTask,
    };

    private StartButtonKind _action = StartButtonKind.None;

    private async Task PressAsync(StartButtonKind action, Func<Task<StatusInfo>> run)
    {
        _action = action;
        try
        {
            await RunAsync(run).ConfigureAwait(true);
        }
        finally
        {
            _action = StartButtonKind.None;
            ChangedAll();
        }
    }
}

/// <summary>One choice of render GPU: what the list shows and the value the setting keeps.</summary>
public sealed record GpuChoice(string Label, string Value);

/// <summary>The settings the Display, Updates, Advanced and About pages show and change.</summary>
public sealed partial class SettingsViewModel : ObservableObject
{
    private readonly DsaService _service;
    private readonly ITextSource _text;
    private SettingsInfo? _settings;
    private ArmTranslationInfo? _arm;
    private IReadOnlyList<GpuInfo> _gpus = Array.Empty<GpuInfo>();
    private string? _error;
    private bool _busy;
    private bool _administrator;

    public SettingsViewModel(DsaService service, ITextSource text)
    {
        _service = service;
        _text = text;
    }

    public SettingsInfo? Settings => _settings;
    public bool Loaded => _settings is not null;
    public bool IsBusy => _busy;
    public string Error => _error ?? "";
    public bool HasError => _error is not null;
    public bool Freeze => _settings?.Freeze ?? false;
    /// <summary>Whether web links apps in Android open go to Android apps instead of the
    /// default browser.</summary>
    public bool LinksInAndroid => _settings?.LinksInAndroid ?? false;
    /// <summary>Whether text copied on Windows can be pasted in Android, and the reverse.</summary>
    public bool Clipboard => _settings?.Clipboard ?? true;
    /// <summary>Whether the chosen Windows folders show in Android's shared storage.</summary>
    public bool FileSharing => _settings?.FileSharing ?? true;
    /// <summary>Whether the folder choices can be changed: only while sharing is on.</summary>
    public bool CanChooseFolders => CanChange && FileSharing;
    /// <summary>Whether <paramref name="folder"/> is shared while file sharing is on.</summary>
    public bool IsFolderShared(string folder) =>
        (_settings?.Folders ?? SettingsInfo.AllFolders).Contains(folder);
    public bool ShareDocuments => IsFolderShared("Documents");
    public bool ShareDownloads => IsFolderShared("Downloads");
    public bool SharePictures => IsFolderShared("Pictures");
    public bool ShareMusic => IsFolderShared("Music");
    public bool ShareVideos => IsFolderShared("Videos");
    public bool ShareDesktop => IsFolderShared("Desktop");
    /// <summary>Whether adb reaches Android through the loopback port.</summary>
    public bool DeveloperMode => _settings?.DeveloperMode ?? false;
    public int AdbPort => _settings?.AdbPort ?? SettingsInfo.DefaultAdbPort;
    /// <summary>The command that connects adb, shown while developer mode is on.</summary>
    public string AdbConnect => _settings?.AdbConnect ?? $"adb connect 127.0.0.1:{SettingsInfo.DefaultAdbPort}";
    /// <summary>Whether developer mode's port is attached to this PC's adb server by itself, so
    /// adb and Android Studio list Android without adb connect.</summary>
    public bool AdbAutoConnect => _settings?.AdbAutoConnect ?? true;
    /// <summary>Where auto-connect stands, as the service last reported it.</summary>
    public AdbAutoConnectState AdbAutoConnectState => _settings?.AdbAutoConnectState ?? AdbAutoConnectState.Off;
    /// <summary>Where auto-connect stands, in the user's language.</summary>
    public string AdbAutoConnectStateText => _text.Get($"AdbAutoConnect_{AdbAutoConnectState}");
    /// <summary>Whether Android uses an installed ARM translation package from its next
    /// start.</summary>
    public bool ArmTranslation => _settings?.ArmTranslation ?? true;
    /// <summary>Whether apps built only for 64-bit ARM can be installed and run.</summary>
    public bool ArmSupported => _arm?.Supported ?? false;
    public bool HasArmPackage => _arm?.Package is not null;
    public bool CanRemoveArmTranslation => CanChange && HasArmPackage;
    /// <summary>Whether the image carries a default translator. Only an x86_64 image does; an
    /// arm64 one runs ARM apps itself.</summary>
    public bool HasArmDefault => _arm?.Default is not null;
    /// <summary>The remove card shows only where there is no default translator: where there
    /// is one, removing the package is going back to it, which its own card does.</summary>
    public bool ShowsArmRemove => !HasArmDefault;
    /// <summary>Whether the default translator can be chosen again: a package is installed in
    /// its place.</summary>
    public bool CanUseDefaultArmTranslator => CanChange && HasArmDefault && HasArmPackage;
    /// <summary>What the default translator is, and what going back to it does.</summary>
    public string ArmDefaultDescription => _arm?.Default is { } d
        ? string.Format(System.Globalization.CultureInfo.CurrentCulture, _text.Get("Arm_DefaultDescription"),
            d.Name, d.Version, d.License.Length > 0 ? d.License : _text.Get("Arm_NoLicense"))
        : "";
    public bool ArmRestartNeeded => _arm?.RestartNeeded ?? false;
    /// <summary>One line on whether ARM apps run, and with what.</summary>
    public string ArmStatus
    {
        get
        {
            var culture = System.Globalization.CultureInfo.CurrentCulture;
            if (_arm?.Translator is { } translator)
            {
                var license = translator.License.Length > 0 ? translator.License : _text.Get("Arm_NoLicense");
                var template = translator.Source == ArmSource.Default
                    ? _text.Get("Arm_SupportedDefault")
                    : _text.Get("Arm_Supported");
                return string.Format(culture, template, translator.Name, translator.Version, license);
            }
            if (_arm is { Enabled: false, Package: { } package })
            {
                return string.Format(culture, _text.Get("Arm_TurnedOff"), package.Name, package.Version);
            }
            if (_arm is { Enabled: false, Default: { } builtIn })
            {
                return string.Format(culture, _text.Get("Arm_DefaultTurnedOff"), builtIn.Name, builtIn.Version);
            }
            return _text.Get("Arm_NotSupported");
        }
    }
    /// <summary>The ABIs the running Android installs apps for, or that it is not running.</summary>
    public string ArmAbis => _arm?.Android is { } android
        ? string.Format(System.Globalization.CultureInfo.CurrentCulture, _text.Get("Arm_Abis"),
            android.Abilist.Length > 0 ? android.Abilist : "?")
        : _text.Get("Arm_NotRunning");
    public bool ProgramUpdates => _settings?.ProgramUpdates ?? false;
    public bool ImageUpdates => _settings?.ImageUpdates ?? false;
    public bool ProgramUpdatesAvailable => _settings?.ProgramUpdatesAvailable ?? false;
    /// <summary>Whether DSA takes pre-releases as well as stable releases: the pre-release
    /// channel. The machine's; it starts from the installer that was used.</summary>
    public bool PrereleaseUpdates => _settings?.PrereleaseUpdates ?? false;
    /// <summary>Whether this installation follows a release channel at all.</summary>
    public bool UpdateChannelAvailable => _settings?.UpdateChannelAvailable ?? false;
    public bool ImageUpdatesAvailable => _settings?.ImageUpdatesAvailable ?? false;
    /// <summary>Whether the app runs as an administrator (an elevated process). The update
    /// settings apply to every user, so the service lets only an administrator change
    /// them.</summary>
    public bool IsAdministrator
    {
        get => _administrator;
        set
        {
            _administrator = value;
            ChangedAll();
        }
    }

    public bool CanChangeProgramUpdates => Loaded && !_busy && ProgramUpdatesAvailable && _administrator;
    public bool CanChangeImageUpdates => Loaded && !_busy && ImageUpdatesAvailable && _administrator;
    public bool CanChangePrereleaseUpdates => Loaded && !_busy && UpdateChannelAvailable && _administrator;
    public bool PrereleaseUpdatesNeedAdministrator => Loaded && !_busy && UpdateChannelAvailable && !_administrator;
    /// <summary>Whether a switch can be changed only by running dsa as an administrator.</summary>
    public bool ProgramUpdatesNeedAdministrator => Loaded && !_busy && ProgramUpdatesAvailable && !_administrator;
    public bool ImageUpdatesNeedAdministrator => Loaded && !_busy && ImageUpdatesAvailable && !_administrator;
    public bool NeedsAdministrator =>
        Loaded && !_administrator && (ProgramUpdatesAvailable || ImageUpdatesAvailable || UpdateChannelAvailable);
    /// <summary>Whether the newest version can be installed now; any user may ask.</summary>
    public bool CanUpdateNow => Loaded && !_busy && ProgramUpdatesAvailable;
    public bool CanChange => Loaded && !_busy;
    public string ServiceVersion => _settings?.Version ?? "";
    public string AndroidVersion => _settings?.AndroidVersion ?? "";
    public bool HasAndroidVersion => !string.IsNullOrEmpty(_settings?.AndroidVersion);
    public string LogDir => _settings?.LogDir ?? "";
    public bool HasLogDir => !string.IsNullOrEmpty(_settings?.LogDir);
    public string RenderGpu => _settings?.RenderGpu ?? "display";

    /// <summary>The GPU that drives the primary monitor, when it is known.</summary>
    public string DisplayGpuName => _gpus.FirstOrDefault(g => g.PrimaryDisplay)?.Name ?? "";

    /// <summary>The three kinds, then each GPU of this machine by name.</summary>
    public IReadOnlyList<GpuChoice> GpuChoices
    {
        get
        {
            var choices = new List<GpuChoice>
            {
                new(_text.Get("Gpu_Display"), "display"),
                new(_text.Get("Gpu_Integrated"), "integrated"),
                new(_text.Get("Gpu_Discrete"), "discrete"),
            };
            foreach (var gpu in _gpus)
            {
                if (!choices.Any(c => c.Value == gpu.Name))
                {
                    choices.Add(new GpuChoice(gpu.Name, gpu.Name));
                }
            }
            // A name chosen before that matches no GPU found now still shows as chosen.
            if (!choices.Any(c => string.Equals(c.Value, RenderGpu, StringComparison.OrdinalIgnoreCase)))
            {
                choices.Add(new GpuChoice(RenderGpu, RenderGpu));
            }
            return choices;
        }
    }

    public int SelectedGpuIndex
    {
        get
        {
            var choices = GpuChoices;
            for (var i = 0; i < choices.Count; i++)
            {
                if (string.Equals(choices[i].Value, RenderGpu, StringComparison.OrdinalIgnoreCase))
                {
                    return i;
                }
            }
            return 0;
        }
    }

    private async Task ChangeAsync(Func<Task<SettingsInfo>> change)
    {
        _busy = true;
        _error = null;
        ChangedAll();
        try
        {
            _settings = await change().ConfigureAwait(true);
            NoteRootElevation(_settings);
        }
        catch (Exception e)
        {
            // The values stay as the service last reported them, so a switch moves back.
            _error = Format.Problem(_text, e);
        }
        finally
        {
            _busy = false;
            ChangedAll();
        }
    }

    /// <summary>Reads where ARM translation stands. A service that cannot say leaves the
    /// section saying ARM apps are not supported.</summary>
    private async Task LoadArmTranslationAsync()
    {
        try
        {
            _arm = await _service.ArmTranslationAsync().ConfigureAwait(true);
        }
        catch (DsaException)
        {
            _arm = null;
        }
        ChangedAll();
    }

    public async Task SetArmTranslationAsync(bool on)
    {
        if (on == ArmTranslation && Loaded)
        {
            return;
        }
        await ChangeAsync(() => _service.SetArmTranslationAsync(on)).ConfigureAwait(true);
        await LoadArmTranslationAsync().ConfigureAwait(true);
    }

    /// <summary>Goes back to the image's default translator: the package installed in its
    /// place is removed, from the next start of Android.</summary>
    public async Task UseDefaultArmTranslatorAsync()
    {
        _busy = true;
        _error = null;
        ChangedAll();
        try
        {
            _arm = await _service.UseDefaultArmTranslatorAsync().ConfigureAwait(true);
        }
        catch (Exception e)
        {
            _error = Format.Problem(_text, e);
        }
        finally
        {
            _busy = false;
            ChangedAll();
        }
    }

    public async Task RemoveArmTranslationAsync()
    {
        _busy = true;
        _error = null;
        ChangedAll();
        try
        {
            _arm = await _service.RemoveArmTranslationAsync().ConfigureAwait(true);
        }
        catch (Exception e)
        {
            _error = Format.Problem(_text, e);
        }
        finally
        {
            _busy = false;
            ChangedAll();
        }
    }

    public async Task LoadAsync()
    {
        await ChangeAsync(_service.SettingsAsync).ConfigureAwait(true);
        await LoadArmTranslationAsync().ConfigureAwait(true);
        await LoadGappsAsync().ConfigureAwait(true);
        await LoadStoresAsync().ConfigureAwait(true);
        await LoadWidevineAsync().ConfigureAwait(true);
        await LoadBackupAsync().ConfigureAwait(true);
        try
        {
            _gpus = await _service.GpusAsync().ConfigureAwait(true);
        }
        catch (DsaException)
        {
            // The list only helps to choose; the kinds still work without it.
            _gpus = Array.Empty<GpuInfo>();
        }
        ChangedAll();
    }

    public Task SetRenderGpuAsync(string value)
    {
        if (string.Equals(value, RenderGpu, StringComparison.OrdinalIgnoreCase) && Loaded)
        {
            return Task.CompletedTask;
        }
        return ChangeAsync(() => _service.SetRenderGpuAsync(value));
    }

    public Task SetFreezeAsync(bool on) =>
        on == Freeze && Loaded ? Task.CompletedTask : ChangeAsync(() => _service.SetFreezeAsync(on));

    public Task SetLinksInAndroidAsync(bool on) =>
        on == LinksInAndroid && Loaded ? Task.CompletedTask : ChangeAsync(() => _service.SetLinksInAndroidAsync(on));

    public Task SetClipboardAsync(bool on) =>
        on == Clipboard && Loaded ? Task.CompletedTask : ChangeAsync(() => _service.SetClipboardAsync(on));

    public Task SetFileSharingAsync(bool on) =>
        on == FileSharing && Loaded ? Task.CompletedTask : ChangeAsync(() => _service.SetFileSharingAsync(on));

    /// <summary>Shares <paramref name="folder"/> or stops sharing it, keeping the other
    /// choices. A folder that cannot be shared changes nothing.</summary>
    public Task SetFolderSharedAsync(string folder, bool shared)
    {
        if (!SettingsInfo.AllFolders.Contains(folder) || (shared == IsFolderShared(folder) && Loaded))
        {
            ChangedAll();
            return Task.CompletedTask;
        }
        var wanted = SettingsInfo.AllFolders
            .Where(name => name == folder ? shared : IsFolderShared(name))
            .ToList();
        return ChangeAsync(() => _service.SetSharedFoldersAsync(wanted));
    }

    /// <summary>Opens Android's shared storage in Explorer. A failure shows as the page's
    /// error.</summary>
    public async Task OpenAndroidFilesAsync()
    {
        _error = null;
        ChangedAll();
        try
        {
            await _service.OpenAndroidFilesAsync().ConfigureAwait(true);
        }
        catch (Exception e)
        {
            _error = Format.Problem(_text, e);
        }
        ChangedAll();
    }

    public Task SetDeveloperModeAsync(bool on) =>
        (on == DeveloperMode && Loaded) || DeveloperModeManaged
            ? Task.CompletedTask
            : ChangeAsync(() => _service.SetDeveloperModeAsync(on));

    public Task SetAdbAutoConnectAsync(bool on) =>
        on == AdbAutoConnect && Loaded ? Task.CompletedTask : ChangeAsync(() => _service.SetAdbAutoConnectAsync(on));

    /// <summary>Reads where auto-connect stands again, when the watch of the status says the
    /// settings changed (auto-connect moving is one such change) while developer mode is on.
    /// Only the state is taken, so a value being typed is kept.</summary>
    public async Task PollAdbAutoConnectAsync()
    {
        if (_busy || _settings is not { DeveloperMode: true })
        {
            return;
        }
        try
        {
            var now = await _service.SettingsAsync().ConfigureAwait(true);
            if (_busy || _settings is null || now.AdbAutoConnectState == _settings.AdbAutoConnectState)
            {
                return;
            }
            _settings = _settings with { AdbAutoConnectState = now.AdbAutoConnectState };
            Changed(nameof(AdbAutoConnectState));
            Changed(nameof(AdbAutoConnectStateText));
        }
        catch (Exception)
        {
            // The state stays as last read; the next tick asks again.
        }
    }

    /// <summary>Picks the loopback port adb connects to. Text that is not a port from 1 to
    /// 65535 changes nothing.</summary>
    public Task SetAdbPortAsync(string text)
    {
        if (!int.TryParse(text.Trim(), System.Globalization.NumberStyles.None,
                System.Globalization.CultureInfo.InvariantCulture, out var port) || port is < 1 or > 65535)
        {
            ChangedAll();
            return Task.CompletedTask;
        }
        return port == AdbPort && Loaded ? Task.CompletedTask : ChangeAsync(() => _service.SetAdbPortAsync(port));
    }

    public Task SetProgramUpdatesAsync(bool on) =>
        on == ProgramUpdates && Loaded ? Task.CompletedTask : ChangeAsync(() => _service.SetProgramUpdatesAsync(on));

    public Task SetImageUpdatesAsync(bool on) =>
        on == ImageUpdates && Loaded ? Task.CompletedTask : ChangeAsync(() => _service.SetImageUpdatesAsync(on));

    public Task SetPrereleaseUpdatesAsync(bool on) =>
        on == PrereleaseUpdates && Loaded ? Task.CompletedTask : ChangeAsync(() => _service.SetPrereleaseUpdatesAsync(on));
}

/// <summary>How the install bar looks.</summary>
public enum InstallSeverity
{
    Informational,
    Success,
    Error,
}

/// <summary>APK files and split-APK bundles dropped on the window: each is installed in Android
/// in turn, and the bar at the top of the window says how it went.</summary>
public sealed class InstallViewModel : ObservableObject
{
    private readonly DsaService _service;
    private readonly ITextSource _text;
    private bool _busy;
    private bool _open;
    private InstallSeverity _severity;
    private string _title = "";
    private string _message = "";

    public InstallViewModel(DsaService service, ITextSource text)
    {
        _service = service;
        _text = text;
    }

    public bool IsBusy => _busy;
    /// <summary>Whether the bar shows; its close button sets it to false.</summary>
    public bool IsOpen
    {
        get => _open;
        set
        {
            _open = value;
            Changed();
        }
    }
    public InstallSeverity Severity => _severity;
    public string Title => _title;
    public string Message => _message;

    /// <summary>The extensions of what goes to the APK Installer: APKs, the split-APK bundles
    /// it installs, and App Bundles, for which it says why it does not.</summary>
    public static readonly string[] InstallExtensions = { ".apk", ".xapk", ".apks", ".apkm", ".aab" };

    /// <summary>Whether <paramref name="path"/> names an APK file or a bundle of APKs.</summary>
    public static bool IsApk(string path) =>
        InstallExtensions.Any(extension => path.EndsWith(extension, StringComparison.OrdinalIgnoreCase));

    /// <summary>Whether a drop of <paramref name="paths"/> would install anything, so the
    /// window shows a drop is welcome.</summary>
    public bool Accepts(IEnumerable<string>? paths) => !_busy && paths is not null && paths.Any(IsApk);

    private void Show(InstallSeverity severity, string title, string message)
    {
        _severity = severity;
        _title = title;
        _message = message;
        _open = true;
        ChangedAll();
    }

    /// <summary>Installs every APK of <paramref name="paths"/>, one after the other, and says
    /// how each went. Files that are not APKs are named and left alone.</summary>
    public async Task DropAsync(IReadOnlyList<string> paths)
    {
        if (_busy)
        {
            return;
        }
        var apks = paths.Where(IsApk).ToList();
        var others = paths.Where(p => !IsApk(p)).Select(p => Path.GetFileName(p)).ToList();
        if (apks.Count == 0)
        {
            Show(InstallSeverity.Error, _text.Get("Install_FailedTitle"),
                string.Format(CultureInfo.CurrentCulture, _text.Get("Install_NotApk"), string.Join(", ", others)));
            return;
        }
        _busy = true;
        var lines = new List<string>();
        var failed = false;
        try
        {
            foreach (var path in apks)
            {
                var name = Path.GetFileName(path);
                Show(InstallSeverity.Informational, _text.Get("Install_BusyTitle"),
                    string.Format(CultureInfo.CurrentCulture, _text.Get("Install_Busy"), name));
                try
                {
                    var report = await _service.InstallAsync(path).ConfigureAwait(true);
                    if (report.Installed)
                    {
                        lines.Add(string.Format(CultureInfo.CurrentCulture, _text.Get("Install_Installed"),
                            name, report.Package ?? ""));
                    }
                    else
                    {
                        failed = true;
                        lines.Add(string.Format(CultureInfo.CurrentCulture, _text.Get("Install_Refused"),
                            name, _text.Get($"Install_Reason_{report.Status}"), report.Detail));
                    }
                }
                catch (Exception e)
                {
                    failed = true;
                    lines.Add(string.Format(CultureInfo.CurrentCulture, _text.Get("Install_NotSent"),
                        name, Format.Problem(_text, e)));
                }
            }
            if (others.Count > 0)
            {
                lines.Add(string.Format(CultureInfo.CurrentCulture, _text.Get("Install_NotApk"), string.Join(", ", others)));
            }
        }
        finally
        {
            _busy = false;
        }
        Show(failed ? InstallSeverity.Error : InstallSeverity.Success,
            _text.Get(failed ? "Install_FailedTitle" : "Install_DoneTitle"),
            string.Join("\n", lines));
    }
}

/// <summary>One line of the memory page: what it is, a detail, and its size.</summary>
public sealed record MemoryRow(string Label, string Detail, string Size);

/// <summary>The Memory page: the host processes that run Android, and Android's own
/// breakdown.</summary>
public sealed partial class MemoryViewModel : ObservableObject
{
    private readonly DsaService _service;
    private readonly ITextSource _text;
    private MemoryReport? _report;
    private string? _error;

    public MemoryViewModel(DsaService service, ITextSource text)
    {
        _service = service;
        _text = text;
    }

    public MemoryReport? Report => _report;
    public string Error => _error ?? "";
    public bool HasError => _error is not null;
    /// <summary>The page's total: the processes it shows as rows, each as its row shows it
    /// (its working set without the pages of the disk files the VM maps directly, which Windows
    /// drops without writing anything). dsa adds it up from the same processes.</summary>
    public string HostTotal => Format.Size(_report?.PageTotalKb ?? 0);

    /// <summary>Whether a process of the user's Android runs: the service, which runs for the
    /// whole PC, does not count.</summary>
    public bool HostRunning => _report is { } report && report.Host.Any(p => p.Role != HostRole.Service);
    /// <summary>Whether the report says no host process of the user's Android runs.</summary>
    public bool HostNotRunning => _report is not null && !HostRunning;
    public bool GuestReported => _report?.Guest is not null;
    public bool GuestNotReported => !GuestReported;
    public string GuestTotal => _report?.Guest is { } guest ? Format.Size(guest.TotalKb) : "";
    public string GuestAvailable => _report?.Guest is { } guest ? Format.Size(guest.AvailableKb) : "";

    /// <summary>How full the guest's memory is, from 0 to 100.</summary>
    public double GuestUsedPercent => _report?.Guest is { TotalKb: > 0 } guest
        ? 100.0 * (guest.TotalKb - Math.Min(guest.AvailableKb, guest.TotalKb)) / guest.TotalKb
        : 0;

    public string GuestAge => _report?.Guest is { } guest
        ? string.Format(CultureInfo.CurrentCulture, _text.Get("Memory_ReportAge"), guest.AgeSeconds)
        : "";

    /// <summary>A row for every process the report puts on the page, so the rows add up to
    /// <see cref="HostTotal"/>. A role this app does not know still gets its row, under a general
    /// label.</summary>
    private IReadOnlyList<MemoryRow> BuildHostRows() => (_report?.Host ?? Array.Empty<HostProcess>())
        .Select(p => new MemoryRow(
            p.Role is { } role ? _text.Get($"Role_{role}") : _text.Get("Role_Other"),
            string.Format(CultureInfo.CurrentCulture,
                _text.Get(p.Role == HostRole.Service ? "Memory_ServiceDetail" : "Memory_ProcessDetail"),
                p.Pid, Format.Size(p.PrivateKb)),
            Format.Size(p.OwnKb)))
        .ToList();

    /// <summary>Android's breakdown: the apps and the system, the caches, the kernel's
    /// reclaimable caches, shared memory and compressed swap, then the largest processes.</summary>
    private IReadOnlyList<MemoryRow> BuildGuestRows()
    {
        if (_report?.Guest is not { } guest)
        {
            return Array.Empty<MemoryRow>();
        }
        // What the processes cost: in memory, plus their compressed share of zram. A service
        // that does not say counts their PSS as in memory.
        var apps = guest.Apps ?? new MemoryShare(guest.TotalPssKb, 0);
        var rows = new List<MemoryRow>
        {
            new(_text.Get("Memory_Apps"), ShareDetail(apps), Format.Size(apps.TotalKb)),
            new(_text.Get("Memory_Cache"), _text.Get("Memory_CacheDetail"), Format.Size(guest.CachedKb + guest.BuffersKb)),
            new(_text.Get("Memory_Kernel"), _text.Get("Memory_KernelDetail"), Format.Size(guest.SlabReclaimableKb)),
            new(_text.Get("Memory_Shared"), _text.Get("Memory_SharedDetail"), Format.Size(guest.ShmemKb)),
            new(_text.Get("Memory_Zram"),
                string.Format(CultureInfo.CurrentCulture, _text.Get("Memory_ZramDetail"), Format.Size(guest.ZramOriginalKb)),
                Format.Size(guest.ZramUsedKb)),
            new(_text.Get("Memory_Free"), _text.Get("Memory_FreeDetail"), Format.Size(guest.FreeKb)),
        };
        // Google Play services, which the user chose to install, on a line of its own, so
        // what it costs is not taken for what Android and DSA cost.
        if (guest.GooglePlay is { } play)
        {
            rows.Insert(1, new(_text.Get("Memory_GooglePlay"),
                string.Format(CultureInfo.CurrentCulture, _text.Get("Memory_GooglePlayDetail"),
                    play.Processes, ShareDetail(play.Cost)),
                Format.Size(play.Cost.TotalKb)));
        }
        return rows;
    }

    /// <summary>"N in memory, M compressed", with the compressed part unknown when zram could
    /// not measure it.</summary>
    private string ShareDetail(MemoryShare share) =>
        string.Format(CultureInfo.CurrentCulture, _text.Get("Memory_AppsDetail"),
            Format.Size(share.ResidentKb),
            share.CompressedKb is { } compressed ? Format.Size(compressed) : _text.Get("Memory_Unknown"));

    private IReadOnlyList<MemoryRow> BuildGuestProcessRows() => (_report?.Guest?.TopProcesses ?? Array.Empty<GuestProcess>())
        .Select(p => new MemoryRow(
            p.Name,
            string.Format(CultureInfo.CurrentCulture,
                _text.Get(p.GooglePlay ? "Memory_GuestProcessGooglePlay" : "Memory_GuestProcessDetail"), p.Pid),
            Format.Size(p.Cost?.TotalKb ?? p.PssKb)))
        .ToList();

    /// <summary>The page's lists. Each stays the same list for the page's life, and a refresh
    /// changes its rows in place, so the window keeps the rows' controls.</summary>
    public LiveRows HostRows { get; } = new();

    public LiveRows GuestRows { get; } = new();

    public LiveRows KernelRows { get; } = new();

    public LiveRows GuestProcessRows { get; } = new();

    private readonly SingleFlight _refresh = new();

    /// <summary>Asks for a new report, for the page's Refresh button. A refresh asked for while
    /// one runs joins the one that runs.</summary>
    public Task RefreshAsync() => _refresh.RunAsync(RefreshOnceAsync);

    /// <summary>Shows each report <c>dsa memory --watch</c> says through
    /// <paramref name="stream"/> until <paramref name="cancel"/> ends it, calling
    /// <paramref name="shown"/> after each (<see cref="MemoryWatch"/>). The page runs it while it
    /// is seen.</summary>
    public Task FollowAsync(ILogStream stream, Action shown, CancellationToken cancel) =>
        MemoryWatch.FollowAsync(stream, news =>
        {
            switch (news.Kind)
            {
                case MemoryNewsKind.Memory:
                    _report = news.Report;
                    _error = null;
                    break;
                case MemoryNewsKind.Error:
                    _error = Format.Problem(_text,
                        new DsaException(Problem.Refused, news.Reason ?? ""));
                    break;
                default:
                    _error = Format.Problem(_text,
                        new DsaException(Problem.ServiceUnreachable, news.Reason ?? ""));
                    break;
            }
            UpdateRows();
            ChangedAll();
            shown();
        }, cancel);

    /// <summary>Lets go of the report and its rows, for a page that is left: the page asks for
    /// a new report each time it is shown. A refresh in progress keeps what it brings.</summary>
    public void Release()
    {
        if (_refresh.Running)
        {
            return;
        }
        _report = null;
        _error = null;
        UpdateRows();
        ChangedAll();
    }

    private void UpdateRows()
    {
        HostRows.Update(BuildHostRows());
        GuestRows.Update(BuildGuestRows());
        KernelRows.Update(BuildKernelRows());
        GuestProcessRows.Update(BuildGuestProcessRows());
    }

    private async Task RefreshOnceAsync()
    {
        try
        {
            _report = await _service.MemoryAsync().ConfigureAwait(true);
            _error = null;
        }
        catch (Exception e)
        {
            _error = Format.Problem(_text, e);
        }
        UpdateRows();
        ChangedAll();
    }
}
