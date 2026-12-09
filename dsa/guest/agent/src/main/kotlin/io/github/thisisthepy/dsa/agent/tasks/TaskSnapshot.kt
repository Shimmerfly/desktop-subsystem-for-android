package io.github.thisisthepy.dsa.agent.tasks

/** A rectangle in guest display pixels: left and top inclusive, right and bottom exclusive. */
data class TaskBounds(val left: Int, val top: Int, val right: Int, val bottom: Int) {
    /** Whether it covers no pixel: the framework has not given the task bounds. */
    fun isEmpty() = right <= left || bottom <= top

    companion object {
        val EMPTY = TaskBounds(0, 0, 0, 0)
    }
}

/** What kind of task the framework says a task is. Only app tasks get a host window. */
enum class TaskKind {
    /** An ordinary app task (the framework's standard activity type). */
    APP,

    /** Home, recents, the assistant, a dream, or anything else that is not an app's own task. */
    OTHER,
}

/** One running task as the framework describes it, read on the guest. */
data class TaskSnapshot(
    val taskId: Int,
    val kind: TaskKind,
    /** The package of the task's root activity; null when the framework names none. */
    val packageName: String?,
    val label: String,
    val bounds: TaskBounds,
    val focused: Boolean,
    /** The density the task's app draws at, in dots per inch; 0 when the framework names none. */
    val densityDpi: Int = 0,
    /**
     * The screen size the task's configuration gives its app; null when the framework names
     * none. The host is not told it: it only says what to hold while a window is resized.
     */
    val screenDp: ScreenDp? = null,
    /**
     * The smallest size the framework gives the task, in pixels; 0 when the framework does not
     * say. The host keeps the task's window to it: asking for less would leave the task at
     * another size than the one asked for.
     */
    val minWidth: Int = 0,
    val minHeight: Int = 0,
    /**
     * What the task's app tells the system about its status bar's icons now, which the host's
     * caption buttons follow: filled in by the agent from the window manager's live reports
     * ([SystemBarAppearances]); unknown while the app has expressed nothing.
     */
    val statusBar: StatusBarAppearance = StatusBarAppearance.UNKNOWN,
    /** The status bar color the app set, as ARGB; 0 when it set none. */
    val statusBarColor: Int = 0,
    /** The orientation the task's top activity is locked to, which the host's window keeps. */
    val orientation: TaskOrientation = TaskOrientation.UNSPECIFIED,
    /** Which kind of full screen the task's app asks for, if any ([fullScreenRequest]). */
    val fullscreenRequest: FullScreenRequest = FullScreenRequest.NONE,
    /**
     * Whether the task is in the fullscreen windowing mode: its app left freeform for it. The
     * host is not told it; the agent keeps such a task in its window when the host says so
     * ([FullScreenHolds]).
     */
    val leftFreeform: Boolean = false,
    /** Whether the task's app went into picture-in-picture. */
    val pictureInPicture: Boolean = false,
    /**
     * Whether the task's app asked to draw its own title bar (a transparent caption bar
     * background), as apps do on Android's own desktop windows.
     */
    val transparentCaption: Boolean = false,
    /**
     * Whether the task is reported with [transparentCaption] because the agent forced the title
     * bar contract on its app ([io.github.thisisthepy.dsa.agent.windowing.TitleBarContract]):
     * filled in by the agent. Such an app never asked and is given no inset, so it draws its top
     * bar from the window's left edge, and the host's window draws no icon cell there.
     */
    val titleBarContractForced: Boolean = false,
    /**
     * Whether the task's app starts below the title bar, as the host's user chose for the app:
     * filled in by the agent ([io.github.thisisthepy.dsa.agent.windowing.BelowTitleBar]). Such
     * a task is never reported with [transparentCaption]: the band is the host's.
     */
    val belowTitleBar: Boolean = false,
    /**
     * Whether Back in the task lands on a screen the user saw, so the host draws the back
     * arrow: filled in by the agent from [stack] ([BackStacks]).
     */
    val canGoBack: Boolean = false,
    /**
     * The task's activities as far as Back is concerned; null for a task whose Back the agent
     * never offers (a widget's setup), which keeps [canGoBack] as it is.
     */
    val stack: TaskStack? = null,
    /**
     * Whether the task's top activity says it handles a change of density itself (its
     * manifest's configChanges include density), so Android redraws it at a new density
     * instead of relaunching it. The host gives only such a task another monitor's density,
     * and scales the window of any other.
     */
    val handlesDensityChange: Boolean = false,
    /**
     * Whether the framework can give the task a new density without relaunching its activity
     * although the activity does not say it handles one ([io.github.thisisthepy.dsa.agent.windowing.ForcedDensity]).
     * The host gives an app set to System (forced) scaling another monitor's density only then.
     */
    val forcedDensityAvailable: Boolean = false,
    /**
     * Whether the task's top and root activities say they handle a change of font scale
     * themselves (configChanges include fontScale), so Android redraws them at a new font
     * scale instead of restarting them. The agent holds a new font scale while a task that
     * does not is open. The host is not told it.
     */
    val handlesFontScaleChange: Boolean = false,
    /**
     * Where in the title bar band the app has controls, relative to the task's top left
     * corner: filled in by the agent from what the app keeps clear of system gestures, while
     * [transparentCaption] is set.
     */
    val captionInteractive: List<TaskBounds> = emptyList(),
    /**
     * Every package the framework names for the task: its root activity's, the one of the
     * intent that started it and its top activity's. An app is still open while any of its
     * activities is in a task: under a permission dialog it opened (which the framework counts
     * as the task's root once the app's own activities are finishing), or on top of another
     * app's task. The host is not told it.
     */
    val activityPackages: Set<String> = emptySet(),
) {
    /** Whether the task's app asks to fill the screen, in either way. */
    val fullscreen: Boolean get() = fullscreenRequest != FullScreenRequest.NONE
}

