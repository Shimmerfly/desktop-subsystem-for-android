package io.github.thisisthepy.dsa.agent.input

import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import io.github.thisisthepy.dsa.agent.FakeInjector
import io.github.thisisthepy.dsa.agent.RecordingLog
import io.github.thisisthepy.dsa.control.v1.CapturedPointer
import io.github.thisisthepy.dsa.control.v1.Envelope
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PointerCaptureTest {
    /** The framework's side: what the agent asked it to end, and whether it takes the request. */
    private class FakeWindows : PointerCaptureWindows {
        var listener: CaptureListener? = null
        val released = mutableListOf<Any>()
        var refuse = false
        val uids = mutableMapOf("com.example.game" to 10123, "com.example.notes" to 10200)

        override fun uidOf(packageName: String): Int? = uids[packageName]

        override fun watch(listener: CaptureListener): Boolean {
            this.listener = listener
            return true
        }

        override fun release(token: Any): Boolean {
            if (refuse) return false
            released += token
            return true
        }
    }

    private val injector = FakeInjector()
    private val windows = FakeWindows()
    private val log = RecordingLog()
    private var focused: Int? = 7
    private val packages = mutableMapOf(7 to "com.example.game", 8 to "com.example.notes")
    private val sent = mutableListOf<Pair<Int, Boolean>>()
    private val navigation = mutableListOf<Triple<Int, Int, Boolean>>()
    private val capture = PointerCapture(
        injector,
        windows,
        focusedTask = { focused },
        tasks = { packages.keys },
        packageOf = { packages[it] },
        send = { frame ->
            val envelope = Envelope.parseFrom(frame)
            assertEquals(Envelope.BodyCase.POINTER_CAPTURE, envelope.bodyCase)
            sent += envelope.pointerCapture.taskId to envelope.pointerCapture.captured
        },
        log = log,
    ) { taskId, keyCode, down -> navigation += Triple(taskId, keyCode, down) }

    /** The game's window in task 7. */
    private val game = Any()

    private fun captured(
        dx: Float = 0f,
        dy: Float = 0f,
        buttons: Int = 0,
        scrollX: Float = 0f,
        scrollY: Float = 0f,
        taskId: Int = 7,
    ): CapturedPointer = CapturedPointer.newBuilder()
        .setTaskId(taskId)
        .setDx(dx)
        .setDy(dy)
        .setButtons(buttons)
        .setScrollX(scrollX)
        .setScrollY(scrollY)
        .build()

    /** What was injected: action, action button, button state, x, y, relative x, relative y. */
    private fun injected(): List<List<Number>> = injector.injected.map { motion ->
        val pointer = motion.pointers.single()
        listOf(
            motion.action, motion.actionButton, motion.buttonState,
            pointer.x, pointer.y, motion.relativeX, motion.relativeY,
        )
    }

    @Test
    fun fr5_a_capture_the_framework_grants_is_told_to_the_host_with_its_task() {
        capture.start { work -> work() }
        windows.listener!!.changed(game, true, 10123)
        assertEquals(listOf(7 to true), sent)
        assertEquals(7, capture.captureTask())
        // A change between the captured modes is not news.
        capture.changed(game, true, 10123)
        assertEquals(listOf(7 to true), sent)
    }

    @Test
    fun fr5_captured_motion_reaches_the_view_as_relative_mouse_motion() {
        capture.changed(game, true, 10123)
        capture.handle(captured(dx = 3f, dy = -2f))
        val motion = injector.injected.single()
        assertEquals(InputDevice.SOURCE_MOUSE_RELATIVE, motion.source)
        assertEquals(MotionEvent.ACTION_MOVE, motion.action)
        assertEquals(MotionEvent.TOOL_TYPE_MOUSE, motion.pointers.single().toolType)
        // The motion is both the pointer's place and its relative axes, as a captured mouse's.
        assertEquals(listOf(listOf(MotionEvent.ACTION_MOVE, 0, 0, 3f, -2f, 3f, -2f)), injected())
        assertEquals(0f, motion.pointers.single().pressure)
    }

    @Test
    fun fr5_captured_events_come_from_the_guests_mouse() {
        // On Android a captured event comes from the mouse's input device, which games read
        // (getDevice(), its sources and its motion ranges): every captured event names the
        // guest's mouse, its motion, its buttons and its wheel alike.
        injector.guestMouse = 0x51
        capture.changed(game, true, 10123)
        capture.handle(captured(dx = 3f, dy = -2f))
        capture.handle(captured(buttons = MotionEvent.BUTTON_PRIMARY))
        capture.handle(captured(buttons = 0))
        capture.handle(captured(scrollY = 0.5f))
        assertTrue(injector.injected.size >= 5)
        assertEquals(setOf(0x51), injector.injected.map { it.deviceId }.toSet())
        assertTrue(injector.injected.all { it.source == InputDevice.SOURCE_MOUSE_RELATIVE })
    }

    @Test
    fun fr5_captured_buttons_go_down_and_up_as_the_input_reader_reports_them() {
        capture.changed(game, true, 10123)
        // The primary button goes down with a move, the secondary joins, both go up.
        capture.handle(captured(dx = 1f, buttons = MotionEvent.BUTTON_PRIMARY))
        capture.handle(captured(buttons = MotionEvent.BUTTON_PRIMARY or MotionEvent.BUTTON_SECONDARY))
        capture.handle(captured(dx = 2f, buttons = MotionEvent.BUTTON_PRIMARY or MotionEvent.BUTTON_SECONDARY))
        capture.handle(captured(buttons = MotionEvent.BUTTON_SECONDARY))
        capture.handle(captured(buttons = 0))
        val both = MotionEvent.BUTTON_PRIMARY or MotionEvent.BUTTON_SECONDARY
        assertEquals(
            listOf(
                // The move first, with the buttons before it; then the down and the press.
                listOf(MotionEvent.ACTION_MOVE, 0, 0, 1f, 0f, 1f, 0f),
                listOf(MotionEvent.ACTION_DOWN, 0, MotionEvent.BUTTON_PRIMARY, 0f, 0f, 0f, 0f),
                listOf(MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.BUTTON_PRIMARY, MotionEvent.BUTTON_PRIMARY, 0f, 0f, 0f, 0f),
                // A second button is only a press.
                listOf(MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.BUTTON_SECONDARY, both, 0f, 0f, 0f, 0f),
                // A move while down is ACTION_MOVE with the buttons held.
                listOf(MotionEvent.ACTION_MOVE, 0, both, 2f, 0f, 2f, 0f),
                listOf(MotionEvent.ACTION_BUTTON_RELEASE, MotionEvent.BUTTON_PRIMARY, MotionEvent.BUTTON_SECONDARY, 0f, 0f, 0f, 0f),
                // The last one up: its release, then ACTION_UP.
                listOf(MotionEvent.ACTION_BUTTON_RELEASE, MotionEvent.BUTTON_SECONDARY, 0, 0f, 0f, 0f, 0f),
                listOf(MotionEvent.ACTION_UP, 0, 0, 0f, 0f, 0f, 0f),
            ),
            injected(),
        )
        val pressures = injector.injected.map { it.pointers.single().pressure }
        assertEquals(listOf(0f, 1f, 1f, 1f, 1f, 1f, 0f, 0f), pressures)
        // Every event of the press keeps the time it went down.
        val down = injector.injected[1].downTime
        assertTrue(injector.injected.drop(1).all { it.downTime == down })
    }

    @Test
    fun fr5_the_captured_wheel_scrolls_after_a_still_move_in_parts_of_a_notch() {
        capture.changed(game, true, 10123)
        capture.handle(captured(scrollY = 0.5f, scrollX = -1f))
        assertEquals(
            listOf(
                listOf(MotionEvent.ACTION_MOVE, 0, 0, 0f, 0f, 0f, 0f),
                listOf(MotionEvent.ACTION_SCROLL, 0, 0, 0f, 0f, 0f, 0f),
            ),
            injected(),
        )
        val scroll = injector.injected[1]
        assertEquals(0.5f, scroll.vscroll)
        assertEquals(-1f, scroll.hscroll)
        assertTrue(injector.injected.all { it.source == InputDevice.SOURCE_MOUSE_RELATIVE })
    }

    @Test
    fun fr5_a_captured_back_button_is_also_the_back_key() {
        capture.changed(game, true, 10123)
        capture.handle(captured(buttons = MotionEvent.BUTTON_BACK))
        capture.handle(captured(buttons = 0))
        assertEquals(
            listOf(Triple(7, KeyEvent.KEYCODE_BACK, true), Triple(7, KeyEvent.KEYCODE_BACK, false)),
            navigation,
        )
        // Not a press of the pointer: no down or up, only the button's press and release.
        assertEquals(
            listOf(MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.ACTION_BUTTON_RELEASE),
            injector.injected.map { it.action },
        )
    }

    @Test
    fun fr5_captured_motion_for_a_task_without_capture_is_dropped() {
        capture.handle(captured(dx = 5f))
        capture.changed(game, true, 10123)
        capture.handle(captured(dx = 5f, taskId = 8))
        assertTrue(injector.injected.isEmpty())
    }

    @Test
    fun fr5_pointer_capture_ends_when_the_app_lets_go() {
        capture.changed(game, true, 10123)
        capture.handle(captured(buttons = MotionEvent.BUTTON_PRIMARY))
        // Another window's word changes nothing.
        capture.changed(Any(), false, 10123)
        assertEquals(listOf(7 to true), sent)
        capture.changed(game, false, 10123)
        assertEquals(listOf(7 to true, 7 to false), sent)
        assertNull(capture.captureTask())
        injector.injected.clear()
        capture.handle(captured(dx = 1f))
        assertTrue(injector.injected.isEmpty())
        // A capture taken again starts with no button down.
        capture.changed(game, true, 10123)
        capture.handle(captured(dx = 1f))
        assertEquals(listOf(listOf(MotionEvent.ACTION_MOVE, 0, 0, 1f, 0f, 1f, 0f)), injected())
    }

    @Test
    fun fr5_a_capture_the_host_lets_go_is_ended_in_the_framework() {
        capture.changed(game, true, 10123)
        capture.hostReleased(8)
        assertTrue(windows.released.isEmpty())
        capture.hostReleased(7)
        assertEquals(listOf(game), windows.released)
        // The framework then says the window lost it, and the host hears so once.
        capture.changed(game, false, 10123)
        assertEquals(listOf(7 to true, 7 to false), sent)
    }

    @Test
    fun fr5_a_release_the_framework_cannot_take_still_frees_the_host() {
        capture.changed(game, true, 10123)
        windows.refuse = true
        capture.hostReleased(7)
        assertEquals(listOf(7 to true, 7 to false), sent)
        assertNull(capture.captureTask())
    }

    @Test
    fun fr5_a_capture_is_the_asking_apps_task_while_the_focus_has_not_caught_up() {
        // The agent still takes Notes (task 8) as focused, but the game (uid 10123) asked.
        focused = 8
        capture.changed(game, true, 10123)
        assertEquals(listOf(7 to true), sent)
    }

    @Test
    fun fr5_a_capture_in_no_task_is_not_told_to_the_host() {
        // No task has the focus, and the app that asked (uid 10999) has none the host shows.
        focused = null
        capture.changed(game, true, 10999)
        assertTrue(sent.isEmpty())
        assertNull(capture.captureTask())
    }

    @Test
    fun fr5_a_host_that_connects_again_hears_which_task_holds_capture() {
        capture.resend()
        assertTrue(sent.isEmpty())
        capture.changed(game, true, 10123)
        capture.resend()
        assertEquals(listOf(7 to true, 7 to true), sent)
    }
}
