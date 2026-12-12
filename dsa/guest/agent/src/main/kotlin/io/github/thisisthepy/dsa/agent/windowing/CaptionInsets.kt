package io.github.thisisthepy.dsa.agent.windowing

import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.requests.TaskActions
import io.github.thisisthepy.dsa.agent.tasks.TaskBounds

/**
 * Gives each task a top inset as high as the title bar its host window draws over it.
 *
 * The host window's title bar is Android's status bar. The window has no title bar above the
 * app: the app's frames fill the window from its top edge, and the window draws its caption
 * over them, where a phone draws its status bar. The host says how high that band is
 * ([setHeight]); the task gets status bar and caption bar inset sources of that height along
 * its top, which its app receives as its status bar, system bar and caption bar inset (the
 * image's window manager passes a freeform window its status bar inset, which stock Android
 * drops). An app that draws edge to edge then keeps its toolbar below the band, as below a
 * phone's status bar, and draws its own status bar background under the caption, whose
 * glyphs follow what it draws there. An app that does not draw edge to edge gets the status
 * bar background Android draws for it there, in its status bar colour. Nothing an app does
 * not choose to draw under the band is covered by it.
 *
 * The framework takes the inset's frame in display pixels, so it is given again whenever the
 * task's top edge moves ([update]). The frame reaches far past the task on both sides: only
 * its overlap with the task's windows counts, so a task that only changes width needs nothing
 * new.
 *
 * An app that draws its own title bar (it asked for a transparent caption bar background, as
 * on Android's desktop windows) is told where the host draws over the band: the caption bar
 * inset then carries two bounding rectangles (WindowInsets.getBoundingRects), the icon's cell
 * at the left end and the caption buttons at the right end, as wide as the host said. Those
 * rectangles are relative to the inset's frame, so that frame is then the task's own width,
 * given again when the task's left or right edge moves. The app's controls in the rest of the
 * band ([controls]) take the pointer on the host.
 *
 * A task that starts below the title bar ([update]'s `opaque`, the user's choice for its app)
 * gets the band another way, as Android's own desktop windows give it to an app that asked
 * for no transparent caption: no status bar inset, and a caption bar inset the framework
 * consumes for the app, so the app's content begins under the band and the app has no top
 * inset to handle. The host paints that band. The user's choice wins over an app that asks to
 * draw its own title bar. The framework does not consume the caption inset of a window that
 * asks for a transparent caption, so the caption bar inset of every such task carries one
 * bounding rectangle over the whole band, which tells the app the host takes all of it.
 *
 * A task whose app has the title bar contract forced ([update]'s `forced`, [TitleBarContract])
 * gets no top inset at all: no status bar and no caption bar source. Such an app never asked to
 * draw its own title bar, so it lays its top bar out below its system bar insets, the caption
 * bar's among them, and Android gives a visible caption bar source's whole height as a top
 * inset (InsetsSource.calculateInsets), so any band given here would keep its top bar below the
 * title bar. Its bounding rectangles cannot go either: they reach an app only with a caption bar
 * source. The band's place is still known ([bandOf]), so the framework can tell the task's windows
 * how high it is, and they find their controls there themselves ([CaptionBands]).
 *
 * A task whose app draws in the title bar by Android's desktop caption contract itself
 * ([update]'s `desktop`, the host's desktop caption list: Chrome) gets the insets Android's own
 * desktop windows give a freeform task: a caption bar source over the band as wide as the task,
 * carrying the icon's cell and the caption buttons as its bounding rectangles whether or not the
 * app has asked for a transparent caption yet, and no status bar source, which a freeform window
 * there never has. Such an app decides from these insets alone whether it is in a desktop
 * window: Chrome counts a status bar inset as one more rectangle over the caption bar, and a
 * caption bar without bounding rectangles as having no free part, so with the band every other
 * task gets it never finds room in the title bar. Given these, it asks for the transparent
 * caption itself and marks its controls, and is then an app that draws its own title bar like
 * any other ([controls]); the insets stay the same, so it keeps finding room. Before the host
 * says anything of such a task, its expected band carries the icon's cell and the caption
 * buttons as the host says its windows draw them at the task's density ([hostGeometry], told
 * for every density the host's monitors have when the agent connects and when the monitors
 * change), so the app's first screen, the first window after DSA starts included, already has
 * its tab strip in the title bar row; the host's own word for the task replaces them when its
 * window opens.
 *
 * The host can only say how high the band is once it has opened the task's window, which is
 * after the task's app has started and laid out its first screen. Many apps read their status
 * bar inset when a screen is created and never again (YouTube's home screen, for one), so a
 * band that arrived only then left such a screen's toolbar under the caption for as long as
 * the screen lived, while screens opened later sat below it. A task the host has not yet said
 * anything of ([update]'s `awaiting`) is therefore given a band at once, as high as the status
 * bar the framework's resources give at the task's density
 * ([TaskActions.statusBarHeight]), which the image sets to the title bar at that density's
 * monitor scale. The host's own height replaces it when it comes, by at most a few pixels on
 * a monitor of another scale.
 *
 * The band of a task whose app draws in the title bar (it asked for the transparent caption,
 * gets the desktop caption insets, or has the contract forced) is higher than the others' on a
 * monitor where the host's caption is lower than Chrome's tab strip: the host says both heights
 * for every window ([setHeight]'s `appDrawnHeight`) and every density ([hostGeometry]), and
 * such a task gets the higher one, its expected band included. So a task's height does not
 * change when the host's window hears later that its app draws in the title bar (Chrome's
 * window opens before Chrome asks for the transparent caption), and the first Chrome window
 * after DSA starts has the band from its first screen.
 *
 * A window that fills the screen has no title bar, and the host says so with a height of 0.
 * When the task is back in a window ([update]'s `awaiting` holds it again), that 0 no longer
 * says anything: the task gets the band it is expected to have until the host says how high
 * the title bar is now. That is the host's last height when the task still draws at the
 * density it had then, else the status bar at its density now. Held at the 0 of its full
 * screen, or at a band from before its density changed, an app that reads its inset once
 * (YouTube's home screen, back from Shorts) kept its toolbar under the caption.
 *
 * Not thread safe: the agent calls it from one thread.
 */