/**
 * How a task's app asks to fill the screen. The host shows each kind as the user's setting
 * for it says: on the whole screen or inside the window.
 */
enum class FullScreenRequest {
    /** It does not. */
    NONE,

    /**
     * A clear request: the task left freeform for the fullscreen windowing mode, its top
     * activity's theme sets android:windowFullscreen, or it hides both system bars while it
     * asks for landscape.
     */
    EXPLICIT,

    /** It hides both system bars and asks for no landscape orientation (immersive mode). */
    BARS_HIDDEN,
}

/**
 * Whether an app asked to fill the screen by hiding its bars (immersive mode): the window
 * insets types its task asks to be visible ([requestedVisibleTypes], a mask of
 * WindowInsets.Type) leave out both the status bars and the navigation bars. Null, when the
 * framework does not say, is not immersive.
 */
fun hidesBothSystemBars(requestedVisibleTypes: Int?): Boolean {
    if (requestedVisibleTypes == null) return false
    val bars = STATUS_BARS or NAVIGATION_BARS
    return requestedVisibleTypes and bars == 0
}

/** WindowInsets.Type.statusBars() and navigationBars(). */
const val STATUS_BARS = 1
const val NAVIGATION_BARS = 2

/** The orientation a task's top activity asks for. */
enum class TaskOrientation {
    /** It does not lock its orientation, or the agent could not read it. */
    UNSPECIFIED,

    /** Portrait, reverse portrait, sensor portrait or user portrait. */
    PORTRAIT,

    /** Landscape, reverse landscape, sensor landscape or user landscape. */
    LANDSCAPE,
    ;

    companion object {
        /** The orientation an activity's screenOrientation (ActivityInfo.SCREEN_ORIENTATION_*) locks. */
        fun of(screenOrientation: Int): TaskOrientation = when (screenOrientation) {
            // PORTRAIT, SENSOR_PORTRAIT, REVERSE_PORTRAIT, USER_PORTRAIT.
            1, 7, 9, 12 -> PORTRAIT
            // LANDSCAPE, SENSOR_LANDSCAPE, REVERSE_LANDSCAPE, USER_LANDSCAPE.
            0, 6, 8, 11 -> LANDSCAPE
            else -> UNSPECIFIED
        }
    }
}

/** Whether an app asked for dark status bar icons (a light status bar) or light ones. */
enum class StatusBarAppearance {
    /** The agent could not read it. */
    UNKNOWN,

    /** Dark icons on a light status bar (APPEARANCE_LIGHT_STATUS_BARS). */
    LIGHT,

    /** Light icons on a dark status bar. */
    DARK,
}

/**
 * A configuration's screen size in density-independent pixels (Configuration's
 * screenWidthDp, screenHeightDp and smallestScreenWidthDp): what an app's resources, layout
 * and orientation are chosen by.
 */
data class ScreenDp(val widthDp: Int, val heightDp: Int, val smallestWidthDp: Int)

/** Reads the guest's running tasks and says when they may have changed. */
interface TaskSource {
    /** Every running task, top first. */
    fun snapshot(): List<TaskSnapshot>

    /** Calls [onChange], on any thread, whenever a task may have appeared, changed or ended. */
    fun listen(onChange: () -> Unit)
}

/** ActivityInfo.CONFIG_DENSITY: the bit of an activity's configChanges for a change of density. */
const val CONFIG_DENSITY = 0x1000

