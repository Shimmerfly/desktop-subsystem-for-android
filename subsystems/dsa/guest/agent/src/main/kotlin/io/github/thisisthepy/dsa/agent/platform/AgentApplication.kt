package io.github.thisisthepy.dsa.agent.platform

import android.app.Application
import android.os.HandlerThread
import android.os.Process
import io.github.thisisthepy.dsa.agent.Agent
import io.github.thisisthepy.dsa.agent.OnFirstUse
import io.github.thisisthepy.dsa.agent.R
import io.github.thisisthepy.dsa.agent.memory.FreeHeap
import io.github.thisisthepy.dsa.agent.tasks.KeptDrawings
import io.github.thisisthepy.dsa.agent.tasks.TaskTokens
import io.github.thisisthepy.dsa.agent.trace.FrameStatsTrace
import io.github.thisisthepy.dsa.agent.trace.InputTrace
import io.github.thisisthepy.dsa.agent.trace.SurfaceFlingerTrace

/**
 * The agent's process. The activity manager starts it at boot because it is persistent, and
 * starts it again if it dies; the agent runs on a thread of its own from here.
 */
class AgentApplication : Application() {
    override fun onCreate() {
        super.onCreate()
        // The agent's thread gives tasks the sizes their windows ask for and tells the host
        // where its tasks are, which the user waits on while resizing a window. At the default
        // priority it lost the processors to the app being resized, whose UI and render threads
        // the framework raises above THREAD_PRIORITY_DISPLAY: on a guest with two processors,
        // handing a size to the framework took 15 ms while the guest was quiet and 200 to
        // 300 ms while the app was busy laying itself out and having its tree read. It runs at
        // the priority of the window manager's own display threads.
        val thread = HandlerThread("dsa-agent", Process.THREAD_PRIORITY_DISPLAY).apply { start() }
        // Pointer input has a thread of its own, at the priority of the framework's input
        // threads, so it waits neither behind the agent's binder calls nor behind apps.
        val input = HandlerThread("dsa-input", Process.THREAD_PRIORITY_URGENT_DISPLAY).apply { start() }
        val log = AndroidLog
        val traced = inputTraceRequested()
        // Reading an app's frame timings is a binder call that can take tens of milliseconds,
        // so it has a thread of its own, made only when the trace is on.
        val frameTrace = if (traced) {
            val reads = HandlerThread("dsa-frame-trace").apply { start() }
            val surfaceFlinger = SurfaceFlingerTrace(
                log,
                list = AndroidFrameStats::surfaceFlingerLayers,
                latency = AndroidFrameStats::surfaceFlingerLatency,
            )
            FrameStatsTrace(
                log,
                enabled = true,
                scheduler = HandlerScheduler(reads.looper),
                dump = AndroidFrameStats::dump,
                surfaceFlinger = surfaceFlinger,
            )
        } else {
            null
        }
        // What the two below read takes memory for a moment, which goes back as the last of them ends.
        val freeHeap = FreeHeap(log, AndroidFreeHeap::letGo)
        val slowReads = java.util.concurrent.ThreadPoolExecutor(
            0,
            1,
            SLOW_READS_IDLE_SECONDS,
            java.util.concurrent.TimeUnit.SECONDS,
            java.util.concurrent.LinkedBlockingQueue(),
        ) { work -> Thread(freeHeap.after(work), "dsa-agent-reads") }
        // The name and icon an app's window waits for are read on another, so they wait behind none
        // of those. It ends the same way.
        val appInfoReads = java.util.concurrent.ThreadPoolExecutor(
            0,
            1,
            SLOW_READS_IDLE_SECONDS,
            java.util.concurrent.TimeUnit.SECONDS,
            java.util.concurrent.LinkedBlockingQueue(),
        ) { work ->
            val reads = freeHeap.after(work)
            Thread({
                Process.setThreadPriority(Process.THREAD_PRIORITY_DISPLAY)
                reads.run()
            }, "dsa-app-info")
        }
        // The icons as the windows have them, and as the list of installed apps has them.
        val drawings = java.io.File(cacheDir, "app-drawings")
        val windowDrawings = KeptDrawings(java.io.File(drawings, "windows"), log)
        val listDrawings = KeptDrawings(java.io.File(drawings, "list"), log)
        val dragCatcher = AndroidDragCatcher(this, log)
        val installer = AndroidPackageInstaller(this, log)
        val uninstaller = AndroidPackageUninstaller(this, log)
        val taskTokens = TaskTokens()
        val agent = Agent(
            ownPackage = packageName,
            tasks = AndroidTaskSource(this, log, taskTokens),
            actions = AndroidTaskActions(this, log, taskTokens),
            locator = BinderChannelLocator(log),
            windowing = AndroidWindowing(this),
            injector = AndroidInputInjector(this),
            pointerCaptureWindows = AndroidPointerCapture(this, log),
            scheduler = HandlerScheduler(thread.looper),
            log = log,
            apps = AndroidAppInfoSource(this, log, windowDrawings),
            editor = { HostInputMethod.connection },
            editorFocused = { HostInputMethod.editorFocused },
            gestureExclusion = AndroidGestureExclusion(log),
            overlayWindows = AndroidOverlayWindows(log),
            bluetooth = AndroidBluetooth(this, log),
            unhandledKeys = AndroidUnhandledKeys(this, log),
            textKeys = AndroidTextKeys(),
            inputMethods = AndroidInputMethodSetup(this),
            power = AndroidDevicePower(this, log),
            // `setprop log.tag.DsaResizeTrace D` turns on the per-stage resize trace lines.
            trace = io.github.thisisthepy.dsa.agent.trace.ResizeTrace(log, detailed = {
                android.util.Log.isLoggable("DsaResizeTrace", android.util.Log.DEBUG)
            }),
            launcherApps = AndroidLauncherApps(this, log, listDrawings) { installed ->
                windowDrawings.only(installed)
                listDrawings.only(installed)
            },
            shortcuts = AndroidShortcuts(this, log),
            memory = AndroidMemorySource(this),
            inputScheduler = HandlerScheduler(input.looper),
            inputFrames = AndroidFrames(AndroidLog),
            inputTrace = InputTrace(log, enabled = traced),
            frameTrace = frameTrace,
            touchSounds = AndroidTouchSounds(this),
            systemSettings = AndroidSystemSettings(this),
            deviceName = AndroidDeviceName(this),
            adbSetting = AndroidAdbSetting(this),
            browserRole = AndroidBrowserRole(this, log),
            guestBrowser = AndroidGuestBrowser(this, log),
            fileStore = io.github.thisisthepy.dsa.agent.files.TransferStore(hostFilesDir(this)),
            fileOpener = AndroidFileOpener(this),
            mediaScan = AndroidMediaScan(this),
            trustStoreNotice = AndroidTrustStoreNotice(this),
            clipboard = AndroidClipboard(this, log),
            notifications = AndroidNotifications(this, log),
            media = AndroidMediaSessions(this, log, android.os.Handler(thread.looper)),
            stopper = AndroidAppStopper(this, log),
            packageInstaller = installer,
            expansionFiles = AndroidExpansionFiles(
                java.io.File(cacheDir, "expansion-files"),
                @Suppress("DEPRECATION") android.os.Environment.getExternalStorageDirectory(),
                log,
            ),
            packageUninstaller = uninstaller,
            installPolicy = AndroidInstallPolicyPort(this, log),
            lockSettings = AndroidLockSettings(this, log),
            userStorage = AndroidUserStorage(this),
            packageReinstaller = AndroidPackageReinstaller(this, installer, uninstaller, AndroidApks()),
            crashRecords = AndroidCrashRecords(this, log),
            arm64Supported = { "arm64-v8a" in android.os.Build.SUPPORTED_64_BIT_ABIS },
            packages = AndroidPackageInfo(this),
            googleDeviceId = AndroidGoogleDeviceId(this),
            appData = AndroidAppData(this),
            componentStates = AndroidComponentStates(this),
            widgets = AndroidWidgets(this, log),
            appProcesses = AndroidAppProcesses(this),
            backgroundProcesses = AndroidBackgroundProcesses(this),
            widgetStore = AndroidWidgetStore(this),
            accessibility = AndroidAccessibilitySource(this, log),
            // Reading an app's accessibility tree waits on the app's UI thread for each node,
            // so it has a thread of its own and never holds up the host's requests. Nothing is read
            // until a program of the host's reads an app, and the threads are made then.
            accessibilityReader = OnFirstUse {
                HandlerScheduler(HandlerThread("dsa-accessibility").apply { start() }.looper)
            },
            // What a screen reader waits for (which node the focus moved to) is asked on a
            // thread of its own, so it never waits behind a tree read on the reader's.
            accessibilityFocusReader = OnFirstUse {
                HandlerScheduler(
                    HandlerThread("dsa-accessibility-focus", Process.THREAD_PRIORITY_DISPLAY).apply { start() }.looper,
                )
            },
            diagnostics = AndroidDiagnostics(this),
            deviceNetwork = AndroidDeviceNetwork(this, mainLooper),
            privateDns = AndroidPrivateDns(this),
            dragCatcher = dragCatcher,
            backupManager = AndroidBackupManager(this, log),
            languageSetup = AndroidLanguageServicesSetup(this),
            appAudio = AndroidAppAudio(this, log),
            appVolumes = AndroidAppVolumeStore(this),
            appMemory = AndroidAppMemory(),
            speedUndoPort = AndroidSpeedUndo(this, android.os.Handler(thread.looper)),
            shareNotice = { reason ->
                val main = android.os.Handler(mainLooper)
                main.post {
                    val text = if (reason.isBlank()) {
                        getString(R.string.share_unavailable)
                    } else {
                        getString(R.string.share_failed, reason)
                    }
                    android.widget.Toast.makeText(this, text, android.widget.Toast.LENGTH_LONG).show()
                }
            },
            // The guest's memory and the launcher's apps are read on a thread of their own,
            // which ends after a short idle time: each read took most of a second, and the
            // agent's thread answers the host's sizes and requests meanwhile.
            reads = { work -> slowReads.execute(work) },
            appInfoReads = { work -> appInfoReads.execute(work) },
        )
        AgentApplication.agent = agent
        HostInputMethod.onCursor = { rect -> agent.cursorMoved(rect.left, rect.top, rect.right, rect.bottom) }
        HostInputMethod.onEditor = { state -> agent.editorChanged(state) }
        HostInputMethod.onRestart = { state -> agent.editorRestarted(state) }
        agent.start()
        dragCatcher.start()
        io.github.thisisthepy.dsa.agent.gapps.GoogleAppsCompile(
            AndroidGoogleAppsCompile(this),
            android.os.SystemClock::elapsedRealtime,
            log,
        ).start()
        // The host's passkeys stay a credential provider whatever another provider writes.
        AndroidCredentialSetup(this, log).start()
        // Starting windows draw on a thread of their own, so a slow app theme never holds up
        // the agent's work or the home activity on the main thread.
        val splash = HandlerThread("dsa-splash").apply { start() }
        AndroidStartingWindows(this, splash.looper, log).start()
    }

    companion object {
        /** The running agent, for the link activity, which runs in the same process. */
        @Volatile
        var agent: Agent? = null
            private set

        /** How long the thread for slow reads waits for more before it ends. */
        private const val SLOW_READS_IDLE_SECONDS = 30L
    }

    /** SystemProperties is not in the SDK and is called by reflection; off when it fails. */
    private fun inputTraceRequested(): Boolean = try {
        Class.forName("android.os.SystemProperties")
            .getMethod("get", String::class.java)
            .invoke(null, InputTrace.PROPERTY) == "1"
    } catch (e: ReflectiveOperationException) {
        false
    }
}