class CaptionInsets(
    private val actions: TaskActions,
    private val log: Log,
) {
    /**
     * What the host said of a task's band: its height, how far its icon and buttons reach, and
     * its height while the task's app draws in the title bar ([appDrawnHeight], 0 for the same
     * as [height]).
     */
    private data class Band(val height: Int, val startWidth: Int, val endWidth: Int, val appDrawnHeight: Int = 0) {
        /** The band's height for a task whose app draws in the title bar ([appDrawn]) or not. */
        fun heightFor(appDrawn: Boolean) = if (appDrawn && height > 0) maxOf(height, appDrawnHeight) else height
    }

    /**
     * What a task was last given: the inset's frame, its bounding rectangles, whether the app
     * starts below the band, and whether the band is a status bar inset too.
     */
    private data class Given(
        val frame: TaskBounds,
        val boundingRects: List<TaskBounds>,
        val opaque: Boolean = false,
        val statusBar: Boolean = true,
    )

    private val bands = HashMap<Int, Band>()

    /** The bands given to tasks the host has not said anything of yet. */
    private val expected = HashMap<Int, Band>()

    /** The tasks [update] last saw with a title bar to come, with the density each drew at. */
    private val titled = HashMap<Int, Int>()

    /** The last height above 0 the host gave each task, with the density the task drew at then. */
    private val lastHeight = HashMap<Int, Pair<Band, Int>>()

    /**
     * How far the icon's cell and the caption buttons reach at each density the host's monitors
     * have, as the host said ([hostGeometry]).
     */
    private var reachAt: Map<Int, Pair<Int, Int>> = emptyMap()

    /**
     * The band's height for an app that draws in the title bar at each density the host's
     * monitors have, as the host said ([hostGeometry]).
     */
    private var appDrawnAt: Map<Int, Int> = emptyMap()

    /** The tasks whose apps draw their own title bar. */
    private val drawing = HashSet<Int>()

    /** The tasks whose apps start below the title bar. */
    private val below = HashSet<Int>()

    /** The tasks whose apps have the title bar contract forced, which get no inset. */
    private val forced = HashSet<Int>()

    /** The tasks given the caption bar insets of Android's own desktop windows. */
    private val desktop = HashSet<Int>()

    /** What each task was last given; null once its inset was removed. */
    private val applied = HashMap<Int, Given?>()
    private var warned = false

    /**
     * The host says how far its windows' icon cell and caption buttons reach in from the band's
     * ends at each density its monitors have ([reaches]: density to start and end width), and
     * how high the band of an app that draws in the title bar is there ([appDrawnHeights]:
     * density to height), which replaces what it said before. A task given the desktop caption
     * insets that the host has said nothing of yet expects the icon and the buttons where they
     * are at its density, and a task whose app draws in the title bar expects that height.
     */
    fun hostGeometry(reaches: Map<Int, Pair<Int, Int>>, appDrawnHeights: Map<Int, Int> = emptyMap()) {
        reachAt = reaches.filterKeys { it > 0 }
            .mapValues { (_, reach) -> reach.first.coerceAtLeast(0) to reach.second.coerceAtLeast(0) }
        appDrawnAt = appDrawnHeights.filter { (density, height) -> density > 0 && height > 0 }
    }

    /**
     * The host's window draws its title bar over the task's top [height] pixels, its icon's
     * cell [startWidth] pixels in from the left end and its caption buttons [endWidth] pixels
     * in from the right end; over [appDrawnHeight] pixels (0 for [height]) while the task's app
     * draws in the title bar.
     */
    fun setHeight(
        taskId: Int,
        height: Int,
        bounds: TaskBounds?,
        startWidth: Int = 0,
        endWidth: Int = 0,
        appDrawnHeight: Int = 0,
    ) {
        val band = Band(height, startWidth.coerceAtLeast(0), endWidth.coerceAtLeast(0), appDrawnHeight.coerceAtLeast(0))
        bands[taskId] = band
        expected.remove(taskId)
        val density = titled[taskId]
        if (height > 0 && density != null) lastHeight[taskId] = band to density
        apply(taskId, bounds)
    }

    /**
     * The tasks the host was told about, where they are now, and those of them whose apps draw
     * their own title bar. Forgets the tasks that ended.
     *
     * [awaiting] holds the tasks whose windows will have a title bar, with the density each
     * draws at: one the host has not said anything of yet gets the band expected at that
     * density until the host does. A task left out (it fills the screen, or is in
     * picture-in-picture) keeps no expected band. A task back in [awaiting] after it was left
     * out, whose host said 0 meanwhile (its window took its title bar away while it filled the
     * screen), waits for the host again.
     *
     * [opaque] holds the tasks whose apps start below the title bar: their band is given as a
     * caption bar inset the framework consumes, with no status bar inset, the expected band
     * included, so such an app never lays out a screen under the band.
     *
     * [forced] holds the tasks whose apps have the title bar contract forced: they are given no
     * inset, and one given before (an expected band, while the task's app was not known yet)
     * is taken away, so the app's top bar starts at the window's top edge under the band.
     *
     * [desktop] holds the tasks whose apps draw in the title bar by the desktop caption contract
     * themselves: they get the caption bar inset of Android's own desktop windows, with the
     * icon's cell and the caption buttons as its bounding rectangles and no status bar inset.
     * [opaque] and [forced] win over it.
     */
    fun update(
        bounds: Map<Int, TaskBounds>,
        appDrawn: Set<Int> = emptySet(),
        awaiting: Map<Int, Int> = emptyMap(),
        opaque: Set<Int> = emptySet(),
        forced: Set<Int> = emptySet(),
        desktop: Set<Int> = emptySet(),
    ) {
        bands.keys.retainAll(bounds.keys)
        expected.keys.retainAll(bounds.keys)
        applied.keys.retainAll(bounds.keys)
        lastHeight.keys.retainAll(bounds.keys)
        drawing.clear()
        drawing.addAll(appDrawn intersect bounds.keys)
        below.clear()
        below.addAll(opaque intersect bounds.keys)
        this.forced.clear()
        this.forced.addAll(forced intersect bounds.keys)
        this.desktop.clear()
        this.desktop.addAll(desktop intersect bounds.keys)
        for (taskId in bounds.keys) {
            val density = awaiting[taskId]
            // Back in a window: the 0 of its full screen goes, until the host speaks again.
            if (density != null && taskId !in titled && bands[taskId]?.height == 0) bands.remove(taskId)
            if (taskId in bands) continue
            val band = density?.let { expectedBand(taskId, it) }
            // A task given the desktop caption insets expects the icon and the buttons where
            // the host's windows draw them at its density, so its app finds its room at once.
            val (start, end) = density?.takeIf { taskId in this.desktop }?.let(reachAt::get) ?: (0 to 0)
            if (band != null && band.height > 0) {
                expected[taskId] = band.copy(startWidth = start, endWidth = end)
            } else {
                expected.remove(taskId)
            }
        }
        titled.clear()
        for ((taskId, density) in awaiting) if (taskId in bounds) titled[taskId] = density
        for ((taskId, at) in bounds) {
            if (taskId in bands || taskId in expected || applied[taskId] != null) apply(taskId, at)
        }
    }

    /**
     * Where in the title bar band of task [taskId] at [bounds] its app has controls, relative
     * to the task's top left corner: the parts of [exclusion] (what the apps on the display
     * keep clear of system gestures, in display pixels) inside the band, between the icon's
     * cell and the caption buttons. This is how Android's own desktop windows tell an app's
     * controls in its title bar from the space that drags the window. Empty unless the app
     * draws its own title bar ([appDrawn]).
     */
    fun controls(taskId: Int, bounds: TaskBounds, appDrawn: Boolean, exclusion: List<TaskBounds>): List<TaskBounds> {
        if (!appDrawn) return emptyList()
        val band = bands[taskId] ?: return emptyList()
        return controlsIn(bounds, band.heightFor(appDrawn = true), band.startWidth, band.endWidth, exclusion)
    }

    /**
     * The title bar band over task [taskId] at [bounds], in display pixels: as wide as the task
     * and as high as the host said, or as the band it is expected to have before the host says,
     * the higher band for a task whose app draws in the title bar. Null while the task has no
     * band (it fills the screen, or nothing is known of it). It is known whether or not the task
     * was given an inset for it.
     */
    fun bandOf(taskId: Int, bounds: TaskBounds): TaskBounds? {
        val band = bands[taskId] ?: expected[taskId] ?: return null
        val height = band.heightFor(drawsInTitleBar(taskId))
        if (height <= 0 || bounds.isEmpty()) return null
        return TaskBounds(bounds.left, bounds.top, bounds.right, bounds.top + height)
    }

    /**
     * Whether task [taskId]'s app draws in the title bar: it asked for the transparent caption,
     * gets the desktop caption insets, or has the contract forced. A task that starts below the
     * title bar never does.
     */
    private fun drawsInTitleBar(taskId: Int) =
        taskId !in below && (taskId in drawing || taskId in desktop || taskId in forced)

    /**
     * The band a task drawing at [densityDpi] is expected to have before the host says: the
     * host's last band, when the task drew at this density then, else the framework's status
     * bar at this density with the height the host said an app drawing in the title bar has
     * there.
     */
    private fun expectedBand(taskId: Int, densityDpi: Int): Band {
        val (band, at) = lastHeight[taskId] ?: (null to 0)
        if (band != null && at == densityDpi) return band.copy(startWidth = 0, endWidth = 0)
        return Band(actions.statusBarHeight(densityDpi), 0, 0, appDrawnAt[densityDpi] ?: 0)
    }

    private fun apply(taskId: Int, bounds: TaskBounds?) {
        val band = bands[taskId] ?: expected[taskId]
        // An expected band that was withdrawn is taken away again.
        if (band == null && applied[taskId] == null) return
        if (bounds == null || bounds.isEmpty()) return
        val given = when {
            band == null || band.height <= 0 -> null
            taskId in below -> opaqueBand(bounds, band.height)
            taskId in forced -> null
            taskId in desktop -> given(bounds, band, appDrawn = true).copy(statusBar = false)
            else -> given(bounds, band, taskId in drawing)
        }
        if (taskId in applied && applied[taskId] == given) return
        if (given == null && taskId !in applied) {
            applied[taskId] = null
            return
        }
        val frame = given?.frame
        val rects = given?.boundingRects.orEmpty()
        if (actions.setCaptionInset(taskId, frame, rects, given?.opaque == true, given?.statusBar ?: true)) {
            applied[taskId] = given
        } else if (!warned) {
            warned = true
            log.warn("could not give task $taskId a top inset for its window's title bar; its app draws under the caption buttons")
        }
    }

    /**
     * The band of a task at [bounds] whose app starts below it, [height] pixels high: the
     * task's own width, with one bounding rectangle over all of it.
     */
    private fun opaqueBand(bounds: TaskBounds, height: Int) = Given(
        TaskBounds(bounds.left, bounds.top, bounds.right, bounds.top + height),
        listOf(TaskBounds(0, 0, bounds.right - bounds.left, height)),
        opaque = true,
    )

    private fun given(bounds: TaskBounds, band: Band, appDrawn: Boolean): Given {
        if (!appDrawn) return Given(frameOf(bounds, band.height), emptyList())
        val height = band.heightFor(appDrawn = true)
        return Given(
            TaskBounds(bounds.left, bounds.top, bounds.right, bounds.top + height),
            boundingRectsOf(bounds.right - bounds.left, height, band.startWidth, band.endWidth),
        )
    }

    companion object {
        /** How far the frame reaches to each side: past any display. */
        const val REACH = 1 shl 20

        /** The inset's frame for a task at [bounds] under a title bar [height] pixels high. */
        fun frameOf(bounds: TaskBounds, height: Int) = TaskBounds(-REACH, bounds.top, REACH, bounds.top + height)

        /**
         * The bounding rectangles of the caption bar of a task [width] pixels wide under a band
         * [height] pixels high, relative to the band: the icon's cell [startWidth] pixels wide
         * at the left, the caption buttons [endWidth] pixels wide at the right. Either is left
         * out when it is 0 wide.
         */
        fun boundingRectsOf(width: Int, height: Int, startWidth: Int, endWidth: Int): List<TaskBounds> {
            val rects = mutableListOf<TaskBounds>()
            if (startWidth > 0) rects += TaskBounds(0, 0, minOf(startWidth, width), height)
            if (endWidth > 0) rects += TaskBounds(maxOf(0, width - endWidth), 0, width, height)
            return rects
        }

        /**
         * The parts of [exclusion] (display pixels) in the band of a task at [bounds], between
         * [startWidth] from its left end and [endWidth] from its right end, [height] pixels
         * high, relative to the task's top left corner.
         */
        fun controlsIn(
            bounds: TaskBounds,
            height: Int,
            startWidth: Int,
            endWidth: Int,
            exclusion: List<TaskBounds>,
        ): List<TaskBounds> {
            if (height <= 0) return emptyList()
            val left = bounds.left + startWidth
            val right = bounds.right - endWidth
            val top = bounds.top
            val bottom = bounds.top + height
            if (right <= left) return emptyList()
            return exclusion.mapNotNull { area ->
                val clipped = TaskBounds(
                    maxOf(area.left, left),
                    maxOf(area.top, top),
                    minOf(area.right, right),
                    minOf(area.bottom, bottom),
                )
                if (clipped.isEmpty()) {
                    null
                } else {
                    TaskBounds(
                        clipped.left - bounds.left,
                        clipped.top - bounds.top,
                        clipped.right - bounds.left,
                        clipped.bottom - bounds.top,
                    )
                }
            }
        }
    }
}
