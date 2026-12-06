package io.github.thisisthepy.dsa.agent.platform

import android.app.ActivityManager
import android.app.ActivityOptions
import android.app.ActivityTaskManager
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.graphics.Insets
import android.graphics.Rect
import android.net.Uri
import android.os.Binder
import android.provider.Settings
import android.view.Display
import android.view.WindowInsets
import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.requests.ResizeOutcome
import io.github.thisisthepy.dsa.agent.requests.SettingsPage
import io.github.thisisthepy.dsa.agent.requests.TaskActions
import io.github.thisisthepy.dsa.agent.tasks.ScreenDp
import io.github.thisisthepy.dsa.agent.tasks.TaskBounds
import io.github.thisisthepy.dsa.agent.windowing.InsetsSourceForm
import io.github.thisisthepy.dsa.agent.windowing.WINDOWING_MODE_FREEFORM
import java.lang.reflect.InvocationTargetException

/** Starts, ends, moves and resizes tasks through the framework. */
class AndroidTaskActions(
    private val context: Context,
    private val log: Log,
) : TaskActions {
    private val themes = FullScreenThemes(context, log)
    private var warnedNoDensity = false
    private var warnedNoInsets = false

    /** Owns the inset sources the agent gives tasks, which name their owner. */
    private val insetsOwner = Binder()
    private var warnedNoScreenOverrides = false

    /** Whether this framework lacks the calls that hold a task's screen size. */
    private var noScreenOverrides = false

    /** The Settings pages this Settings lacks, each said once in the log. */
    private val missingPages = mutableSetOf<String>()

    override fun launchApp(packageName: String): Boolean = launch(packageName, Intent.FLAG_ACTIVITY_NEW_TASK)

    override fun supportsMultipleWindows(packageName: String): Boolean =
        io.github.thisisthepy.dsa.agent.platform.supportsMultipleWindows(context.packageManager, packageName)

    /**
     * Starts the launcher activity with FLAG_ACTIVITY_MULTIPLE_TASK beside NEW_TASK, which
     * makes the framework start another task rather than bring the app's task to the front,
     * as Android's desktop windows do for New window.
     */
    override fun launchNewWindow(packageName: String): Boolean =
        launch(packageName, Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_MULTIPLE_TASK)

    /**
     * Starts the shortcut through LauncherApps, as the default launcher, in a freeform window
     * on the guest display like any app the host launches. Android throws when the app has no
     * such shortcut or it is turned off.
     */
    override fun launchShortcut(packageName: String, shortcutId: String): Boolean {
        val launcher = context.getSystemService(android.content.pm.LauncherApps::class.java) ?: return false
        val options = ActivityOptions.makeBasic().setLaunchDisplayId(Display.DEFAULT_DISPLAY)
        freeform(options)
        return try {
            launcher.startShortcut(packageName, shortcutId, null, options.toBundle(), android.os.Process.myUserHandle())
            true
        } catch (e: ActivityNotFoundException) {
            log.warn("$packageName has no shortcut $shortcutId to start, or it is turned off", e)
            false
        } catch (e: IllegalStateException) {
            log.warn("the shortcut $shortcutId of $packageName cannot start before the user's storage is unlocked", e)
            false
        } catch (e: SecurityException) {
            log.warn("the framework refused to start the shortcut $shortcutId of $packageName", e)
            false
        }
    }

    private fun launch(packageName: String, flags: Int): Boolean {
        val intent = context.packageManager.getLaunchIntentForPackage(packageName) ?: return false
        intent.addFlags(flags)
        val options = ActivityOptions.makeBasic().setLaunchDisplayId(Display.DEFAULT_DISPLAY)
        freeform(options)
        themes.startBounds(intent)?.let { options.setLaunchBounds(it) }
        return try {
            context.startActivity(intent, options.toBundle())
            true
        } catch (e: ActivityNotFoundException) {
            log.warn("$packageName has no activity to start", e)
            false
        } catch (e: SecurityException) {
            log.warn("the framework refused to start $packageName", e)
            false
        }
    }

    override fun openAppSettings(packageName: String?, page: SettingsPage): Boolean {
        if (packageName == null) return startSettings(Intent(Settings.ACTION_MANAGE_APPLICATIONS_SETTINGS), "the list of apps")
        val action = when (page) {
            SettingsPage.DETAILS -> Settings.ACTION_APPLICATION_DETAILS_SETTINGS
            // Settings' UserAspectRatioAppActivity, which takes the package as its data.
            SettingsPage.ASPECT_RATIO -> ACTION_MANAGE_USER_ASPECT_RATIO_SETTINGS
            SettingsPage.OPEN_BY_DEFAULT -> Settings.ACTION_APP_OPEN_BY_DEFAULT_SETTINGS
        }
        val data = Uri.fromParts("package", packageName, null)
        if (action == Settings.ACTION_APPLICATION_DETAILS_SETTINGS) return startSettings(Intent(action, data), packageName)
        return try {
            startSettings(Intent(action, data), packageName, rethrowMissing = true)
        } catch (e: ActivityNotFoundException) {
            // A Settings without this page still has the app's info, where the user finds it.
            if (missingPages.add(action)) log.warn("Settings has no $action page; the app's info opens instead", e)
            startSettings(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, data), packageName)
        }
    }

    /**
     * Starts the Settings page [intent] as a task of its own in a freeform window; [what] names
     * it in the log. A missing page is thrown on when [rethrowMissing], else it is false.
     */
    private fun startSettings(intent: Intent, what: String, rethrowMissing: Boolean = false): Boolean {
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_MULTIPLE_TASK)
        val options = ActivityOptions.makeBasic().setLaunchDisplayId(Display.DEFAULT_DISPLAY)
        freeform(options)
        return try {
            context.startActivity(intent, options.toBundle())
            true
        } catch (e: ActivityNotFoundException) {
            if (rethrowMissing) throw e
            log.warn("Settings has no page for $what", e)
            false
        } catch (e: SecurityException) {
            log.warn("the framework refused to open the settings of $what", e)
            false
        }
    }

    override fun closeTask(taskId: Int): Boolean = ActivityTaskManager.getService().removeTask(taskId)

    /**
     * Focuses the task through IActivityTaskManager.setFocusedTask, which moves it to the
     * front of its display and makes its top window the one keys go to. A task that has
     * ended, or a framework without the call, refuses.
     */
    override fun focusTask(taskId: Int): Boolean = try {
        ActivityTaskManager.getService().setFocusedTask(taskId)
        true
    } catch (e: LinkageError) {
        log.warn("this framework has no setFocusedTask; keys go to whichever task the guest focused", e)
        false
    } catch (e: RuntimeException) {
        log.warn("the framework refused to focus task $taskId", e)
        false
    }

    /**
     * Moves a freeform task through IActivityTaskManager.resizeTask, the call behind
     * `cmd activity task resize`. It returns nothing: the window manager drops a request for a
     * task it cannot resize, and with shell transitions it may apply the bounds after the
     * call returns. The agent sees the result in the task's bounds.
     */
    override fun moveTask(taskId: Int, bounds: TaskBounds): Boolean = try {
        ActivityTaskManager.getService().resizeTask(
            taskId,
            Rect(bounds.left, bounds.top, bounds.right, bounds.bottom),
            RESIZE_MODE_PRESERVE_WINDOW,
        )
        true
    } catch (e: LinkageError) {
        log.warn("this framework has no resizeTask; tasks cannot be moved apart", e)
        false
    }

    /**
     * Gives the task [bounds], and its app [densityDpi] when one is asked for. A density goes
     * with the bounds in one window container transaction, so the app relays out once; if
     * that is not possible, the task still gets its bounds through [moveTask].
     */
    override fun resizeTask(taskId: Int, bounds: TaskBounds, densityDpi: Int?): ResizeOutcome {
        if (densityDpi != null && applyWithDensity(taskId, bounds, densityDpi)) return ResizeOutcome.APPLIED
        return when {
            !moveTask(taskId, bounds) -> ResizeOutcome.REFUSED
            densityDpi == null -> ResizeOutcome.APPLIED
            else -> ResizeOutcome.BOUNDS_ONLY
        }
    }

    /**
     * Gives the task [bounds] while its configuration keeps [screen], in one window container
     * transaction (setBounds, setScreenSizeDp and setSmallestScreenWidthDp). The screen size in
     * dp is what an app's resources and layout are chosen by; held at [screen], only the
     * task's window configuration changes, which does not relaunch the task's activities, so
     * the app lays itself out again in the new bounds within a frame. Split screen holds a
     * task's configuration the same way while its divider is dragged. The orientation follows
     * from the screen size in dp, so it holds too. If this framework lacks the calls, the agent
     * logs it once and the task gets plain bounds through [moveTask].
     */
    override fun resizeTaskLive(taskId: Int, bounds: TaskBounds, screen: ScreenDp): ResizeOutcome {
        val pin = listOf(
            "setScreenSizeDp" to listOf(screen.widthDp, screen.heightDp),
            "setSmallestScreenWidthDp" to listOf(screen.smallestWidthDp),
        )
        if (!noScreenOverrides && applyTransaction(taskId, bounds, pin, ::warnNoScreenOverrides)) return ResizeOutcome.APPLIED
        return if (moveTask(taskId, bounds)) ResizeOutcome.BOUNDS_ONLY else ResizeOutcome.REFUSED
    }

    /**
     * Gives the task [bounds] and clears the screen size [resizeTaskLive] held, so the task's
     * configuration follows its bounds again, with [densityDpi] when one is asked for, all in
     * one window container transaction: the app is reconfigured once, at its final size and
     * density. A screen size of 0 (Configuration's SCREEN_WIDTH_DP_UNDEFINED and the others)
     * is how a transaction removes the override. If this framework lacks the calls, the task
     * was never held either, and this is [resizeTask].
     */
    override fun endLiveResize(taskId: Int, bounds: TaskBounds, densityDpi: Int?): ResizeOutcome {
        val clear = mutableListOf(
            "setScreenSizeDp" to listOf(Configuration.SCREEN_WIDTH_DP_UNDEFINED, Configuration.SCREEN_HEIGHT_DP_UNDEFINED),
            "setSmallestScreenWidthDp" to listOf(Configuration.SMALLEST_SCREEN_WIDTH_DP_UNDEFINED),
        )
        if (densityDpi != null) clear += "setDensityDpi" to listOf(densityDpi)
        if (!noScreenOverrides && applyTransaction(taskId, bounds, clear, ::warnNoScreenOverrides)) return ResizeOutcome.APPLIED
        return resizeTask(taskId, bounds, densityDpi)
    }

    /**
     * Sets the task's bounds and density in one WindowContainerTransaction, applied through
     * the window organizer controller. This is how the framework's own desktop windowing
     * gives a task a density of its own (WindowContainerTransaction.setDensityDpi): the task's
     * configuration carries the density, so each task on the one display can draw at the
     * density of its own host monitor. False when this framework lacks the calls or refused.
     */
    private fun applyWithDensity(taskId: Int, bounds: TaskBounds, densityDpi: Int): Boolean =
        applyTransaction(taskId, bounds, listOf("setDensityDpi" to listOf(densityDpi)), ::warnNoDensity)

    /**
     * Applies one WindowContainerTransaction to the task through the window organizer
     * controller: setBounds with [bounds], then each of [calls], a method that takes the
     * task's token and the given ints. Applying a transaction needs MANAGE_ACTIVITY_TASKS, not
     * a registered organizer. None of these classes is in the SDK, so they are reached by
     * reflection. False when this framework lacks them or refused; [warn] hears why.
     */
    private fun applyTransaction(
        taskId: Int,
        bounds: TaskBounds,
        calls: List<Pair<String, List<Int>>>,
        warn: (Throwable) -> Unit,
    ): Boolean {
        return try {
            val token = taskToken(taskId) ?: return false
            val tokenClass = Class.forName("android.window.WindowContainerToken")
            val transactionClass = Class.forName("android.window.WindowContainerTransaction")
            val transaction = transactionClass.getConstructor().newInstance()
            transactionClass.getMethod("setBounds", tokenClass, Rect::class.java)
                .invoke(transaction, token, Rect(bounds.left, bounds.top, bounds.right, bounds.bottom))
            for ((name, args) in calls) {
                val types = arrayOf<Class<*>>(tokenClass) + args.map { Int::class.javaPrimitiveType!! }
                transactionClass.getMethod(name, *types).invoke(transaction, token, *args.toTypedArray())
            }
            commit(transactionClass, transaction)
        } catch (e: ReflectiveOperationException) {
            warn(e)
            false
        } catch (e: LinkageError) {
            warn(e)
            false
        } catch (e: RuntimeException) {
            warn(e)
            false
        }
    }

    /**
     * Puts the task in the freeform windowing mode at [freeformBounds], or in the fullscreen
     * one with null, in one WindowContainerTransaction (setWindowingMode, and setBounds for
     * freeform). A task whose app left freeform for fullscreen comes back to its host window
     * this way, at the size it had, when the user keeps its full screen inside the window.
     */
    override fun setWindowingMode(taskId: Int, freeformBounds: TaskBounds?): Boolean = try {
        val token = taskToken(taskId)
        if (token == null) {
            false
        } else {
            val tokenClass = Class.forName("android.window.WindowContainerToken")
            val transactionClass = Class.forName("android.window.WindowContainerTransaction")
            val transaction = transactionClass.getConstructor().newInstance()
            // WindowConfiguration.WINDOWING_MODE_FULLSCREEN is 1.
            val mode = if (freeformBounds != null) WINDOWING_MODE_FREEFORM else 1
            transactionClass.getMethod("setWindowingMode", tokenClass, Int::class.javaPrimitiveType)
                .invoke(transaction, token, mode)
            if (freeformBounds != null) {
                transactionClass.getMethod("setBounds", tokenClass, Rect::class.java).invoke(
                    transaction,
                    token,
                    Rect(freeformBounds.left, freeformBounds.top, freeformBounds.right, freeformBounds.bottom),
                )
            }
            commit(transactionClass, transaction)
        }
    } catch (e: ReflectiveOperationException) {
        log.warn("the framework cannot change task $taskId's windowing mode", e)
        false
    } catch (e: LinkageError) {
        log.warn("the framework cannot change task $taskId's windowing mode", e)
        false
    } catch (e: RuntimeException) {
        log.warn("the framework refused to change task $taskId's windowing mode", e)
        false
    }

    /**
     * Applies [transaction] through the window organizer controller, which needs
     * MANAGE_ACTIVITY_TASKS, not a registered organizer. False when the framework has no
     * controller.
     */
    private fun commit(transactionClass: Class<*>, transaction: Any): Boolean {
        val controller = organizer
            ?: Class.forName("android.app.IActivityTaskManager")
                .getMethod("getWindowOrganizerController")
                .invoke(ActivityTaskManager.getService())
                ?.also { organizer = it }
            ?: return false
        Class.forName("android.window.IWindowOrganizerController")
            .getMethod("applyTransaction", transactionClass)
            .invoke(controller, transaction)
        return true
    }

    /**
     * Gives the task inset sources of the status bar and the caption bar types covering
     * [frame], or removes them when [frame] is null, in one window container transaction
     * (WindowContainerTransaction.addInsetsSource and removeInsetsSource). This is how the
     * framework's own desktop windowing gives a freeform task the inset of the caption it draws
     * over the task: the frame is in display pixels, and the task's windows receive the part
     * that overlaps them. The status bar type is given too because the host window's title bar
     * is Android's status bar: the guest has no status bar of its own, and most apps lay out
     * their top edge by the status bar inset, as on a phone. Stock Android hands a freeform
     * window only its caption bar and IME insets; the image's window manager keeps the status
     * bar inset too (make-image.py's SERVICES_CODE), so an app that pads by it keeps its
     * toolbar below the title bar. The sources do not force their insets to be consumed, so an
     * app drawing edge to edge draws its status bar background under the band, and Android
     * draws the status bar colour of an app that does not there.
     *
     * The caption bar source carries [boundingRects], relative to [frame], as Android's own
     * desktop windows give an app that draws its own title bar the places their caption draws
     * over (WindowDecoration's calculateBoundingRectsInsets); the app reads them with
     * WindowInsets.getBoundingRects(captionBar()). The status bar source carries none.
     *
     * With [opaque] the task's app starts below the band, as the user chose for it. The task
     * then gets what the framework's desktop windowing gives an app that asked for no
     * transparent caption (DesktopModeWindowDecoration.updateRelayoutParams): no status bar
     * source, which a freeform window never has there, and a caption bar source that carries
     * InsetsSource.FLAG_FORCE_CONSUMING_OPAQUE_CAPTION_BAR (with FLAG_FORCE_CONSUMING, for an
     * app that hides the caption). DecorView.updateColorViews consumes such a caption inset
     * for the app: the content root gets it as its top margin, the app is dispatched a top
     * inset of 0, and the decor paints the app's status bar colour, or its window background,
     * in the band. DecorView does not do so for a window that asks for a transparent caption
     * bar background, which keeps its caption inset.
     *
     * Without [statusBar] the task gets only the caption bar source, as the framework's own
     * desktop windowing gives every freeform task (WindowDecoration.relayout adds a caption bar
     * source and no status bar one), with [boundingRects] on it; a status bar source given
     * before is taken away.
     */
    override fun setCaptionInset(
        taskId: Int,
        frame: TaskBounds?,
        boundingRects: List<TaskBounds>,
        opaque: Boolean,
        statusBar: Boolean,
    ): Boolean = try {
        val token = taskToken(taskId)
        if (token == null) {
            false
        } else {
            val tokenClass = Class.forName("android.window.WindowContainerToken")
            val transactionClass = Class.forName("android.window.WindowContainerTransaction")
            val transaction = transactionClass.getConstructor().newInstance()
            val types = listOf(WindowInsets.Type.statusBars(), WindowInsets.Type.captionBar())
            for ((index, type) in types.withIndex()) {
                // A task below the title bar, or given the desktop caption insets, has no status
                // bar inset; one it was given while it was still expected under the unified
                // title bar is taken away.
                if (frame == null || ((opaque || !statusBar) && type == WindowInsets.Type.statusBars())) {
                    transactionClass.getMethod(
                        "removeInsetsSource",
                        tokenClass,
                        android.os.IBinder::class.java,
                        Int::class.javaPrimitiveType,
                        Int::class.javaPrimitiveType,
                    ).invoke(transaction, token, insetsOwner, index, type)
                } else {
                    val rects = boundingRects
                        .takeIf { it.isNotEmpty() && type == WindowInsets.Type.captionBar() }
                        ?.map { Rect(it.left, it.top, it.right, it.bottom) }
                        ?.toTypedArray()
                    val flags = if (opaque) FORCE_CONSUMING_CAPTION else 0
                    addInsetsSource(transactionClass, transaction, token, index, type, frame, rects, flags)
                }
            }
            commit(transactionClass, transaction)
        }
    } catch (e: ReflectiveOperationException) {
        warnNoInsets(e)
        false
    } catch (e: LinkageError) {
        warnNoInsets(e)
        false
    } catch (e: RuntimeException) {
        warnNoInsets(e)
        false
    }

    /**
     * WindowContainerTransaction.addInsetsSource in whichever form this framework has: with
     * bounding rectangles and flags (Android 15 and later), with bounding rectangles, or with
     * the frame alone. [boundingRects] and [flags] (InsetsSource's) go where the form takes
     * them. A form without flags cannot make the framework consume an inset, so flags asked of
     * it are refused rather than dropped: the caller then knows the task did not get them.
     */
    private fun addInsetsSource(
        transactionClass: Class<*>,
        transaction: Any,
        token: Any,
        index: Int,
        type: Int,
        frame: TaskBounds,
        boundingRects: Array<Rect>?,
        flags: Int = 0,
    ) {
        val methods = transactionClass.methods.filter { it.name == "addInsetsSource" }
        val form = InsetsSourceForm.choose(methods.map { m -> m.parameterTypes.map { it.typeName } })
            ?: throw NoSuchMethodException("WindowContainerTransaction.addInsetsSource")
        // A frame in display pixels, or the same band as a size from the task's top edge.
        val area: Any = when (form) {
            is InsetsSourceForm.Frame -> Rect(frame.left, frame.top, frame.right, frame.bottom)
            is InsetsSourceForm.Size -> Insets.of(0, frame.bottom - frame.top, 0, 0)
        }
        val count = when (form) {
            is InsetsSourceForm.Frame -> form.parameterCount
            is InsetsSourceForm.Size -> form.parameterCount
        }
        if (flags != 0 && count < 7) {
            throw NoSuchMethodException("WindowContainerTransaction.addInsetsSource with flags")
        }
        val args: Array<Any?> = when (count) {
            7 -> arrayOf(token, insetsOwner, index, type, area, boundingRects, flags)
            6 -> arrayOf(token, insetsOwner, index, type, area, boundingRects)
            else -> arrayOf(token, insetsOwner, index, type, area)
        }
        methods[form.index].invoke(transaction, *args)
    }

    /** The status bar heights read so far, by density. */
    /**
     * Asks the window manager's dsa-forced-density shell command, which DSA's framework adds,
     * to answer. An image without that change answers "Unknown command", which [serviceShell]
     * turns into a failure.
     */
    override fun forcedDensitySupported(): Boolean = try {
        serviceShell(WINDOW_SERVICE, FORCED_DENSITY_COMMAND) == "supported"
    } catch (e: Exception) {
        log.info("the window manager has no $FORCED_DENSITY_COMMAND command (${e.message})")
        false
    }

    /**
     * Marks the task, or takes the mark away, through the window manager's dsa-forced-density
     * shell command (`cmd window dsa-forced-density <task> true|false`), which needs the
     * MANAGE_ACTIVITY_TASKS permission the agent holds. The framework keeps the mark on the
     * task itself, so it ends with the task.
     */
    override fun markForcedDensity(taskId: Int, forced: Boolean): Boolean = try {
        serviceShell(WINDOW_SERVICE, FORCED_DENSITY_COMMAND, taskId.toString(), forced.toString())
        true
    } catch (e: Exception) {
        log.warn("the window manager did not mark task $taskId for forced system scaling", e)
        false
    }

    /**
     * Asks the window manager's dsa-caption-band shell command, which DSA's framework adds, to
     * answer. An image without that change answers "Unknown command", which [serviceShell]
     * turns into a failure.
     */
    override fun captionBandSupported(): Boolean = try {
        serviceShell(WINDOW_SERVICE, CAPTION_BAND_COMMAND) == "supported"
    } catch (e: Exception) {
        log.info("the window manager has no $CAPTION_BAND_COMMAND command (${e.message})")
        false
    }

    /**
     * Gives the task the height of the host's title bar band, or takes it away with 0, through
     * the window manager's dsa-caption-band shell command (`cmd window dsa-caption-band <task>
     * <pixels>`), which needs the MANAGE_ACTIVITY_TASKS permission the agent holds. The window
     * manager tells the task's activity windows, which then find their app's controls in the
     * band themselves. The framework keeps the band with the task, so it ends with the task.
     */
    override fun setCaptionBand(taskId: Int, height: Int): Boolean = try {
        serviceShell(WINDOW_SERVICE, CAPTION_BAND_COMMAND, taskId.toString(), height.toString())
        true
    } catch (e: Exception) {
        log.warn("the window manager did not take the title bar band of task $taskId", e)
        false
    }

    /**
     * Asks the window manager's dsa-keep-focus shell command, which DSA's framework adds, to
     * answer. An image without that change answers "Unknown command", which [serviceShell]
     * turns into a failure.
     */
    override fun keepFocusSupported(): Boolean = try {
        serviceShell(WINDOW_SERVICE, KEEP_FOCUS_COMMAND) == "supported"
    } catch (e: Exception) {
        log.info("the window manager has no $KEEP_FOCUS_COMMAND command (${e.message})")
        false
    }

    /**
     * Sets the apps that keep their focus through the window manager's dsa-keep-focus shell
     * command (`cmd window dsa-keep-focus set [PACKAGE...]`), which needs the
     * MANAGE_ACTIVITY_TASKS permission the agent holds. The framework keeps the list until the
     * window manager's process ends.
     */
    override fun setKeepFocus(packages: Set<String>): Boolean = try {
        serviceShell(WINDOW_SERVICE, KEEP_FOCUS_COMMAND, "set", *packages.sorted().toTypedArray())
        true
    } catch (e: Exception) {
        log.warn("the window manager did not take the apps that keep their focus", e)
        false
    }

    /**
     * Asks the window manager's dsa-return-size shell command, which DSA's framework adds, to
     * answer. An image without that change answers "Unknown command", which [serviceShell]
     * turns into a failure.
     */
    override fun returnSizeSupported(): Boolean = try {
        serviceShell(WINDOW_SERVICE, RETURN_SIZE_COMMAND) == "supported"
    } catch (e: Exception) {
        log.info("the window manager has no $RETURN_SIZE_COMMAND command (${e.message})")
        false
    }

    /**
     * Gives the task's top activity the size the task returns to when it finishes, or takes it
     * away with 0 by 0, through the window manager's dsa-return-size shell command (`cmd window
     * dsa-return-size <task> <width> <height>`), which needs the MANAGE_ACTIVITY_TASKS
     * permission the agent holds. The framework keeps the size with that activity, so it ends
     * with the activity.
     */
    override fun setReturnSize(taskId: Int, width: Int, height: Int): Boolean = try {
        serviceShell(WINDOW_SERVICE, RETURN_SIZE_COMMAND, taskId.toString(), width.toString(), height.toString())
        true
    } catch (e: Exception) {
        log.warn("the window manager did not take the size task $taskId returns to", e)
        false
    }

    /**
     * Asks the window manager's dsa-turn-size shell command, which DSA's framework adds, to
     * answer. An image without that change answers "Unknown command", which [serviceShell]
     * turns into a failure.
     */
    override fun turnSizeSupported(): Boolean = try {
        serviceShell(WINDOW_SERVICE, TURN_SIZE_COMMAND) == "supported"
    } catch (e: Exception) {
        log.info("the window manager has no $TURN_SIZE_COMMAND command (${e.message})")
        false
    }

    /**
     * Gives the task the size it takes when an activity of another fixed orientation starts on
     * it, or takes it away with 0 by 0, through the window manager's dsa-turn-size shell command
     * (`cmd window dsa-turn-size <task> <width> <height>`), which needs the
     * MANAGE_ACTIVITY_TASKS permission the agent holds.
     */
    override fun setTurnSize(taskId: Int, width: Int, height: Int): Boolean = try {
        serviceShell(WINDOW_SERVICE, TURN_SIZE_COMMAND, taskId.toString(), width.toString(), height.toString())
        true
    } catch (e: Exception) {
        log.warn("the window manager did not take the size task $taskId turns to", e)
        false
    }

    /**
     * Asks the window manager's dsa-overlay-density shell command, which DSA's framework adds,
     * to answer. An image without that change answers "Unknown command", which [serviceShell]
     * turns into a failure.
     */
    override fun overlayDensitySupported(): Boolean = try {
        serviceShell(WINDOW_SERVICE, OVERLAY_DENSITY_COMMAND) == "supported"
    } catch (e: Exception) {
        log.info("the window manager has no $OVERLAY_DENSITY_COMMAND command (${e.message})")
        false
    }

    /**
     * Gives the overlay window its density, or takes it away with 0, through the window
     * manager's dsa-overlay-density shell command (`cmd window dsa-overlay-density <window>
     * <dpi>`), which needs the MANAGE_ACTIVITY_TASKS permission the agent holds. The window
     * manager passes it to the window's app, which converts that window's views.
     */
    override fun setOverlayDensity(window: String, densityDpi: Int): Boolean = try {
        serviceShell(WINDOW_SERVICE, OVERLAY_DENSITY_COMMAND, window, densityDpi.toString())
        true
    } catch (e: Exception) {
        log.warn("the window manager did not give overlay window $window $densityDpi dpi", e)
        false
    }

    /** The density the window manager says it gave the overlay window last, 0 for none. */
    override fun overlayDensity(window: String): Int = try {
        serviceShell(WINDOW_SERVICE, OVERLAY_DENSITY_COMMAND, window).toIntOrNull() ?: 0
    } catch (e: Exception) {
        log.info("could not read the density of overlay window $window (${e.message})")
        0
    }

    private val statusBarHeights = HashMap<Int, Int>()

    /**
     * Reads the framework's status_bar_height at [densityDpi], as an app drawing at that
     * density reads it: the system configuration with only its density changed. The image's
     * framework overlay sets it to the title bar's height in pixels at each density Android
     * draws at on a monitor scale.
     */
    override fun statusBarHeight(densityDpi: Int): Int {
        if (densityDpi <= 0) return 0
        statusBarHeights[densityDpi]?.let { return it }
        val height = try {
            val system = android.content.res.Resources.getSystem()
            val id = system.getIdentifier("status_bar_height", "dimen", "android")
            if (id == 0) {
                0
            } else {
                val config = Configuration(system.configuration).apply { this.densityDpi = densityDpi }
                context.createConfigurationContext(config).resources.getDimensionPixelSize(id)
            }
        } catch (e: RuntimeException) {
            log.warn("could not read the status bar height at $densityDpi dpi", e)
            0
        }
        statusBarHeights[densityDpi] = height
        return height
    }

    private fun warnNoInsets(error: Throwable) {
        if (warnedNoInsets) return
        warnedNoInsets = true
        log.warn("could not give a task an inset through a window container transaction", error)
    }

    /**
     * The task's window container token (TaskInfo.token, not in the SDK). A task keeps its
     * token for as long as it lives, and a task ID is not given to another task while the
     * guest runs, so the tokens are kept: a resize then asks the framework for nothing before
     * its transaction. Reading the running tasks is a binder call that waits for the window
     * manager's lock and builds every task's description; on a busy guest it is one more wait
     * between a new size and the window manager, on the thread the size waits on. The tasks are
     * read again only for a task not seen yet, and the tokens of tasks that ended go then.
     */
    private fun taskToken(taskId: Int): Any? {
        tokens[taskId]?.let { return it }
        @Suppress("DEPRECATION")
        val running = context.getSystemService(ActivityManager::class.java).getRunningTasks(MAX_TASKS)
        val field = Class.forName("android.app.TaskInfo").getField("token")
        val read = HashMap<Int, Any>()
        for (info in running) field.get(info)?.let { read[info.taskId] = it }
        tokens = read
        return read[taskId]
    }

    /** Each running task's window container token, as [taskToken] last read them. */
    @Volatile
    private var tokens: Map<Int, Any> = emptyMap()

    /**
     * The window organizer controller, read once: it is the window manager's, which lives as
     * long as the guest does.
     */
    @Volatile
    private var organizer: Any? = null

    private fun warnNoDensity(error: Throwable) {
        if (warnedNoDensity) return
        warnedNoDensity = true
        log.warn("could not set a task's density through a window container transaction", error)
    }

    /**
     * Logs once that a task's screen size cannot be held. A framework that lacks the calls
     * (a missing class or method, not a refusal of one call) is not asked again, so each
     * step of a drag does not pay for the failed lookup.
     */
    private fun warnNoScreenOverrides(error: Throwable) {
        val missing = error is LinkageError || (error is ReflectiveOperationException && error !is InvocationTargetException)
        if (missing) noScreenOverrides = true
        if (warnedNoScreenOverrides) return
        warnedNoScreenOverrides = true
        log.warn(
            "could not hold a task's screen size through a window container transaction; " +
                "apps are reconfigured at each step of a resize",
            error,
        )
    }

    /**
     * Asks for a freeform window. On a freeform display that is what a new task gets anyway;
     * this covers a display the window manager has not switched yet. ActivityOptions'
     * setLaunchWindowingMode is not in the SDK, so it is called by reflection.
     */
    private fun freeform(options: ActivityOptions) {
        try {
            ActivityOptions::class.java.getMethod("setLaunchWindowingMode", Int::class.javaPrimitiveType)
                .invoke(options, WINDOWING_MODE_FREEFORM)
        } catch (e: ReflectiveOperationException) {
            log.warn("could not ask for a freeform window; the display's mode decides", e)
        }
    }

    private companion object {
        // ActivityTaskManager.RESIZE_MODE_PRESERVE_WINDOW: keep the app's window, do not
        // relaunch the activity.
        const val RESIZE_MODE_PRESERVE_WINDOW = 1

        const val MAX_TASKS = 1000

        // Context.WINDOW_SERVICE, the window manager's binder, and the shell command DSA's
        // framework adds to it.
        const val WINDOW_SERVICE = "window"
        const val FORCED_DENSITY_COMMAND = "dsa-forced-density"
        const val CAPTION_BAND_COMMAND = "dsa-caption-band"
        const val KEEP_FOCUS_COMMAND = "dsa-keep-focus"
        const val OVERLAY_DENSITY_COMMAND = "dsa-overlay-density"
        const val RETURN_SIZE_COMMAND = "dsa-return-size"
        const val TURN_SIZE_COMMAND = "dsa-turn-size"

        // InsetsSource.FLAG_FORCE_CONSUMING (1 shl 2) and
        // FLAG_FORCE_CONSUMING_OPAQUE_CAPTION_BAR (1 shl 4), the same in Android 16 and 17:
        // the flags the framework's desktop windowing gives the caption source of an app that
        // asked for no transparent caption. The SDK hides them.
        const val FORCE_CONSUMING_CAPTION = (1 shl 2) or (1 shl 4)

        // Settings.ACTION_MANAGE_USER_ASPECT_RATIO_SETTINGS, which the SDK hides. Settings of
        // Android 16 and 17 answers it with the package as data (UserAspectRatioAppActivity).
        const val ACTION_MANAGE_USER_ASPECT_RATIO_SETTINGS = "android.settings.MANAGE_USER_ASPECT_RATIO_SETTINGS"
    }
}
