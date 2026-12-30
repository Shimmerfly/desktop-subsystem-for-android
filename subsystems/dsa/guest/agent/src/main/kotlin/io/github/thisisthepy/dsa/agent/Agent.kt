package io.github.thisisthepy.dsa.agent

import com.google.protobuf.InvalidProtocolBufferException
import io.github.thisisthepy.dsa.agent.accessibility.AccessibilityExport
import io.github.thisisthepy.dsa.agent.accessibility.AccessibilitySource
import io.github.thisisthepy.dsa.agent.audio.AppAudio
import io.github.thisisthepy.dsa.agent.audio.AppAudioPort
import io.github.thisisthepy.dsa.agent.audio.AppVolumeStore
import io.github.thisisthepy.dsa.agent.channel.ChannelClient
import io.github.thisisthepy.dsa.agent.channel.ChannelLocator
import io.github.thisisthepy.dsa.agent.clipboard.ClipboardSync
import io.github.thisisthepy.dsa.agent.clipboard.GuestClipboard
import io.github.thisisthepy.dsa.agent.diagnostics.CrashRecordSource
import io.github.thisisthepy.dsa.agent.diagnostics.DiagnosticsCollector
import io.github.thisisthepy.dsa.agent.diagnostics.DiagnosticsSource
import io.github.thisisthepy.dsa.agent.diagnostics.NativeLibraryCrashes
import io.github.thisisthepy.dsa.agent.gapps.ComponentStates
import io.github.thisisthepy.dsa.agent.gapps.DesktopPlayServices
import io.github.thisisthepy.dsa.agent.input.EditorConnection
import io.github.thisisthepy.dsa.agent.install.ApkInstaller
import io.github.thisisthepy.dsa.agent.install.AppReinstaller
import io.github.thisisthepy.dsa.agent.install.AppUninstaller
import io.github.thisisthepy.dsa.agent.install.PackageReinstallerPort
import io.github.thisisthepy.dsa.agent.install.PackageUninstallerPort
import io.github.thisisthepy.dsa.agent.install.GoogleDeviceIdPort
import io.github.thisisthepy.dsa.agent.install.GoogleDeviceIds
import io.github.thisisthepy.dsa.agent.install.PackageInfoPort
import io.github.thisisthepy.dsa.agent.install.PackageInstallerPort
import io.github.thisisthepy.dsa.agent.install.PackageQueries
import io.github.thisisthepy.dsa.agent.input.InputInjector
import io.github.thisisthepy.dsa.agent.input.InputMethodSetup
import io.github.thisisthepy.dsa.agent.input.KeyInput
import io.github.thisisthepy.dsa.agent.input.PointerInput
import io.github.thisisthepy.dsa.agent.input.PointerQueue
import io.github.thisisthepy.dsa.agent.input.TextInput
import io.github.thisisthepy.dsa.agent.input.TextKeys
import io.github.thisisthepy.dsa.agent.input.TouchSounds
import io.github.thisisthepy.dsa.agent.input.UnhandledKeys
import io.github.thisisthepy.dsa.agent.files.DragCatcher
import io.github.thisisthepy.dsa.agent.files.DragOut
import io.github.thisisthepy.dsa.agent.files.GuestDrag
import io.github.thisisthepy.dsa.agent.geocode.GeocodeAnswer
import io.github.thisisthepy.dsa.agent.geocode.GeocodeLookup
import io.github.thisisthepy.dsa.agent.geocode.HostGeocoder
import io.github.thisisthepy.dsa.agent.bluetooth.BluetoothPort
import io.github.thisisthepy.dsa.agent.bluetooth.BluetoothUse
import io.github.thisisthepy.dsa.agent.location.NetworkLocation
import io.github.thisisthepy.dsa.agent.location.NetworkLocationSink
import io.github.thisisthepy.dsa.agent.files.FileOpener
import io.github.thisisthepy.dsa.agent.files.FileReceiver
import io.github.thisisthepy.dsa.agent.files.MediaScan
import io.github.thisisthepy.dsa.agent.files.SharedFolders
import io.github.thisisthepy.dsa.agent.files.TransferStore
import io.github.thisisthepy.dsa.agent.language.HostLanguage
import io.github.thisisthepy.dsa.agent.language.LanguageServicesSetup
import io.github.thisisthepy.dsa.agent.links.BrowserRole
import io.github.thisisthepy.dsa.agent.links.GuestBrowser
import io.github.thisisthepy.dsa.agent.links.Links
import io.github.thisisthepy.dsa.agent.power.DevicePower
import io.github.thisisthepy.dsa.agent.power.Lifecycle
import io.github.thisisthepy.dsa.agent.memory.AppProcesses
import io.github.thisisthepy.dsa.agent.memory.BackgroundProcesses
import io.github.thisisthepy.dsa.agent.memory.AppMemoryPort
import io.github.thisisthepy.dsa.agent.memory.CachedProcesses
import io.github.thisisthepy.dsa.agent.memory.HiddenApps
import io.github.thisisthepy.dsa.agent.memory.SpeedUndo
import io.github.thisisthepy.dsa.agent.memory.SpeedUndoPort
import io.github.thisisthepy.dsa.agent.memory.ClosedApps
import io.github.thisisthepy.dsa.agent.memory.MemoryReporter
import io.github.thisisthepy.dsa.agent.memory.MemorySource
import io.github.thisisthepy.dsa.agent.network.NetworkSetup
import io.github.thisisthepy.dsa.agent.network.PrivateDnsPort
import io.github.thisisthepy.dsa.agent.background.AppStopper
import io.github.thisisthepy.dsa.agent.background.BackgroundApps
import io.github.thisisthepy.dsa.agent.background.MediaSource
import io.github.thisisthepy.dsa.agent.notifications.NotificationForwarder
import io.github.thisisthepy.dsa.agent.notifications.NotificationSource
import io.github.thisisthepy.dsa.agent.print.HostPrinter
import io.github.thisisthepy.dsa.agent.print.AppPrintDocument
import io.github.thisisthepy.dsa.agent.requests.HostRequests
import io.github.thisisthepy.dsa.agent.requests.RequestResult
import io.github.thisisthepy.dsa.agent.requests.TaskActions
import io.github.thisisthepy.dsa.agent.settings.AdbSettingPort
import io.github.thisisthepy.dsa.agent.settings.DeveloperModeSync
import io.github.thisisthepy.dsa.agent.settings.DeviceNamePort
import io.github.thisisthepy.dsa.agent.settings.DeviceNameSync
import io.github.thisisthepy.dsa.agent.settings.SystemSettingsPort
import io.github.thisisthepy.dsa.agent.settings.SystemSettingsSync
import io.github.thisisthepy.dsa.agent.storage.AppData
import io.github.thisisthepy.dsa.agent.storage.DataCheck
import io.github.thisisthepy.dsa.agent.tasks.AppDetails
import io.github.thisisthepy.dsa.agent.tasks.AppInfoSource
import io.github.thisisthepy.dsa.agent.tasks.AppList
import io.github.thisisthepy.dsa.agent.tasks.BackStacks
import io.github.thisisthepy.dsa.agent.tasks.FullScreenHolds
import io.github.thisisthepy.dsa.agent.tasks.ReturnSizes
import io.github.thisisthepy.dsa.agent.tasks.WindowingChange
import io.github.thisisthepy.dsa.agent.tasks.InstalledAppReporter
import io.github.thisisthepy.dsa.agent.tasks.LauncherApps
import io.github.thisisthepy.dsa.agent.tasks.LauncherShortcut
import io.github.thisisthepy.dsa.agent.tasks.PinRequest
import io.github.thisisthepy.dsa.agent.tasks.PinRequests
import io.github.thisisthepy.dsa.agent.tasks.ShortcutReporter
import io.github.thisisthepy.dsa.agent.tasks.ShortcutSource
import io.github.thisisthepy.dsa.agent.tasks.TaskBounds
import io.github.thisisthepy.dsa.agent.tasks.TaskReporter
import io.github.thisisthepy.dsa.agent.tasks.TaskSource
import io.github.thisisthepy.dsa.agent.tasks.restartedByFontScale
import io.github.thisisthepy.dsa.agent.trace.FrameStatsTrace
import io.github.thisisthepy.dsa.agent.trace.InputTrace
import io.github.thisisthepy.dsa.agent.trace.ResizeTrace
import io.github.thisisthepy.dsa.agent.widgets.WidgetManager
import io.github.thisisthepy.dsa.agent.widgets.WidgetPlatform
import io.github.thisisthepy.dsa.agent.widgets.WidgetStore
import io.github.thisisthepy.dsa.agent.windowing.ForcedDensity
import io.github.thisisthepy.dsa.agent.windowing.FrameworkReturnSizes
import io.github.thisisthepy.dsa.agent.windowing.FrameworkTurnSizes
import io.github.thisisthepy.dsa.agent.windowing.KeepFocus
import io.github.thisisthepy.dsa.agent.windowing.FreeformSetup
import io.github.thisisthepy.dsa.agent.windowing.GestureExclusion
import io.github.thisisthepy.dsa.agent.windowing.BelowTitleBar
import io.github.thisisthepy.dsa.agent.windowing.TitleBarContract
import io.github.thisisthepy.dsa.agent.windowing.CaptionInsets
import io.github.thisisthepy.dsa.agent.windowing.CaptionBands
import io.github.thisisthepy.dsa.agent.windowing.Size
import io.github.thisisthepy.dsa.agent.windowing.TaskArranger
import io.github.thisisthepy.dsa.agent.windowing.WindowingControl
import io.github.thisisthepy.dsa.agent.backup.BackupManagerPort
import io.github.thisisthepy.dsa.agent.backup.BackupRuns
import io.github.thisisthepy.dsa.agent.backup.HostBackup
import io.github.thisisthepy.dsa.agent.channel.AnyThreadSend
import io.github.thisisthepy.dsa.agent.channel.HostCalls
import io.github.thisisthepy.dsa.agent.passkeys.HostPasskeys
import io.github.thisisthepy.dsa.control.v1.AgentConnected
import io.github.thisisthepy.dsa.control.v1.Envelope
import io.github.thisisthepy.dsa.control.v1.KeyAction
import io.github.thisisthepy.dsa.control.v1.PointerAction

