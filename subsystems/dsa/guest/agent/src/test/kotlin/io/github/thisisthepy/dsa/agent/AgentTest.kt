package io.github.thisisthepy.dsa.agent

import android.view.MotionEvent
import io.github.thisisthepy.dsa.agent.tasks.ScreenDp
import io.github.thisisthepy.dsa.agent.tasks.TaskBounds
import io.github.thisisthepy.dsa.agent.tasks.TaskKind
import io.github.thisisthepy.dsa.agent.tasks.TaskSource
import io.github.thisisthepy.dsa.agent.windowing.Size
import io.github.thisisthepy.dsa.agent.windowing.WINDOWING_MODE_FREEFORM
import io.github.thisisthepy.dsa.control.v1.CloseTask
import io.github.thisisthepy.dsa.control.v1.Envelope
import io.github.thisisthepy.dsa.control.v1.ImeCommit
import io.github.thisisthepy.dsa.control.v1.ImeComposition
import io.github.thisisthepy.dsa.control.v1.ImeInputKind
import io.github.thisisthepy.dsa.control.v1.KeyAction
import io.github.thisisthepy.dsa.control.v1.KeyEvent
import io.github.thisisthepy.dsa.control.v1.LaunchApp
import io.github.thisisthepy.dsa.control.v1.ResizeTask
import io.github.thisisthepy.dsa.control.v1.SetTaskDensity
import io.github.thisisthepy.dsa.control.v1.TaskUpdated
import io.github.thisisthepy.dsa.agent.requests.ResizeOutcome
import io.github.thisisthepy.dsa.control.v1.PointerAction
import io.github.thisisthepy.dsa.control.v1.PointerEvent
import io.github.thisisthepy.dsa.control.v1.PointerTool
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AgentTest {
    private val scheduler = FakeScheduler()
    private val tasks = FakeTasks()
    private val actions = FakeActions()
    private val locator = FakeLocator()
    private val daemon = FakeEndpoint()
    private val windowing = FakeWindowing()
    private val log = RecordingLog()
    private val injector = FakeInjector()

    // Where Android's freeform launch put both Settings and Clock on a real machine.
    private val defaultPlace = TaskBounds(686, 53, 1234, 1027)

    private val editor = io.github.thisisthepy.dsa.agent.input.FakeEditor()
    private var hostInputMethodSelected = 0

    private fun started(source: TaskSource = tasks): Agent {
        locator.up = daemon
        val agent = Agent(
            AGENT, source, actions, locator, windowing, injector, scheduler, log,
            editor = { editor },
            inputMethods = { hostInputMethodSelected++ },
        )
        agent.start()
        scheduler.runDue()
        return agent
    }

    /**
     * The task reports [endpoint] heard, alone. A connection also carries what other parts of
     * the agent tell the host at once (the apps' sound streams, the request for the host's
     * voices), which these tests are not about.
     */
    private fun taskUpdates(endpoint: FakeEndpoint = daemon) =
        endpoint.sentMessages().filter { it.hasTaskUpdated() }.map { it.taskUpdated }

    @Test
    fun fr2_the_agent_tells_the_daemon_it_is_there_each_time_it_connects() {
        started()
        assertEquals(1, daemon.connectionsAnnounced)
    }

    @Test
    fun fr36_the_agent_asks_for_androids_lock_again_when_android_has_booted_or_an_app_does_not_start() {
        var booted: () -> Unit = {}
        val storage = object : io.github.thisisthepy.dsa.agent.lock.UserStorage {
            override fun whenBooted(done: () -> Unit) {
                booted = done
            }

            override val open = false
            override fun whenOpen(ready: () -> Unit) = Unit
        }
        val unlocked = java.util.concurrent.CountDownLatch(1)
        val locked = object : io.github.thisisthepy.dsa.agent.lock.LockCalls {
            override fun hasLock() = true
            override fun set(credential: ByteArray) = false
            override fun clear(credential: ByteArray) = false
            override fun unlock(credential: ByteArray): Boolean {
                unlocked.countDown()
                return true
            }
            override fun attest(credential: ByteArray, operationId: Long): ByteArray? = null
            override fun enrollFinger(credential: ByteArray) = true
        }
        locator.up = daemon
        Agent(
            AGENT, tasks, actions, locator, windowing, injector, scheduler, log,
            lockSettings = locked, userStorage = storage,
        ).start()
        scheduler.runDue()
        fun questions() = daemon.sentMessages().filter { it.hasHostLockRequest() }.map { it.hostLockRequest.requestId }
        assertEquals(1, questions().size)

        // The first answer was lost on the way.
        booted()
        scheduler.runDue()
        assertEquals(2, questions().size)
        daemon.deliver(
            Envelope.newBuilder().setLaunchApp(LaunchApp.newBuilder().setPackageName("org.example.mail")).build().toByteArray(),
        )
        scheduler.runDue()
        assertEquals(3, questions().size)

        // The answer comes on the agent's thread, and Android's lock opens off it.
        daemon.deliver(
            Envelope.newBuilder().setHostLock(
                io.github.thisisthepy.dsa.control.v1.HostLock.newBuilder()
                    .setRequestId(questions().last())
                    .setSecured(true)
                    .setCredential(com.google.protobuf.ByteString.copyFrom(ByteArray(32))),
            ).build().toByteArray(),
        )
        scheduler.runDue()
        assertTrue(unlocked.await(10, java.util.concurrent.TimeUnit.SECONDS))
    }

    @Test
    fun nfr4_an_app_opened_before_the_storage_is_open_starts_once_it_opens() {
        val opened = mutableListOf<() -> Unit>()
        val storage = object : io.github.thisisthepy.dsa.agent.lock.UserStorage {
            override var open = false
            override fun whenBooted(done: () -> Unit) = Unit
            override fun whenOpen(ready: () -> Unit) {
                opened += ready
            }
        }
        locator.up = daemon
        Agent(
            AGENT, tasks, actions, locator, windowing, injector, scheduler, log,
            userStorage = storage,
        ).start()
        scheduler.runDue()
        // What waits for the storage besides launches, such as the shared folders.
        val others = opened.size
        fun launch(app: String) {
            daemon.deliver(Envelope.newBuilder().setLaunchApp(LaunchApp.newBuilder().setPackageName(app)).build().toByteArray())
            scheduler.runDue()
        }

        // An app that runs on locked storage starts at once, and is not started again.
        actions.launchable = setOf("org.example.clock")
        launch("org.example.clock")
        // The user clicks twice on one that does not.
        launch("org.example.mail")
        launch("org.example.mail")
        assertEquals(listOf("org.example.clock", "org.example.mail", "org.example.mail"), actions.launched)
        assertEquals(others + 1, opened.size)

        actions.launched.clear()
        actions.launchable = setOf("org.example.clock", "org.example.mail")
        storage.open = true
        opened.last()()
        scheduler.runDue()
        assertEquals(listOf("org.example.mail"), actions.launched)

        // With the storage open, an app that does not start is not tried again.
        actions.launched.clear()
        launch("org.example.gone")
        scheduler.runDue()
        assertEquals(listOf("org.example.gone"), actions.launched)
        assertEquals(others + 1, opened.size)
    }

    @Test
    fun fr3_at_boot_the_display_is_freeform_and_running_app_tasks_are_reported() {
        tasks.running = listOf(appTask(1), appTask(2, packageName = AGENT))

        started()

        assertEquals(WINDOWING_MODE_FREEFORM, windowing.mode)
        assertEquals(listOf(1), taskUpdates().map { it.taskId })
    }

    @Test
    fun fr3_an_agent_that_takes_over_ends_only_the_tasks_that_no_longer_run() {
        // The daemon had not heard of the last agent's death, so it gives this one its tasks.
        tasks.running = listOf(appTask(6))
        started()
        for (task in listOf(4, 6)) {
            daemon.deliver(Envelope.newBuilder().setTaskUpdated(TaskUpdated.newBuilder().setTaskId(task)).build().toByteArray())
        }
        scheduler.runDue()

        val ended = daemon.sentMessages().filter { it.hasTaskRemoved() }.map { it.taskRemoved.taskId }
        assertEquals(listOf(4), ended)
        assertEquals(listOf(6), taskUpdates().map { it.taskId })
    }

    @Test
    fun fr3_a_launched_app_is_reported_once_its_task_appears() {
        started()
        actions.launchable = setOf("org.example.mail")

        daemon.deliver(
            Envelope.newBuilder().setLaunchApp(LaunchApp.newBuilder().setPackageName("org.example.mail")).build().toByteArray(),
        )
        scheduler.runDue()
        assertEquals(listOf("org.example.mail"), actions.launched)

        tasks.change(listOf(appTask(9, packageName = "org.example.mail", label = "Mail", focused = true)))
        scheduler.runDue()

        val update = taskUpdates().single()
        assertEquals(9, update.taskId)
        assertEquals("org.example.mail", update.packageName)
        assertEquals("Mail", update.label)
        assertTrue(update.focused)
    }

    @Test
    fun fr3_closing_a_window_ends_its_task_and_reports_it_removed() {
        tasks.running = listOf(appTask(4))
        started()
        actions.closable = setOf(4)

        daemon.deliver(Envelope.newBuilder().setCloseTask(CloseTask.newBuilder().setTaskId(4)).build().toByteArray())
        scheduler.runDue()
        assertEquals(listOf(4), actions.closed)

        tasks.change(emptyList())
        scheduler.runDue()
        assertEquals(4, daemon.sentMessages().last().taskRemoved.taskId)
    }

    @Test
    fun fr3_a_burst_of_task_changes_is_read_once() {
        var reads = 0
        val counting = object : TaskSource by tasks {
            override fun snapshot() = tasks.snapshot().also { reads++ }
        }
        started(counting)
        reads = 0

        repeat(5) { tasks.change(listOf(appTask(1))) }
        scheduler.runDue()

        assertEquals(1, reads)
    }

    @Test
    fun fr3_after_the_daemon_restarts_the_host_is_told_every_task_again() {
        tasks.running = listOf(appTask(1))
        started()
        locator.up = null
        daemon.die()
        scheduler.runDue()

        val restarted = FakeEndpoint()
        locator.up = restarted
        scheduler.advance(1000)

        assertEquals(listOf(1), taskUpdates(restarted).map { it.taskId })
    }

    @Test
    fun nfr1_the_agent_lets_go_of_its_own_graphics_when_the_hosts_renderer_waits() {
        val told = mutableListOf<Set<Int>>()
        val memory = object : io.github.thisisthepy.dsa.agent.memory.AppMemoryPort {
            override fun trim(packageName: String, level: io.github.thisisthepy.dsa.agent.memory.TrimLevel) = Unit
            override fun releaseOwnGraphics(processIds: Set<Int>) {
                told += processIds
            }
        }
        locator.up = daemon
        Agent(AGENT, tasks, actions, locator, windowing, injector, scheduler, log, appMemory = memory).start()
        scheduler.runDue()
        val waits = io.github.thisisthepy.dsa.control.v1.GraphicsWaits.newBuilder().addProcessIds(40).addProcessIds(41)
        daemon.deliver(Envelope.newBuilder().setGraphicsWaits(waits).build().toByteArray())
        scheduler.runDue()
        assertEquals(listOf(setOf(40, 41)), told)
    }

    private fun launcherApp(packageName: String) =
        io.github.thisisthepy.dsa.agent.tasks.LauncherApp(packageName, packageName.substringAfterLast('.'), byteArrayOf(1))

    private fun startedWithApps(apps: FakeLauncherApps): Agent {
        locator.up = daemon
        val agent = Agent(AGENT, tasks, actions, locator, windowing, injector, scheduler, log, launcherApps = apps)
        agent.start()
        scheduler.runDue()
        return agent
    }

    private fun listed(endpoint: FakeEndpoint) =
        endpoint.sentMessages().filter { it.hasInstalledApps() }.map { it.installedApps.packageNamesList }

    @Test
    fun fr7_the_installed_apps_go_to_the_host_when_the_channel_connects() {
        val apps = FakeLauncherApps().apply { installed = listOf(launcherApp("org.example.clock")) }

        startedWithApps(apps)

        assertEquals(listOf("org.example.clock"), daemon.sentMessages().filter { it.hasInstalledApp() }.map { it.installedApp.packageName })
        assertEquals(listOf(listOf("org.example.clock")), listed(daemon))
    }

    @Test
    fun fr4_listing_the_launchers_apps_does_not_hold_the_agents_thread() {
        // Drawing every app's icon and reading its sizes and shortcuts took most of a second
        // when the host connected, and a window's new size waited behind it. The apps are read
        // elsewhere; the agent's thread only sends what was read.
        val apps = FakeLauncherApps().apply {
            installed = listOf(launcherApp("org.example.clock"))
            unlisted = listOf(io.github.thisisthepy.dsa.agent.tasks.UnlistedApp("org.example.keyboard", "Keyboard", 10_200))
        }
        val newChat = io.github.thisisthepy.dsa.agent.tasks.LauncherShortcut("new-chat", "New chat", dynamic = true)
        val shortcuts = FakeShortcuts().apply { byPackage = mapOf("org.example.clock" to listOf(newChat)) }
        val reads = mutableListOf<() -> Unit>()
        locator.up = daemon
        Agent(
            AGENT, tasks, actions, locator, windowing, injector, scheduler, log,
            launcherApps = apps,
            shortcuts = shortcuts,
            reads = { work -> reads += work },
        ).start()
        scheduler.runDue()

        // Connected, with the apps still being read: the agent's thread is free.
        assertEquals(1, reads.size)
        assertTrue(listed(daemon).isEmpty())

        // The host asks for the list meanwhile: it is read again once the first read is sent.
        daemon.deliver(
            Envelope.newBuilder()
                .setRefreshApps(io.github.thisisthepy.dsa.control.v1.RefreshApps.getDefaultInstance())
                .build().toByteArray(),
        )
        scheduler.runDue()
        assertEquals(1, reads.size)

        // The icons of the apps no launcher lists are drawn there too.
        assertTrue(apps.drawn.isEmpty())
        reads.removeAt(0)()
        assertEquals(listOf("org.example.keyboard"), apps.drawn)
        scheduler.runDue()
        assertEquals(listOf(listOf("org.example.clock")), listed(daemon))
        assertEquals("org.example.clock", daemon.sentMessages().single { it.hasAppShortcuts() }.appShortcuts.packageName)
        assertEquals(1, reads.size)
        reads.removeAt(0)()
        scheduler.runDue()
        assertEquals(listOf(listOf("org.example.clock"), listOf("org.example.clock")), listed(daemon))
        assertTrue(reads.isEmpty())
        // The host has it already.
        assertEquals(listOf("org.example.keyboard"), apps.drawn)
    }

    @Test
    fun fr7_installing_and_removing_an_app_reaches_the_host() {
        val apps = FakeLauncherApps().apply { installed = listOf(launcherApp("org.example.clock")) }
        startedWithApps(apps)

        apps.change(listOf(launcherApp("org.example.clock"), launcherApp("org.example.maps")))
        scheduler.runDue()
        apps.change(listOf(launcherApp("org.example.maps")))
        scheduler.runDue()

        assertEquals(
            listOf(
                listOf("org.example.clock"),
                listOf("org.example.clock", "org.example.maps"),
                listOf("org.example.maps"),
            ),
            listed(daemon),
        )
    }

    @Test
    fun fr7_after_the_daemon_restarts_the_host_is_told_every_app_again() {
        val apps = FakeLauncherApps().apply { installed = listOf(launcherApp("org.example.clock")) }
        startedWithApps(apps)
        locator.up = null
        daemon.die()
        scheduler.runDue()

        val restarted = FakeEndpoint()
        locator.up = restarted
        scheduler.advance(1000)

        assertTrue(restarted.sentMessages().any { it.hasInstalledApp() })
        assertEquals(listOf(listOf("org.example.clock")), listed(restarted))
    }

    @Test
    fun fr7_app_shortcuts_are_jump_list_tasks_and_desktop_shortcuts() {
        val apps = FakeLauncherApps().apply { installed = listOf(launcherApp("org.example.chat")) }
        val newChat = io.github.thisisthepy.dsa.agent.tasks.LauncherShortcut("new-chat", "New chat", dynamic = true)
        val shortcuts = FakeShortcuts().apply { byPackage = mapOf("org.example.chat" to listOf(newChat)) }
        locator.up = daemon
        val agent = Agent(
            AGENT, tasks, actions, locator, windowing, injector, scheduler, log,
            launcherApps = apps,
            shortcuts = shortcuts,
        )
        agent.start()
        scheduler.runDue()

        // The app's shortcuts follow the list of apps, so the host builds its jump list.
        val bodies = daemon.sentMessages().map { it.bodyCase }
        assertTrue(bodies.indexOf(Envelope.BodyCase.APP_SHORTCUTS) > bodies.indexOf(Envelope.BodyCase.INSTALLED_APPS))
        val reported = daemon.sentMessages().single { it.hasAppShortcuts() }.appShortcuts
        assertEquals("org.example.chat", reported.packageName)
        assertEquals(listOf("New chat"), reported.shortcutsList.map { it.shortLabel })

        // The app publishes another; the host hears of it.
        shortcuts.change("org.example.chat", listOf(newChat, io.github.thisisthepy.dsa.agent.tasks.LauncherShortcut("ana", "Ana", dynamic = true, rank = 1)))
        scheduler.runDue()
        assertEquals(listOf("new-chat", "ana"), daemon.sentMessages().last { it.hasAppShortcuts() }.appShortcuts.shortcutsList.map { it.id })

        // A jump list task starts its shortcut.
        actions.startableShortcuts = setOf("org.example.chat" to "ana")
        daemon.deliver(
            Envelope.newBuilder()
                .setLaunchShortcut(io.github.thisisthepy.dsa.control.v1.LaunchShortcut.newBuilder().setPackageName("org.example.chat").setShortcutId("ana"))
                .build().toByteArray(),
        )
        scheduler.runDue()
        assertEquals(listOf("org.example.chat" to "ana"), actions.shortcutsLaunched)

        // The app asks to pin a shortcut: the host asks the user, and yes pins it.
        val pin = FakePinRequest("org.example.chat", io.github.thisisthepy.dsa.agent.tasks.LauncherShortcut("ana", "Ana", pinned = true), appLabel = "Chat")
        agent.pinRequested(pin)
        scheduler.runDue()
        val asked = daemon.sentMessages().single { it.hasPinShortcutRequest() }.pinShortcutRequest
        assertEquals("Chat", asked.appLabel)
        assertEquals("ana", asked.shortcut.id)
        daemon.deliver(
            Envelope.newBuilder()
                .setPinShortcutAnswer(io.github.thisisthepy.dsa.control.v1.PinShortcutAnswer.newBuilder().setRequestId(asked.requestId).setAccepted(true))
                .build().toByteArray(),
        )
        scheduler.runDue()
        assertEquals(1, pin.accepted)
    }

    @Test
    fun fr3_two_apps_launched_at_the_same_place_get_places_of_their_own() {
        tasks.running = listOf(appTask(4, bounds = defaultPlace))
        started()

        tasks.change(listOf(appTask(5, bounds = defaultPlace), appTask(4, bounds = defaultPlace)))
        scheduler.runDue()

        val target = TaskBounds(0, 0, 548, 974)
        assertEquals(listOf(5 to target), actions.moved)
        // The host never hears of the two tasks overlapping: the moving task is reported at
        // the place it is going to.
        val reported = taskUpdates().associate { it.taskId to it.bounds }
        assertEquals(686, reported.getValue(4).left)
        assertEquals(0, reported.getValue(5).left)
        assertEquals(548, reported.getValue(5).right)
    }

    @Test
    fun fr3_a_moved_task_is_not_moved_or_reported_again_once_it_lands() {
        tasks.running = listOf(appTask(4, bounds = defaultPlace), appTask(5, bounds = defaultPlace))
        started()
        val sent = daemon.sent.size

        // The window manager applies the move after the call returns, without telling the
        // task stack listener; the agent's next check sees it.
        tasks.running = listOf(appTask(4, bounds = defaultPlace), appTask(5, bounds = TaskBounds(0, 0, 548, 974)))
        scheduler.advance(2000)

        assertEquals(1, actions.moved.size)
        assertEquals(sent, daemon.sent.size)
    }

    @Test
    fun fr3_a_move_that_never_lands_is_given_up_and_the_task_reported_where_it_is() {
        tasks.running = listOf(appTask(4, bounds = defaultPlace), appTask(5, bounds = defaultPlace))
        started()

        scheduler.advance(5000)

        assertEquals(1, actions.moved.size)
        val last = daemon.sentMessages().last().taskUpdated
        assertEquals(5, last.taskId)
        assertEquals(686, last.bounds.left)
        assertTrue(log.lines.any { it.startsWith("warn: task 5 did not move") })
    }

    @Test
    fun fr3_a_task_appearing_on_a_full_display_goes_where_it_overlaps_least() {
        val full = listOf(
            appTask(1, bounds = TaskBounds(0, 0, 548, 974)),
            appTask(2, bounds = TaskBounds(548, 0, 1096, 974)),
            appTask(3, bounds = TaskBounds(1096, 0, 1644, 974)),
        )
        tasks.running = full
        started()

        tasks.change(full + appTask(4, bounds = defaultPlace))
        scheduler.runDue()

        assertEquals(listOf(4 to TaskBounds(1371, 105, 1919, 1079)), actions.moved)
        assertTrue(log.lines.any { it.startsWith("warn: the 1919x1079 display has no free place for task 4") })
    }

    @Test
    fun nfr5_a_failed_move_does_not_stop_the_agent() {
        actions.onMove = { _, _ -> throw IllegalArgumentException("cannot resize") }
        tasks.running = listOf(appTask(4, bounds = defaultPlace), appTask(5, bounds = defaultPlace))
        started()
        scheduler.advance(1000)

        assertEquals(1, actions.moved.size)
        assertEquals(listOf(4, 5), taskUpdates().map { it.taskId }.sorted())
    }

    @Test
    fun nfr5_an_unreadable_display_size_leaves_tasks_in_place_and_reported() {
        windowing.size = null
        tasks.running = listOf(appTask(4, bounds = defaultPlace), appTask(5, bounds = defaultPlace))
        started()

        assertTrue(actions.moved.isEmpty())
        assertEquals(listOf(4, 5), taskUpdates().map { it.taskId }.sorted())
    }

    @Test
    fun fr3_the_agents_home_task_gets_no_window_is_never_moved_and_cannot_be_ended() {
        // The agent's own home activity fills the display behind every app task.
        val home = appTask(3, packageName = AGENT, kind = TaskKind.OTHER, bounds = TaskBounds(0, 0, 1920, 1080))
        tasks.running = listOf(appTask(4, bounds = defaultPlace), home)
        actions.closable = setOf(3, 4)
        started()

        daemon.deliver(Envelope.newBuilder().setCloseTask(CloseTask.newBuilder().setTaskId(3)).build().toByteArray())
        resize(3, 800, 600)
        density(3, 320)
        scheduler.runDue()

        assertEquals(listOf(4), daemon.sentMessages().filter { it.hasTaskUpdated() }.map { it.taskUpdated.taskId })
        assertTrue(daemon.sentMessages().none { it.hasAppInfo() && it.appInfo.packageName == AGENT })
        assertTrue(actions.closed.isEmpty())
        assertTrue(actions.moved.isEmpty())
        assertTrue(actions.resized.isEmpty())
    }

    private fun resize(taskId: Int, width: Int, height: Int, live: Boolean = false) = daemon.deliver(
        Envelope.newBuilder()
            .setResizeTask(ResizeTask.newBuilder().setTaskId(taskId).setWidth(width).setHeight(height).setLive(live))
            .build().toByteArray(),
    )

    private fun density(taskId: Int, densityDpi: Int, forced: Boolean = false) = daemon.deliver(
        Envelope.newBuilder()
            .setSetTaskDensity(SetTaskDensity.newBuilder().setTaskId(taskId).setDensityDpi(densityDpi).setForced(forced))
            .build().toByteArray(),
    )

    @Test
    fun fr4_a_forced_density_marks_the_task_and_then_gives_it_the_density() {
        actions.forcedDensity = true
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 400, 300)))
        started()

        density(1, 262, forced = true)
        scheduler.runDue()

        assertEquals(listOf(1 to true), actions.forcedMarks)
        assertEquals(listOf(Triple(1, TaskBounds(0, 0, 400, 300), 262 as Int?)), actions.resized)
    }

    @Test
    fun fr4_an_app_mode_task_moved_to_a_125_percent_monitor_takes_164_dpi_as_its_own_density() {
        // The host gives Chrome's task, moved from a 200% to a 125% monitor, 164 dpi without
        // the forced mark: the agent sets it as the task's own density in the window manager
        // (WindowContainerTransaction.setDensityDpi), which the image's framework then gives to
        // the Display the app reads and to its window contexts. The task is not marked, so a
        // change of density still relaunches an activity that does not handle one.
        actions.forcedDensity = true
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 1000, 750)))
        started()

        density(1, 164)
        scheduler.runDue()

        assertTrue(actions.forcedMarks.none { it.second })
        assertEquals(listOf(Triple(1, TaskBounds(0, 0, 1000, 750), 164 as Int?)), actions.resized)
    }

    /** The display's windows, as a fake SurfaceFlinger lists them, and its listener. */
    private class FakeOverlayWindows : io.github.thisisthepy.dsa.agent.overlays.OverlaySource {
        var listener: ((List<io.github.thisisthepy.dsa.agent.overlays.GuestWindow>) -> Unit)? = null
        var windows = emptyList<io.github.thisisthepy.dsa.agent.overlays.GuestWindow>()

        override fun listen(onChange: (List<io.github.thisisthepy.dsa.agent.overlays.GuestWindow>) -> Unit): Boolean {
            listener = onChange
            onChange(windows)
            return true
        }

        override fun density() = 262

        fun list(now: List<io.github.thisisthepy.dsa.agent.overlays.GuestWindow>) {
            windows = now
            listener?.invoke(now)
        }
    }

    /** FLO's floating lyrics, `width` by `height`, as SurfaceFlinger lists them. */
    private fun floLyrics(width: Int, height: Int) = io.github.thisisthepy.dsa.agent.overlays.GuestWindow(
        identity = "faa9c03",
        packageName = "skplanet.musicmate",
        ownerUid = 10157,
        type = io.github.thisisthepy.dsa.agent.overlays.OverlayRules.TYPE_APPLICATION_OVERLAY,
        surface = TaskBounds(158, 82, 158 + width, 82 + height),
        title = "",
        visible = true,
        focusable = false,
        touchable = true,
        windowName = "faa9c03",
    )

    private fun overlayDensity(overlayId: Int, densityDpi: Int) = daemon.deliver(
        Envelope.newBuilder()
            .setSetOverlayDensity(
                io.github.thisisthepy.dsa.control.v1.SetOverlayDensity.newBuilder().setOverlayId(overlayId).setDensityDpi(densityDpi),
            )
            .build().toByteArray(),
    )

    @Test
    fun fr41_the_host_gives_an_overlay_window_a_density_and_hears_when_its_app_drew_it() {
        actions.overlayDensity = true
        val overlays = FakeOverlayWindows().apply { windows = listOf(floLyrics(318, 86)) }
        locator.up = daemon
        Agent(AGENT, tasks, actions, locator, windowing, injector, scheduler, log, overlayWindows = overlays).start()
        scheduler.runDue()
        val lyrics = io.github.thisisthepy.dsa.agent.overlays.OverlayRules.FIRST_ID
        assertEquals(0, taskUpdates().last { it.taskId == lyrics }.overlay.densityDpi)

        // The lyrics are on the 200% monitor: their window alone is given 262 dpi, by its name.
        overlayDensity(lyrics, 262)
        scheduler.runDue()
        assertEquals(listOf("faa9c03" to 262), actions.overlayDensities)

        // FLO lays the window out at 262, 508 by 137: the host hears it is drawn at 262.
        overlays.list(listOf(floLyrics(508, 137)))
        scheduler.runDue()
        assertEquals(262, taskUpdates().last { it.taskId == lyrics }.overlay.densityDpi)

        // An overlay the host was never told of is given nothing.
        overlayDensity(lyrics + 1, 262)
        scheduler.runDue()
        assertEquals(listOf("faa9c03" to 262), actions.overlayDensities)
    }

    @Test
    fun fr41_an_image_without_the_change_gives_an_overlay_window_no_density() {
        actions.overlayDensity = false
        val overlays = FakeOverlayWindows().apply { windows = listOf(floLyrics(318, 86)) }
        locator.up = daemon
        Agent(AGENT, tasks, actions, locator, windowing, injector, scheduler, log, overlayWindows = overlays).start()
        scheduler.runDue()

        overlayDensity(io.github.thisisthepy.dsa.agent.overlays.OverlayRules.FIRST_ID, 262)
        scheduler.runDue()

        assertTrue(actions.overlayDensities.isEmpty())
    }

    @Test
    fun fr4_a_forced_density_is_not_given_on_an_image_that_would_relaunch_the_app() {
        actions.forcedDensity = false
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 400, 300)))
        started()

        density(1, 262, forced = true)
        scheduler.runDue()

        assertTrue(actions.forcedMarks.isEmpty())
        assertTrue(actions.resized.isEmpty())
    }

    @Test
    fun fr4_the_host_hears_whether_a_task_can_take_a_density_without_a_relaunch() {
        actions.forcedDensity = true
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 400, 300)))
        started()

        val update = daemon.sentMessages().last { it.hasTaskUpdated() }.taskUpdated
        assertTrue(update.forcedDensityAvailable)
    }

    @Test
    fun fr4_resizing_a_window_gives_its_task_the_size_and_tells_the_host_at_once() {
        tasks.running = listOf(appTask(1, bounds = TaskBounds(100, 100, 500, 400)))
        started()

        resize(1, 600, 500)
        scheduler.runDue()

        val target = TaskBounds(100, 100, 700, 600)
        assertEquals(listOf(Triple(1, target, null as Int?)), actions.resized)
        // Reported at the size it is taking, before the window manager applies it.
        val reported = daemon.sentMessages().last().taskUpdated
        assertEquals(1, reported.taskId)
        assertEquals(700, reported.bounds.right)
        assertEquals(600, reported.bounds.bottom)
    }

    @Test
    fun fr4_a_density_and_its_size_are_applied_in_one_change() {
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 548, 974)))
        started()

        density(1, 320)
        resize(1, 1096, 1080)
        scheduler.runDue()

        assertEquals(listOf(Triple(1, TaskBounds(0, 0, 1096, 1079), 320 as Int?)), actions.resized)
    }

    @Test
    fun fr4_a_resize_goes_ahead_of_work_already_waiting_for_the_agents_thread() {
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 400, 300)))
        started()
        // Work the agent's thread has queued already (a tree to read, a notification), which
        // on a real guest can take a second.
        var resizedBefore = -1
        var reportedBefore = -1
        scheduler.post {
            resizedBefore = actions.resizedLive.size
            reportedBefore = taskUpdates().count { it.bounds.right == 500 }
        }

        resize(1, 500, 300, live = true)
        scheduler.runDue()

        // The size reached the framework, and the host heard the task is taking it, first.
        assertEquals(1, resizedBefore)
        assertEquals(1, reportedBefore)
    }

    @Test
    fun fr4_a_density_and_its_size_ahead_of_other_work_still_go_in_one_change() {
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 548, 974)))
        started()
        var resizedBefore = -1
        scheduler.post { resizedBefore = actions.resized.size }

        density(1, 320)
        resize(1, 1096, 1080)
        scheduler.runDue()

        assertEquals(1, resizedBefore)
        assertEquals(listOf(Triple(1, TaskBounds(0, 0, 1096, 1079), 320 as Int?)), actions.resized)
    }

    @Test
    fun fr4_the_resize_trace_says_how_long_a_size_waited_for_the_agents_thread() {
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 400, 300)))
        started()

        resize(1, 500, 300)
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 500, 300)))
        scheduler.advance(100)

        val summary = log.lines.single { "stage=agent.summary" in it }
        assertTrue(summary, summary.contains("size=500x300"))
        assertTrue(summary, Regex(" queued=\\d+\\.\\d").containsMatchIn(summary))
    }

    @Test
    fun fr4_a_task_that_grows_into_a_newer_one_moves_the_newer_one() {
        tasks.running = listOf(
            appTask(1, bounds = TaskBounds(0, 0, 500, 400)),
            appTask(2, bounds = TaskBounds(500, 0, 900, 400)),
        )
        started()

        resize(1, 700, 400)
        scheduler.runDue()

        assertEquals(listOf(Triple(1, TaskBounds(0, 0, 700, 400), null as Int?)), actions.resized)
        assertEquals(listOf(2 to TaskBounds(700, 0, 1100, 400)), actions.moved)
    }

    @Test
    fun fr4_a_newer_task_that_grows_into_an_older_one_moves_itself() {
        tasks.running = listOf(
            appTask(1, bounds = TaskBounds(500, 0, 900, 400)),
            appTask(2, bounds = TaskBounds(0, 0, 500, 400)),
        )
        started()

        resize(2, 400, 700)
        resize(2, 700, 400)
        scheduler.runDue()

        // Only the latest size counts. At its place it would cover task 1, which is older,
        // so it takes its new size at the first free place instead.
        assertEquals(listOf(Triple(2, TaskBounds(900, 0, 1600, 400), null as Int?)), actions.resized)
        assertTrue(actions.moved.isEmpty())
    }

    @Test
    fun fr5_a_task_the_framework_opened_over_the_whole_display_leaves_the_mouse_pointers_strip_free() {
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 1920, 1080)))
        started()

        // One pixel on the right and at the bottom stays free for the parked mouse pointer.
        assertEquals(listOf(Triple(1, TaskBounds(0, 0, 1919, 1079), null as Int?)), actions.resized)
    }

    @Test
    fun fr4_a_task_is_never_larger_than_the_display_nor_past_its_edge() {
        tasks.running = listOf(appTask(1, bounds = TaskBounds(1500, 700, 1900, 1000)))
        started()

        resize(1, 4000, 600)
        scheduler.runDue()

        assertEquals(listOf(Triple(1, TaskBounds(0, 479, 1919, 1079), null as Int?)), actions.resized)
    }

    @Test
    fun fr4_the_next_size_waits_for_the_last_one_to_land() {
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 400, 300)))
        started()

        resize(1, 500, 300)
        scheduler.runDue()
        resize(1, 600, 300)
        scheduler.runDue()
        assertEquals(1, actions.resized.size)

        // The window manager applies the first size; the agent sees it within a frame and
        // asks for the next.
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 500, 300)))
        scheduler.advance(20)
        assertEquals(TaskBounds(0, 0, 600, 300), actions.resized.last().second)
    }

    @Test
    fun fr4_a_resize_the_window_manager_never_applies_is_given_up() {
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 400, 300)))
        started()

        resize(1, 500, 300)
        scheduler.advance(3000)

        assertTrue(log.lines.any { it.startsWith("warn: task 1 did not take [0,0][500,300]") })
        assertEquals(400, daemon.sentMessages().last().taskUpdated.bounds.right)
    }

    @Test
    fun fr4_a_framework_without_task_densities_still_resizes_and_says_so() {
        actions.onResize = { _, _, densityDpi -> if (densityDpi == null) ResizeOutcome.APPLIED else ResizeOutcome.BOUNDS_ONLY }
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 400, 300)))
        started()

        density(1, 240)
        resize(1, 600, 450)
        scheduler.runDue()

        assertEquals(TaskBounds(0, 0, 600, 450), actions.resized.single().second)
        assertTrue(log.lines.any { it.startsWith("warn: the framework cannot set a task's density") })
    }

    @Test
    fun fr4_a_resize_the_framework_refuses_leaves_the_task_where_it_is() {
        actions.onResize = { _, _, _ -> ResizeOutcome.REFUSED }
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 400, 300)))
        started()

        resize(1, 600, 450)
        scheduler.runDue()

        // A refused size sends no report of its own: the host's last word on the task is still
        // where it is, and it never heard of the size the framework refused.
        val updates = taskUpdates()
        assertEquals(400, updates.last().bounds.right)
        assertTrue(updates.none { it.bounds.right == 600 })
        assertTrue(log.lines.any { it.startsWith("warn: the framework refused to give task 1") })
    }

    @Test
    fun fr4_a_resize_outside_a_drag_is_a_plain_resize() {
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 400, 300)))
        started()

        resize(1, 500, 300)
        scheduler.runDue()

        assertEquals(listOf(Triple(1, TaskBounds(0, 0, 500, 300), null as Int?)), actions.resized)
        assertTrue(actions.resizedLive.isEmpty())
        assertTrue(actions.endedLive.isEmpty())
    }

    @Test
    fun fr4_a_live_resize_keeps_the_screen_size_the_task_had_when_the_drag_began() {
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 400, 300)))
        started()
        val atStart = ScreenDp(400, 300, 300)

        resize(1, 500, 300, live = true)
        scheduler.runDue()
        assertEquals(listOf(Triple(1, TaskBounds(0, 0, 500, 300), atStart)), actions.resizedLive)

        // The step lands. Whatever screen size the framework reports now, the next step
        // holds the one from the start of the drag.
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 500, 300)))
        scheduler.advance(20)
        resize(1, 600, 300, live = true)
        scheduler.runDue()

        assertEquals(Triple(1, TaskBounds(0, 0, 600, 300), atStart), actions.resizedLive.last())
        assertEquals(2, actions.resizedLive.size)
        assertTrue(actions.resized.isEmpty())
        assertTrue(actions.endedLive.isEmpty())
        // Reported at the size it is taking, as any resize is.
        assertEquals(600, daemon.sentMessages().last().taskUpdated.bounds.right)
    }

    @Test
    fun fr4_the_end_of_a_drag_reconfigures_the_task_once_even_at_an_unchanged_size() {
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 400, 300)))
        started()

        resize(1, 500, 300, live = true)
        scheduler.runDue()
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 500, 300)))
        scheduler.advance(20)

        // The drag ends where the last step left the task.
        resize(1, 500, 300)
        scheduler.advance(100)

        assertEquals(listOf(Triple(1, TaskBounds(0, 0, 500, 300), null as Int?)), actions.endedLive)
        assertTrue(actions.resized.isEmpty())

        // After the drag, a size is a plain resize again.
        resize(1, 550, 300)
        scheduler.runDue()
        assertEquals(listOf(Triple(1, TaskBounds(0, 0, 550, 300), null as Int?)), actions.resized)
        assertEquals(1, actions.endedLive.size)
    }

    @Test
    fun fr4_the_end_of_a_drag_is_not_lost_behind_a_step_that_has_not_landed() {
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 400, 300)))
        started()

        resize(1, 500, 300, live = true)
        scheduler.runDue()
        resize(1, 600, 300, live = true)
        resize(1, 650, 300)
        scheduler.runDue()
        assertEquals(1, actions.resizedLive.size)
        assertTrue(actions.endedLive.isEmpty())

        // The first step lands; the end of the drag goes out next, at its own size.
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 500, 300)))
        scheduler.advance(20)

        assertEquals(listOf(Triple(1, TaskBounds(0, 0, 650, 300), null as Int?)), actions.endedLive)
        assertEquals(1, actions.resizedLive.size)
    }

    @Test
    fun fr4_a_drag_that_starts_again_before_its_end_is_applied_still_ends() {
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 400, 300)))
        started()

        resize(1, 500, 300, live = true)
        scheduler.runDue()
        resize(1, 520, 300)
        resize(1, 540, 300, live = true)
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 500, 300)))
        scheduler.advance(20)

        // The first drag ends at the latest size; the next step starts a new hold from the
        // screen size the task has then.
        assertEquals(listOf(Triple(1, TaskBounds(0, 0, 540, 300), null as Int?)), actions.endedLive)
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 540, 300)))
        scheduler.advance(20)
        resize(1, 560, 300, live = true)
        scheduler.runDue()
        assertEquals(Triple(1, TaskBounds(0, 0, 560, 300), ScreenDp(540, 300, 300)), actions.resizedLive.last())
    }

    @Test
    fun fr4_the_end_of_a_drag_keeps_the_density_the_host_asked_for() {
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 400, 300)))
        started()
        density(1, 320)
        scheduler.runDue()
        assertEquals(listOf(Triple(1, TaskBounds(0, 0, 400, 300), 320 as Int?)), actions.resized)
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 400, 300), densityDpi = 320))
        scheduler.advance(20)

        resize(1, 500, 300, live = true)
        scheduler.runDue()
        assertEquals(ScreenDp(200, 150, 150), actions.resizedLive.single().third)
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 500, 300), densityDpi = 320))
        scheduler.advance(20)
        resize(1, 500, 300)
        scheduler.runDue()

        assertEquals(listOf(Triple(1, TaskBounds(0, 0, 500, 300), 320 as Int?)), actions.endedLive)
    }

    @Test
    fun fr4_a_density_during_a_drag_ends_the_hold_and_the_next_step_holds_anew() {
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 400, 300)))
        started()

        resize(1, 500, 300, live = true)
        scheduler.runDue()
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 500, 300)))
        scheduler.advance(20)
        density(1, 320)
        resize(1, 600, 300, live = true)
        scheduler.runDue()
        assertEquals(listOf(Triple(1, TaskBounds(0, 0, 600, 300), 320 as Int?)), actions.endedLive)

        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 600, 300), densityDpi = 320))
        scheduler.advance(20)
        resize(1, 700, 300, live = true)
        scheduler.runDue()
        assertEquals(Triple(1, TaskBounds(0, 0, 700, 300), ScreenDp(300, 150, 150)), actions.resizedLive.last())
    }

    @Test
    fun fr4_a_size_below_the_tasks_smallest_is_asked_at_its_smallest_and_reported_so() {
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 500, 400)).copy(minWidth = 300, minHeight = 250))
        started()

        resize(1, 200, 100, live = true)
        scheduler.runDue()

        assertEquals(TaskBounds(0, 0, 300, 250), actions.resizedLive.single().second)
        val reported = daemon.sentMessages().filter { it.hasTaskUpdated() }.last { it.taskUpdated.taskId == 1 }.taskUpdated
        assertEquals(300, reported.bounds.right)
        assertEquals(250, reported.bounds.bottom)
    }

    @Test
    fun fr4_a_size_kept_at_the_tasks_smallest_is_summarised_at_the_size_it_landed_at() {
        val smallest = appTask(1, bounds = TaskBounds(0, 0, 500, 400)).copy(minWidth = 300, minHeight = 250)
        tasks.running = listOf(smallest)
        started()

        resize(1, 200, 400)
        scheduler.runDue()
        assertEquals(TaskBounds(0, 0, 300, 400), actions.resized.single().second)
        // The window manager gives the task its smallest width.
        tasks.running = listOf(smallest.copy(bounds = TaskBounds(0, 0, 300, 400)))
        scheduler.advance(100)

        assertTrue(log.lines.toString(), log.lines.any { "task 1 takes 300x400, not the 200x400 the host asked for" in it })
        // The resize ended when the task landed at the size it was given, not never.
        val summary = log.lines.single { "stage=agent.summary" in it }
        assertTrue(summary, summary.contains("size=300x400"))
        assertTrue(summary, summary.contains("asked=200x400"))
    }

    @Test
    fun fr4_a_size_that_does_not_land_holds_up_the_next_one_only_briefly() {
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 500, 400)))
        started()

        resize(1, 600, 400, live = true)
        scheduler.runDue()
        // The framework does not take it, and the user drags on.
        resize(1, 700, 400, live = true)
        scheduler.advance(100)
        assertEquals(1, actions.resizedLive.size)
        scheduler.advance(300)

        assertEquals(TaskBounds(0, 0, 700, 400), actions.resizedLive.last().second)
    }

    @Test
    fun fr4_a_task_dragged_into_a_newer_one_moves_the_newer_one() {
        tasks.running = listOf(
            appTask(1, bounds = TaskBounds(0, 0, 500, 400)),
            appTask(2, bounds = TaskBounds(500, 0, 900, 400)),
        )
        started()

        resize(1, 700, 400, live = true)
        scheduler.runDue()

        assertEquals(TaskBounds(0, 0, 700, 400), actions.resizedLive.single().second)
        assertEquals(listOf(2 to TaskBounds(700, 0, 1100, 400)), actions.moved)
        val reported = daemon.sentMessages().filter { it.hasTaskUpdated() }.map { it.taskUpdated }
        assertEquals(700, reported.last { it.taskId == 1 }.bounds.right)
        assertEquals(700, reported.last { it.taskId == 2 }.bounds.left)
    }

    @Test
    fun fr4_a_task_whose_screen_size_is_unknown_is_resized_plainly_while_dragged() {
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 400, 300), screenDp = null))
        started()

        resize(1, 500, 300, live = true)
        scheduler.runDue()
        tasks.running = listOf(appTask(1, bounds = TaskBounds(0, 0, 500, 300), screenDp = null))
        scheduler.advance(20)
        resize(1, 500, 300)
        scheduler.runDue()

        assertEquals(listOf(Triple(1, TaskBounds(0, 0, 500, 300), null as Int?)), actions.resized)
        assertTrue(actions.resizedLive.isEmpty())
        assertEquals(1, actions.endedLive.size)
    }

    @Test
    fun fr4_a_change_of_screen_size_alone_is_no_news_to_the_host() {
        tasks.running = listOf(appTask(1))
        started()
        val sent = daemon.sent.size

        tasks.change(listOf(appTask(1, screenDp = ScreenDp(1, 2, 1))))
        scheduler.runDue()

        assertEquals(sent, daemon.sent.size)
    }

    @Test
    fun fr4_the_host_hears_the_smallest_size_a_task_can_have_and_any_change_to_it() {
        tasks.running = listOf(appTask(1).copy(minWidth = 700, minHeight = 500))
        started()

        val update = taskUpdates().single()
        assertEquals(700, update.minWidth)
        assertEquals(500, update.minHeight)

        // Another activity on top of the task declares another minimum.
        tasks.change(listOf(appTask(1).copy(minWidth = 800, minHeight = 500)))
        scheduler.runDue()

        assertEquals(800, daemon.sentMessages().last().taskUpdated.minWidth)
    }

    @Test
    fun fr4_the_host_hears_each_tasks_density_and_the_largest_size_it_can_have() {
        tasks.running = listOf(appTask(1, densityDpi = 240))
        started()

        val update = taskUpdates().single()
        assertEquals(240, update.densityDpi)
        // The display less the strip the mouse pointer parks in.
        assertEquals(1919, update.maxWidth)
        assertEquals(1079, update.maxHeight)

        // A new density is news.
        tasks.change(listOf(appTask(1, densityDpi = 320)))
        scheduler.runDue()
        assertEquals(320, daemon.sentMessages().last().taskUpdated.densityDpi)
    }

    @Test
    fun fr4_when_the_display_grows_every_task_is_told_its_new_largest_size() {
        tasks.running = listOf(
            appTask(1, bounds = TaskBounds(0, 0, 548, 974)),
            appTask(2, bounds = TaskBounds(548, 0, 1096, 974)),
        )
        started()
        assertEquals(setOf(1919), taskUpdates().map { it.maxWidth }.toSet())
        val before = daemon.sentMessages().size

        // The host grew the display for a window on a lower-scale monitor; nothing about the
        // tasks themselves changed.
        windowing.resize(Size(4096, 4096))
        scheduler.runDue()

        val again = daemon.sentMessages().drop(before).filter { it.hasTaskUpdated() }.map { it.taskUpdated }
        assertEquals(setOf(1, 2), again.map { it.taskId }.toSet())
        assertTrue(again.all { it.maxWidth == 4095 && it.maxHeight == 4095 })
    }

    @Test
    fun fr4_a_size_for_a_task_the_host_never_heard_of_is_refused() {
        tasks.running = listOf(appTask(1, packageName = AGENT))
        started()

        resize(1, 600, 450)
        scheduler.runDue()

        assertTrue(actions.resized.isEmpty())
        assertTrue(log.lines.any { it.startsWith("warn: did not resize task 1") })
    }

    @Test
    fun nfr5_a_bad_frame_does_not_stop_the_agent() {
        tasks.running = listOf(appTask(1))
        started()

        daemon.deliver(byteArrayOf(0x0a, 0x7f))
        scheduler.runDue()
        tasks.change(listOf(appTask(1), appTask(2)))
        scheduler.runDue()

        assertEquals(listOf(1, 2), taskUpdates().map { it.taskId })
    }

    private fun keyFrame(taskId: Int, action: KeyAction, keyCode: Int, meta: Int = 0): ByteArray =
        Envelope.newBuilder().setKeyEvent(
            KeyEvent.newBuilder()
                .setTaskId(taskId)
                .setAction(action)
                .setKeyCode(keyCode)
                .setMetaState(meta),
        ).build().toByteArray()

    @Test
    fun fr16_a_key_from_the_host_focuses_its_task_and_reaches_it() {
        tasks.running = listOf(appTask(4), appTask(5, focused = true))
        started()
        val sentBefore = daemon.sent.size

        daemon.deliver(keyFrame(4, KeyAction.KEY_ACTION_DOWN, android.view.KeyEvent.KEYCODE_DPAD_LEFT))
        daemon.deliver(keyFrame(4, KeyAction.KEY_ACTION_UP, android.view.KeyEvent.KEYCODE_DPAD_LEFT))
        // A key for the task that holds the focus does not move it.
        daemon.deliver(keyFrame(5, KeyAction.KEY_ACTION_DOWN, android.view.KeyEvent.KEYCODE_ENTER))
        scheduler.runDue()

        assertEquals(listOf(4), actions.focused)
        assertEquals(
            listOf(
                android.view.KeyEvent.KEYCODE_DPAD_LEFT to android.view.KeyEvent.ACTION_DOWN,
                android.view.KeyEvent.KEYCODE_DPAD_LEFT to android.view.KeyEvent.ACTION_UP,
                android.view.KeyEvent.KEYCODE_ENTER to android.view.KeyEvent.ACTION_DOWN,
            ),
            injector.keys.map { it.keyCode to it.action },
        )
        // Input is not a request: it reports nothing.
        assertEquals(sentBefore, daemon.sent.size)
    }

    private fun pointerFrame(
        taskId: Int,
        action: PointerAction,
        x: Float,
        y: Float,
        buttons: Int = 0,
        tool: PointerTool = PointerTool.POINTER_TOOL_MOUSE,
    ): ByteArray =
        Envelope.newBuilder().setPointerEvent(
            PointerEvent.newBuilder()
                .setTaskId(taskId)
                .setAction(action)
                .setTool(tool)
                .setX(x)
                .setY(y)
                .setButtons(buttons)
                .setPressure(if (buttons != 0 || tool == PointerTool.POINTER_TOOL_TOUCH) 1f else 0f),
        ).build().toByteArray()

    @Test
    fun fr5_a_right_click_from_the_host_lands_in_its_task_as_a_secondary_click() {
        tasks.running = listOf(appTask(4))
        started()
        val sentBefore = daemon.sent.size

        daemon.deliver(pointerFrame(4, PointerAction.POINTER_ACTION_DOWN, 10.5f, 30f, buttons = 2))
        daemon.deliver(pointerFrame(4, PointerAction.POINTER_ACTION_UP, 10.5f, 30f))
        scheduler.runDue()

        // The guest's mouse moves to the place, presses the secondary button and lets it go;
        // nothing is injected. appTask(4) sits at (40, 20) on the display.
        assertTrue(injector.injected.isEmpty())
        assertEquals(
            listOf(
                listOf(0, 50.5f, 50f, MotionEvent.BUTTON_SECONDARY, 0, 0),
                listOf(0, 50.5f, 50f, 0, 0, 0),
            ),
            daemon.mouseCalls,
        )
        // Input is not a request: it reports nothing.
        assertEquals(sentBefore, daemon.sent.size)
    }

    @Test
    fun fr44_a_key_map_touch_goes_to_the_daemons_key_map_touchscreen_not_the_injected_stream() {
        tasks.running = listOf(appTask(4))
        started()
        val keyMapTouch = { action: PointerAction ->
            Envelope.newBuilder().setPointerEvent(
                PointerEvent.newBuilder()
                    .setTaskId(4)
                    .setAction(action)
                    .setTool(PointerTool.POINTER_TOOL_TOUCH)
                    .setPointerId(io.github.thisisthepy.dsa.agent.input.PointerInput.KEY_MAP_POINTERS)
                    .setX(10f)
                    .setY(30f)
                    .setPressure(1f),
            ).build().toByteArray()
        }

        daemon.deliver(keyMapTouch(PointerAction.POINTER_ACTION_DOWN))
        daemon.deliver(keyMapTouch(PointerAction.POINTER_ACTION_UP))
        // The mouse still moves over the game while a key holds a touch.
        daemon.deliver(keyMapTouch(PointerAction.POINTER_ACTION_DOWN))
        daemon.deliver(pointerFrame(4, PointerAction.POINTER_ACTION_HOVER_MOVE, 12f, 30f))
        scheduler.runDue()

        // appTask(4) sits at (40, 20) on the display, which is 1920 by 1080: the touch is at
        // (50, 50), as fractions of the display.
        val first = io.github.thisisthepy.dsa.agent.input.PointerInput.KEY_MAP_POINTERS
        assertEquals(
            listOf(
                listOf(first, 0, 50f / 1920, 50f / 1080),
                listOf(first, 2, 50f / 1920, 50f / 1080),
                listOf(first, 0, 50f / 1920, 50f / 1080),
            ),
            daemon.touches,
        )
        // The mouse went to the guest's mouse, at (52, 50) on the display; nothing was injected.
        assertEquals(listOf(0, 52f, 50f, 0, 0, 0), daemon.mouseCalls.last())
        assertTrue(injector.injected.isEmpty())
    }

    @Test
    fun fr5_a_touch_is_injected_while_the_agents_own_thread_is_busy() {
        tasks.running = listOf(appTask(4))
        locator.up = daemon
        val input = FakeScheduler()
        val agent = Agent(
            AGENT, tasks, actions, locator, windowing, injector, scheduler, log,
            inputMethods = { hostInputMethodSelected++ },
            inputScheduler = input,
        )
        agent.start()
        scheduler.runDue()
        input.runDue()

        // The agent's own thread does not run from here on, as when a binder call holds it.
        // A finger, since the mouse is the guest's own mouse and is never injected.
        val finger = PointerTool.POINTER_TOOL_TOUCH
        daemon.deliver(pointerFrame(4, PointerAction.POINTER_ACTION_DOWN, 10f, 30f, tool = finger))
        input.runDue()

        assertEquals(MotionEvent.ACTION_DOWN, injector.injected.first().action)
        assertEquals(50f, injector.injected.first().pointers.single().x)
    }

    @Test
    fun fr5_with_the_trace_on_releasing_a_press_reads_that_apps_frame_timings() {
        tasks.running = listOf(appTask(4, packageName = "com.android.settings"))
        locator.up = daemon
        val reads = FakeScheduler()
        val read = mutableListOf<String>()
        val frames = io.github.thisisthepy.dsa.agent.trace.FrameStatsTrace(
            log, enabled = true, scheduler = reads, dump = { pkg -> read += pkg; "" },
        )
        Agent(AGENT, tasks, actions, locator, windowing, injector, scheduler, log, frameTrace = frames).start()
        scheduler.runDue()

        daemon.deliver(pointerFrame(4, PointerAction.POINTER_ACTION_DOWN, 10f, 30f, buttons = 1))
        scheduler.runDue()
        reads.advance(2_000)
        assertTrue(read.isEmpty())

        daemon.deliver(pointerFrame(4, PointerAction.POINTER_ACTION_UP, 10f, 30f))
        scheduler.runDue()
        reads.advance(io.github.thisisthepy.dsa.agent.trace.FrameStatsTrace.DELAY_MILLIS)

        assertEquals(listOf("com.android.settings"), read)
    }

    @Test
    fun fr5_input_for_a_task_the_host_was_never_told_about_is_dropped() {
        tasks.running = listOf(appTask(4), appTask(5, packageName = AGENT))
        started()

        daemon.deliver(pointerFrame(5, PointerAction.POINTER_ACTION_DOWN, 1f, 1f, buttons = 1))
        scheduler.runDue()

        assertTrue(injector.injected.isEmpty())
    }

    @Test
    fun fr5_at_boot_click_sounds_are_turned_off() {
        var turnedOff = 0
        locator.up = daemon
        Agent(
            AGENT, tasks, actions, locator, windowing, injector, scheduler, log,
            touchSounds = { turnedOff++ },
        ).start()
        scheduler.runDue()

        assertEquals(1, turnedOff)
    }

    @Test
    fun fr5_a_click_sound_setting_that_cannot_be_written_stops_nothing_else() {
        locator.up = daemon
        Agent(
            AGENT, tasks, actions, locator, windowing, injector, scheduler, log,
            inputMethods = { hostInputMethodSelected++ },
            touchSounds = { throw IllegalStateException("refused") },
        ).start()
        scheduler.runDue()

        assertEquals(1, hostInputMethodSelected)
        assertEquals(WINDOWING_MODE_FREEFORM, windowing.mode)
        assertTrue(daemon.subscriber != null)
    }

    @Test
    fun fr6_at_boot_the_agents_input_method_becomes_the_guests() {
        started()

        assertEquals(1, hostInputMethodSelected)
    }

    @Test
    fun fr6_text_from_the_host_input_method_reaches_the_focused_editor_of_its_task() {
        tasks.running = listOf(appTask(4, focused = true))
        started()
        val sentBefore = daemon.sent.size

        daemon.deliver(
            Envelope.newBuilder().setImeComposition(
                ImeComposition.newBuilder().setTaskId(4).setText("\ud55c").setCursor(1),
            ).build().toByteArray(),
        )
        daemon.deliver(
            Envelope.newBuilder().setImeCommit(ImeCommit.newBuilder().setTaskId(4).setText("\ud55c"))
                .build().toByteArray(),
        )
        scheduler.runDue()

        assertEquals(listOf("compose \ud55c 1", "commit \ud55c"), editor.calls)
        assertEquals("\ud55c", editor.text.toString())
        assertTrue(injector.keys.isEmpty())
        assertEquals(sentBefore, daemon.sent.size)
    }

    @Test
    fun fr6_the_focused_editors_cursor_goes_to_the_host_in_its_tasks_pixels() {
        tasks.running = listOf(appTask(4, focused = true))
        val agent = started()
        val bounds = daemon.sentMessages().last { it.hasTaskUpdated() }.taskUpdated.bounds

        agent.cursorMoved(bounds.left + 30f, bounds.top + 40f, bounds.left + 32f, bounds.top + 70f)
        scheduler.runDue()

        val cursor = daemon.sentMessages().last().imeCursor
        assertEquals(4, cursor.taskId)
        assertEquals(listOf(30, 40, 32, 70), cursor.cursor.let { listOf(it.left, it.top, it.right, it.bottom) })
    }

    @Test
    fun fr6_a_focused_editor_in_a_freeform_task_reaches_the_host_ime() {
        // The window manager names no focused task, as Android 17 did with every task freeform,
        // while the app's search field has the agent's input method.
        tasks.running = listOf(appTask(3), appTask(4, packageName = "com.spotify.music"))
        val agent = started()
        val bounds = daemon.sentMessages().last { it.hasTaskUpdated() && it.taskUpdated.taskId == 4 }.taskUpdated.bounds
        val focusedBefore = actions.focused.size

        agent.editorChanged(
            io.github.thisisthepy.dsa.agent.input.EditorState(
                ImeInputKind.IME_INPUT_KIND_SEARCH, "", 0, 0, 0, 0, 0, "com.spotify.music",
            ),
        )
        agent.cursorMoved(bounds.left + 30f, bounds.top + 40f, bounds.left + 31f, bounds.top + 70f)
        scheduler.runDue()

        val described = daemon.sentMessages().last { it.hasImeEditor() }.imeEditor
        assertEquals(4, described.taskId)
        assertEquals(ImeInputKind.IME_INPUT_KIND_SEARCH, described.kind)
        val cursor = daemon.sentMessages().last { it.hasImeCursor() }.imeCursor
        assertEquals(4, cursor.taskId)
        assertEquals(listOf(30, 40, 31, 70), cursor.cursor.let { listOf(it.left, it.top, it.right, it.bottom) })
        // The task is given the focus its editor has, and a composition then asks for no more.
        assertEquals(listOf(4), actions.focused.drop(focusedBefore))
        daemon.deliver(
            Envelope.newBuilder().setImeComposition(
                ImeComposition.newBuilder().setTaskId(4).setText("한").setCursor(1),
            ).build().toByteArray(),
        )
        scheduler.runDue()
        assertEquals(listOf("compose 한 1"), editor.calls)
        assertEquals(listOf(4), actions.focused.drop(focusedBefore))
    }

    private fun captionCompat(vararg packages: String) = Envelope.newBuilder()
        .setCaptionCompat(
            io.github.thisisthepy.dsa.control.v1.CaptionCompat.newBuilder().addAllBelowTitleBar(packages.toList()),
        )
        .build().toByteArray()

    @Test
    fun fr22_a_task_below_the_title_bar_gets_a_consumed_caption_inset_and_no_status_bar_inset() {
        actions.statusBarHeights = mapOf(262 to 58)
        started()
        // The host says which apps start below the title bar before any of them runs.
        daemon.deliver(captionCompat("com.example.player"))
        scheduler.runDue()
        tasks.change(
            listOf(
                appTask(1, densityDpi = 262).copy(packageName = "com.example.player", transparentCaption = true),
                appTask(2, densityDpi = 262).copy(packageName = "com.example.notes"),
            ),
        )
        scheduler.runDue()

        // The player's task is given a band the framework consumes, as wide as the task, and
        // the host is told it starts below the title bar and does not draw its own.
        val player = taskUpdates().last { it.taskId == 1 }
        assertTrue(player.belowTitleBar)
        assertFalse(player.transparentCaption)
        assertTrue(player.captionInteractiveList.isEmpty())
        val given = actions.captionInsets.indexOfLast { it.first == 1 }
        assertEquals(true, actions.captionOpaque[given])
        val frame = actions.captionInsets[given].second!!
        assertEquals(listOf(player.bounds.left, player.bounds.top, player.bounds.right), listOf(frame.left, frame.top, frame.right))
        assertEquals(58, frame.bottom - frame.top)
        // The other app's task stays under the unified title bar.
        val notes = taskUpdates().last { it.taskId == 2 }
        assertFalse(notes.belowTitleBar)
        assertEquals(false, actions.captionOpaque[actions.captionInsets.indexOfLast { it.first == 2 }])
    }

    @Test
    fun fr22_the_switch_is_settled_when_a_task_starts() {
        actions.statusBarHeights = mapOf(262 to 58)
        val first = appTask(1, densityDpi = 262).copy(packageName = "com.example.player")
        tasks.running = listOf(first)
        started()
        assertFalse(taskUpdates().last { it.taskId == 1 }.belowTitleBar)

        // The user turns the switch on while the app is open: its task keeps what it started
        // with, since its screens have laid out for the insets they were given.
        daemon.deliver(captionCompat("com.example.player"))
        scheduler.runDue()
        tasks.change(listOf(first.copy(label = "Player, another screen")))
        scheduler.runDue()
        assertFalse(taskUpdates().last { it.taskId == 1 }.belowTitleBar)
        assertTrue(actions.captionOpaque.none { it })

        // The next task of the app starts below the title bar.
        val second = appTask(2, densityDpi = 262).copy(packageName = "com.example.player")
        tasks.change(listOf(second))
        scheduler.runDue()
        assertTrue(taskUpdates().last { it.taskId == 2 }.belowTitleBar)
        assertEquals(true, actions.captionOpaque[actions.captionInsets.indexOfLast { it.first == 2 }])

        // Turned off again, that task stays as it started too.
        daemon.deliver(captionCompat())
        scheduler.runDue()
        tasks.change(listOf(second.copy(label = "Player, another screen")))
        scheduler.runDue()
        assertTrue(taskUpdates().last { it.taskId == 2 }.belowTitleBar)
    }

    /**
     * The host's lists: the apps that start below the title bar, those that draw in it with the
     * contract forced, and those given the desktop caption insets.
     */
    private fun captionLists(
        below: List<String> = emptyList(),
        drawIn: List<String> = emptyList(),
        desktop: List<String> = emptyList(),
    ) = Envelope.newBuilder()
        .setCaptionCompat(
            io.github.thisisthepy.dsa.control.v1.CaptionCompat.newBuilder()
                .addAllBelowTitleBar(below)
                .addAllTitleBarContract(drawIn)
                .addAllDesktopCaption(desktop),
        )
        .build().toByteArray()

    /**
     * The host's windows draw a title bar band [bands] (density to height, start and end) on its
     * monitors, [appDrawn] (density to height) high over an app that draws in it.
     */
    private fun captionGeometry(
        vararg bands: Pair<Int, Triple<Int, Int, Int>>,
        appDrawn: Map<Int, Int> = emptyMap(),
    ) = Envelope.newBuilder()
        .setCaptionGeometry(
            io.github.thisisthepy.dsa.control.v1.CaptionGeometry.newBuilder().addAllCaption(
                bands.map { (density, band) ->
                    io.github.thisisthepy.dsa.control.v1.DensityCaption.newBuilder()
                        .setDensityDpi(density)
                        .setHeight(band.first)
                        .setStartWidth(band.second)
                        .setEndWidth(band.third)
                        .setAppDrawnHeight(appDrawn[density] ?: 0)
                        .build()
                },
            ),
        )
        .build().toByteArray()

    /**
     * The host's window over task [taskId] draws a title bar [height] pixels high,
     * [appDrawnHeight] (0 for [height]) over an app that draws in it.
     */
    private fun titleBar(taskId: Int, height: Int, startWidth: Int, endWidth: Int, appDrawnHeight: Int = 0) =
        Envelope.newBuilder()
            .setSetTaskCaption(
                io.github.thisisthepy.dsa.control.v1.SetTaskCaption.newBuilder()
                    .setTaskId(taskId)
                    .setHeight(height)
                    .setStartWidth(startWidth)
                    .setEndWidth(endWidth)
                    .setAppDrawnHeight(appDrawnHeight),
            )
            .build().toByteArray()

    @Test
    fun fr22_an_app_drawn_task_gets_the_app_drawn_band_height() {
        started()
        val browser = appTask(1, packageName = "com.example.browser", densityDpi = 262, bounds = TaskBounds(100, 50, 1100, 750))
            .copy(transparentCaption = true)
        val notes = appTask(2, packageName = "com.example.notes", densityDpi = 262, bounds = TaskBounds(100, 50, 1100, 750))
        tasks.change(listOf(browser, notes))
        scheduler.runDue()
        val at = taskUpdates().last { it.taskId == 1 }.bounds
        val width = at.right - at.left
        fun lastInset(taskId: Int) = actions.captionInsets.indexOfLast { it.first == taskId }

        // At 200% the host's caption is 58 pixels and Chrome's tab strip 69: both windows say both.
        daemon.deliver(titleBar(1, 58, 70, 200, appDrawnHeight = 69))
        daemon.deliver(titleBar(2, 58, 70, 200, appDrawnHeight = 69))
        scheduler.runDue()
        // The app that draws its own title bar gets the tab strip's height, its icon cell and
        // caption buttons as high.
        val drawn = lastInset(1)
        assertEquals(TaskBounds(at.left, at.top, at.right, at.top + 69), actions.captionInsets[drawn].second)
        assertEquals(listOf(TaskBounds(0, 0, 70, 69), TaskBounds(width - 200, 0, width, 69)), actions.captionBoundingRects[drawn])
        // The other app keeps the caption's height.
        val other = actions.captionInsets[lastInset(2)].second!!
        assertEquals(58, other.bottom - other.top)
        // An older host that says no second height gives every task the one it says.
        daemon.deliver(titleBar(1, 58, 70, 200))
        scheduler.runDue()
        assertEquals(TaskBounds(at.left, at.top, at.right, at.top + 58), actions.captionInsets[lastInset(1)].second)
    }

    @Test
    fun fr22_a_desktop_caption_task_keeps_its_inset_when_it_asks_for_the_transparent_caption() {
        actions.statusBarHeights = mapOf(262 to 58)
        started()
        daemon.deliver(captionLists(desktop = listOf("com.android.chrome")))
        scheduler.runDue()
        val chromeTask = appTask(1, packageName = "com.android.chrome", densityDpi = 262, bounds = TaskBounds(100, 50, 1100, 750))
        tasks.change(listOf(chromeTask))
        scheduler.runDue()
        val at = taskUpdates().last { it.taskId == 1 }.bounds
        val width = at.right - at.left

        // Chrome's window opens before Chrome asks for anything, and already gives it the tab
        // strip's height.
        daemon.deliver(titleBar(1, 58, 70, 200, appDrawnHeight = 69))
        scheduler.runDue()
        val given = actions.captionInsets.indexOfLast { it.first == 1 }
        assertEquals(TaskBounds(at.left, at.top, at.right, at.top + 69), actions.captionInsets[given].second)
        assertEquals(listOf(TaskBounds(0, 0, 70, 69), TaskBounds(width - 200, 0, width, 69)), actions.captionBoundingRects[given])

        // Chrome asks for the transparent caption: its inset does not move.
        val before = actions.captionInsets.size
        tasks.change(listOf(chromeTask.copy(transparentCaption = true)))
        scheduler.runDue()
        assertTrue(taskUpdates().last { it.taskId == 1 }.transparentCaption)
        assertTrue(actions.captionInsets.drop(before).none { it.first == 1 })
    }

    @Test
    fun fr22_the_first_chrome_window_after_dsa_starts_gets_the_app_drawn_band() {
        actions.statusBarHeights = mapOf(262 to 58)
        started()
        // When the agent connects the host says, for each density, the band over an app that
        // draws in the title bar next to the caption's.
        daemon.deliver(captionGeometry(262 to Triple(58, 70, 200), 130 to Triple(31, 40, 138), appDrawn = mapOf(262 to 69, 130 to 35)))
        daemon.deliver(captionLists(desktop = listOf("com.android.chrome")))
        scheduler.runDue()

        // The first Chrome task, before its window has opened: the tab strip's height, with the
        // icon cell and the caption buttons as high, from its first screen.
        tasks.change(
            listOf(
                appTask(1, packageName = "com.android.chrome", densityDpi = 262, bounds = TaskBounds(100, 50, 1100, 750)),
                appTask(2, packageName = "com.example.notes", densityDpi = 262, bounds = TaskBounds(100, 50, 1100, 750)),
            ),
        )
        scheduler.runDue()
        val at = taskUpdates().last { it.taskId == 1 }.bounds
        val width = at.right - at.left
        val given = actions.captionInsets.indexOfLast { it.first == 1 }
        assertEquals(TaskBounds(at.left, at.top, at.right, at.top + 69), actions.captionInsets[given].second)
        assertEquals(listOf(TaskBounds(0, 0, 70, 69), TaskBounds(width - 200, 0, width, 69)), actions.captionBoundingRects[given])
        // Another app expects the caption's height, as before.
        val notes = actions.captionInsets[actions.captionInsets.indexOfLast { it.first == 2 }].second!!
        assertEquals(58, notes.bottom - notes.top)
        // Its window then says the same: nothing is given again.
        val before = actions.captionInsets.size
        daemon.deliver(titleBar(1, 58, 70, 200, appDrawnHeight = 69))
        scheduler.runDue()
        assertEquals(before, actions.captionInsets.size)
    }

    @Test
    fun fr22_a_forced_task_is_reported_forced_and_keeps_its_controls_at_the_left_end() {
        var exclusionChanged: ((List<TaskBounds>) -> Unit)? = null
        locator.up = daemon
        Agent(
            AGENT, tasks, actions, locator, windowing, injector, scheduler, log,
            editor = { editor },
            inputMethods = { hostInputMethodSelected++ },
            accessibility = io.github.thisisthepy.dsa.agent.accessibility.FakeAccessibility(),
            clock = { scheduler.now },
            gestureExclusion = { onChange ->
                exclusionChanged = onChange
                true
            },
        ).start()
        scheduler.runDue()
        daemon.deliver(captionLists(drawIn = listOf("org.mozilla.firefox")))
        scheduler.runDue()
        val firefox = appTask(1, packageName = "org.mozilla.firefox", bounds = TaskBounds(100, 50, 1100, 750))
        val chrome = appTask(2, packageName = "com.android.chrome").copy(transparentCaption = true)
        val notes = appTask(3, packageName = "com.example.notes")
        tasks.change(listOf(firefox, chrome, notes))
        scheduler.runDue()

        // Only the task the agent forced is reported forced: not an app that asked itself, nor
        // one that draws nothing in the title bar.
        assertTrue(taskUpdates().last { it.taskId == 1 }.titleBarContractForced)
        assertTrue(taskUpdates().last { it.taskId == 1 }.transparentCaption)
        assertFalse(taskUpdates().last { it.taskId == 2 }.titleBarContractForced)
        assertFalse(taskUpdates().last { it.taskId == 3 }.titleBarContractForced)

        // Told so, the window leaves out its icon's cell and says nothing reaches in from the
        // left end: Firefox's first tab, at the window's left edge, is its control, and the band
        // is the tab strip's height.
        val at = taskUpdates().last { it.taskId == 1 }.bounds
        daemon.deliver(titleBar(1, 31, 0, 138, appDrawnHeight = 35))
        scheduler.runDue()
        assertEquals(1 to 35, actions.captionBands.last())
        exclusionChanged!!.invoke(listOf(TaskBounds(at.left, at.top, at.left + 240, at.top + 35)))
        scheduler.runDue()
        val update = taskUpdates().last { it.taskId == 1 }
        assertTrue(update.titleBarContractForced)
        assertEquals(
            listOf(listOf(0, 0, 240, 35)),
            update.captionInteractiveList.map { listOf(it.left, it.top, it.right, it.bottom) },
        )
    }

    @Test
    fun fr22_a_task_with_the_contract_forced_gets_no_top_inset_and_draws_its_own_title_bar() {
        actions.statusBarHeights = mapOf(262 to 58)
        started()
        // The host says which apps draw in the title bar before any of them runs.
        daemon.deliver(captionLists(drawIn = listOf("org.mozilla.firefox")))
        scheduler.runDue()
        tasks.change(
            listOf(
                appTask(1, packageName = "org.mozilla.firefox", densityDpi = 262),
                appTask(2, packageName = "com.example.notes", densityDpi = 262),
            ),
        )
        scheduler.runDue()

        // Firefox's task is told to the host as one that draws its own title bar, and it is
        // given no band at all, so its tab strip starts at the window's top edge.
        val firefox = taskUpdates().last { it.taskId == 1 }
        assertTrue(firefox.transparentCaption)
        assertFalse(firefox.belowTitleBar)
        assertTrue(actions.captionInsets.none { it.first == 1 && it.second != null })
        // Nor once its window says how high its title bar is.
        daemon.deliver(titleBar(1, 58, 70, 200))
        scheduler.runDue()
        assertTrue(actions.captionInsets.none { it.first == 1 && it.second != null })
        assertTrue(taskUpdates().last { it.taskId == 1 }.transparentCaption)
        // The other app keeps its band under the unified title bar.
        assertTrue(actions.captionInsets.any { it.first == 2 && it.second != null })
        assertFalse(taskUpdates().last { it.taskId == 2 }.transparentCaption)
    }

    @Test
    fun fr22_the_forced_contract_is_settled_when_a_task_starts() {
        val first = appTask(1, packageName = "org.mozilla.firefox")
        tasks.running = listOf(first)
        started()
        assertFalse(taskUpdates().last { it.taskId == 1 }.transparentCaption)

        // Turned on while Firefox is open: its task keeps the insets it started with.
        daemon.deliver(captionLists(drawIn = listOf("org.mozilla.firefox")))
        scheduler.runDue()
        tasks.change(listOf(first.copy(label = "Firefox, another page")))
        scheduler.runDue()
        assertFalse(taskUpdates().last { it.taskId == 1 }.transparentCaption)

        // Its next task draws in the title bar.
        tasks.change(listOf(appTask(2, packageName = "org.mozilla.firefox")))
        scheduler.runDue()
        assertTrue(taskUpdates().last { it.taskId == 2 }.transparentCaption)
    }

    @Test
    fun fr22_below_the_title_bar_and_the_apps_own_request_win_over_the_forced_contract() {
        started()
        daemon.deliver(
            captionLists(
                below = listOf("com.example.player"),
                drawIn = listOf("com.example.player", "com.android.chrome"),
            ),
        )
        scheduler.runDue()
        tasks.change(
            listOf(
                appTask(1, packageName = "com.example.player"),
                appTask(2, packageName = "com.android.chrome").copy(transparentCaption = true),
            ),
        )
        scheduler.runDue()

        // The player starts below the title bar, as the user's other switch says.
        val player = taskUpdates().last { it.taskId == 1 }
        assertTrue(player.belowTitleBar)
        assertFalse(player.transparentCaption)
        // Chrome asks for the transparent caption itself: it gets the contract's band with the
        // bounding rectangles of the icon and the caption buttons, as it always has.
        daemon.deliver(titleBar(2, 31, 48, 138))
        scheduler.runDue()
        val chrome = actions.captionInsets.indexOfLast { it.first == 2 }
        assertTrue(actions.captionInsets[chrome].second != null)
        assertEquals(2, actions.captionBoundingRects[chrome].size)
        assertTrue(taskUpdates().last { it.taskId == 2 }.transparentCaption)
    }

    @Test
    fun fr22_chrome_gets_the_desktop_caption_insets_and_draws_its_own_title_bar() {
        actions.statusBarHeights = mapOf(262 to 58)
        val service = io.github.thisisthepy.dsa.agent.accessibility.FakeAccessibility()
        var exclusionChanged: ((List<TaskBounds>) -> Unit)? = null
        locator.up = daemon
        Agent(
            AGENT, tasks, actions, locator, windowing, injector, scheduler, log,
            editor = { editor },
            inputMethods = { hostInputMethodSelected++ },
            accessibility = service,
            clock = { scheduler.now },
            gestureExclusion = { onChange ->
                exclusionChanged = onChange
                true
            },
        ).start()
        scheduler.runDue()
        // The host names Chrome as an app that draws in the title bar by the contract itself.
        daemon.deliver(captionLists(desktop = listOf("com.android.chrome")))
        scheduler.runDue()
        val chromeTask = appTask(1, packageName = "com.android.chrome", densityDpi = 262, bounds = TaskBounds(100, 50, 1100, 750))
        val notes = appTask(2, packageName = "com.example.notes", densityDpi = 262)
        tasks.change(listOf(chromeTask, notes))
        scheduler.runDue()
        val at = taskUpdates().last { it.taskId == 1 }.bounds
        fun lastInset(taskId: Int) = actions.captionInsets.indexOfLast { it.first == taskId }

        // Before its window says anything, Chrome's task has the expected band as a caption bar
        // inset alone: no status bar inset, as on Android's own desktop windows. The other app
        // keeps the band as a status bar inset too.
        val expected = lastInset(1)
        assertEquals(TaskBounds(at.left, at.top, at.right, at.top + 58), actions.captionInsets[expected].second)
        assertFalse(actions.captionStatusBar[expected])
        assertTrue(actions.captionStatusBar[lastInset(2)])
        assertFalse(taskUpdates().last { it.taskId == 1 }.transparentCaption)

        // The window says how high its title bar is and how far its icon and buttons reach: the
        // caption bar inset carries them as its bounding rectangles before Chrome asks for
        // anything, so Chrome finds the room between them that it draws its tab strip in.
        daemon.deliver(titleBar(1, 58, 70, 200))
        scheduler.runDue()
        val width = at.right - at.left
        val given = lastInset(1)
        assertEquals(TaskBounds(at.left, at.top, at.right, at.top + 58), actions.captionInsets[given].second)
        assertEquals(listOf(TaskBounds(0, 0, 70, 58), TaskBounds(width - 200, 0, width, 58)), actions.captionBoundingRects[given])
        assertFalse(actions.captionStatusBar[given])
        assertFalse(actions.captionOpaque[given])

        // Chrome asks for the transparent caption and marks its tab strip's controls as it does
        // on Android's own desktop windows. It is then like any app that asks: the host is told
        // its own controls, the insets stay the same, and no accessibility node is read.
        val givenBefore = actions.captionInsets.size
        tasks.change(listOf(chromeTask.copy(transparentCaption = true), notes))
        exclusionChanged!!.invoke(listOf(TaskBounds(at.left + 80, at.top, at.left + 400, at.top + 58)))
        scheduler.runDue()
        val chrome = taskUpdates().last { it.taskId == 1 }
        assertTrue(chrome.transparentCaption)
        assertFalse(chrome.belowTitleBar)
        assertEquals(
            listOf(listOf(80, 0, 400, 58)),
            chrome.captionInteractiveList.map { listOf(it.left, it.top, it.right, it.bottom) },
        )
        assertTrue(actions.captionInsets.drop(givenBefore).none { it.first == 1 })
        assertFalse("no node is read for an app that marks its own controls", service.on)
        assertEquals(0, service.reads)
    }

    @Test
    fun fr22_the_first_chrome_window_after_dsa_starts_has_room_for_its_tabs_in_the_title_bar_row() {
        actions.statusBarHeights = mapOf(262 to 58)
        started()
        // When the agent connects the host says what its windows draw at each density its
        // monitors have, and which apps draw in the title bar by the desktop caption contract.
        daemon.deliver(captionGeometry(262 to Triple(58, 70, 200), 130 to Triple(32, 48, 138)))
        daemon.deliver(captionLists(desktop = listOf("com.android.chrome")))
        scheduler.runDue()

        // The first Chrome task, before any window has opened and said anything: its caption
        // bar inset already carries the icon cell and the caption buttons at its density, so
        // Chrome finds its room in the title bar row from its first screen.
        tasks.change(listOf(appTask(1, packageName = "com.android.chrome", densityDpi = 262, bounds = TaskBounds(100, 50, 1100, 750))))
        scheduler.runDue()
        val at = taskUpdates().last { it.taskId == 1 }.bounds
        val width = at.right - at.left
        val given = actions.captionInsets.indexOfLast { it.first == 1 }
        assertEquals(TaskBounds(at.left, at.top, at.right, at.top + 58), actions.captionInsets[given].second)
        assertEquals(listOf(TaskBounds(0, 0, 70, 58), TaskBounds(width - 200, 0, width, 58)), actions.captionBoundingRects[given])
        assertFalse(actions.captionStatusBar[given])
        // Its window then says the same: nothing is given again.
        val before = actions.captionInsets.size
        daemon.deliver(titleBar(1, 58, 70, 200))
        scheduler.runDue()
        assertEquals(before, actions.captionInsets.size)
    }

    @Test
    fun fr22_the_forced_contract_and_below_the_title_bar_win_over_the_desktop_caption_insets() {
        actions.statusBarHeights = mapOf(262 to 58)
        started()
        daemon.deliver(
            captionLists(
                below = listOf("com.chrome.beta"),
                drawIn = listOf("com.chrome.dev"),
                desktop = listOf("com.android.chrome", "com.chrome.beta", "com.chrome.dev"),
            ),
        )
        scheduler.runDue()
        tasks.change(
            listOf(
                appTask(1, packageName = "com.chrome.beta", densityDpi = 262),
                appTask(2, packageName = "com.chrome.dev", densityDpi = 262),
            ),
        )
        scheduler.runDue()
        // Below the title bar: the consumed caption inset of an app that starts below the band.
        assertTrue(taskUpdates().last { it.taskId == 1 }.belowTitleBar)
        assertTrue(actions.captionOpaque[actions.captionInsets.indexOfLast { it.first == 1 }])
        // Forced: no inset at all.
        assertTrue(actions.captionInsets.none { it.first == 2 && it.second != null })
        assertTrue(taskUpdates().last { it.taskId == 2 }.transparentCaption)
    }

    @Test
    fun fr22_the_desktop_caption_insets_are_settled_when_a_task_starts() {
        actions.statusBarHeights = mapOf(262 to 58)
        val first = appTask(1, packageName = "com.android.chrome", densityDpi = 262)
        tasks.running = listOf(first)
        started()
        scheduler.runDue()
        assertTrue(actions.captionStatusBar[actions.captionInsets.indexOfLast { it.first == 1 }])

        // Named while Chrome is open: its task keeps the insets it started with.
        daemon.deliver(captionLists(desktop = listOf("com.android.chrome")))
        scheduler.runDue()
        tasks.change(listOf(first.copy(label = "Chrome, another page")))
        scheduler.runDue()
        assertTrue(actions.captionStatusBar[actions.captionInsets.indexOfLast { it.first == 1 }])

        // Its next task gets the desktop caption insets.
        tasks.change(listOf(appTask(2, packageName = "com.android.chrome", densityDpi = 262)))
        scheduler.runDue()
        assertFalse(actions.captionStatusBar[actions.captionInsets.indexOfLast { it.first == 2 }])
    }

    @Test
    fun fr22_a_forced_tasks_windows_find_their_controls_in_the_band_the_framework_tells_them() {
        val service = io.github.thisisthepy.dsa.agent.accessibility.FakeAccessibility()
        var exclusionChanged: ((List<TaskBounds>) -> Unit)? = null
        locator.up = daemon
        Agent(
            AGENT, tasks, actions, locator, windowing, injector, scheduler, log,
            editor = { editor },
            inputMethods = { hostInputMethodSelected++ },
            accessibility = service,
            clock = { scheduler.now },
            gestureExclusion = { onChange ->
                exclusionChanged = onChange
                true
            },
        ).start()
        scheduler.runDue()
        daemon.deliver(captionLists(drawIn = listOf("org.mozilla.firefox")))
        scheduler.runDue()
        val firefox = appTask(1, packageName = "org.mozilla.firefox", bounds = TaskBounds(100, 50, 1100, 750))
        val notes = appTask(2, packageName = "com.example.notes")
        tasks.change(listOf(firefox, notes))
        scheduler.runDue()
        val at = taskUpdates().last { it.taskId == 1 }.bounds

        // The window's title bar: 31 pixels high, its icon 48 pixels in, its buttons 138. The
        // framework is told the band's height over Firefox's task, and over no other.
        daemon.deliver(titleBar(1, 31, 48, 138))
        scheduler.runDue()
        assertEquals(1 to 31, actions.captionBands.last())
        assertTrue(actions.captionBands.none { it.first == 2 })

        // Firefox's window finds its two tabs, its new tab button and its tab counter in the
        // band and reports them as its system gesture exclusion there, with what the app keeps
        // clear below the band (its page's edges): the controls are those in the band, less
        // the caption buttons, and the strip's empty space drags the window.
        exclusionChanged!!.invoke(
            listOf(
                TaskBounds(at.left + 60, at.top, at.left + 260, at.top + 31),
                TaskBounds(at.left + 264, at.top, at.left + 464, at.top + 31),
                TaskBounds(at.left + 468, at.top, at.left + 508, at.top + 31),
                TaskBounds(at.left + 820, at.top, at.left + 870, at.top + 31),
                TaskBounds(at.left, at.top + 200, at.left + 20, at.top + 400),
            ),
        )
        scheduler.runDue()
        fun controls() = taskUpdates().last { it.taskId == 1 }.captionInteractiveList.map { listOf(it.left, it.top, it.right, it.bottom) }
        assertTrue(taskUpdates().last { it.taskId == 1 }.transparentCaption)
        assertEquals(
            listOf(listOf(60, 0, 260, 31), listOf(264, 0, 464, 31), listOf(468, 0, 508, 31), listOf(820, 0, 862, 31)),
            controls(),
        )
        // No accessibility service is turned on for it, and no node is read.
        assertFalse(service.on)
        assertEquals(0, service.reads)

        // Nothing is asked again while the band stays as it is, however long.
        val given = actions.captionBands.size
        tasks.change(listOf(firefox.copy(label = "Firefox, another page"), notes))
        scheduler.runDue()
        scheduler.advance(60_000)
        assertEquals(given, actions.captionBands.size)

        // A band of another height is told again; a full screen, where the host says the band
        // is 0 high, has none.
        daemon.deliver(titleBar(1, 40, 60, 180))
        scheduler.runDue()
        assertEquals(1 to 40, actions.captionBands.last())
        daemon.deliver(titleBar(1, 0, 0, 0))
        scheduler.runDue()
        assertEquals(1 to 0, actions.captionBands.last())

        // Firefox closes: its band ends with its task, and nothing more is asked.
        val before = actions.captionBands.size
        tasks.change(listOf(notes))
        scheduler.runDue()
        assertEquals(before, actions.captionBands.size)
        assertFalse(service.on)
    }

    @Test
    fun fr22_no_app_is_forced_where_the_framework_cannot_find_its_controls() {
        actions.statusBarHeights = mapOf(262 to 58)
        actions.captionBand = false
        started()
        daemon.deliver(captionLists(drawIn = listOf("org.mozilla.firefox")))
        scheduler.runDue()
        tasks.change(listOf(appTask(1, packageName = "org.mozilla.firefox", densityDpi = 262)))
        scheduler.runDue()

        // Its tabs could not be pressed in a band that only drags, so Firefox stays as it is
        // without the switch: under the unified title bar with its band, drawing nothing there.
        assertFalse(taskUpdates().last { it.taskId == 1 }.transparentCaption)
        assertTrue(actions.captionInsets.any { it.first == 1 && it.second != null })
        assertTrue(actions.captionBands.isEmpty())
        // The framework is asked once.
        tasks.change(listOf(appTask(2, packageName = "org.mozilla.firefox", densityDpi = 262)))
        scheduler.runDue()
        assertEquals(1, actions.captionBandAsked)
    }

    @Test
    fun fr18_drawing_a_forced_app_in_the_title_bar_turns_no_accessibility_service_on() {
        val service = io.github.thisisthepy.dsa.agent.accessibility.FakeAccessibility()
        locator.up = daemon
        Agent(
            AGENT, tasks, actions, locator, windowing, injector, scheduler, log,
            editor = { editor },
            inputMethods = { hostInputMethodSelected++ },
            accessibility = service,
            clock = { scheduler.now },
        ).start()
        scheduler.runDue()
        daemon.deliver(captionLists(drawIn = listOf("org.mozilla.firefox")))
        scheduler.runDue()
        tasks.change(listOf(appTask(1, packageName = "org.mozilla.firefox")))
        scheduler.runDue()
        daemon.deliver(titleBar(1, 31, 48, 138))
        scheduler.runDue()
        assertTrue(taskUpdates().last { it.taskId == 1 }.transparentCaption)
        // With no accessibility client on the host, every app in the guest stays as it is
        // without accessibility: the service is never turned on.
        assertFalse(service.on)
        assertEquals(0, service.reads)
        assertEquals(null, service.onEvent)
    }

    @Test
    fun fr22_a_windowed_task_gets_no_bottom_inset() {
        actions.statusBarHeights = mapOf(262 to 39)
        tasks.running = listOf(appTask(1, densityDpi = 262))
        started()

        // The only band the task is given is its title bar, along its top edge: nothing along
        // its bottom edge stands in for a navigation bar the host does not have.
        val at = taskUpdates().first { it.taskId == 1 }.bounds
        val given = actions.captionInsets.filter { it.first == 1 }.mapNotNull { it.second }
        assertTrue(given.isNotEmpty())
        for (frame in given) {
            assertEquals(at.top, frame.top)
            assertTrue("$frame reaches the task's bottom edge at ${at.bottom}", frame.bottom < at.bottom)
        }
    }
}
