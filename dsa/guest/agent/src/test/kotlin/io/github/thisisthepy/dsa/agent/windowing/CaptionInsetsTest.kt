package io.github.thisisthepy.dsa.agent.windowing

import io.github.thisisthepy.dsa.agent.FakeActions
import io.github.thisisthepy.dsa.agent.RecordingLog
import io.github.thisisthepy.dsa.agent.tasks.TaskBounds
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class CaptionInsetsTest {
    private val actions = FakeActions()
    private val log = RecordingLog()
    private val insets = CaptionInsets(actions, log)
    private val reach = CaptionInsets.REACH

    @Test
    fun fr22_a_task_gets_a_top_inset_as_high_as_its_windows_title_bar() {
        insets.setHeight(7, 62, TaskBounds(100, 40, 900, 1040))

        // The band along the task's top, as high as the title bar, reaching past both sides.
        assertEquals(listOf(7 to TaskBounds(-reach, 40, reach, 102)), actions.captionInsets)
    }

    @Test
    fun fr22_the_inset_follows_the_tasks_top_edge_and_the_height() {
        insets.setHeight(7, 31, TaskBounds(100, 40, 900, 1040))
        actions.captionInsets.clear()

        // A change of width alone needs nothing new.
        insets.update(mapOf(7 to TaskBounds(100, 40, 1200, 1040)))
        assertTrue(actions.captionInsets.isEmpty())

        insets.update(mapOf(7 to TaskBounds(100, 90, 1200, 1040)))
        assertEquals(listOf(7 to TaskBounds(-reach, 90, reach, 121)), actions.captionInsets)

        actions.captionInsets.clear()
        insets.setHeight(7, 62, TaskBounds(100, 90, 1200, 1040))
        assertEquals(listOf(7 to TaskBounds(-reach, 90, reach, 152)), actions.captionInsets)

        actions.captionInsets.clear()
        insets.setHeight(7, 0, TaskBounds(100, 90, 1200, 1040))
        assertEquals(listOf<Pair<Int, TaskBounds?>>(7 to null), actions.captionInsets)
    }

    @Test
    fun fr22_a_task_with_the_contract_forced_is_given_no_band_but_its_band_is_known() {
        actions.statusBarHeights = mapOf(262 to 58)
        val at = TaskBounds(100, 40, 900, 1040)

        // Expected before its app was known, the band is given; once the task is known to have
        // the contract forced, it is taken away, so the app's top bar moves to the window's top.
        insets.update(mapOf(7 to at), awaiting = mapOf(7 to 262))
        assertEquals(listOf(7 to TaskBounds(-reach, 40, reach, 98)), actions.captionInsets)
        insets.update(mapOf(7 to at), awaiting = mapOf(7 to 262), forced = setOf(7))
        assertEquals(7 to null, actions.captionInsets.last())
        // The window's own height gives it nothing either, but the band's place is known.
        insets.setHeight(7, 60, at, startWidth = 48, endWidth = 138)
        insets.update(mapOf(7 to at), awaiting = mapOf(7 to 262), forced = setOf(7))
        assertEquals(2, actions.captionInsets.size)
        assertEquals(TaskBounds(100, 40, 900, 100), insets.bandOf(7, at))
        // Its controls are what it is given, clipped to the band between the icon and the
        // buttons, relative to the task.
        assertEquals(
            listOf(TaskBounds(48, 0, 300, 60), TaskBounds(600, 0, 662, 60)),
            insets.controls(7, at, true, listOf(TaskBounds(120, 40, 400, 100), TaskBounds(700, 40, 850, 100), TaskBounds(100, 200, 900, 300))),
        )
        // A window that fills the screen has no band.
        insets.setHeight(7, 0, at)
        assertEquals(null, insets.bandOf(7, at))
    }

    @Test
    fun fr22_a_desktop_caption_task_gets_the_caption_bar_inset_of_androids_own_desktop_windows() {
        actions.statusBarHeights = mapOf(262 to 58)
        val at = TaskBounds(100, 40, 900, 1040)

        // The expected band: a caption bar inset as wide as the task, no status bar inset, and
        // no bounding rectangles yet, since the host has not said where its icon and buttons go.
        insets.update(mapOf(7 to at), awaiting = mapOf(7 to 262), desktop = setOf(7))
        assertEquals(listOf(7 to TaskBounds(100, 40, 900, 98)), actions.captionInsets)
        assertEquals(listOf(false), actions.captionStatusBar)
        assertEquals(listOf(emptyList<TaskBounds>()), actions.captionBoundingRects)

        // The host's band carries the icon's cell and the caption buttons as bounding
        // rectangles, whether or not the app has asked for the transparent caption.
        insets.setHeight(7, 60, at, startWidth = 48, endWidth = 138)
        assertEquals(7 to TaskBounds(100, 40, 900, 100), actions.captionInsets.last())
        assertEquals(listOf(TaskBounds(0, 0, 48, 60), TaskBounds(662, 0, 800, 60)), actions.captionBoundingRects.last())
        assertEquals(false, actions.captionStatusBar.last())
        assertEquals(false, actions.captionOpaque.last())

        // Once the app asks, nothing changes: it keeps finding the same room.
        actions.captionInsets.clear()
        insets.update(mapOf(7 to at), appDrawn = setOf(7), awaiting = mapOf(7 to 262), desktop = setOf(7))
        assertTrue(actions.captionInsets.isEmpty())

        // Its controls are what it marks, clipped to the band between the icon and the buttons.
        assertEquals(
            listOf(TaskBounds(48, 0, 300, 60)),
            insets.controls(7, at, true, listOf(TaskBounds(120, 40, 400, 100))),
        )

        // The frame follows the task's left and right edges, since the rectangles are relative
        // to it.
        val wider = TaskBounds(100, 40, 1100, 1040)
        insets.update(mapOf(7 to wider), appDrawn = setOf(7), awaiting = mapOf(7 to 262), desktop = setOf(7))
        assertEquals(7 to TaskBounds(100, 40, 1100, 100), actions.captionInsets.last())
        assertEquals(listOf(TaskBounds(0, 0, 48, 60), TaskBounds(862, 0, 1000, 60)), actions.captionBoundingRects.last())

        // An app that starts below the title bar gets the consumed band instead.
        insets.update(mapOf(7 to wider), awaiting = mapOf(7 to 262), opaque = setOf(7), desktop = setOf(7))
        assertEquals(true, actions.captionOpaque.last())
    }

    @Test
    fun fr22_the_first_desktop_caption_task_at_a_density_expects_the_icon_and_buttons_the_host_draws_there() {
        actions.statusBarHeights = mapOf(262 to 58, 196 to 44)
        val next = TaskBounds(200, 80, 1000, 1080)

        // The host says where its windows draw the icon and the buttons at each density its
        // monitors have, before any window has opened.
        insets.hostGeometry(mapOf(262 to (48 to 138), 320 to (56 to 160)))

        // The first task at 262 dpi expects them there before its own window says anything,
        // so its first screen finds its room in the title bar row.
        insets.update(mapOf(8 to next), awaiting = mapOf(8 to 262), desktop = setOf(8))
        assertEquals(listOf(8 to TaskBounds(200, 80, 1000, 138)), actions.captionInsets)
        assertEquals(listOf(listOf(TaskBounds(0, 0, 48, 58), TaskBounds(662, 0, 800, 58))), actions.captionBoundingRects)

        // A task of an app that is not given the desktop caption insets expects nothing of
        // them, as before.
        actions.captionBoundingRects.clear()
        insets.update(mapOf(8 to next, 9 to next), awaiting = mapOf(8 to 262, 9 to 262), desktop = setOf(8))
        assertEquals(listOf(emptyList<TaskBounds>()), actions.captionBoundingRects)

        // A density no monitor has: the expected band carries no rectangles there.
        actions.captionBoundingRects.clear()
        insets.update(mapOf(10 to next), awaiting = mapOf(10 to 196), desktop = setOf(10))
        assertEquals(listOf(emptyList<TaskBounds>()), actions.captionBoundingRects)

        // The monitors change: what the host says now replaces what it said.
        actions.captionBoundingRects.clear()
        insets.hostGeometry(mapOf(262 to (60 to 150)))
        insets.update(mapOf(8 to next), awaiting = mapOf(8 to 262), desktop = setOf(8))
        assertEquals(listOf(listOf(TaskBounds(0, 0, 60, 58), TaskBounds(650, 0, 800, 58))), actions.captionBoundingRects)

        // The host's own word for the task replaces what it expected.
        actions.captionBoundingRects.clear()
        insets.setHeight(8, 60, next, startWidth = 48, endWidth = 138)
        assertEquals(listOf(listOf(TaskBounds(0, 0, 48, 60), TaskBounds(662, 0, 800, 60))), actions.captionBoundingRects)
    }

    @Test
    fun fr22_a_task_that_gets_the_desktop_caption_insets_loses_the_status_bar_inset_it_had() {
        actions.statusBarHeights = mapOf(262 to 58)
        val at = TaskBounds(100, 40, 900, 1040)

        // Expected before its app was known: the band of every task, status bar included.
        insets.update(mapOf(7 to at), awaiting = mapOf(7 to 262))
        assertEquals(listOf(true), actions.captionStatusBar)
        // Known to get the desktop caption insets: given again without the status bar.
        insets.update(mapOf(7 to at), awaiting = mapOf(7 to 262), desktop = setOf(7))
        assertEquals(listOf(true, false), actions.captionStatusBar)
        assertEquals(7 to TaskBounds(100, 40, 900, 98), actions.captionInsets.last())
    }

    @Test
    fun fr22_an_ended_task_is_forgotten_and_a_task_without_a_height_gets_nothing() {
        insets.update(mapOf(3 to TaskBounds(0, 0, 400, 300)))
        assertTrue(actions.captionInsets.isEmpty())

        insets.setHeight(3, 31, TaskBounds(0, 0, 400, 300))
        insets.update(emptyMap())
        actions.captionInsets.clear()
        insets.update(mapOf(3 to TaskBounds(0, 50, 400, 300)))
        assertTrue("a new task 3 has no height yet", actions.captionInsets.isEmpty())
    }

    @Test
    fun fr22_a_new_task_gets_its_top_inset_before_its_window_says_how_high_the_title_bar_is() {
        // At 262 dpi the framework's status bar is the title bar of a 200% monitor, 58 px.
        actions.statusBarHeights = mapOf(262 to 58)
        val at = TaskBounds(100, 40, 900, 1040)

        // Told of the task, before its window has opened: the band it is expected to have.
        insets.update(mapOf(7 to at), awaiting = mapOf(7 to 262))
        assertEquals(listOf(7 to TaskBounds(-reach, 40, reach, 98)), actions.captionInsets)

        // Nothing new while it waits.
        insets.update(mapOf(7 to at), awaiting = mapOf(7 to 262))
        assertEquals(1, actions.captionInsets.size)

        // The window's own height replaces it, and the task stops waiting.
        insets.setHeight(7, 60, at)
        assertEquals(7 to TaskBounds(-reach, 40, reach, 100), actions.captionInsets.last())
        insets.update(mapOf(7 to at), awaiting = mapOf(7 to 262))
        assertEquals(2, actions.captionInsets.size)

        // A window that fills the screen has no title bar: the host's 0 stands.
        insets.setHeight(7, 0, at)
        insets.update(mapOf(7 to at), awaiting = mapOf(7 to 262))
        assertEquals(3, actions.captionInsets.size)
        assertEquals(7 to null, actions.captionInsets.last())
    }

    @Test
    fun fr22_an_expected_inset_is_taken_back_when_the_task_fills_the_screen_first() {
        actions.statusBarHeights = mapOf(262 to 58)
        val at = TaskBounds(0, 0, 800, 600)
        insets.update(mapOf(4 to at), awaiting = mapOf(4 to 262))
        actions.captionInsets.clear()

        // It left the freeform windowing mode before its window opened: no title bar to expect.
        insets.update(mapOf(4 to at))
        assertEquals(listOf<Pair<Int, TaskBounds?>>(4 to null), actions.captionInsets)

        // A density the framework has no status bar height for expects nothing.
        insets.update(mapOf(5 to at), awaiting = mapOf(5 to 999))
        assertEquals(1, actions.captionInsets.size)
    }

    @Test
    fun fr22_a_task_back_from_full_screen_gets_the_hosts_title_bar_band_again() {
        actions.statusBarHeights = mapOf(262 to 58)
        val at = TaskBounds(100, 40, 900, 1040)
        insets.update(mapOf(7 to at), awaiting = mapOf(7 to 262))
        insets.setHeight(7, 58, at)
        insets.update(mapOf(7 to at), awaiting = mapOf(7 to 262))

        // The app hid its bars and asked for full screen: its window takes its title bar away.
        insets.update(mapOf(7 to at))
        insets.setHeight(7, 0, at)
        assertEquals(7 to null, actions.captionInsets.last())

        // Back in a window, the band comes back at once, as high as the title bar the host gave
        // it at this density, not left at the 0 of its full screen until the host speaks again.
        actions.captionInsets.clear()
        insets.update(mapOf(7 to at), awaiting = mapOf(7 to 262))
        assertEquals(listOf(7 to TaskBounds(-reach, 40, reach, 98)), actions.captionInsets)

        // The host's word on its return changes nothing.
        insets.setHeight(7, 58, at)
        assertEquals(1, actions.captionInsets.size)
    }

    @Test
    fun fr22_a_task_back_from_full_screen_at_another_density_gets_the_band_of_that_density() {
        // 262 dpi is a 200% monitor's density, 164 dpi a 125% one's.
        actions.statusBarHeights = mapOf(262 to 58, 164 to 38)
        val at = TaskBounds(0, 0, 800, 600)
        insets.update(mapOf(3 to at), awaiting = mapOf(3 to 262))
        insets.setHeight(3, 58, at)
        insets.update(mapOf(3 to at))
        insets.setHeight(3, 0, at)

        // Its density changed while it filled the screen: the band follows the density it has
        // now, not the height the host gave at the old one.
        actions.captionInsets.clear()
        insets.update(mapOf(3 to at), awaiting = mapOf(3 to 164))
        assertEquals(listOf(3 to TaskBounds(-reach, 0, reach, 38)), actions.captionInsets)

        // Then the host says how high the title bar is now, which stands.
        insets.setHeight(3, 37, at)
        insets.update(mapOf(3 to at), awaiting = mapOf(3 to 164))
        assertEquals(
            listOf(3 to TaskBounds(-reach, 0, reach, 38), 3 to TaskBounds(-reach, 0, reach, 37)),
            actions.captionInsets,
        )
    }

    @Test
    fun fr22_an_inset_the_framework_refused_is_tried_again_and_logged_once() {
        actions.insetsTaken = false
        insets.setHeight(7, 31, TaskBounds(0, 0, 400, 300))
        insets.update(mapOf(7 to TaskBounds(0, 0, 400, 300)))
        assertEquals(2, actions.captionInsets.size)
        assertEquals(1, log.lines.count { it.startsWith("warn:") })

        actions.insetsTaken = true
        insets.update(mapOf(7 to TaskBounds(0, 0, 400, 300)))
        insets.update(mapOf(7 to TaskBounds(0, 0, 400, 300)))
        assertEquals(3, actions.captionInsets.size)
    }

    @Test
    fun fr22_an_app_that_draws_its_own_title_bar_is_told_where_the_hosts_buttons_and_icon_are() {
        val at = TaskBounds(100, 40, 900, 1040)
        insets.setHeight(7, 31, at, startWidth = 40, endWidth = 138)
        assertEquals(listOf(emptyList<TaskBounds>()), actions.captionBoundingRects)
        actions.captionInsets.clear()
        actions.captionBoundingRects.clear()

        // It asks for a transparent caption bar: the band is the task's own width, and the
        // caption bar inset carries the icon's cell and the buttons, relative to the band.
        insets.update(mapOf(7 to at), appDrawn = setOf(7))
        assertEquals(listOf(7 to TaskBounds(100, 40, 900, 71)), actions.captionInsets)
        assertEquals(
            listOf(listOf(TaskBounds(0, 0, 40, 31), TaskBounds(662, 0, 800, 31))),
            actions.captionBoundingRects,
        )

        // A change of width moves the buttons' rectangle.
        insets.update(mapOf(7 to TaskBounds(100, 40, 1100, 1040)), appDrawn = setOf(7))
        assertEquals(listOf(TaskBounds(0, 0, 40, 31), TaskBounds(862, 0, 1000, 31)), actions.captionBoundingRects.last())

        // Withdrawn, it gets the plain band again.
        insets.update(mapOf(7 to TaskBounds(100, 40, 1100, 1040)))
        assertEquals(7 to TaskBounds(-reach, 40, reach, 71), actions.captionInsets.last())
        assertEquals(emptyList<TaskBounds>(), actions.captionBoundingRects.last())
    }

    @Test
    fun fr22_a_task_below_the_title_bar_gets_a_consumed_caption_inset_and_no_status_bar_inset() {
        actions.statusBarHeights = mapOf(262 to 58)
        val at = TaskBounds(100, 40, 900, 1040)

        // Told of the task before its window has opened: the band it is expected to have is
        // already one the framework consumes for the app, so its first screen starts below it.
        insets.update(mapOf(7 to at), awaiting = mapOf(7 to 262), opaque = setOf(7))
        assertEquals(listOf(7 to TaskBounds(100, 40, 900, 98)), actions.captionInsets)
        assertEquals(listOf(true), actions.captionOpaque)

        // The window's own height replaces it, still consumed.
        insets.setHeight(7, 60, at, startWidth = 40, endWidth = 138)
        assertEquals(7 to TaskBounds(100, 40, 900, 100), actions.captionInsets.last())
        assertEquals(true, actions.captionOpaque.last())

        // A task under the unified title bar gets its band the usual way, with nothing consumed.
        insets.update(mapOf(7 to at, 8 to at), awaiting = mapOf(7 to 262, 8 to 262), opaque = setOf(7))
        assertEquals(8 to TaskBounds(-reach, 40, reach, 98), actions.captionInsets.last())
        assertEquals(false, actions.captionOpaque.last())

        // A window that fills the screen has no title bar: the band goes, as for any task.
        insets.setHeight(7, 0, at)
        assertEquals(7 to null, actions.captionInsets.last())
    }

    @Test
    fun fr22_the_switch_wins_over_an_app_drawn_title_bar() {
        val at = TaskBounds(100, 40, 900, 1040)
        // The app asks to draw its own title bar, and the user set it to start below the band.
        insets.update(mapOf(7 to at), appDrawn = setOf(7), opaque = setOf(7))
        insets.setHeight(7, 31, at, startWidth = 40, endWidth = 138)

        // The band is the host's from end to end: one bounding rectangle over all of it, not
        // the icon's cell and the buttons with the app's space between them.
        assertEquals(7 to TaskBounds(100, 40, 900, 71), actions.captionInsets.last())
        assertEquals(listOf(TaskBounds(0, 0, 800, 31)), actions.captionBoundingRects.last())
        assertEquals(true, actions.captionOpaque.last())

        // A change of width moves the rectangle's end.
        insets.update(mapOf(7 to TaskBounds(100, 40, 1100, 1040)), appDrawn = setOf(7), opaque = setOf(7))
        assertEquals(listOf(TaskBounds(0, 0, 1000, 31)), actions.captionBoundingRects.last())
    }

    @Test
    fun fr22_an_apps_controls_in_its_title_bar_are_what_it_keeps_gestures_out_of() {
        val at = TaskBounds(100, 40, 900, 1040)
        insets.setHeight(7, 31, at, startWidth = 40, endWidth = 138)
        val exclusion = listOf(
            // A tab strip running under the icon's cell: only the part after it counts.
            TaskBounds(110, 40, 500, 71),
            // A button below the band: none of it counts.
            TaskBounds(600, 200, 700, 260),
            // A control reaching under the caption buttons: cut where they begin.
            TaskBounds(700, 45, 880, 70),
            // Another task's window.
            TaskBounds(1000, 40, 1200, 71),
        )
        assertEquals(
            listOf(TaskBounds(40, 0, 400, 31), TaskBounds(600, 5, 662, 30)),
            insets.controls(7, at, appDrawn = true, exclusion = exclusion),
        )
        // An app that does not draw its own title bar has none there.
        assertTrue(insets.controls(7, at, appDrawn = false, exclusion = exclusion).isEmpty())
        // Nor has a task the host said nothing of.
        assertTrue(insets.controls(8, at, appDrawn = true, exclusion = exclusion).isEmpty())
    }
}