/**
 * Whether an activity whose manifest declares [configChanges] (ActivityInfo.configChanges)
 * handles a change of density itself. Android relaunches any other activity when its density
 * changes.
 */
fun handlesDensityChange(configChanges: Int): Boolean = (configChanges and CONFIG_DENSITY) != 0

/** ActivityInfo.CONFIG_FONT_SCALE: the bit of an activity's configChanges for a change of font scale. */
const val CONFIG_FONT_SCALE = 0x40000000

/**
 * Whether an activity whose manifest declares [configChanges] handles a change of font scale
 * itself. Android restarts any other activity when the font scale changes.
 */
fun handlesFontScaleChange(configChanges: Int): Boolean = (configChanges and CONFIG_FONT_SCALE) != 0

/**
 * The open apps Android would restart for a change of font scale: each app task whose
 * activities do not say they handle one, by package.
 */
fun restartedByFontScale(tasks: List<TaskSnapshot>): List<String> =
    tasks.filter { it.kind == TaskKind.APP && !it.handlesFontScaleChange }
        .map { it.packageName ?: "task ${it.taskId}" }
        .distinct()

/**
 * Whether a task's app asked to fill the screen, in any of the ways an app asks: its task left
 * the freeform windowing mode for fullscreen ([fullscreenMode]), its top activity's theme sets
 * android:windowFullscreen ([fullscreenTheme]), or it hides both its status and navigation
 * bars ([requestedVisibleTypes], see [hidesBothSystemBars]) while it asks for landscape
 * ([orientation]). The theme is read from the app's manifest before any of its code runs, so
 * a task that asks this way is known to fill the screen from the moment it is created, before
 * its activity has a window.
 *
 * Hiding both bars alone does not count. A phone app hides them to fill the screen it is in,
 * which in a window is the window: YouTube's Shorts feed does on every visit, and turning its
 * window into a monitor-filling one without a title bar (and without minimize) took away the
 * window the user had. A video player's or a game's full screen button on a phone hides the
 * bars and turns the phone on its side, so the two together are the request.
 */
fun asksForFullScreen(
    fullscreenMode: Boolean,
    requestedVisibleTypes: Int?,
    fullscreenTheme: Boolean,
    orientation: TaskOrientation = TaskOrientation.UNSPECIFIED,
): Boolean =
    fullScreenRequest(fullscreenMode, requestedVisibleTypes, fullscreenTheme, orientation) ==
        FullScreenRequest.EXPLICIT

/**
 * Which kind of full screen a task's app asks for: [FullScreenRequest.EXPLICIT] in the ways
 * [asksForFullScreen] counts, [FullScreenRequest.BARS_HIDDEN] when it hides both its bars
 * without landscape, which the agent reports apart so the host can keep it inside its window
 * (the default) or fill the screen with it, as the user chose.
 */
fun fullScreenRequest(
    fullscreenMode: Boolean,
    requestedVisibleTypes: Int?,
    fullscreenTheme: Boolean,
    orientation: TaskOrientation = TaskOrientation.UNSPECIFIED,
): FullScreenRequest = when {
    fullscreenMode || fullscreenTheme -> FullScreenRequest.EXPLICIT
    !hidesBothSystemBars(requestedVisibleTypes) -> FullScreenRequest.NONE
    orientation == TaskOrientation.LANDSCAPE -> FullScreenRequest.EXPLICIT
    else -> FullScreenRequest.BARS_HIDDEN
}

/**
 * The bounds the agent starts an app at, on a display of [displayWidth] by [displayHeight]
 * guest pixels: the whole display when the activity it starts sets android:windowFullscreen
 * in its theme ([fullscreenTheme]), else null for the framework's own freeform default.
 *
 * The host fills its monitor with the window of a task whose app asks for full screen. Started
 * at the framework's phone-sized default, such a task would be resized to the monitor right
 * after its activity was created, across Android's size classes (smallest width, screen
 * layout size), and Android relaunches an activity that does not declare it handles those,
 * so the app would lose its state and draw its first frames twice. Started at the whole
 * display, which is at least as large as the main monitor, fitting the task to its monitor
 * keeps it in the size classes of a large screen, and where the monitor is the display's size
 * it is not resized at all. Null when the display's size is not known.
 */
fun launchBounds(fullscreenTheme: Boolean, displayWidth: Int, displayHeight: Int): TaskBounds? =
    if (fullscreenTheme && displayWidth > 0 && displayHeight > 0) {
        TaskBounds(0, 0, displayWidth, displayHeight)
    } else {
        null
    }