/**
 * The agent: makes the display freeform, keeps app tasks from overlapping on it, reports
 * them to the host over the control daemon, and acts on the host's requests: launching an
 * app, ending a task, and giving a task the size and density of its host window.
 *
 * Everything but pointer input runs on the scheduler's one thread. Task changes are
 * coalesced: however many arrive before the agent gets to them, it reads the tasks once.
 * Pointer input from the host goes to [inputScheduler]'s thread as it arrives, past whatever
 * the scheduler's thread is doing, because reading tasks and starting apps are binder calls
 * into a framework that may be busy for hundreds of milliseconds, and a touch must not wait
 * for them. A key first gives its
 * task the input focus if the task does not hold it. Text from the host's input method goes
 * to the focused editor through the agent's own input method, which the agent makes the
 * guest's at boot, and the editor's cursor goes back to the host. The apps a launcher lists
 * go to the host too, on each connection and whenever one is installed, updated or removed,
 * so the host's start menu can show them. With a [MemorySource], it also reports the guest's
 * memory when it changed and whenever the host asks. When the host says no task window is
 * shown the agent turns the screen off and puts the device into Doze, and the host's battery
 * saver becomes the guest's ([Lifecycle]). Text and images copied on the host become the guest's
 * clip, and those copied in the guest go to the host, while the user shares the clipboard
 * ([ClipboardSync]). Web links apps open go to the host's browser unless the host says they
 * stay in the guest ([Links]), and files the host sends are stored and offered to the apps
 * that can open them ([FileReceiver]). Files and text an app drags out of its window go on to
 * the host's own drag and drop ([DragOut]). APKs the host sends are installed through the guest's
 * package installer ([ApkInstaller]), and the host is told how each install went. The guest's
 * notifications go to the host's notification centre, and a click or a dismissal there comes
 * back to them ([NotificationForwarder]). Apps that keep running with no window, because they
 * run a foreground service, are shown in the host's notification area, and their media sessions
 * reach the host's media keys ([BackgroundApps]). While a host accessibility client watches a task, the
 * agent's accessibility service is on and the task's accessibility tree goes to the host
 * ([AccessibilityExport]); otherwise the service is off. The widgets the user placed on the
 * host's desktop are hosted and drawn here, and their images go to the host ([WidgetManager]).
 * When the host gathers diagnostics, the agent sends its part: the system services' state and
 * the dropbox ([DiagnosticsCollector]). When an app prints, the host's print dialog opens in
 * place of Android's, and the app lays its document out for the choices made there
 * ([HostPrinter]). Android's app data backups go
 * to the host's backup folder through the agent's backup transport, and come back from it
 * ([HostBackup], [BackupRuns]), and passkeys are made and used by the host's authenticator
 * ([HostPasskeys]). The host's time zone, display
 * languages, regional format, dark theme and accent color become the guest's
 * ([SystemSettingsSync]), and the computer's name becomes the guest's device name ([DeviceNameSync]).
 * The agent's text-to-speech engine, speech recognition service and spell checker, the guest's
 * defaults, answer apps with the host's voices, speech recognition and spell checker
 * ([HostLanguage]).
 * With Google Play installed, the parts of Play services a desktop does not use stay off,
 * across Play services' updates ([DesktopPlayServices]).
 * The host's location is also the guest's network location ([NetworkLocation]), the guest's
 * geocoder asks the host ([HostGeocoder]), and what apps share through "Share on PC" goes to
 * the host's share UI, its files read like a drag's ([DragOut.share]). Each app with a window
 * plays on an output of its own, which the host plays as that app at the app's volume, and the
 * host's volume mixer is the only place the guest's sound is turned down ([AppAudio]).
 */
