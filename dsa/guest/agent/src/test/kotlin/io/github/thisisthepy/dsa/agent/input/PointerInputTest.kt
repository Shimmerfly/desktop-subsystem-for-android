package io.github.thisisthepy.dsa.agent.input

import android.view.InputDevice
import android.view.MotionEvent
import io.github.thisisthepy.dsa.agent.FakeInjector
import io.github.thisisthepy.dsa.agent.RecordingLog
import io.github.thisisthepy.dsa.agent.tasks.TaskBounds
import io.github.thisisthepy.dsa.control.v1.PointerAction
import io.github.thisisthepy.dsa.control.v1.PointerEvent
import io.github.thisisthepy.dsa.control.v1.PointerTool
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class PointerInputTest {
    private val injector = FakeInjector()
    private val log = RecordingLog()
    private val bounds = mutableMapOf(7 to TaskBounds(100, 50, 500, 650), 8 to TaskBounds(600, 50, 1000, 650))
    private val navigation = mutableListOf<Triple<Int, Int, Boolean>>()
    private val input = PointerInput(injector, { bounds[it] }, log) { taskId, keyCode, down ->
        navigation += Triple(taskId, keyCode, down)
    }

    private fun event(
        action: PointerAction,
        x: Float,
        y: Float,
        tool: PointerTool = PointerTool.POINTER_TOOL_MOUSE,
        buttons: Int = 0,
        pointerId: Int = 0,
        pressure: Float = if (buttons != 0) 1f else 0f,
        taskId: Int = 7,
    ): PointerEvent = PointerEvent.newBuilder()
        .setTaskId(taskId)
        .setAction(action)
        .setTool(tool)
        .setPointerId(pointerId)
        .setX(x)
        .setY(y)
        .setButtons(buttons)
        .setPressure(pressure)
        .build()

    private fun actions() = injector.injected.map { it.action }

    @Test
    fun fr5_the_mouse_back_and_forward_buttons_are_keys_that_press_nothing() {
        val back = MotionEvent.BUTTON_BACK
        val forward = MotionEvent.BUTTON_FORWARD
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 10f, 10f, buttons = back))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 10f, 10f, buttons = 0))
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 10f, 10f, buttons = forward, taskId = 8))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 10f, 10f, buttons = 0, taskId = 8))

        assertEquals(
            listOf(
                Triple(7, android.view.KeyEvent.KEYCODE_BACK, true),
                Triple(7, android.view.KeyEvent.KEYCODE_BACK, false),
                Triple(8, android.view.KeyEvent.KEYCODE_FORWARD, true),
                Triple(8, android.view.KeyEvent.KEYCODE_FORWARD, false),
            ),
            navigation,
        )
        // Nothing under the pointer was pressed.
        assertTrue(injector.injected.none { it.action == MotionEvent.ACTION_DOWN })
    }

    @Test
    fun fr5_back_while_the_primary_button_is_held_keeps_the_press_and_adds_the_key() {
        val primary = MotionEvent.BUTTON_PRIMARY
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 10f, 10f, buttons = primary))
        input.handle(event(PointerAction.POINTER_ACTION_MOVE, 12f, 10f, buttons = primary or MotionEvent.BUTTON_BACK))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 12f, 10f, buttons = 0))

        assertEquals(
            listOf(Triple(7, android.view.KeyEvent.KEYCODE_BACK, true), Triple(7, android.view.KeyEvent.KEYCODE_BACK, false)),
            navigation,
        )
        assertTrue(injector.injected.all { it.buttonState and MotionEvent.BUTTON_BACK == 0 })
        assertEquals(MotionEvent.ACTION_UP, injector.injected.last().action)
    }

    @Test
    fun fr5_a_press_that_begins_with_back_starts_with_the_next_button() {
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 10f, 10f, buttons = MotionEvent.BUTTON_BACK))
        input.handle(event(PointerAction.POINTER_ACTION_MOVE, 10f, 10f, buttons = MotionEvent.BUTTON_BACK or MotionEvent.BUTTON_PRIMARY))
        input.handle(event(PointerAction.POINTER_ACTION_MOVE, 10f, 10f, buttons = MotionEvent.BUTTON_BACK))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 10f, 10f, buttons = 0))

        // The primary button is the first that presses the pointer: a finger's touch.
        assertEquals(listOf(MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP), actions())
        assertTrue(injector.injected.all { it.source == InputDevice.SOURCE_TOUCHSCREEN })
        assertEquals(2, navigation.size)
    }

    @Test
    fun fr5_a_position_relative_to_the_task_lands_at_the_tasks_place_on_the_display() {
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 0f, 0f, buttons = MotionEvent.BUTTON_PRIMARY))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 399f, 599f))

        val (down, up) = injector.injected.filter { it.action == MotionEvent.ACTION_DOWN || it.action == MotionEvent.ACTION_UP }
        assertEquals(100f to 50f, down.pointers.single().let { it.x to it.y })
        assertEquals(499f to 649f, up.pointers.single().let { it.x to it.y })
    }

    @Test
    fun fr5_the_four_corners_of_a_task_land_on_its_corners_on_the_display() {
        for ((x, y) in listOf(0f to 0f, 399f to 0f, 0f to 599f, 399f to 599f)) {
            input.handle(event(PointerAction.POINTER_ACTION_DOWN, x, y, buttons = MotionEvent.BUTTON_PRIMARY))
            input.handle(event(PointerAction.POINTER_ACTION_UP, x, y))
        }
        val downs = injector.injected.filter { it.action == MotionEvent.ACTION_DOWN }.map { it.pointers.single() }
        assertEquals(
            listOf(100f to 50f, 499f to 50f, 100f to 649f, 499f to 649f),
            downs.map { it.x to it.y },
        )
    }

    @Test
    fun fr5_a_mouse_click_is_a_down_a_button_press_a_button_release_and_an_up() {
        // The middle button presses as the mouse; the primary is a finger (below).
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 10f, 10f, buttons = MotionEvent.BUTTON_TERTIARY))
        injector.clock += 80
        input.handle(event(PointerAction.POINTER_ACTION_MOVE, 12f, 10f, buttons = MotionEvent.BUTTON_TERTIARY))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 12f, 10f))

        assertEquals(
            listOf(
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_BUTTON_PRESS,
                MotionEvent.ACTION_MOVE,
                MotionEvent.ACTION_BUTTON_RELEASE,
                MotionEvent.ACTION_UP,
            ),
            actions(),
        )
        assertTrue(injector.injected.all { it.source == InputDevice.SOURCE_MOUSE })
        assertTrue(injector.injected.all { it.pointers.single().toolType == MotionEvent.TOOL_TYPE_MOUSE })
        // The whole click is one gesture, from the time it began.
        assertTrue(injector.injected.all { it.downTime == 1000L })
        assertEquals(
            listOf(MotionEvent.BUTTON_TERTIARY, MotionEvent.BUTTON_TERTIARY, MotionEvent.BUTTON_TERTIARY, 0, 0),
            injector.injected.map { it.buttonState },
        )
        assertEquals(MotionEvent.BUTTON_TERTIARY, injector.injected[1].actionButton)
        assertEquals(MotionEvent.BUTTON_TERTIARY, injector.injected[3].actionButton)
    }

    @Test
    fun fr5_a_right_click_is_the_secondary_button_not_a_long_press() {
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 10f, 10f, buttons = MotionEvent.BUTTON_SECONDARY))
        injector.clock += 2000
        input.handle(event(PointerAction.POINTER_ACTION_UP, 10f, 10f))

        val press = injector.injected[1]
        assertEquals(MotionEvent.ACTION_BUTTON_PRESS, press.action)
        assertEquals(MotionEvent.BUTTON_SECONDARY, press.actionButton)
        assertEquals(MotionEvent.BUTTON_SECONDARY, press.buttonState)
        assertEquals(MotionEvent.BUTTON_SECONDARY, injector.injected[0].buttonState)
        assertTrue(injector.injected.none { it.source == InputDevice.SOURCE_TOUCHSCREEN })
    }

    @Test
    fun fr5_a_second_button_while_one_is_down_is_only_a_button_press() {
        val both = MotionEvent.BUTTON_SECONDARY or MotionEvent.BUTTON_TERTIARY
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 10f, 10f, buttons = MotionEvent.BUTTON_SECONDARY))
        input.handle(event(PointerAction.POINTER_ACTION_MOVE, 10f, 10f, buttons = both))
        input.handle(event(PointerAction.POINTER_ACTION_MOVE, 10f, 10f, buttons = MotionEvent.BUTTON_TERTIARY))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 10f, 10f))

        assertEquals(
            listOf(
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_BUTTON_PRESS,
                MotionEvent.ACTION_BUTTON_PRESS,
                MotionEvent.ACTION_BUTTON_RELEASE,
                MotionEvent.ACTION_BUTTON_RELEASE,
                MotionEvent.ACTION_UP,
            ),
            actions(),
        )
        assertEquals(
            listOf(
                MotionEvent.BUTTON_SECONDARY,
                MotionEvent.BUTTON_SECONDARY,
                MotionEvent.BUTTON_TERTIARY,
                MotionEvent.BUTTON_SECONDARY,
                MotionEvent.BUTTON_TERTIARY,
                0,
            ),
            injector.injected.map { it.actionButton.takeIf { button -> button != 0 } ?: it.buttonState },
        )
    }

    @Test
    fun fr5_the_mouse_hovers_enters_and_exits() {
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f))
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 6f, 5f))
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 6f, 5f, buttons = MotionEvent.BUTTON_TERTIARY))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 6f, 5f))
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 7f, 5f))
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_EXIT, 7f, 5f))
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_EXIT, 7f, 5f))

        assertEquals(
            listOf(
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
                MotionEvent.ACTION_HOVER_MOVE,
                MotionEvent.ACTION_HOVER_EXIT,
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_BUTTON_PRESS,
                MotionEvent.ACTION_BUTTON_RELEASE,
                MotionEvent.ACTION_UP,
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
                MotionEvent.ACTION_HOVER_EXIT,
            ),
            actions(),
        )
    }

    @Test
    fun fr5_a_hover_and_a_click_at_one_point_reach_the_same_display_point() {
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 87f, 54f))
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 87f, 54f, buttons = MotionEvent.BUTTON_PRIMARY))

        val hover = injector.injected.first { it.action == MotionEvent.ACTION_HOVER_MOVE }
        val down = injector.injected.first { it.action == MotionEvent.ACTION_DOWN }
        assertEquals(187f to 104f, hover.pointers.single().let { it.x to it.y })
        assertEquals(hover.pointers.single().let { it.x to it.y }, down.pointers.single().let { it.x to it.y })
        assertEquals(InputDevice.SOURCE_MOUSE, hover.source)
    }

    @Test
    fun fr5_the_wheel_scrolls_at_the_mouses_place() {
        val scroll = PointerEvent.newBuilder(event(PointerAction.POINTER_ACTION_SCROLL, 20f, 30f))
            .setScrollY(-1f)
            .setScrollX(0.5f)
            .build()
        input.handle(scroll)

        val injected = injector.injected.single()
        assertEquals(MotionEvent.ACTION_SCROLL, injected.action)
        assertEquals(InputDevice.SOURCE_MOUSE, injected.source)
        assertEquals(-1f, injected.vscroll)
        assertEquals(0.5f, injected.hscroll)
        assertEquals(120f to 80f, injected.pointers.single().let { it.x to it.y })
    }

    @Test
    fun fr5_a_cancelled_mouse_gesture_is_cancelled_in_the_guest() {
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 10f, 10f, buttons = MotionEvent.BUTTON_TERTIARY))
        input.handle(event(PointerAction.POINTER_ACTION_CANCEL, 10f, 10f))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 10f, 10f))

        assertEquals(
            listOf(MotionEvent.ACTION_DOWN, MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.ACTION_CANCEL),
            actions(),
        )
    }

    private fun wheel(scrollY: Float, scrollX: Float = 0f, x: Float = 20f, y: Float = 30f) =
        PointerEvent.newBuilder(event(PointerAction.POINTER_ACTION_SCROLL, x, y))
            .setScrollY(scrollY)
            .setScrollX(scrollX)
            .build()

    @Test
    fun fr5_the_wheel_comes_from_a_mouse_device_in_fractions_of_a_notch() {
        // The guest's mouse, the uinput device with both wheels the control daemon makes.
        injector.guestMouse = 0x51
        input.handle(wheel(1f))
        input.handle(wheel(-1f))
        // A high resolution wheel or a precise touchpad: half a notch, then a quarter.
        input.handle(wheel(0.5f))
        input.handle(wheel(0f, scrollX = 0.25f))

        val scrolls = injector.injected
        assertEquals(List(4) { MotionEvent.ACTION_SCROLL }, scrolls.map { it.action })
        assertTrue(scrolls.all { it.source == InputDevice.SOURCE_MOUSE })
        assertTrue(scrolls.all { it.deviceId == 0x51 })
        // Each turn goes as it came, never gathered into whole notches.
        assertEquals(listOf(1f, -1f, 0.5f, 0f), scrolls.map { it.vscroll })
        assertEquals(listOf(0f, 0f, 0f, 0.25f), scrolls.map { it.hscroll })
        // At the pointer's exact place.
        assertTrue(scrolls.all { it.pointers.single().let { p -> p.x to p.y } == 120f to 80f })
        assertTrue(scrolls.all { it.pointers.single().toolType == MotionEvent.TOOL_TYPE_MOUSE })
    }

    @Test
    fun fr5_without_the_guests_mouse_the_wheel_still_scrolls_and_nothing_else_names_it() {
        input.handle(wheel(0.5f))
        assertEquals(PointerInput.MOUSE_DEVICE, injector.injected.single().deviceId)

        // The guest's mouse names only the wheel: hovers and presses stay the injected stream's.
        injector.guestMouse = 0x51
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f))
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 5f, 5f, buttons = MotionEvent.BUTTON_SECONDARY))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 5f, 5f))
        assertTrue(injector.injected.drop(1).none { it.deviceId == 0x51 })
    }

    @Test
    fun fr5_a_primary_button_drag_is_a_finger_swipe_so_compose_lists_scroll() {
        // Issue 1146: a drag of the mouse's pointer type never scrolls a Compose list (Settings'
        // All apps, much of Google Play). The press is a finger's touch instead.
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 50f, 300f))
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 50f, 300f, buttons = MotionEvent.BUTTON_PRIMARY))
        injector.clock += 16
        input.handle(event(PointerAction.POINTER_ACTION_MOVE, 50f, 260f, buttons = MotionEvent.BUTTON_PRIMARY))
        injector.clock += 16
        input.handle(event(PointerAction.POINTER_ACTION_MOVE, 50f, 200f, buttons = MotionEvent.BUTTON_PRIMARY))
        injector.clock += 16
        input.handle(event(PointerAction.POINTER_ACTION_UP, 50f, 120f))
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 50f, 120f))

        assertNothingRefused()
        assertEquals(
            listOf(
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
                // The hover ends where it was before the finger goes down.
                MotionEvent.ACTION_HOVER_EXIT,
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_MOVE,
                MotionEvent.ACTION_MOVE,
                MotionEvent.ACTION_UP,
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
            ),
            actions(),
        )
        val swipe = injector.injected.subList(3, 7)
        assertTrue(swipe.all { it.source == InputDevice.SOURCE_TOUCHSCREEN })
        assertTrue(swipe.all { it.pointers.single().toolType == MotionEvent.TOOL_TYPE_FINGER })
        assertTrue(swipe.all { it.buttonState == 0 && it.actionButton == 0 })
        assertTrue(swipe.all { it.pointers.single().pressure == 1f })
        // One gesture from the time it began, at the mouse's places.
        assertTrue(swipe.all { it.downTime == 1000L })
        assertEquals(listOf(350f, 310f, 250f, 170f), swipe.map { it.pointers.single().y })
    }

    @Test
    fun fr5_a_primary_click_is_a_tap_where_the_mouse_is() {
        // Issue 1146: clicks that partly failed in WhatsApp land as taps, as on a phone.
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 40f, 40f))
        injector.clock += 5
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 40f, 40f, buttons = MotionEvent.BUTTON_PRIMARY))
        injector.clock += 90
        input.handle(event(PointerAction.POINTER_ACTION_UP, 40f, 40f))

        assertNothingRefused()
        val tap = injector.injected.filter { it.source == InputDevice.SOURCE_TOUCHSCREEN }
        assertEquals(listOf(MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP), tap.map { it.action })
        assertTrue(tap.all { it.pointers.single().let { p -> p.x to p.y } == 140f to 90f })
        assertTrue(tap.all { it.downTime == 1005L })
        assertTrue(injector.injected.none { it.action == MotionEvent.ACTION_BUTTON_PRESS })
        assertTrue(!injector.holdsAnything)
    }

    @Test
    fun fr5_other_buttons_during_a_primary_press_add_nothing_and_are_let_go_first() {
        val primary = MotionEvent.BUTTON_PRIMARY
        val secondary = MotionEvent.BUTTON_SECONDARY
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 10f, 10f, buttons = primary))
        input.handle(event(PointerAction.POINTER_ACTION_MOVE, 10f, 20f, buttons = primary or secondary))
        // The primary goes up first: the touch lifts, and the right button still held is let go.
        input.handle(event(PointerAction.POINTER_ACTION_MOVE, 10f, 30f, buttons = secondary))
        input.handle(event(PointerAction.POINTER_ACTION_MOVE, 10f, 40f, buttons = secondary))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 10f, 40f))
        // Then a right click is the mouse's again.
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 10f, 40f, buttons = secondary))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 10f, 40f))

        assertNothingRefused()
        assertEquals(
            listOf(
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_MOVE,
                MotionEvent.ACTION_UP,
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_BUTTON_PRESS,
                MotionEvent.ACTION_BUTTON_RELEASE,
                MotionEvent.ACTION_UP,
            ),
            actions(),
        )
        assertTrue(injector.injected.take(3).all { it.source == InputDevice.SOURCE_TOUCHSCREEN })
        assertTrue(injector.injected.drop(3).all { it.source == InputDevice.SOURCE_MOUSE })
        assertEquals(secondary, injector.injected[4].actionButton)
    }

    @Test
    fun fr5_a_primary_press_whose_release_was_lost_is_called_off_by_the_next() {
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 1f, 1f, buttons = MotionEvent.BUTTON_PRIMARY, taskId = 7))
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 1f, 1f, buttons = MotionEvent.BUTTON_PRIMARY, taskId = 8))
        // The first press's release, late, ends nothing.
        input.handle(event(PointerAction.POINTER_ACTION_UP, 1f, 1f, taskId = 7))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 1f, 1f, taskId = 8))

        assertNothingRefused()
        assertEquals(
            listOf(MotionEvent.ACTION_DOWN, MotionEvent.ACTION_CANCEL, MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP),
            actions(),
        )
        assertEquals(listOf(101f, 601f), injector.injected.filter { it.action == MotionEvent.ACTION_DOWN }.map { it.pointers.single().x })
        assertTrue(!injector.holdsAnything)
    }

    @Test
    fun fr5_a_task_that_ends_under_a_primary_press_calls_it_off() {
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 1f, 1f, buttons = MotionEvent.BUTTON_PRIMARY))
        input.retainTasks(setOf(8))
        // Its release, should the host still send it, ends nothing more.
        input.handle(event(PointerAction.POINTER_ACTION_UP, 2f, 1f))
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 1f, 1f, buttons = MotionEvent.BUTTON_PRIMARY, taskId = 8))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 1f, 1f, taskId = 8))

        assertNothingRefused()
        assertEquals(
            listOf(MotionEvent.ACTION_DOWN, MotionEvent.ACTION_CANCEL, MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP),
            actions(),
        )
    }

    private fun touch(action: PointerAction, pointerId: Int, x: Float, y: Float) =
        event(action, x, y, tool = PointerTool.POINTER_TOOL_TOUCH, pointerId = pointerId, pressure = 1f)

    @Test
    fun fr5_every_finger_down_goes_in_each_event_of_a_touch() {
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 11, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 12, 200f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_MOVE, 12, 210f, 20f))
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 11, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 12, 210f, 20f))

        assertEquals(
            listOf(
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_POINTER_DOWN or (1 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT),
                MotionEvent.ACTION_MOVE,
                MotionEvent.ACTION_POINTER_UP or (0 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT),
                MotionEvent.ACTION_UP,
            ),
            actions(),
        )
        assertEquals(listOf(1, 2, 2, 2, 1), injector.injected.map { it.pointers.size })
        val move = injector.injected[2]
        assertEquals(listOf(0, 1), move.pointers.map { it.id })
        assertEquals(310f to 70f, move.pointers[1].let { it.x to it.y })
        assertTrue(injector.injected.all { it.source == InputDevice.SOURCE_TOUCHSCREEN })
        assertTrue(injector.injected.all { event -> event.pointers.all { it.toolType == MotionEvent.TOOL_TYPE_FINGER } })
        assertEquals(listOf(1), injector.injected.last().pointers.map { it.id })
    }

    @Test
    fun fr5_ten_fingers_with_any_host_ids_get_the_pointer_ids_0_to_9() {
        // Windows numbers its contacts with large IDs; the input dispatcher takes 0 to 31.
        val hostIds = (0 until 10).map { 1500 + it * 7 }
        for ((finger, id) in hostIds.withIndex()) {
            input.handle(touch(PointerAction.POINTER_ACTION_DOWN, id, 20f + finger * 30f, 300f))
        }
        val last = injector.injected.last()
        assertEquals((0 until 10).toList(), last.pointers.map { it.id })
        assertEquals(
            listOf(MotionEvent.ACTION_DOWN) +
                (1 until 10).map { MotionEvent.ACTION_POINTER_DOWN or (it shl MotionEvent.ACTION_POINTER_INDEX_SHIFT) },
            actions(),
        )
        assertTrue(injector.injected.all { event -> event.pointers.all { it.id in 0..31 } })
        assertEquals((0 until 10).map { 120f + it * 30f to 350f }, last.pointers.map { it.x to it.y })
    }

    @Test
    fun fr5_a_lifted_fingers_pointer_id_goes_to_the_next_finger_in_order() {
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 900, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 901, 20f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 902, 30f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 900, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 903, 40f, 10f))

        val (lift, down) = injector.injected.takeLast(2)
        assertEquals(MotionEvent.ACTION_POINTER_UP or (0 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT), lift.action)
        // The new finger takes ID 0 again, and comes first, as a touchscreen lists its pointers.
        assertEquals(MotionEvent.ACTION_POINTER_DOWN or (0 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT), down.action)
        assertEquals(listOf(0, 1, 2), down.pointers.map { it.id })
        assertEquals(listOf(140f, 120f, 130f), down.pointers.map { it.x })
    }

    @Test
    fun fr5_a_pinch_moves_both_fingers_in_each_event() {
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 40, 180f, 300f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 41, 220f, 300f))
        for (step in 1..3) {
            input.handle(touch(PointerAction.POINTER_ACTION_MOVE, 40, 180f - step * 20f, 300f))
            input.handle(touch(PointerAction.POINTER_ACTION_MOVE, 41, 220f + step * 20f, 300f))
        }
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 40, 120f, 300f))
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 41, 280f, 300f))

        val moves = injector.injected.filter { it.action == MotionEvent.ACTION_MOVE }
        assertEquals(6, moves.size)
        assertTrue(moves.all { it.pointers.size == 2 })
        assertEquals(listOf(220f, 380f), moves.last().pointers.map { it.x })
        assertEquals(MotionEvent.ACTION_UP, injector.injected.last().action)
        assertTrue(injector.injected.all { it.downTime == injector.injected.first().downTime })
    }

    @Test
    fun fr5_a_finger_drag_and_fling_are_touch_moves_never_a_scroll() {
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 5, 200f, 500f))
        for (step in 1..5) {
            injector.clock += 8
            input.handle(touch(PointerAction.POINTER_ACTION_MOVE, 5, 200f, 500f - step * 80f))
        }
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 5, 200f, 100f))
        // A scroll from a finger is not something a touchscreen does.
        input.handle(touch(PointerAction.POINTER_ACTION_SCROLL, 5, 200f, 100f))

        assertEquals(
            listOf(MotionEvent.ACTION_DOWN) + List(5) { MotionEvent.ACTION_MOVE } + MotionEvent.ACTION_UP,
            actions(),
        )
        assertTrue(injector.injected.all { it.source == InputDevice.SOURCE_TOUCHSCREEN && it.vscroll == 0f })
        assertEquals(1000L, injector.injected.last().downTime)
    }

    @Test
    fun fr5_a_held_finger_is_a_down_until_it_lifts_so_the_guest_sees_a_long_press() {
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 5, 200f, 200f))
        injector.clock += 800
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 5, 200f, 200f))

        assertEquals(listOf(MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP), actions())
        assertEquals(1000L, injector.injected.last().downTime)
        assertEquals(0, injector.injected.first().buttonState)
    }

    @Test
    fun fr5_fingers_on_two_task_windows_are_one_touch_of_the_display() {
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 60, 10f, 10f).toBuilder().setTaskId(7).build())
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 61, 10f, 10f).toBuilder().setTaskId(8).build())
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 61, 10f, 10f).toBuilder().setTaskId(8).build())
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 60, 10f, 10f).toBuilder().setTaskId(7).build())

        assertEquals(
            listOf(
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_POINTER_DOWN or (1 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT),
                MotionEvent.ACTION_POINTER_UP or (1 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT),
                MotionEvent.ACTION_UP,
            ),
            actions(),
        )
        assertEquals(listOf(110f to 60f, 610f to 60f), injector.injected[1].pointers.map { it.x to it.y })
    }

    @Test
    fun fr5_a_touch_carries_at_most_16_fingers() {
        for (finger in 0 until 17) input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 100 + finger, finger * 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_MOVE, 116, 5f, 5f))

        assertEquals(16, injector.injected.size)
        assertEquals(16, injector.injected.last().pointers.size)
    }

    @Test
    fun fr5_a_task_that_ends_under_a_finger_cancels_the_touch() {
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 1, 10f, 10f))
        input.retainTasks(setOf(8))
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 1, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 2, 10f, 10f).toBuilder().setTaskId(8).build())

        assertEquals(listOf(MotionEvent.ACTION_DOWN, MotionEvent.ACTION_CANCEL, MotionEvent.ACTION_DOWN), actions())
    }

    @Test
    fun fr5_a_finger_that_was_never_down_moves_nothing() {
        input.handle(touch(PointerAction.POINTER_ACTION_MOVE, 3, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 3, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_CANCEL, 3, 10f, 10f))

        assertTrue(injector.injected.isEmpty())
    }

    @Test
    fun fr5_a_cancelled_touch_cancels_every_finger() {
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 1, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 2, 20f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_CANCEL, 1, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_MOVE, 2, 20f, 30f))

        assertEquals(MotionEvent.ACTION_CANCEL, injector.injected.last().action)
        assertEquals(2, injector.injected.last().pointers.size)
        assertEquals(3, injector.injected.size)
    }

    @Test
    fun fr5_a_pen_is_a_stylus_with_its_pressure_buttons_and_hover() {
        val pen = PointerTool.POINTER_TOOL_PEN
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f, tool = pen, buttons = MotionEvent.BUTTON_STYLUS_PRIMARY))
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 5f, 5f, tool = pen, pressure = 0.25f))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 5f, 5f, tool = pen, pressure = 0.25f))
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 5f, 5f, tool = PointerTool.POINTER_TOOL_ERASER, pressure = 0.5f))

        assertEquals(
            listOf(
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
                MotionEvent.ACTION_HOVER_EXIT,
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_UP,
                MotionEvent.ACTION_DOWN,
            ),
            actions(),
        )
        assertTrue(injector.injected.all { it.source == InputDevice.SOURCE_STYLUS })
        assertEquals(MotionEvent.BUTTON_STYLUS_PRIMARY, injector.injected[1].buttonState)
        assertEquals(0.25f, injector.injected[3].pointers.single().pressure)
        assertEquals(MotionEvent.TOOL_TYPE_STYLUS, injector.injected[3].pointers.single().toolType)
        assertEquals(MotionEvent.TOOL_TYPE_ERASER, injector.injected[5].pointers.single().toolType)
    }

    @Test
    fun fr5_a_pens_tilt_is_the_angle_from_upright_and_the_direction_it_leans() {
        val pen = PointerTool.POINTER_TOOL_PEN
        fun tilted(x: Float, y: Float) = event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f, tool = pen)
            .toBuilder().setTiltX(x).setTiltY(y).build()
        input.handle(tilted(0f, 0f))
        input.handle(tilted(30f, 0f))
        input.handle(tilted(0f, 45f))
        input.handle(tilted(0f, -45f))

        val pointers = injector.injected.drop(1).map { it.pointers.single() }
        assertEquals(0f, pointers[0].tilt)
        // Its top leaning right: 30 degrees from upright, its tip pointing left.
        assertEquals(Math.toRadians(30.0).toFloat(), pointers[1].tilt, 1e-5f)
        assertEquals((-Math.PI / 2).toFloat(), pointers[1].orientation, 1e-5f)
        // Leaning toward the user, and away from the user.
        assertEquals(Math.toRadians(45.0).toFloat(), pointers[2].tilt, 1e-5f)
        assertEquals(0f, pointers[2].orientation, 1e-5f)
        assertEquals(Math.PI.toFloat(), kotlin.math.abs(pointers[3].orientation), 1e-5f)
    }

    @Test
    fun fr5_a_finger_has_no_tilt() {
        input.handle(
            touch(PointerAction.POINTER_ACTION_DOWN, 1, 10f, 10f).toBuilder().setTiltX(40f).setTiltY(10f).build(),
        )

        assertEquals(0f, injector.injected.single().pointers.single().tilt)
    }

    @Test
    fun fr5_a_press_in_another_window_calls_off_the_one_whose_release_was_lost() {
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 1f, 1f, buttons = MotionEvent.BUTTON_TERTIARY, taskId = 7))
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 1f, 1f, buttons = MotionEvent.BUTTON_TERTIARY, taskId = 8))
        // The release of the first press, should it come now, is too late to end anything.
        input.handle(event(PointerAction.POINTER_ACTION_UP, 1f, 1f, taskId = 7))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 1f, 1f, taskId = 8))

        assertNothingRefused()
        assertEquals(
            listOf(
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_BUTTON_PRESS,
                MotionEvent.ACTION_CANCEL,
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_BUTTON_PRESS,
                MotionEvent.ACTION_BUTTON_RELEASE,
                MotionEvent.ACTION_UP,
            ),
            actions(),
        )
        val cancel = injector.injected[2]
        assertEquals(PointerInput.FLAG_CANCELED, cancel.flags)
        assertEquals(101f, cancel.pointers.single().x)
        val downs = injector.injected.filter { it.action == MotionEvent.ACTION_DOWN }
        assertEquals(listOf(101f, 601f), downs.map { it.pointers.single().x })
    }

    private fun assertNothingRefused() = assertEquals(emptyList<String>(), injector.rejected.map { it.second })

    /** A click of the middle button, which presses as the mouse (the primary is a finger's touch). */
    private fun click(x: Float, y: Float, taskId: Int) {
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, x, y, buttons = MotionEvent.BUTTON_TERTIARY, taskId = taskId))
        input.handle(event(PointerAction.POINTER_ACTION_UP, x, y, taskId = taskId))
    }

    @Test
    fun fr5_moving_the_mouse_into_another_window_keeps_clicks_working() {
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f, taskId = 7))
        // The host's HOVER_EXIT for the first window comes after the second window's first move.
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 20f, 30f, taskId = 8))
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_EXIT, 6f, 5f, taskId = 7))
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 21f, 30f, taskId = 8))
        click(21f, 30f, taskId = 8)
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 22f, 30f, taskId = 8))
        click(22f, 30f, taskId = 8)

        assertNothingRefused()
        assertEquals(
            listOf(
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
                // The hover over the first window ends where it was, before the second begins.
                MotionEvent.ACTION_HOVER_EXIT,
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
                // The late HOVER_EXIT ends nothing.
                MotionEvent.ACTION_HOVER_MOVE,
                MotionEvent.ACTION_HOVER_EXIT,
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_BUTTON_PRESS,
                MotionEvent.ACTION_BUTTON_RELEASE,
                MotionEvent.ACTION_UP,
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
                MotionEvent.ACTION_HOVER_EXIT,
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_BUTTON_PRESS,
                MotionEvent.ACTION_BUTTON_RELEASE,
                MotionEvent.ACTION_UP,
            ),
            actions(),
        )
        assertEquals(105f to 55f, injector.injected[2].pointers.single().let { it.x to it.y })
        assertEquals(620f to 80f, injector.injected[3].pointers.single().let { it.x to it.y })
        val downs = injector.injected.filter { it.action == MotionEvent.ACTION_DOWN }
        assertEquals(listOf(621f, 622f), downs.map { it.pointers.single().x })
    }

    @Test
    fun fr5_a_click_after_a_lost_hover_exit_still_lands() {
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f, taskId = 7))
        // The host's HOVER_EXIT for the first window is lost, and the second window is clicked
        // before the mouse moves in it.
        click(40f, 40f, taskId = 8)
        click(41f, 40f, taskId = 8)

        assertNothingRefused()
        assertEquals(
            listOf(
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
                MotionEvent.ACTION_HOVER_EXIT,
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_BUTTON_PRESS,
                MotionEvent.ACTION_BUTTON_RELEASE,
                MotionEvent.ACTION_UP,
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_BUTTON_PRESS,
                MotionEvent.ACTION_BUTTON_RELEASE,
                MotionEvent.ACTION_UP,
            ),
            actions(),
        )
        assertEquals(105f, injector.injected[2].pointers.single().x)
        assertEquals(640f to 90f, injector.injected[3].pointers.single().let { it.x to it.y })
    }

    private fun seed(action: Int) {
        assertTrue(
            injector.inject(
                InjectedMotion(
                    action = action,
                    source = InputDevice.SOURCE_MOUSE,
                    deviceId = PointerInput.MOUSE_DEVICE,
                    downTime = injector.now(),
                    buttonState = 0,
                    actionButton = 0,
                    pointers = listOf(InjectedPointer(0, MotionEvent.TOOL_TYPE_MOUSE, 1f, 1f, 0f)),
                ),
            ),
        )
        injector.injected.clear()
    }

    @Test
    fun fr5_a_hover_the_framework_still_holds_is_ended_and_the_hover_begins_again() {
        // The framework holds a hover of the mouse that the agent never sent, as after the
        // agent restarts.
        seed(MotionEvent.ACTION_HOVER_ENTER)
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f))

        assertEquals(
            listOf(MotionEvent.ACTION_HOVER_EXIT, MotionEvent.ACTION_HOVER_ENTER, MotionEvent.ACTION_HOVER_MOVE),
            actions(),
        )
        // A click there still lands.
        click(5f, 5f, taskId = 7)
        assertEquals(MotionEvent.ACTION_UP, injector.injected.last().action)

        // Said once, however often it happens.
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_EXIT, 5f, 5f))
        seed(MotionEvent.ACTION_HOVER_ENTER)
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f))
        assertEquals(MotionEvent.ACTION_HOVER_MOVE, injector.injected.last().action)
        assertEquals(1, log.lines.count { "mouse hover" in it })
    }

    @Test
    fun fr5_a_press_the_framework_still_holds_is_called_off_and_the_click_lands() {
        seed(MotionEvent.ACTION_DOWN)
        click(5f, 5f, taskId = 7)

        assertEquals(
            listOf(
                MotionEvent.ACTION_CANCEL,
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_BUTTON_PRESS,
                MotionEvent.ACTION_BUTTON_RELEASE,
                MotionEvent.ACTION_UP,
            ),
            actions(),
        )
        assertEquals(1, log.lines.count { "mouse press" in it })
    }

    @Test
    fun fr5_moving_the_pen_into_another_window_ends_its_hover_in_the_first() {
        val pen = PointerTool.POINTER_TOOL_PEN
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f, tool = pen, taskId = 7))
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 20f, 30f, tool = pen, taskId = 8))
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_EXIT, 6f, 5f, tool = pen, taskId = 7))
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 20f, 30f, tool = pen, pressure = 0.5f, taskId = 8))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 20f, 30f, tool = pen, pressure = 0.5f, taskId = 8))
        // A finger is the same stream as the pen to the framework, which takes no touch while
        // anything hovers: the pen's hover ends, and the finger's touch lands.
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 20f, 30f, tool = pen, taskId = 8))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 1, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 1, 10f, 10f))

        assertNothingRefused()
        assertEquals(
            listOf(
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
                MotionEvent.ACTION_HOVER_EXIT,
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
                MotionEvent.ACTION_HOVER_EXIT,
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_UP,
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
                MotionEvent.ACTION_HOVER_EXIT,
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_UP,
            ),
            actions(),
        )
        assertEquals(105f to 55f, injector.injected[2].pointers.single().let { it.x to it.y })
        assertEquals(InputDevice.SOURCE_TOUCHSCREEN, injector.injected.last().source)
    }

    @Test
    fun fr5_input_for_a_task_the_host_was_not_told_about_is_dropped_and_said_once() {
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 1f, 1f, taskId = 99))
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 2f, 1f, taskId = 99))

        assertTrue(injector.injected.isEmpty())
        assertEquals(1, log.lines.count { "task 99" in it })
    }

    @Test
    fun nfr5_a_refused_injection_is_said_once_and_the_next_one_still_goes() {
        injector.refuse = true
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 1f, 1f))
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 2f, 1f))
        assertEquals(1, log.lines.count { "refused" in it })

        injector.refuse = false
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 3f, 1f))
        // The framework never took the hover, so it begins again.
        assertEquals(listOf(MotionEvent.ACTION_HOVER_ENTER, MotionEvent.ACTION_HOVER_MOVE), actions())
    }

    @Test
    fun fr5_a_task_that_ends_takes_its_gesture_with_it() {
        input.handle(event(PointerAction.POINTER_ACTION_DOWN, 1f, 1f, buttons = MotionEvent.BUTTON_TERTIARY))
        input.retainTasks(setOf(8))
        input.handle(event(PointerAction.POINTER_ACTION_UP, 1f, 1f))
        // The framework does not hold the mouse down where the task was: a click elsewhere lands.
        click(1f, 1f, taskId = 8)

        assertNothingRefused()
        assertEquals(
            listOf(
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_BUTTON_PRESS,
                MotionEvent.ACTION_CANCEL,
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_BUTTON_PRESS,
                MotionEvent.ACTION_BUTTON_RELEASE,
                MotionEvent.ACTION_UP,
            ),
            actions(),
        )
    }

    @Test
    fun fr5_a_task_that_ends_under_the_hovering_mouse_ends_the_hover() {
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 1f, 1f))
        input.retainTasks(setOf(8))
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 1f, 1f, taskId = 8))

        assertNothingRefused()
        assertEquals(
            listOf(
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
                MotionEvent.ACTION_HOVER_EXIT,
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
            ),
            actions(),
        )
    }

    /** The key map's touchscreen: what it was given, and whether it takes it. */
    private class FakeKeyMapTouchscreen : KeyMapTouchscreen {
        val given = mutableListOf<Pair<Int, Int>>()
        val at = mutableListOf<Pair<Float, Float>>()
        var takes = true

        override fun touch(pointerId: Int, action: Int, x: Float, y: Float): Boolean {
            if (!takes) return false
            given += pointerId to action
            at += x to y
            return true
        }
    }

    private val keyMapDevice = FakeKeyMapTouchscreen()
    private val mapped = PointerInput(injector, { bounds[it] }, log, keyMapDevice)

    private fun keyMapTouch(action: PointerAction, control: Int, x: Float, y: Float, taskId: Int = 7) =
        event(
            action,
            x,
            y,
            tool = PointerTool.POINTER_TOOL_TOUCH,
            pointerId = PointerInput.KEY_MAP_POINTERS + control,
            pressure = 1f,
            taskId = taskId,
        )

    @Test
    fun fr44_key_map_touches_go_to_their_own_device_and_the_mouse_still_moves() {
        // Three keys held down: the joystick, a hold and a repeat, as in the game.
        mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 0, 10f, 20f))
        mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 2, 30f, 40f))
        mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 1, 50f, 60f))
        mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_MOVE, 0, 15f, 20f))
        // The mouse moves and clicks while they are down.
        mapped.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f))
        mapped.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 6f, 5f))
        mapped.handle(event(PointerAction.POINTER_ACTION_DOWN, 6f, 5f, buttons = MotionEvent.BUTTON_TERTIARY))
        mapped.handle(event(PointerAction.POINTER_ACTION_UP, 6f, 5f))
        mapped.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 7f, 5f))

        assertNothingRefused()
        // Not one key map touch went through the framework's injection.
        assertTrue(injector.injected.all { it.source == InputDevice.SOURCE_MOUSE })
        assertEquals(
            listOf(
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
                MotionEvent.ACTION_HOVER_MOVE,
                MotionEvent.ACTION_HOVER_EXIT,
                MotionEvent.ACTION_DOWN,
                MotionEvent.ACTION_BUTTON_PRESS,
                MotionEvent.ACTION_BUTTON_RELEASE,
                MotionEvent.ACTION_UP,
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
            ),
            actions(),
        )
        val first = PointerInput.KEY_MAP_POINTERS
        assertEquals(
            listOf(
                first to KeyMapTouchscreen.DOWN,
                first + 2 to KeyMapTouchscreen.DOWN,
                first + 1 to KeyMapTouchscreen.DOWN,
                first to KeyMapTouchscreen.MOVE,
            ),
            keyMapDevice.given,
        )
        // At the task's place on the display.
        assertEquals(110f to 70f, keyMapDevice.at.first())

        // Released: each lifts on its device, once.
        for (control in listOf(0, 1, 2)) {
            mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_UP, control, 1f, 1f))
            mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_UP, control, 1f, 1f))
        }
        assertEquals(3, keyMapDevice.given.count { it.second == KeyMapTouchscreen.UP })
    }

    @Test
    fun fr44_a_window_that_goes_away_cancels_the_key_map_touches_on_it() {
        mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 0, 10f, 20f, taskId = 7))
        mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 1, 10f, 20f, taskId = 8))
        // Task 7's window goes: its touch is called off on the key map's device, task 8's stays.
        mapped.retainTasks(setOf(8))
        val first = PointerInput.KEY_MAP_POINTERS
        assertEquals(first to KeyMapTouchscreen.CANCEL, keyMapDevice.given.last())
        assertEquals(1, keyMapDevice.given.count { it.second == KeyMapTouchscreen.CANCEL })
        // Its lift, if the host still sends it, ends nothing more.
        mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_UP, 0, 10f, 20f, taskId = 8))
        assertEquals(1, keyMapDevice.given.count { it.first == first && it.second != KeyMapTouchscreen.DOWN })
        mapped.retainTasks(emptySet())
        assertEquals(first + 1 to KeyMapTouchscreen.CANCEL, keyMapDevice.given.last())
        assertTrue(injector.injected.isEmpty())
    }

    @Test
    fun fr44_a_window_that_goes_away_cancels_the_fingers_on_it() {
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 1, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 2, 20f, 10f))
        input.retainTasks(setOf(8))

        assertNothingRefused()
        val cancel = injector.injected.last()
        assertEquals(MotionEvent.ACTION_CANCEL, cancel.action)
        assertEquals(listOf(0, 1), cancel.pointers.map { it.id })
        assertTrue(!injector.holdsAnything)
    }

    @Test
    fun fr44_without_the_key_map_device_the_key_map_touches_as_fingers() {
        keyMapDevice.takes = false
        mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_DOWN, 0, 10f, 20f))
        mapped.handle(keyMapTouch(PointerAction.POINTER_ACTION_UP, 0, 10f, 20f))

        assertNothingRefused()
        assertEquals(listOf(MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP), actions())
        assertTrue(injector.injected.all { it.source == InputDevice.SOURCE_TOUCHSCREEN })
        assertEquals(1, log.lines.count { "key map's touchscreen" in it })
    }

    @Test
    fun fr44_touches_the_framework_still_holds_never_keep_the_mouse_out() {
        // Three fingers down; their lifts are refused, as when the framework and the agent
        // fell out of step, so the framework still holds them and the agent does not.
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 11, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 12, 20f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 13, 30f, 10f))
        injector.refuse = true
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 11, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 12, 20f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_UP, 13, 30f, 10f))
        injector.refuse = false
        injector.injected.clear()

        // The mouse moves: what the framework holds is called off, exactly, and it hovers.
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f))
        input.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 6f, 5f))

        assertEquals(
            listOf(
                MotionEvent.ACTION_CANCEL,
                MotionEvent.ACTION_HOVER_ENTER,
                MotionEvent.ACTION_HOVER_MOVE,
                MotionEvent.ACTION_HOVER_MOVE,
            ),
            actions(),
        )
        assertEquals(listOf(0, 1, 2), injector.injected.first().pointers.map { it.id })
    }

    @Test
    fun fr44_touches_left_from_before_the_agent_started_never_keep_the_mouse_out() {
        // The framework holds three fingers the agent never sent, as after the agent restarts
        // with a touch left down.
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 11, 10f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 12, 20f, 10f))
        input.handle(touch(PointerAction.POINTER_ACTION_DOWN, 13, 30f, 10f))
        injector.injected.clear()
        val restarted = PointerInput(injector, { bounds[it] }, log)

        restarted.handle(event(PointerAction.POINTER_ACTION_HOVER_MOVE, 5f, 5f))
        restarted.handle(event(PointerAction.POINTER_ACTION_DOWN, 5f, 5f, buttons = MotionEvent.BUTTON_TERTIARY))
        restarted.handle(event(PointerAction.POINTER_ACTION_UP, 5f, 5f))

        val cancel = injector.injected.first()
        assertEquals(MotionEvent.ACTION_CANCEL, cancel.action)
        assertEquals(listOf(0, 1, 2), cancel.pointers.map { it.id })
        assertEquals(
            listOf(MotionEvent.ACTION_HOVER_ENTER, MotionEvent.ACTION_HOVER_MOVE),
            actions().drop(1).take(2),
        )
        assertEquals(MotionEvent.ACTION_UP, injector.injected.last().action)
    }
}