class Agent(
    private val ownPackage: String,
    private val tasks: TaskSource,
    private val actions: TaskActions,
    locator: ChannelLocator,
    private val windowing: WindowingControl,
    injector: InputInjector,
    private val scheduler: Scheduler,
    private val log: Log,
    apps: AppInfoSource = AppInfoSource.NONE,
    editor: () -> EditorConnection = { EditorConnection.NONE },
    textKeys: TextKeys = TextKeys { null },
    private val inputMethods: InputMethodSetup = InputMethodSetup.NONE,
    private val trace: ResizeTrace = ResizeTrace(log),
    power: DevicePower = DevicePower.NONE,
    private val launcherApps: LauncherApps = LauncherApps.NONE,
    /** The apps' launcher shortcuts, which the host shows in each app's jump list. */
    private val shortcuts: ShortcutSource = ShortcutSource.NONE,
    memory: MemorySource? = null,
    private val inputScheduler: Scheduler = scheduler,
    /**
     * The display's frames on [inputScheduler]'s thread, which pace the key map's touches so
     * an app has each press in a frame before its lift; null sends them at once.
     */
    inputFrames: io.github.thisisthepy.dsa.agent.input.FrameSource? = null,
    private val inputTrace: InputTrace = InputTrace(log),
    private val frameTrace: FrameStatsTrace? = null,
    private val touchSounds: TouchSounds = TouchSounds.NONE,
    browserRole: BrowserRole = BrowserRole.NONE,
    guestBrowser: GuestBrowser = GuestBrowser.NONE,
    fileStore: TransferStore? = null,
    fileOpener: FileOpener = FileOpener.NONE,
    mediaScan: MediaScan = MediaScan.NONE,
    trustStoreNotice: io.github.thisisthepy.dsa.agent.network.TrustStoreNotice =
        io.github.thisisthepy.dsa.agent.network.TrustStoreNotice.NONE,
    sharedStorage: java.io.File = java.io.File("/storage/emulated/0"),
    clipboard: GuestClipboard = GuestClipboard.NONE,
    notifications: NotificationSource = NotificationSource.NONE,
    media: MediaSource = MediaSource.NONE,
    stopper: AppStopper = AppStopper.NONE,
    packageInstaller: PackageInstallerPort = PackageInstallerPort.NONE,
    expansionFiles: io.github.thisisthepy.dsa.agent.install.ExpansionFiles =
        io.github.thisisthepy.dsa.agent.install.ExpansionFiles.NONE,
    packages: PackageInfoPort = PackageInfoPort.NONE,
    googleDeviceId: GoogleDeviceIdPort = GoogleDeviceIdPort.NONE,
    appData: AppData = AppData.NONE,
    packageUninstaller: PackageUninstallerPort = PackageUninstallerPort.NONE,
    packageReinstaller: PackageReinstallerPort = PackageReinstallerPort.NONE,
    private val crashRecords: CrashRecordSource = CrashRecordSource.NONE,
    arm64Supported: () -> Boolean = { false },
    widgets: WidgetPlatform = WidgetPlatform.NONE,
    appProcesses: AppProcesses = AppProcesses.NONE,
    /** The app processes for ending those that stay cached with no window; null ends none. */
    backgroundProcesses: BackgroundProcesses? = null,
    widgetStore: WidgetStore = WidgetStore.memory(),
    accessibility: AccessibilitySource = AccessibilitySource.NONE,
    /** Where the accessibility trees of watched tasks are read, past the scheduler's thread. */
    accessibilityReader: Scheduler = scheduler,
    /** Where the node an accessibility focus event names is asked for, past the reader's queue. */
    accessibilityFocusReader: Scheduler = accessibilityReader,
    /** The desktop widgets' views as accessibility nodes: the widget platform's, when it has them. */
    widgetNodes: io.github.thisisthepy.dsa.agent.accessibility.WidgetNodes =
        (widgets as? io.github.thisisthepy.dsa.agent.accessibility.WidgetNodes)
            ?: io.github.thisisthepy.dsa.agent.accessibility.WidgetNodes.NONE,
    clock: () -> Long = { System.nanoTime() / 1_000_000 },
    diagnostics: DiagnosticsSource = DiagnosticsSource.NONE,
    diagnosticsRunner: (Runnable) -> Unit = { Thread(it, "dsa-diagnostics").start() },
    systemSettings: SystemSettingsPort = SystemSettingsPort.NONE,
    deviceName: DeviceNamePort = DeviceNamePort.NONE,
    adbSetting: AdbSettingPort = AdbSettingPort.NONE,
    /** Where the host's connection becomes the device's, for a guest without a network of its own. */
    deviceNetwork: io.github.thisisthepy.dsa.agent.network.DeviceNetworkPort =
        io.github.thisisthepy.dsa.agent.network.DeviceNetworkPort.NONE,
    privateDns: PrivateDnsPort = PrivateDnsPort.NONE,
    dragCatcher: DragCatcher = DragCatcher.NONE,
    dragRunner: ((Runnable) -> Unit)? = null,
    private val gestureExclusion: GestureExclusion = GestureExclusion.NONE,
    private val unhandledKeys: UnhandledKeys = UnhandledKeys.NONE,
    private val editorFocused: () -> Boolean = { false },
    private val languageSetup: LanguageServicesSetup = LanguageServicesSetup.NONE,
    componentStates: ComponentStates = ComponentStates.NONE,
    backupManager: BackupManagerPort = BackupManagerPort.NONE,
    /** Tells the user that a share did not reach the PC (the host's reason, or empty). */
    shareNotice: (String) -> Unit = {},
    appAudio: AppAudioPort = AppAudioPort.NONE,
    appVolumes: AppVolumeStore = AppVolumeStore.memory(),
    /** Trims the apps the user cannot see, and lets go of the agent's own graphics. */
    private val appMemory: AppMemoryPort = AppMemoryPort.NONE,
    /** Takes the apps an earlier agent compiled with speed back, once. */
    speedUndoPort: SpeedUndoPort = SpeedUndoPort.NONE,
    /** The default display's windows, among them the apps' overlay windows the host shows. */
    private val overlayWindows: io.github.thisisthepy.dsa.agent.overlays.OverlaySource =
        io.github.thisisthepy.dsa.agent.overlays.OverlaySource.NONE,
    /** Android's Bluetooth adapter, which is on only while an app uses it. */
    bluetooth: BluetoothPort = BluetoothPort.NONE,
    /**
     * Runs a slow read off the scheduler's thread: the guest's memory and the launcher's apps
     * with their icons and shortcuts. Each took most of a second on a test runner with two
     * processors, and every window size and request from the host waits for that thread.
     * The fakes' default runs the read at once.
     */
    private val reads: (() -> Unit) -> Unit = { work -> work() },
    /**
     * Runs the reading of an app's name and icon off the scheduler's thread, apart from [reads]:
     * the app's window waits for it, and those can take seconds. The fakes' default runs it at once.
     */
    private val appInfoReads: (() -> Unit) -> Unit = { work -> work() },
    /** Android's side of the install verifier, which the host's install policy is applied through. */
    installPolicy: io.github.thisisthepy.dsa.agent.install.InstallPolicyPort =
        io.github.thisisthepy.dsa.agent.install.InstallPolicyPort.NONE,
    /** The framework's pointer capture: which window holds it, and ending it for the host. */
    pointerCaptureWindows: io.github.thisisthepy.dsa.agent.input.PointerCaptureWindows =
        io.github.thisisthepy.dsa.agent.input.PointerCaptureWindows.NONE,
    /** User 0's lock, which follows the host's sign-in ([HostLock]). */
    lockSettings: io.github.thisisthepy.dsa.agent.lock.LockCalls =
        io.github.thisisthepy.dsa.agent.lock.LockCalls.NONE,
    /** When Android has booted, and when the user's storage opens, which that lock keeps shut. */
    private val userStorage: io.github.thisisthepy.dsa.agent.lock.UserStorage =
        io.github.thisisthepy.dsa.agent.lock.UserStorage.OPEN,
) {
    private val network = NetworkSetup(privateDns, log)
    private val hostConnection = io.github.thisisthepy.dsa.agent.network.HostConnection(deviceNetwork, log)
    private val channel = ChannelClient(
        locator = locator,
        scheduler = scheduler,
        log = log,
        onFrame = ::onFrame,
        onConnected = ::onConnected,
        intercept = ::interceptFrame,
        onLost = ::onLost,
    )
    private val reporter = TaskReporter(ownPackage, apps, aside = ::readAppInfo) { frame -> channel.send(frame) }
    private val requests = HostRequests(
        ownPackage,
        actions,
        overlayReported = { id -> overlays.isReported(id) },
        reported = reporter::isReported,
    )

    /** The densities the host gives single overlay windows of apps set to System (forced) scaling. */
    private val overlayDensity = io.github.thisisthepy.dsa.agent.windowing.OverlayDensity(actions, log)

    /**
     * The apps' overlay windows (floating lyrics, a chat head), which are in no task: the host
     * shows each in a window of its own, and its input comes with the overlay's ID.
     */
    private val overlays = io.github.thisisthepy.dsa.agent.overlays.OverlayReporter(
        ownPackage,
        apps,
        givenDensity = { window -> overlayDensity.given(window) },
        // A system dialog about an app goes over the app's task the user last worked in.
        taskOf = { packageName ->
            reporter.focusedTask()?.takeIf { reporter.reportedPackage(it) == packageName }
                ?: reporter.reported.firstOrNull { reporter.reportedPackage(it) == packageName }
        },
    ) { frame ->
        channel.send(frame)
    }

    /** The default display's windows as SurfaceFlinger last listed them, until the agent's thread takes them. */
    private val listedWindows =
        java.util.concurrent.atomic.AtomicReference<List<io.github.thisisthepy.dsa.agent.overlays.GuestWindow>?>(null)
    private var lastWindows: List<io.github.thisisthepy.dsa.agent.overlays.GuestWindow> = emptyList()

    /** Where the host was last told each task is, for the input thread to read. */
    @Volatile
    private var taskBounds: Map<Int, TaskBounds> = emptyMap()

    /** Whether Back in each task lands on a screen the user saw, for the title bar's back arrow. */
    private val backStacks = BackStacks()
    private val backClock = clock
    /**
     * The control daemon's key map touchscreen, a device of its own for the host's key map:
     * its contacts go as fractions of the display, which the device spans.
     */
    private val keyMapTouchscreen = io.github.thisisthepy.dsa.agent.input.KeyMapTouchscreen { pointerId, action, x, y ->
        val display = windowing.displaySize()
        display.width > 0 && display.height > 0 &&
            channel.touch(pointerId, action, x / display.width, y / display.height)
    }

    /**
     * The display's size for the input thread: read when first needed, and again after the
     * display says it changed.
     */
    @Volatile
    private var inputDisplaySize: Pair<Int, Int>? = null

    private fun displaySizeForInput(): Pair<Int, Int>? = inputDisplaySize ?: try {
        windowing.displaySize().takeIf { it.width > 0 && it.height > 0 }?.let { it.width to it.height }
    } catch (e: Exception) {
        null
    }?.also { inputDisplaySize = it }

    /** The control daemon's mouse, which the host's mouse moves, on the input thread. */
    private val guestMouse = io.github.thisisthepy.dsa.agent.input.GuestMouse(
        { kind, x, y, buttons, wheel, hwheel -> channel.mouse(kind, x, y, buttons, wheel, hwheel) },
        ::displaySizeForInput,
        log,
    )
    private val pointer = PointerInput(
        injector,
        { taskId -> taskBounds[taskId] },
        log,
        guestMouse,
        keyMapTouchscreen,
        inputFrames,
    ) { taskId, keyCode, down ->
        // Keys belong to the scheduler's thread.
        scheduler.post {
            try {
                keys.navigationButton(taskId, keyCode, down)
            } catch (e: Exception) {
                log.warn("injecting a mouse's back or forward button failed", e)
            }
        }
    }
    private val pointerQueue = PointerQueue(inputScheduler) { event, queuedNanos ->
        val started = System.nanoTime()
        try {
            pointer.handle(event)
        } catch (e: Exception) {
            log.warn("injecting pointer input failed", e)
        }
        inputTrace.injected(event, queuedNanos, System.nanoTime() - started)
        // A press or a scroll is the user acting on the screen on top.
        if (event.action == PointerAction.POINTER_ACTION_DOWN || event.action == PointerAction.POINTER_ACTION_SCROLL) {
            backStacks.interacted(event.taskId)
        }
        if (event.action == PointerAction.POINTER_ACTION_DOWN) {
            // The editor a press focuses is in this task's window; text input belongs to the
            // scheduler's thread. A press in a task's window takes the keys back from a dialog
            // of the system that had them, so the guest's focus follows the user's window.
            val taskId = event.taskId
            scheduler.post {
                // A press in a dialog's own window gives it the keys, as its window becomes the
                // active one on the host.
                if (dialogFocus.isDialog(taskId)) {
                    dialogFocus.focus(taskId)
                } else if (reporter.isReported(taskId)) {
                    dialogFocus.release()
                }
                text.addressed(taskId)
            }
        }
        val frames = frameTrace
        if (frames != null && event.action == PointerAction.POINTER_ACTION_UP) {
            // The reporter belongs to the scheduler's thread.
            scheduler.post { frames.released(reporter.reportedPackage(event.taskId)) }
        }
    }
    /**
     * Which window takes the keys while a dialog of the system is up: the dialog while the user
     * works in its desktop window, else the task the user works in.
     */
    private val dialogFocus = io.github.thisisthepy.dsa.agent.overlays.DialogFocus(
        dialogWindow = { id -> overlays.dialogWindow(id) },
        giveKeys = actions::setDialogFocus,
        focusTask = actions::focusTask,
    )

    /**
     * Whether a window has the keys. An app's overlay is never given the focus as a task is:
     * the window manager gives a focusable overlay the focus itself, and a key for it goes
     * where the focus is. A dialog of the system has them once it was given them, and a task
     * while no dialog has them.
     */
    private fun hasKeys(id: Int): Boolean =
        if (overlays.isReported(id) && !dialogFocus.isDialog(id)) true else dialogFocus.holds(id, reporter::reportedFocused)

    private val keys = KeyInput(
        injector,
        { id -> reporter.isReported(id) || overlays.isReported(id) },
        ::hasKeys,
        dialogFocus::focus,
        log,
        // A task the agent has not read yet counts as on its first screen, so a key never
        // takes it back past where it began.
        onFirstScreen = { taskId -> taskId !in pastFirstScreen },
        editorFocused = { editorFocused() },
    )

    /**
     * The task whose app holds pointer capture, which the host's window holds the mouse for,
     * and the host's captured mouse, injected on the input thread.
     */
    private val pointerCapture = io.github.thisisthepy.dsa.agent.input.PointerCapture(
        guestMouse,
        pointerCaptureWindows,
        focusedTask = reporter::focusedTask,
        tasks = { reporter.reported },
        packageOf = reporter::reportedPackage,
        send = { frame -> channel.send(frame) },
        log = log,
    ) { taskId, keyCode, down ->
        // Keys belong to the scheduler's thread.
        scheduler.post {
            try {
                keys.navigationButton(taskId, keyCode, down)
            } catch (e: Exception) {
                log.warn("injecting a captured mouse's back or forward button failed", e)
            }
        }
    }
    private val text = TextInput(
        editor = editor,
        injector = injector,
        keys = textKeys,
        isReported = { id -> reporter.isReported(id) || overlays.isReported(id) },
        isFocused = ::hasKeys,
        focus = dialogFocus::focus,
        bounds = { id -> reporter.reportedBounds(id) ?: overlays.bounds[id] },
        focusedTask = reporter::focusedTask,
        send = { frame -> channel.send(frame) },
        log = log,
        reportedTasks = { reporter.reported },
        packageOf = reporter::reportedPackage,
    )
    private val lifecycle = Lifecycle(
        power,
        { frame -> channel.send(frame) },
        log,
        { reporter.reported.isNotEmpty() },
        memoryChanged = { memoryReporter?.changed() },
        screenChanged = hostConnection::screen,
    )
    private val memoryReporter = memory?.let {
        MemoryReporter(
            it,
            scheduler,
            log,
            isConnected = { channel.connected },
            send = { frame -> channel.sendAside(frame) },
            background = reads,
        )
    }
    private val clipboardSync = ClipboardSync(clipboard, { frame -> channel.send(frame) }, log, isConnected = { channel.connected })
    private val settingsSync = SystemSettingsSync(systemSettings, log)
    private val deviceNameSync = DeviceNameSync(deviceName, log)
    private val developerModeSync = DeveloperModeSync(adbSetting, log)
    private val focusTrace = io.github.thisisthepy.dsa.agent.accessibility.FocusTraceLog()
    private val diagnosticsCollector = DiagnosticsCollector(
        diagnostics, { frame -> channel.send(frame) }, log, diagnosticsRunner, focusTrace::text,
        // The apps whose windows the host shows: their memory and graphics caches go in the
        // memory snapshot. Read on the scheduler's thread, which hands the request in.
        shownPackages = { reporter.reported.mapNotNull(reporter::reportedPackage) },
    )
    private val backgroundApps = BackgroundApps(
        ownPackage,
        notifications,
        media,
        stopper,
        { frame -> channel.send(frame) },
        log,
        isConnected = { channel.connected },
    )
    private val notificationForwarder = NotificationForwarder(
        ownPackage,
        notifications,
        { frame -> channel.send(frame) },
        log,
        isConnected = { channel.connected },
        also = backgroundApps,
    )
    private val apkInstaller = ApkInstaller(
        packageInstaller,
        { frame -> channel.send(frame) },
        log,
        post = { work -> scheduler.post(work) },
        onInstalled = { requestAppsRefresh() },
        expansionFiles = expansionFiles,
    )
    /** The thread the scheduler runs the agent's work on, once it has started. */
    @Volatile
    private var agentThread: Thread? = null

    /**
     * The backup transport's and the credential provider's requests to the host, which they
     * make on Android's binder threads and wait for ([HostCalls]).
     */
    private val hostCalls = HostCalls(
        AnyThreadSend(
            onAgentThread = { Thread.currentThread() === agentThread },
            post = { work -> scheduler.post(work) },
            sendNow = { frame -> channel.send(frame) },
            waitMillis = SEND_WAIT_MILLIS,
        )::send,
        log,
    )

    /** The required package verifier's side of the agent: every install asks the host. */
    private val installVerification = io.github.thisisthepy.dsa.agent.install.InstallVerification(
        port = installPolicy,
        send = { channel.send(it.toByteArray()) },
        hostConnected = { channel.connected },
        log = log,
    )

    /** The backup transport's half on the host's side ([HostBackup]). */
    val hostBackup = HostBackup(hostCalls, log)

    /** The credential provider's half on the host's side ([HostPasskeys]). */
    val passkeys = HostPasskeys(hostCalls, log)

    /**
     * Android's lock, which is the host's sign-in, and the check of the user apps ask for,
     * which is the host's own ([io.github.thisisthepy.dsa.agent.lock.HostLock]).
     */
    val hostLock = io.github.thisisthepy.dsa.agent.lock.HostLock(hostCalls, lockSettings, log)
    private val backupRuns = BackupRuns(
        backupManager,
        hostBackup,
        { frame -> channel.send(frame) },
        log,
        post = { work -> scheduler.post(work) },
    )
    private val printer = HostPrinter(
        { frame -> channel.send(frame) },
        log,
        isConnected = { channel.connected },
        post = { work -> scheduler.post(work) },
    )
    /** Speech and spelling from the host, for the agent's speech and spelling services. */
    val language = HostLanguage(
        { frame -> channel.send(frame) },
        post = { work -> scheduler.post(work) },
        isConnected = { channel.connected },
        log = log,
    )
    private val packageQueries = PackageQueries(packages, { frame -> channel.send(frame) }, log)
    private val googleDeviceIds = GoogleDeviceIds(googleDeviceId, { frame -> channel.send(frame) }, log)
    private val dataCheck = DataCheck(appData, { frame -> channel.send(frame) }, log)
    private val appUninstaller = AppUninstaller(
        ownPackage,
        packageUninstaller,
        { frame -> channel.send(frame) },
        log,
        post = { work -> scheduler.post(work) },
        onUninstalled = { requestAppsRefresh() },
    )
    private val appReinstaller = AppReinstaller(
        ownPackage,
        packageReinstaller,
        { frame -> channel.send(frame) },
        log,
        post = { work -> scheduler.post(work) },
        onReinstalled = { requestAppsRefresh() },
    )
    private val nativeCrashes = NativeLibraryCrashes(
        ownPackage,
        { frame -> channel.send(frame) },
        log,
        arm64Supported,
        clock,
    )
    /**
     * Draws the widgets' previews a gallery asks for. Its one thread ends after a short idle
     * time, so no thread is kept for a gallery that is seldom opened.
     */
    private val previewThread by lazy {
        java.util.concurrent.ThreadPoolExecutor(
            0,
            1,
            PREVIEW_THREAD_IDLE_SECONDS,
            java.util.concurrent.TimeUnit.SECONDS,
            java.util.concurrent.LinkedBlockingQueue(),
        ) { work -> Thread(work, "dsa-widget-previews") }
    }
    private val widgetManager = WidgetManager(
        widgets,
        widgetStore,
        { frame -> channel.send(frame) },
        log,
        isConnected = { channel.connected },
        background = { work -> previewThread.execute(work) },
    )
    private val closedApps = ClosedApps(
        appProcesses,
        hasPlacedWidget = { packageName ->
            widgets.placedIds().any { id -> widgets.info(id)?.packageName == packageName }
        },
        scheduler = scheduler,
        log = log,
        clock = clock,
        ended = { memoryReporter?.changed() },
    )
    private val cachedProcesses = backgroundProcesses?.let {
        CachedProcesses(
            it,
            scheduler,
            log,
            clock,
            isConnected = { channel.connected },
            ownPackage = ownPackage,
            shownPackages = {
                notifications.active().map { notice -> notice.packageName }.toSet() +
                    widgets.placedIds().mapNotNull { id -> widgets.info(id)?.packageName }
            },
        )
    }
    private val playServices =DesktopPlayServices(componentStates, scheduler, log, clock)
    private val freeform = FreeformSetup(windowing, scheduler, log)
    // Tasks stay out of the strip the guest's mouse pointer parks in; the area is also what the
    // host is told is the largest a task can be.
    private val arranger = TaskArranger(
        actions,
        { io.github.thisisthepy.dsa.agent.windowing.TaskArea.of(windowing.displaySize()) },
        log,
    )
    private val captions = CaptionInsets(actions, log)
    private val belowTitleBar = BelowTitleBar()
    private val titleBarContract = TitleBarContract()

    /** The tasks whose apps draw in the title bar by the desktop caption contract themselves. */
    private val desktopCaption = TitleBarContract()
    private val forcedDensity = ForcedDensity(actions, log)
    private val keepFocus = KeepFocus(actions, log)

    // The size each task returns to as an activity on top of it finishes, which the framework
    // gives it before the activity below resumes, and the agent where the framework cannot.
    private val returnSizes = ReturnSizes()
    private val frameworkReturnSizes = FrameworkReturnSizes(actions, log)
    private val frameworkTurnSizes = FrameworkTurnSizes(actions, log)
    private val fullScreenHolds = FullScreenHolds()
    private val installed = InstalledAppReporter(ownPackage) { frame -> channel.send(frame) }
    private val shortcutReporter = ShortcutReporter(ownPackage) { frame -> channel.send(frame) }
    private val pinRequests = PinRequests(
        { frame -> channel.send(frame) },
        log,
        later = { delay, work -> scheduler.postDelayed(delay, work) },
    )

    /** The apps a launcher lists, as last read, whose shortcuts the host is told. */
    private var listedPackages: List<String> = emptyList()
    private var shortcutsPending = false
    private val changedShortcuts = HashSet<String>()
    private val links = Links(browserRole, guestBrowser, { frame -> channel.send(frame) }, log)
    private val files = FileReceiver(fileStore, fileOpener, { frame -> channel.send(frame) }, log)
    private val sharedFolders = SharedFolders(sharedStorage, mediaScan, scheduler, log, whenStorageOpen = ::whenStorageOpen)
    private val hostCertificates = io.github.thisisthepy.dsa.agent.network.HostCertificates(trustStoreNotice, log)
    private val dragThread by lazy {
        java.util.concurrent.Executors.newSingleThreadExecutor { work -> Thread(work, "dsa-drag-out") }
    }
    private val dragOut = DragOut(
        dragCatcher,
        releasePointer = { taskId, x, y, tool, pointerId ->
            // The pointer lifts where it left the window, as the host's own UP would, so the
            // app's drag drops on the agent's window and the input stays in step.
            pointerQueue.add(
                io.github.thisisthepy.dsa.control.v1.PointerEvent.newBuilder()
                    .setTaskId(taskId)
                    .setAction(PointerAction.POINTER_ACTION_UP)
                    .setTool(tool)
                    .setPointerId(pointerId)
                    .setX(x)
                    .setY(y)
                    .setButtons(0)
                    .setPressure(0f)
                    .build(),
            )
        },
        send = { frame -> channel.send(frame) },
        log = log,
        run = dragRunner ?: { work -> dragThread.execute(work) },
        notify = shareNotice,
    )
    private val appSound = AppAudio(
        appAudio,
        appVolumes,
        { frame -> channel.send(frame) },
        log,
        isConnected = { channel.connected },
    )
    private val hiddenApps = HiddenApps(
        appMemory,
        scheduler,
        log,
        clock,
        playing = { appAudio.playing() },
        hasForegroundService = appProcesses::hasForegroundService,
        ownPackage = ownPackage,
        followBusy = { changed ->
            appAudio.followPlaying(changed)
            appProcesses.followForegroundServices(changed)
        },
    )
    private val speedUndo = SpeedUndo(speedUndoPort, scheduler, log, clock)
    private val networkLocation = NetworkLocation({ frame -> channel.send(frame) }, log, isConnected = { channel.connected })
    private val bluetoothUse = BluetoothUse(
        send = { frame -> channel.send(frame) },
        port = bluetooth,
        log = log,
        isConnected = { channel.connected },
        schedule = { delay, work -> scheduler.postDelayed(delay, work) },
        clock = clock,
    )
    private val geocoder = HostGeocoder({ frame -> channel.send(frame) }, log, isConnected = { channel.connected }, scheduler)
    /** The tasks that drew in the title bar with the contract forced, as last read. */
    private var forcedTasks: Set<Int> = emptySet()

    /** The title bar bands the forced tasks' windows find their controls in themselves. */
    private val captionBands = CaptionBands(actions, log)
    private val accessibilityExport = AccessibilityExport(
        accessibility,
        scheduler,
        { frame -> channel.send(frame) },
        log,
        reporter::reportedBounds,
        clock,
        accessibilityReader,
        widgetNodes,
        reporter::reportedPackage,
        accessibilityFocusReader,
        focusTrace,
    )
    /** Where the apps on the display keep system gestures out, as last heard. */
    private var exclusion: List<TaskBounds> = emptyList()

    /** The tasks past their first screen, as last read: Back has somewhere to go in them. */
    private var pastFirstScreen: Set<Int> = emptySet()
    private var refreshPending = false
    private var appsPending = false

    /** Whether [refreshApps] is reading the apps off the scheduler's thread now, and whether another refresh was asked for meanwhile. */
    private var appsReading = false
    private var appsAgain = false
    private var appsForced = false
    private var checkPending = false

    /** Sizes and densities from the host, with when each arrived, for [takeWindowFrames]. */
    private val windowFrames = java.util.concurrent.ConcurrentLinkedQueue<Pair<ByteArray, Long>>()
    private val windowFramesPosted = java.util.concurrent.atomic.AtomicBoolean(false)

    fun start() {
        scheduler.post {
            agentThread = Thread.currentThread()
            backupRuns.start()
            try {
                bluetoothUse.start()
            } catch (e: Exception) {
                log.warn("could not take charge of Bluetooth; Android's adapter is left as it is", e)
            }
            freeform.start()
            closedApps.configure()
            cachedProcesses?.start()
            playServices.start()
            try {
                inputMethods.useHostInputMethod()
            } catch (e: Exception) {
                log.warn("could not make the agent's input method the guest's; typed text may not reach editors", e)
            }
            network.useHostResolver()
            try {
                languageSetup.useHostServices()
            } catch (e: Exception) {
                log.warn("could not make the agent's speech and spelling services the guest's defaults", e)
            }
            try {
                touchSounds.turnOff()
            } catch (e: Exception) {
                log.warn("could not turn click sounds off; each click spends time on a sound nobody hears", e)
            }
            accessibilityExport.start()
            appSound.start { work -> scheduler.post(work) }
            // The framework's word of a capture is read with the focused task, on this thread.
            pointerCapture.start { work -> scheduler.post(work) }
            listen()
            lifecycle.start { work -> scheduler.post(work) }
            clipboardSync.start { work -> scheduler.post(work) }
            notificationForwarder.start { work -> scheduler.post(work) }
            backgroundApps.start { work -> scheduler.post(work) }
            widgetManager.start(later = { work -> scheduler.postDelayed(RETRY_MILLIS, work) }) { work ->
                scheduler.post(work)
            }
            listenToApps()
            listenToShortcuts()
            listenToCrashes()
            listenToExclusion()
            listenToUnhandledKeys()
            listenToOverlays()
            listenToDisplay()
            try {
                userStorage.whenBooted { scheduler.post { hostLock.booted() } }
            } catch (e: Exception) {
                log.warn("could not hear when Android has booted; the host is asked for Android's lock when it connects only", e)
            }
            channel.start()
            requestRefresh()
        }
    }

    /**
     * Follows the default display, which the host grows while Android runs when a window opens
     * on monitors that need more of it. Every task and overlay is then reported again with
     * the display's new size as its largest, which is the host windows' new limit.
     */
    private fun listenToDisplay() {
        try {
            windowing.listenToDisplay {
                // The mouse's display is read again with its next event, which says its place.
                inputDisplaySize = null
                scheduler.post {
                    requestRefresh()
                    // After the refresh, which reads the display's new size.
                    scheduler.post(::reportOverlays)
                }
            }
        } catch (e: Exception) {
            log.warn("could not follow the display; a display the host grows reaches the windows with the next change to a task", e)
        }
    }

    /**
     * Follows the default display's windows for the apps' overlay windows. SurfaceFlinger
     * calls on a binder thread and waits for the call to return, so the list is only kept
     * there, the newest in the place of any the agent's thread has not taken yet.
     */
    private fun listenToOverlays() {
        try {
            val listening = overlayWindows.listen { windows ->
                if (listedWindows.getAndSet(windows) == null) scheduler.post(::takeListedWindows)
            }
            if (listening) log.info("following the display's windows for app overlay windows")
        } catch (e: Exception) {
            log.warn("could not follow the display's windows; app overlay windows are not shown on the host", e)
        }
    }

    private fun takeListedWindows() {
        lastWindows = listedWindows.getAndSet(null) ?: return
        reportOverlays()
    }

    /** Tells the host of the app overlay windows as last listed, and where their input goes. */
    private fun reportOverlays() {
        if (!channel.connected) return
        val before = overlays.reported
        try {
            overlays.update(lastWindows, arranger.display, overlayWindows.density())
            dialogFocus.gone()
        } catch (e: Exception) {
            log.warn("reporting the app overlay windows failed", e)
            return
        }
        val now = overlays.reported
        for (overlayId in now - before) log.info("app overlay window $overlayId is shown on the host")
        for (overlayId in before - now) log.info("app overlay window $overlayId is gone")
        syncInputBounds()
        // An app that only has an overlay keeps its processes like one with a task.
        if (now != before) requestRefresh()
    }

    /**
     * Where the host was told each task and each app overlay window is, for the input thread,
     * and which of them key and text input may still name.
     */
    private fun syncInputBounds() {
        val reported = reporter.reported
        val told = reported.mapNotNull { taskId -> reporter.reportedBounds(taskId)?.let { taskId to it } }.toMap() +
            overlays.bounds
        val known = reported + overlays.reported
        if (told != taskBounds) {
            taskBounds = told
            inputScheduler.post { pointer.retainTasks(known) }
        }
        keys.retainTasks(known)
        text.retainTasks(known)
    }

    private fun listenToApps() {
        try {
            launcherApps.listen { scheduler.post(::requestAppsRefresh) }
        } catch (e: Exception) {
            log.warn("listening to installed apps failed; the host's list stays as it is until it connects again", e)
        }
    }

    /** Hears where apps keep system gestures out, which marks an app's controls in its title bar. */
    private fun listenToExclusion() {
        try {
            gestureExclusion.listen { rects ->
                scheduler.post {
                    if (rects != exclusion) {
                        exclusion = rects
                        requestRefresh()
                    }
                }
            }
        } catch (e: Exception) {
            log.warn("listening to the display's gesture exclusion failed; apps that draw their own title bar get no controls there", e)
        }
    }

    /** Hears the Esc presses no app took, which become Back past a task's first screen. */
    private fun listenToUnhandledKeys() {
        try {
            unhandledKeys.listen { scheduler.post { keys.escapeUnhandled() } }
        } catch (e: Exception) {
            log.warn("listening to the keys no app takes failed; Esc never goes back", e)
        }
    }

    /** Reports the apps that end because a native library did not load, while the host listens. */
    private fun listenToCrashes() {
        try {
            crashRecords.listen { tag, text ->
                scheduler.post { if (channel.connected) nativeCrashes.record(tag, text) }
            }
        } catch (e: Exception) {
            log.warn("listening to the system's crash records failed; crashes of apps are not reported", e)
        }
    }

    private fun listenToShortcuts() {
        try {
            shortcuts.listen { packageName -> scheduler.post { shortcutsChanged(packageName) } }
        } catch (e: Exception) {
            log.warn("listening to the apps' shortcuts failed; they are read with the list of apps alone", e)
        }
    }

    /**
     * An app's shortcuts changed: they are read again once the changes that come together
     * have arrived, so an app that publishes several at once is reported once.
     */
    private fun shortcutsChanged(packageName: String) {
        changedShortcuts += packageName
        if (shortcutsPending) return
        shortcutsPending = true
        scheduler.post {
            shortcutsPending = false
            val changed = changedShortcuts.toSet()
            changedShortcuts.clear()
            if (channel.connected) shortcutReporter.changed(changed.filter { it in listedPackages }, ::readShortcuts)
        }
    }

    private fun readShortcuts(packageName: String): List<io.github.thisisthepy.dsa.agent.tasks.LauncherShortcut>? = try {
        shortcuts.shortcuts(packageName)
    } catch (e: Exception) {
        log.warn("reading the shortcuts of $packageName failed", e)
        null
    }

    /**
     * An app asks to pin one of its shortcuts, as the agent's pin activity received it: the
     * host asks the user. Called from any thread.
     */
    fun pinRequested(request: PinRequest) {
        scheduler.post {
            if (!channel.connected) {
                log.warn("an app asked to pin a shortcut while the host is not connected; the request lapses")
            } else {
                pinRequests.requested(request)
            }
        }
    }

    private fun requestAppsRefresh(force: Boolean = false) {
        if (force) appsForced = true
        if (appsReading) {
            appsAgain = true
            return
        }
        if (appsPending) return
        appsPending = true
        scheduler.post {
            appsPending = false
            val forced = appsForced
            appsForced = false
            refreshApps(forced)
        }
    }

    /**
     * Tells the host which apps a launcher lists, when that changed; when [force]d, sends the
     * list even when nothing changed, since the host waits for it.
     *
     * The apps, their icons and their shortcuts are read through [reads], off the scheduler's
     * thread: drawing every app's icon and reading its sizes and shortcuts took most of a
     * second, which a window's new size waited behind. What was read goes to the host from
     * the scheduler's thread. A refresh asked for while a read runs follows it.
     */
    private fun refreshApps(force: Boolean) {
        if (!channel.connected) return
        appsReading = true
        val icons = installed.icons()
        val started = try {
            reads {
                val read: AppsRead? =
                    try {
                        val apps = launcherApps.list()
                        val shortcutsOf = apps?.apps.orEmpty()
                            .map { it.packageName }
                            .filter { it.isNotEmpty() && it != ownPackage }
                            .distinct()
                            .associateWith { packageName -> readShortcuts(packageName) }
                        apps?.let { AppsRead(it, it.missingIcons(icons, ownPackage), shortcutsOf) }
                    } catch (e: Throwable) {
                        log.warn("reading the installed apps failed", e)
                        null
                    }
                scheduler.post { appsRead(read, force) }
            }
            true
        } catch (e: Exception) {
            log.warn("could not start reading the installed apps", e)
            false
        }
        if (!started) appsReading = false
    }

    /**
     * Has [read] give an app's name and icon off the scheduler's thread, and [then] take them on
     * it: drawing an icon took up to 2.5 s, with a new window's title bar and size and every
     * request of the host's waiting behind it.
     */
    private fun readAppInfo(read: () -> AppDetails?, then: (AppDetails?) -> Unit) {
        try {
            appInfoReads {
                val details = read()
                scheduler.post { then(details) }
            }
        } catch (e: Exception) {
            log.warn("could not start reading an app's name and icon", e)
            then(read())
        }
    }

    /** What [refreshApps] reads. */
    private class AppsRead(
        val apps: AppList,
        /** The icons the host lacked, of the apps no launcher lists. */
        val icons: Map<String, ByteArray>,
        val shortcutsOf: Map<String, List<LauncherShortcut>?>,
    )

    /** What [refreshApps] read, on the scheduler's thread; null when it could not. */
    private fun appsRead(read: AppsRead?, force: Boolean) {
        appsReading = false
        if (read != null && channel.connected) {
            installed.update(read.apps, read.icons, force)
            listedPackages = read.apps.apps.map { it.packageName }
            shortcutReporter.update(listedPackages) { packageName -> read.shortcutsOf[packageName] }
        }
        if (appsAgain) {
            appsAgain = false
            requestAppsRefresh()
        }
    }

    private fun listen() {
        try {
            tasks.listen { scheduler.post(::requestRefresh) }
        } catch (e: Exception) {
            log.warn("listening to task changes failed; the host hears of the windows only when it connects", e)
        }
    }

    /**
     * The focused editor's cursor is at these display pixels, as the agent's input method
     * read it. Called from any thread.
     */
    fun cursorMoved(left: Float, top: Float, right: Float, bottom: Float) {
        scheduler.post {
            if (channel.connected) text.cursorMoved(left, top, right, bottom)
        }
    }

    /**
     * The focused editor is now [state], as the agent's input method read it. Called from any
     * thread.
     */
    fun editorChanged(state: io.github.thisisthepy.dsa.agent.input.EditorState) {
        scheduler.post {
            if (channel.connected) text.editorChanged(state)
        }
    }

    /**
     * Input restarted on the focused editor, which is now [state]: a composition being typed
     * there goes on. Called from any thread.
     */
    fun editorRestarted(state: io.github.thisisthepy.dsa.agent.input.EditorState) {
        scheduler.post {
            if (channel.connected) text.editorRestarted(state)
        }
    }

    /**
     * Android asks the verifier about an install: [read] reads the APK's and the installer's
     * signers off the agent's thread, and the host is asked on it. Called from any thread.
     */
    fun verifyInstall(read: () -> io.github.thisisthepy.dsa.agent.install.InstallToCheck) {
        reads {
            val install = read()
            scheduler.post { installVerification.check(install) }
        }
    }

    private fun onConnected() {
        // The daemon tells the host from this that the guest's requests have someone to reach.
        channel.send(Envelope.newBuilder().setAgentConnected(AgentConnected.getDefaultInstance()).build().toByteArray())
        reporter.resend()
        overlays.resend()
        // After the tasks, so the host knows the task that holds capture.
        pointerCapture.resend()
        settingsSync.connected()
        deviceNameSync.connected()
        lifecycle.connected()
        clipboardSync.connected()
        notificationForwarder.connected()
        backgroundApps.connected()
        widgetManager.connected()
        apkInstaller.connected()
        printer.connected()
        hostCalls.connected()
        // Android's lock follows the host's sign-in, which opens the user's storage at boot.
        hostLock.follow()
        installVerification.connected()
        language.connected()
        networkLocation.connected()
        bluetoothUse.connected()
        installed.resend()
        shortcutReporter.resend()
        pinRequests.disconnected()
        memoryReporter?.connected()
        cachedProcesses?.connected()
        links.connected()
        files.connected()
        accessibilityExport.connected()
        appSound.connected()
        requestRefresh()
        requestAppsRefresh()
    }

    /** The control daemon is gone, until [onConnected] says it is back. */
    private fun onLost() {
        // What Android's Bluetooth stack holds is heard only from the daemon.
        bluetoothUse.disconnected()
    }

    private fun onFrame(frame: ByteArray) {
        if (inheritedTask(frame)) return
        if (input(frame)) return
        if (memoryRequest(frame)) return
        if (stopRequest(frame)) return
        if (diagnosticsCollector.handle(frame)) return
        if (settingsSync.handle(frame)) return
        if (deviceNameSync.handle(frame)) return
        if (linksOrFiles(frame)) return
        if (handleRequest(frame)) requestRefresh()
    }

    /**
     * Takes over a task the daemon still has from an agent before this one, whose death it has
     * not heard of. The host shows its window: that stays when the task runs still, and closes
     * once this agent has read the tasks and it is not among them. False for any other frame.
     */
    private fun inheritedTask(frame: ByteArray): Boolean {
        val envelope = try {
            Envelope.parseFrom(frame)
        } catch (e: InvalidProtocolBufferException) {
            return false
        }
        if (envelope.bodyCase != Envelope.BodyCase.TASK_UPDATED) return false
        val task = envelope.taskUpdated
        if (task.hasOverlay()) {
            overlays.inherit(task.taskId)
            reportOverlays()
        } else {
            reporter.inherit(task.taskId)
            requestRefresh()
        }
        return true
    }

    /**
     * Acts on a request from the host (a launch, a close, a size, ...). Returns whether it was
     * one for the agent, after which the tasks are read again. [queuedMillis] is how long the
     * frame waited for the scheduler's thread, for the resize trace.
     */
    private fun handleRequest(frame: ByteArray, queuedMillis: Double? = null): Boolean {
        noteClosing(frame)
        // Read before the launch: a storage that opens in between has the launch tried again.
        val storageWasOpen = userStorage.open
        val result = try {
            requests.handle(frame)
        } catch (e: Exception) {
            log.warn("acting on a frame from the channel failed", e)
            return false
        }
        when (result) {
            is RequestResult.Launched ->
                log.info(if (result.newWindow) "opened a new window of ${result.packageName}" else "launched ${result.packageName}")
            is RequestResult.LaunchFailed -> {
                log.warn("could not launch ${result.packageName}: ${result.reason}")
                hostLock.appDidNotStart()
                if (!storageWasOpen) launchOnceOpen(result.packageName, frame)
            }
            is RequestResult.ShortcutLaunched -> log.info(
                if (result.appInstead) {
                    "the shortcut ${result.shortcutId} of ${result.packageName} did not start; launched the app instead"
                } else {
                    "started the shortcut ${result.shortcutId} of ${result.packageName}"
                },
            )
            is RequestResult.SettingsOpened ->
                log.info("opened the ${result.page.name.lowercase()} settings of ${result.packageName ?: "every app"}")
            is RequestResult.SettingsFailed ->
                log.warn("could not open the settings of ${result.packageName ?: "every app"}: ${result.reason}")
            is RequestResult.Closed -> log.info("ended task ${result.taskId}")
            is RequestResult.CloseRefused -> log.warn("did not end task ${result.taskId}: ${result.reason}")
            is RequestResult.Resize -> {
                trace.received(result.taskId, result.size, result.live, queuedMillis)
                arranger.resize(result.taskId, result.size, result.live)
                accessibilityExport.resizing(result.taskId)
            }
            is RequestResult.Density -> {
                // A task whose app is set to forced system scaling is marked first, or is not
                // given the density at all: unmarked, Android would restart the app for it.
                if (forcedDensity.beforeDensity(result.taskId, result.forced)) {
                    log.info("task ${result.taskId} draws at ${result.densityDpi} dpi" + if (result.forced) ", without a relaunch" else "")
                    arranger.setDensity(result.taskId, result.densityDpi)
                    accessibilityExport.resizing(result.taskId)
                }
            }
            is RequestResult.OverlayDensity -> {
                // The overlay's window alone takes the density; the host is told it has it once
                // its app has laid it out again.
                val window = overlays.windowName(result.overlayId)
                when {
                    window == null ->
                        log.warn("did not give app overlay window ${result.overlayId} a density: it is not on the screen")
                    overlayDensity.give(window, result.densityDpi) -> {
                        overlays.densityGiven(result.overlayId, result.densityDpi)
                        log.info(
                            if (result.densityDpi == 0) {
                                "app overlay window ${result.overlayId} draws at its app's density again"
                            } else {
                                "app overlay window ${result.overlayId} draws at ${result.densityDpi} dpi"
                            },
                        )
                    }
                    else -> Unit
                }
            }
            is RequestResult.Caption -> {
                log.info("task ${result.taskId} is under a title bar ${result.height} pixels high")
                captions.setHeight(
                    result.taskId,
                    result.height,
                    reporter.reportedBounds(result.taskId),
                    result.startWidth,
                    result.endWidth,
                    result.appDrawnHeight,
                )
                // A task that draws in the title bar with the contract forced tells its windows
                // the band's new height, where they find their controls.
                if (result.taskId in forcedTasks) requestRefresh()
            }
            is RequestResult.FullScreen -> {
                log.info(
                    if (result.inWindow) {
                        "task ${result.taskId} keeps a full screen request inside its window"
                    } else {
                        "task ${result.taskId} fills the screen when it asks to"
                    },
                )
                fullScreenHolds.hostSays(result.taskId, result.inWindow)
                requestRefresh()
            }
            is RequestResult.ReturnSize -> {
                log.info(
                    if (result.width == 0) {
                        "task ${result.taskId} has no size to return to when its top activity finishes"
                    } else {
                        "task ${result.taskId} returns to ${result.width}x${result.height} when its top activity finishes"
                    },
                )
                // DSA's framework returns the task itself, whichever way the activity finishes,
                // before the one below resumes. Only an image without that change leaves it to
                // the agent, which can do it only once it reads that the activity has gone.
                if (frameworkReturnSizes.available) {
                    frameworkReturnSizes.give(result.taskId, result.width, result.height)
                } else if (!returnSizes.hostSays(result.taskId, result.width, result.height)) {
                    log.warn("task ${result.taskId}'s activities were not read yet; it cannot return to its size when its top activity finishes")
                }
            }
            is RequestResult.TurnSize -> {
                log.info(
                    if (result.width == 0) {
                        "task ${result.taskId} has no size to turn to"
                    } else {
                        "task ${result.taskId} turns to ${result.width}x${result.height} when an activity of the other orientation starts on it"
                    },
                )
                frameworkTurnSizes.give(result.taskId, result.width, result.height)
            }
            is RequestResult.CaptionCompat -> {
                log.info(
                    "${result.belowTitleBar.size} apps start below the title bar, " +
                        "${result.titleBarContract.size} draw in it with the contract forced, " +
                        "${result.desktopCaption.size} by it themselves",
                )
                belowTitleBar.hostSays(result.belowTitleBar)
                titleBarContract.hostSays(result.titleBarContract)
                desktopCaption.hostSays(result.desktopCaption)
                keepFocus.hostSays(result.keepFocus)
            }
            is RequestResult.CaptionGeometry -> {
                log.info(
                    "the title bar is " + result.bands.entries.sortedBy { it.key }.joinToString("; ") { (density, band) ->
                        "${band.height} pixels high at $density dpi (${band.appDrawnHeight} over an app drawing in it), " +
                            "its icon ${band.startWidth} and its buttons ${band.endWidth} in"
                    },
                )
                captions.hostGeometry(
                    result.bands.mapValues { (_, band) -> band.startWidth to band.endWidth },
                    result.bands.mapValues { (_, band) -> band.appDrawnHeight },
                )
                // A task still waiting for its window takes the icon and buttons of its density.
                requestRefresh()
            }
            is RequestResult.SizeRefused -> log.warn("did not resize task ${result.taskId}: ${result.reason}")
            is RequestResult.Malformed -> log.warn("dropped a frame: ${result.reason}")
            is RequestResult.NotForTheAgent -> Unit
        }
        return result !is RequestResult.NotForTheAgent
    }

    /**
     * Queues the frame for the input thread if it is pointer input, and ahead of the
     * scheduler's other work if it gives a task a new size or density. Called on a binder
     * thread.
     */
    private fun interceptFrame(frame: ByteArray): Boolean {
        val envelope = try {
            Envelope.parseFrom(frame)
        } catch (e: InvalidProtocolBufferException) {
            // The scheduler's thread reports it.
            return false
        }
        when (envelope.bodyCase) {
            Envelope.BodyCase.POINTER_EVENT -> pointerQueue.add(envelope.pointerEvent)
            // Each one, in order: its motion counts from the one before, so none is merged or
            // left out.
            Envelope.BodyCase.CAPTURED_POINTER -> {
                val event = envelope.capturedPointer
                inputScheduler.post {
                    try {
                        pointerCapture.handle(event)
                    } catch (e: Exception) {
                        log.warn("injecting a captured mouse failed", e)
                    }
                }
            }
            Envelope.BodyCase.RESIZE_TASK, Envelope.BodyCase.SET_TASK_DENSITY -> windowFrame(frame)
            else -> return false
        }
        return true
    }

    /**
     * A window's new size or density, which the user is waiting to see. It goes ahead of
     * whatever else waits for the scheduler's thread (task reads, notifications, an
     * accessibility tree being sent), so a window resized while the thread is busy is not
     * held back by that work. The frames that arrive together are handled together and in
     * order, with one read of the tasks after them, so a density and the size that comes with
     * it still reach the framework in one change. Called on a binder thread.
     */
    private fun windowFrame(frame: ByteArray) {
        windowFrames.add(frame to System.nanoTime())
        if (windowFramesPosted.compareAndSet(false, true)) scheduler.postFirst(::takeWindowFrames)
    }

    private fun takeWindowFrames() {
        windowFramesPosted.set(false)
        var any = false
        while (true) {
            val (frame, arrived) = windowFrames.poll() ?: break
            handleRequest(frame, queuedMillis = (System.nanoTime() - arrived) / 1_000_000.0)
            any = true
        }
        if (any) refresh()
    }

    /**
     * What the trims of the apps the user cannot see and the way back from speed follow: which
     * task windows the user can see, whether any window is shown, and the host's power. And
     * the processes the host's renderer waits for before it ends. Each frame goes on to
     * whatever else acts on it.
     */
    private fun appMemoryFrame(envelope: Envelope) {
        try {
            when (envelope.bodyCase) {
                Envelope.BodyCase.SCREEN_STATE -> {
                    hiddenApps.screen(envelope.screenState.on)
                    speedUndo.screen(envelope.screenState.on)
                }
                Envelope.BodyCase.TASKS_SHOWN -> hiddenApps.shown(envelope.tasksShown.taskIdsList.toSet())
                Envelope.BodyCase.GRAPHICS_WAITS -> envelope.graphicsWaits.processIdsList.toSet().let {
                    cachedProcesses?.waitedFor(it)
                    appMemory.releaseOwnGraphics(it)
                }
                Envelope.BodyCase.POWER_STATE -> envelope.powerState.let {
                    speedUndo.power(it.acOnline, it.batteryPresent, it.powerSaver)
                }
                else -> Unit
            }
        } catch (e: Exception) {
            log.warn("following which apps the user can see failed", e)
        }
    }

    /** Injects the frame if it is key or text input. False for any other frame. */
    private fun input(frame: ByteArray): Boolean {
        val envelope = try {
            Envelope.parseFrom(frame)
        } catch (e: InvalidProtocolBufferException) {
            return false
        }
        if (envelope.bodyCase == Envelope.BodyCase.SCREEN_STATE) widgetManager.screen(envelope.screenState.on)
        appMemoryFrame(envelope)
        if (lifecycle.handle(envelope)) return true
        if (hostConnection.handle(envelope)) return true
        try {
            if (widgetManager.handle(envelope)) return true
        } catch (e: Exception) {
            log.warn("acting on a widget frame from the host failed", e)
            return true
        }
        if (sharedFolders.handle(envelope)) return true
        if (hostCertificates.handle(envelope)) return true
        if (developerModeSync.handle(envelope)) return true
        if (clipboardSync.handle(envelope)) return true
        if (notificationForwarder.handle(envelope)) return true
        if (backgroundApps.handle(envelope)) return true
        if (apkInstaller.handle(envelope)) return true
        if (packageQueries.handle(envelope)) return true
        if (googleDeviceIds.handle(envelope)) return true
        if (dataCheck.handle(envelope)) return true
        if (dragOut.handle(envelope)) return true
        if (printer.handle(envelope)) return true
        if (language.handle(envelope)) return true
        if (networkLocation.handle(envelope)) return true
        if (bluetoothUse.handle(envelope)) return true
        if (geocoder.handle(envelope)) return true
        if (appUninstaller.handle(envelope)) return true
        if (appReinstaller.handle(envelope)) return true
        if (hostCalls.handle(envelope)) return true
        if (installVerification.handle(envelope)) return true
        if (backupRuns.handle(envelope)) return true
        if (appSound.handle(envelope)) return true
        if (envelope.bodyCase == Envelope.BodyCase.PIN_SHORTCUT_ANSWER) {
            pinRequests.answered(envelope.pinShortcutAnswer.requestId, envelope.pinShortcutAnswer.accepted)
            return true
        }
        when (envelope.bodyCase) {
            Envelope.BodyCase.REFRESH_APPS -> requestAppsRefresh(force = true)
            // The host takes a capture only from the guest; from the host it is always a release.
            Envelope.BodyCase.POINTER_CAPTURE -> try {
                if (!envelope.pointerCapture.captured) pointerCapture.hostReleased(envelope.pointerCapture.taskId)
            } catch (e: Exception) {
                log.warn("ending a pointer capture the host let go of failed", e)
            }
            Envelope.BodyCase.KEY_EVENT -> try {
                // A key is the user acting on the screen on top; Back itself leaves it.
                val key = envelope.keyEvent
                // KeyEvent.KEYCODE_BACK.
                if (key.action == KeyAction.KEY_ACTION_DOWN && key.keyCode != 4) {
                    backStacks.interacted(key.taskId)
                }
                if (key.action == KeyAction.KEY_ACTION_DOWN) text.addressed(key.taskId)
                keys.handle(envelope.keyEvent)
            } catch (e: Exception) {
                log.warn("injecting key input failed", e)
            }
            Envelope.BodyCase.IME_COMPOSITION -> try {
                text.handle(envelope.imeComposition)
            } catch (e: Exception) {
                log.warn("putting a composition into the editor failed", e)
            }
            Envelope.BodyCase.IME_COMMIT -> try {
                text.handle(envelope.imeCommit)
            } catch (e: Exception) {
                log.warn("typing committed text failed", e)
            }
            Envelope.BodyCase.IME_DELETE_SURROUNDING -> try {
                text.handle(envelope.imeDeleteSurrounding)
            } catch (e: Exception) {
                log.warn("deleting text around the cursor failed", e)
            }
            Envelope.BodyCase.IME_SET_SELECTION -> try {
                text.handle(envelope.imeSetSelection)
            } catch (e: Exception) {
                log.warn("selecting text in the editor failed", e)
            }
            Envelope.BodyCase.IME_SET_COMPOSING_REGION -> try {
                text.handle(envelope.imeSetComposingRegion)
            } catch (e: Exception) {
                log.warn("making text the composition again failed", e)
            }
            else -> return false
        }
        return true
    }

    /** Takes the frame if it is about web links or a file from the host. False for any other frame. */
    private fun linksOrFiles(frame: ByteArray): Boolean {
        val envelope = try {
            Envelope.parseFrom(frame)
        } catch (e: InvalidProtocolBufferException) {
            return false
        }
        return try {
            links.handle(envelope) || files.handle(envelope) || accessibilityExport.handle(envelope)
        } catch (e: Exception) {
            log.warn("acting on a link, file or accessibility frame from the host failed", e)
            true
        }
    }

    /**
     * An app opened [url] through the agent's browser activity: it goes to the host, or opens
     * in a browser in the guest when links stay there or the host cannot be reached. Called
     * from any thread.
     */
    fun openLink(url: String?) {
        scheduler.post { links.open(url, channel.connected) }
    }

    /**
     * An app started printing [document]: the host opens its print dialog for it. Called from
     * any thread.
     */
    fun startPrint(document: AppPrintDocument) {
        scheduler.post { printer.started(document) }
    }

    /**
     * Android's location manager bound the network location provider ([sink]), or let it go
     * (null). Called from any thread.
     */
    fun networkLocationProvider(sink: NetworkLocationSink?) {
        scheduler.post {
            networkLocation.sink = sink ?: NetworkLocationSink.NONE
            if (sink == null) networkLocation.request(false, 0)
        }
    }

    /**
     * Android wants network locations every [intervalMillis], or none ([active] false); the
     * host is asked for its location while it does. Called from any thread.
     */
    fun wantNetworkLocation(active: Boolean, intervalMillis: Long) {
        scheduler.post { networkLocation.request(active, intervalMillis) }
    }

    /** An app looks an address up through Android's geocoder: the host answers. Called from any thread. */
    fun geocode(lookup: GeocodeLookup, answer: GeocodeAnswer) {
        scheduler.post { geocoder.lookup(lookup, answer) }
    }

    /**
     * An app shared [drag] through "Share on PC": it goes to the host's share UI. [drag] is
     * released once the host has its files, or at once when it cannot be shared. Called from
     * any thread.
     */
    fun share(drag: GuestDrag, title: String, packageName: String, appLabel: String) {
        dragOut.share(drag, title, packageName, appLabel) { channel.connected }
    }

    /**
     * The launches Android refused while the user's storage was locked, by app: nearly every app is
     * missing then. The agent's thread alone touches it.
     */
    private val heldLaunches = LinkedHashMap<String, ByteArray>()

    /**
     * Has the launch that [frame] asks for tried again when the storage opens. The host sends it as
     * soon as Android has booted, which is before that, and an app the user opened is not lost for it.
     * An app asked for again keeps its last launch only.
     */
    private fun launchOnceOpen(packageName: String, frame: ByteArray) {
        if (packageName.isEmpty()) return
        val waiting = heldLaunches.isNotEmpty()
        heldLaunches.remove(packageName)
        heldLaunches[packageName] = frame
        log.info("$packageName opens as soon as the user's storage is open")
        if (waiting) return
        // Posted even when it is open by now, so that this launch is done with first.
        userStorage.whenOpen {
            scheduler.post {
                val launches = heldLaunches.values.toList()
                heldLaunches.clear()
                launches.forEach { if (handleRequest(it)) requestRefresh() }
            }
        }
    }

    /** Runs [work] on the agent's thread once the user's storage is open, at once when it is. */
    private fun whenStorageOpen(work: () -> Unit) {
        // Open already: it runs as part of this call, which is on the agent's thread.
        val calling = Thread.currentThread()
        userStorage.whenOpen { if (Thread.currentThread() === calling) work() else scheduler.post(work) }
    }

    /** Reports the guest's memory if the frame asks for it. False for any other frame. */
    private fun memoryRequest(frame: ByteArray): Boolean {
        val envelope = try {
            Envelope.parseFrom(frame)
        } catch (e: InvalidProtocolBufferException) {
            return false
        }
        if (envelope.bodyCase != Envelope.BodyCase.REQUEST_GUEST_MEMORY) return false
        val reporter = memoryReporter
        if (reporter == null) {
            log.warn("the host asked for the guest's memory, which this agent does not read")
        } else {
            try {
                reporter.report()
            } catch (e: Exception) {
                log.warn("reporting the guest's memory failed", e)
            }
        }
        return true
    }

    /**
     * When the host closes an app's last task window, has [closedApps] read what the app holds
     * first: removing the task ends its processes, so read afterwards their memory would already
     * be free and the close would seem to give nothing back.
     */
    private fun noteClosing(frame: ByteArray) {
        val envelope = try {
            Envelope.parseFrom(frame)
        } catch (e: InvalidProtocolBufferException) {
            return
        }
        if (envelope.bodyCase != Envelope.BodyCase.CLOSE_TASK) return
        val taskId = envelope.closeTask.taskId
        val packageName = reporter.reportedPackage(taskId) ?: return
        val others = reporter.reported.any { it != taskId && reporter.reportedPackage(it) == packageName }
        if (others || packageName == ownPackage) return
        try {
            closedApps.closing(packageName)
        } catch (e: Exception) {
            log.warn("could not read what $packageName holds before its window closes", e)
        }
    }

    /**
     * Ends an app when the host says Stop (StopApp), even one a widget or a foreground service
     * keeps running. False for any other frame.
     */
    private fun stopRequest(frame: ByteArray): Boolean {
        val envelope = try {
            Envelope.parseFrom(frame)
        } catch (e: InvalidProtocolBufferException) {
            return false
        }
        if (envelope.bodyCase != Envelope.BodyCase.STOP_APP) return false
        val packageName = envelope.stopApp.packageName
        if (packageName.isEmpty() || packageName == ownPackage) {
            log.warn("the host asked to stop ${packageName.ifEmpty { "no app" }}, which is not an app it can stop")
        } else {
            closedApps.stop(packageName, force = true)
        }
        return true
    }

    private fun requestRefresh() {
        if (refreshPending) return
        refreshPending = true
        scheduler.post {
            refreshPending = false
            refresh()
        }
    }

    /**
     * Reads the tasks, gives them the sizes the host asked for, moves app tasks that overlap
     * apart, and reports them. A task that is being moved or resized is reported at the
     * bounds it is going to, so the host never hears of two app tasks that overlap, and a
     * window hears at once that its task is taking its size.
     */
    private fun refresh() {
        val read = try {
            tasks.snapshot()
        } catch (e: Exception) {
            log.warn("reading the running tasks failed", e)
            return
        }
        // Every change to a task's stack is followed, connected or not, so the back arrow
        // knows which screens below the top the user saw.
        val now = backClock()
        backStacks.retain(read.map { it.taskId })
        val stacked = read.map { task ->
            val stack = task.stack ?: return@map task
            task.copy(canGoBack = backStacks.update(task.taskId, stack, now))
        }
        // A task whose app left freeform goes back to its window when the host says so, and is
        // reported at its window's bounds from the start.
        val (running, windowing) = fullScreenHolds.apply(stacked)
        // An activity the task's window took another size for has finished on an image whose
        // framework cannot return the task: the task takes its size from before.
        for (back in returnSizes.apply(stacked)) {
            log.info("task ${back.taskId} returns to ${back.width}x${back.height}: the activity it was sized for has finished")
            arranger.resize(back.taskId, Size(back.width, back.height), live = false)
        }
        // Bluetooth is on while an app that uses it has a window (or works without one, which
        // BluetoothUse follows itself), connected or not.
        try {
            bluetoothUse.tasks(running.mapNotNull { it.packageName }.toSet())
        } catch (e: Exception) {
            log.warn("following which open apps use Bluetooth failed", e)
        }
        for (change in windowing) {
            val done = when (change) {
                is WindowingChange.ToFreeform -> actions.setWindowingMode(change.taskId, change.bounds)
                is WindowingChange.ToFullscreen -> actions.setWindowingMode(change.taskId, null)
            }
            if (!done) log.warn("could not change the windowing mode of task ${change.taskId}: the framework refused or lacks the call")
        }
        for (task in running) trace.boundsRead(task.taskId, task.bounds.right - task.bounds.left, task.bounds.bottom - task.bounds.top)
        // A font scale the host asked for waits while an app that would be restarted for it
        // is open.
        settingsSync.tasksRunning(restartedByFontScale(running))
        val arranging = System.nanoTime()
        val bounds = arranger.arrange(running.filter(reporter::reportable))
        for ((taskId, to) in arranger.resizedTo) trace.asked(taskId, to.right - to.left, to.bottom - to.top)
        trace.applied((System.nanoTime() - arranging) / 1_000_000.0)
        if (arranger.waiting) checkMoves()
        if (!channel.connected) return
        // Whether a task starts below the title bar, or draws in it with the contract forced on
        // its app, is settled when it is first seen here.
        val taskPackages = running.associate { it.taskId to it.packageName }
        val below = belowTitleBar.tasks(taskPackages)
        // Below the title bar wins over the forced contract, and an app that asks for the
        // transparent caption itself keeps what it asked for, its own controls included.
        val contract = titleBarContract.tasks(taskPackages) - below
        // A framework that cannot find a window's controls in its band leaves the app as it is:
        // forced, its tabs would sit in a band that only drags the window.
        val forced: Set<Int> = if (contract.isEmpty() || !captionBands.available) {
            emptySet()
        } else {
            running.filter { it.taskId in contract && !it.transparentCaption }.map { it.taskId }.toSet()
        }
        forcedTasks = forced
        // An app that draws in the title bar by the contract itself gets the insets of
        // Android's own desktop windows, and is then like any app that asks for the transparent
        // caption: its own controls. A forced or below title bar choice wins.
        val desktop = desktopCaption.tasks(taskPackages) - below - contract
        forcedDensity.running(running.map { it.taskId }.toSet())
        val forcedDensityAvailable = forcedDensity.available
        val placedTasks = running.map { task ->
            val placed = bounds[task.taskId]
            val bounded = if (placed == null || placed == task.bounds) task else task.copy(bounds = placed)
            val moved = if (forcedDensityAvailable) bounded.copy(forcedDensityAvailable = true) else bounded
            if (moved.taskId in below) {
                // The user's switch wins over an app that asks to draw its own title bar: the
                // whole band is the host's, and the app has no controls in it.
                return@map moved.copy(belowTitleBar = true, transparentCaption = false, captionInteractive = emptyList())
            }
            if (moved.taskId in forced) {
                // Drawn as if the app had asked: its controls are what its windows found in the
                // band and reported as their system gesture exclusion there. The host is told the
                // contract is forced: the app draws its top bar from the window's left edge, so
                // the window leaves out its icon's cell.
                val controls = captions.controls(moved.taskId, moved.bounds, true, exclusion)
                return@map moved.copy(
                    transparentCaption = true,
                    titleBarContractForced = true,
                    captionInteractive = controls,
                )
            }
            val controls = captions.controls(moved.taskId, moved.bounds, moved.transparentCaption, exclusion)
            if (controls.isEmpty()) moved else moved.copy(captionInteractive = controls)
        }
        reporter.update(placedTasks, arranger.display)
        pastFirstScreen = placedTasks.filter { it.canGoBack }.map { it.taskId }.toSet()
        val reported = reporter.reported
        val told = reported.mapNotNull { taskId -> reporter.reportedBounds(taskId)?.let { taskId to it } }.toMap()
        // A task's band is given as soon as the host is told of it, before its window has
        // opened and said how high its title bar is, so the app's first screen lays out below it.
        val titled = placedTasks.filter { it.taskId in told && !it.fullscreen && !it.pictureInPicture }
        captions.update(
            told,
            placedTasks.filter { it.transparentCaption && it.taskId !in forced }.map { it.taskId }.toSet(),
            awaiting = titled.associate { it.taskId to it.densityDpi },
            opaque = below,
            forced = forced,
            desktop = desktop,
        )
        // The windows of the forced tasks find their controls in the band, as high as it is now;
        // a task with no band (full screen) has none.
        captionBands.update(
            forced.associateWith { taskId ->
                told[taskId]?.let { at -> captions.bandOf(taskId, at) }?.let { band -> band.bottom - band.top } ?: 0
            },
            running.map { it.taskId }.toSet(),
        )
        // The overlays go with every report of the tasks: after a new connection, and with the
        // display's size once it is known.
        try {
            overlays.update(lastWindows, arranger.display, overlayWindows.density())
            dialogFocus.gone()
        } catch (e: Exception) {
            log.warn("reporting the app overlay windows failed", e)
        }
        syncInputBounds()
        val packages = reported.mapNotNull(reporter::reportedPackage).toSet()
        // An app whose overlay is on the screen is open, though it has no task.
        // An app with an activity in any task (under a permission dialog it opened, or on top
        // of another app's task) is open too, though no task the host was told of is its own.
        closedApps.tasks(packages + overlays.packages, inTasks = running.flatMap { it.activityPackages }.toSet())
        // Every task's app keeps its processes, a task the host was not told of included.
        cachedProcesses?.tasks(packages + overlays.packages + running.mapNotNull { it.packageName })
        appSound.tasks(packages, reporter.focusedTask()?.let(reporter::reportedPackage))
        hiddenApps.tasks(reported.mapNotNull { taskId -> reporter.reportedPackage(taskId)?.let { taskId to it } }.toMap())
    }

    /**
     * Reads the tasks again shortly: a move or a resize does not always call the task stack
     * listener.
     */
    private fun checkMoves() {
        if (checkPending) return
        checkPending = true
        val interval = arranger.checkIntervalMillis
        scheduler.postDelayed(interval) {
            checkPending = false
            arranger.tick(interval)
            requestRefresh()
        }
    }

    private companion object {
        const val RETRY_MILLIS = 1000L

        /** How long the thread that draws widget previews waits for more before it ends. */
        const val PREVIEW_THREAD_IDLE_SECONDS = 30L

        /** How long a frame from another thread waits for the agent's thread to send it. */
        const val SEND_WAIT_MILLIS = 10_000L
    }
}
