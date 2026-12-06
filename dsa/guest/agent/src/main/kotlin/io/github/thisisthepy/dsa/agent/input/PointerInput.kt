package io.github.thisisthepy.dsa.agent.input

import android.view.InputDevice
import android.view.MotionEvent
import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.tasks.TaskBounds
import io.github.thisisthepy.dsa.control.v1.PointerAction
import io.github.thisisthepy.dsa.control.v1.PointerEvent
import io.github.thisisthepy.dsa.control.v1.PointerTool

/** One pointer of a motion event, in guest display pixels. */
data class InjectedPointer(
    val id: Int,
    /** MotionEvent.TOOL_TYPE_*. */
    val toolType: Int,
    val x: Float,
    val y: Float,
    val pressure: Float,
    /** AXIS_TILT: radians from upright, from 0 to pi/2. 0 for anything but a pen. */
    val tilt: Float = 0f,
    /** AXIS_ORIENTATION of a pen: the way its tip points, in radians from up, clockwise. */
    val orientation: Float = 0f,
)

/**
 * A pen's tilt from the host, in degrees from upright toward the right and toward the user,
 * as the framework reads a tablet's two tilt axes: the angle from upright and the way the
 * tip points (the input reader's own conversion of a tilt X and a tilt Y).
 */
fun penTilt(tiltXDegrees: Float, tiltYDegrees: Float): Pair<Float, Float> {
    if (!tiltXDegrees.isFinite() || !tiltYDegrees.isFinite()) return 0f to 0f
    val x = Math.toRadians(tiltXDegrees.coerceIn(-90f, 90f).toDouble())
    val y = Math.toRadians(tiltYDegrees.coerceIn(-90f, 90f).toDouble())
    if (x == 0.0 && y == 0.0) return 0f to 0f
    val tilt = Math.acos(Math.cos(x) * Math.cos(y))
    val orientation = Math.atan2(-Math.sin(x), Math.sin(y))
    return tilt.toFloat() to orientation.toFloat()
}

/** A motion event for the framework to dispatch, as MotionEvent.obtain takes it. */
data class InjectedMotion(
    /** MotionEvent.ACTION_*, with the pointer index for a pointer down or up. */
    val action: Int,
    /** InputDevice.SOURCE_*. */
    val source: Int,
    /** Tells the framework which stream of events this one belongs to. */
    val deviceId: Int,
    /** When the gesture began, in the framework's uptime milliseconds. */
    val downTime: Long,
    /** MotionEvent.BUTTON_* held after this event. */
    val buttonState: Int,
    /** The button a BUTTON_PRESS or BUTTON_RELEASE is about; 0 otherwise. */
    val actionButton: Int,
    val pointers: List<InjectedPointer>,
    /** For ACTION_SCROLL: AXIS_VSCROLL (positive up) and AXIS_HSCROLL (positive right). */
    val vscroll: Float = 0f,
    val hscroll: Float = 0f,
    /** MotionEvent.FLAG_*: FLAG_CANCELED on an ACTION_CANCEL, which the framework requires. */
    val flags: Int = 0,
)

/** What puts a motion or key event into the guest's input, as a real device's would be. */
interface InputInjector {
    /** The framework's uptime clock, in milliseconds, which event times are on. */
    fun now(): Long

    /** Dispatches [motion] without waiting for an app to handle it. False when refused. */
    fun inject(motion: InjectedMotion): Boolean

    /** Dispatches [key] without waiting for an app to handle it. False when refused. */
    fun injectKey(key: InjectedKey): Boolean

    /**
     * The input device ID of the guest's mouse, a real mouse with wheel axes that the wheel's
     * scrolls name as their device, so an app's MotionEvent.getDevice() finds a mouse with a
     * wheel; null while the guest has none.
     */
    fun wheelDevice(): Int? = null
}

/**
 * The guest's own touchscreen for the host's key map: an input device of its own, so the key
 * map's touches are never one stream with the mouse, the fingers and the pen.
 *
 * Every event injected through InputManager is one device to the framework, whatever device
 * ID it names: the input dispatcher counts them all as the virtual keyboard's (device -1),
 * and refuses a mouse hover while any pointer of that device is down. A key map touch left
 * down there kept the mouse from moving in every window until Android restarted. A real
 * device's touches are its own, and the framework checks them apart.
 */
fun interface KeyMapTouchscreen {
    /**
     * One contact of the key map, [pointerId] (the host's ID of the key map's touch), doing
     * [action] ([DOWN], [MOVE], [UP] or [CANCEL]) at ([x], [y]) in display pixels. False when
     * the device did not take it.
     */
    fun touch(pointerId: Int, action: Int, x: Float, y: Float): Boolean

    companion object {
        const val DOWN = 0
        const val MOVE = 1
        const val UP = 2

        /** The contact ends without completing: the app is told the touch was cancelled. */
        const val CANCEL = 3
    }
}

/**
 * Turns the host's pointer events into the motion events the guest's apps receive, at the
 * task's place on the display.
 *
 * The host sends one event per pointer as it happens. Android wants more than that, and
 * this class keeps what it needs to supply it:
 *
 * - The mouse is SOURCE_MOUSE while it hovers, scrolls, and presses with any button but the
 *   primary. A press is ACTION_DOWN then ACTION_BUTTON_PRESS for the button, so the right
 *   button arrives as BUTTON_SECONDARY, which the framework treats as a context click, not as
 *   a long press. A second button while one is down is only a BUTTON_PRESS. Hovering begins
 *   with ACTION_HOVER_ENTER and stops before a press.
 * - A press that begins with the primary button is a finger's touch (SOURCE_TOUCHSCREEN,
 *   TOOL_TYPE_FINGER) from its down to the primary button's release, so a click is a tap and
 *   a drag is a swipe in every app. A drag of the mouse's pointer type does not scroll a list
 *   an app draws with Compose (its scrollables take no drag from PointerType.Mouse), which is
 *   most of Settings' app lists and much of Google Play. Another button pressed during it adds
 *   nothing; buttons still held when the primary goes up are let go before the mouse presses
 *   again.
 * - The mouse's back and forward buttons are keys, not presses of the pointer: Back
 *   (KEYCODE_BACK) and Forward (KEYCODE_FORWARD) go down and up with the button
 *   ([onNavigationKey]), as the framework's input reader makes them of a real mouse's, and
 *   they never touch what is under the pointer.
 * - The wheel is ACTION_SCROLL with AXIS_VSCROLL and AXIS_HSCROLL at the mouse's position, in
 *   notches and the parts of a notch the host gives (half a notch is 0.5), never gathered into
 *   whole notches. It names the guest's mouse ([InputInjector.wheelDevice]) as its device.
 * - Fingers are SOURCE_TOUCHSCREEN, and a pen is SOURCE_STYLUS. Every finger that is down
 *   goes in each event of the touch: the second finger is ACTION_POINTER_DOWN, a move carries
 *   them all, and lifting all but the last is ACTION_POINTER_UP.
 * - The fingers on every task window are one touch of the display, as they would be on a
 *   phone's screen: a finger on a second window while one is down on the first is that
 *   touch's next pointer, and the framework splits the touch between the windows. Two touches
 *   from one device at once would make the second ACTION_DOWN cancel the first.
 * - Each finger gets the lowest pointer ID the touch does not use. The host's IDs tell its
 *   fingers apart but can be any number, and the input dispatcher refuses a motion event
 *   with a pointer ID above 31. A touch carries at most [MAX_POINTERS] fingers, as a
 *   MotionEvent does; fingers beyond that are left out.
 * - Scrolling and flinging with a finger are moves of a touch, never ACTION_SCROLL, so an
 *   app sees the drag and its speed as it would from a touchscreen.
 * - A pen's tilt is AXIS_TILT and AXIS_ORIENTATION, as the framework reads a tablet's.
 * - Every task window is on the one guest display, and the mouse and the pen are one device
 *   each, so each hovers or presses in one window at a time. The framework checks each
 *   device's events: it refuses a HOVER_ENTER while the device still hovers and an
 *   ACTION_DOWN while it still hovers or is down. So before the mouse or the pen hovers over
 *   or presses in a window, its hover over another window ends (HOVER_EXIT where it last
 *   was) and a press still open in another window is called off (ACTION_CANCEL). The host's
 *   HOVER_EXIT for a window can be lost or come after the next window's first move; a late
 *   one is ignored.
 * - Every event injected is one device to the framework, whatever device ID it names (the
 *   input dispatcher counts every injected event as the virtual keyboard's), so the mouse,
 *   the fingers and the pen are one stream there: a hover is refused while a finger or a
 *   press is down, and a press while anything hovers. This class keeps what the framework
 *   took for that stream, and a touch ends the mouse's or the pen's hover before it starts.
 * - If the framework still refuses a HOVER_ENTER or an ACTION_DOWN, what it holds for the
 *   stream is ended (exactly what it took, a guess at what it holds from before the agent
 *   started, and at last the pointer IDs this class gives out, lowest first) and the event is
 *   sent once more, so no pointer stays stuck. Each kind of recovery is said once.
 * - The key map's touches (the host's pointer IDs from [KEY_MAP_POINTERS]) go to the guest's
 *   key map touchscreen ([KeyMapTouchscreen]), a device of their own, so a key map touch can
 *   never block the mouse or a finger, nor they it. Without that device they are fingers.
 * - A task that ends calls off what is down in it, on every device ([retainTasks]).
 *
 * Positions are relative to the task, and the task's place is where the agent last told
 * the host it is, which is where the host draws it. An event for a task the host was not
 * told about, or one that does not continue a gesture this class saw begin, is dropped.
 *
 * Not thread safe: the agent calls it from one thread.
 */
class PointerInput(
    private val injector: InputInjector,
    /** Where the host was told the task is on the display; null for a task it was not told about. */
    private val boundsOf: (Int) -> TaskBounds?,
    private val log: Log,
    /** The key map's own touchscreen; null to send the key map's touches as fingers. */
    private val keyMap: KeyMapTouchscreen? = null,
    /**
     * A mouse's back or forward button went down or up over task `taskId`: the key code
     * (KEYCODE_BACK or KEYCODE_FORWARD) and whether it is down. Called on this class's thread.
     */
    private val onNavigationKey: (taskId: Int, keyCode: Int, down: Boolean) -> Unit = { _, _, _ -> },
) {
    /** The one mouse the guest sees, whichever task window it is over. */
    private class Mouse {
        /** The task the mouse hovers over or presses in; null when it is in none. */
        var taskId: Int? = null
        var buttons = 0
        var downTime = 0L
        var down = false
        var hovering = false

        /** The task a press that began with the primary button touches as a finger; null when none. */
        var finger: Int? = null

        /** Buttons still held after such a press ended: nothing until all are up. */
        var spent = false

        /** Where the mouse last was on the display, for the event that ends its hover or press. */
        var x = 0f
        var y = 0f
    }

    /** The pen hovering over a task window: the task, and the pen as it last hovered. */
    private class PenHover(val taskId: Int, val source: Int, val buttons: Int, val pointer: InjectedPointer)

    /** A finger or a pen that is down: the task it is on, and the pointer the framework sees. */
    private class Contact(val taskId: Int, val pointer: InjectedPointer)

    private class Touch(val source: Int, val deviceId: Int, val downTime: Long) {
        /** The pointers down, in the order they went down, by the host's pointer ID. */
        val pointers = LinkedHashMap<Int, Contact>()

        /** The pointers in the order of their IDs, as a touchscreen of the guest lists them. */
        fun ordered(): List<InjectedPointer> = pointers.values.map { it.pointer }.sortedBy { it.id }

        /** The lowest pointer ID no pointer of this touch has. */
        fun freeId(): Int {
            val used = pointers.values.mapTo(HashSet()) { it.pointer.id }
            return (0 until MAX_POINTERS).first { it !in used }
        }
    }

    private val mouse = Mouse()

    /** A key map touch down on the key map's touchscreen: its task, and where it last was. */
    private class KeyMapContact(val taskId: Int, var x: Float, var y: Float)

    /** The key map's touches down on its touchscreen, by the host's pointer ID. */
    private val keyMapContacts = HashMap<Int, KeyMapContact>()
    private var keyMapFailing = false

    /**
     * What the framework took for the one stream every injected pointer event belongs to: the
     * last event it took while pointers are down (with those pointers), and the last hover.
     */
    private var heldDown: InjectedMotion? = null
    private var heldHover: InjectedMotion? = null

    /** The mouse's back and forward buttons held over each task, as BUTTON_BACK and BUTTON_FORWARD bits. */
    private val navigationHeld = HashMap<Int, Int>()

    /** The touch of the display going on now, whichever task windows its fingers are on. */
    private var touch: Touch? = null
    private var penHover: PenHover? = null
    private val unknownTasks = HashSet<Int>()
    private var failing = false

    /** The kinds of recovery already said, so each is said once. */
    private val recoveries = HashSet<String>()

    /** Acts on one pointer event from the host. */
    fun handle(event: PointerEvent) {
        val bounds = boundsOf(event.taskId)
        if (bounds == null) {
            if (unknownTasks.add(event.taskId)) {
                log.warn("dropped pointer input for task ${event.taskId}, which the host was never told about")
            }
            return
        }
        unknownTasks.remove(event.taskId)
        val x = bounds.left + event.x
        val y = bounds.top + event.y
        if (!x.isFinite() || !y.isFinite()) return
        when (event.tool) {
            PointerTool.POINTER_TOOL_MOUSE -> mouse(event, x, y)
            PointerTool.POINTER_TOOL_TOUCH -> if (!keyMapContact(event, x, y)) {
                contact(event, x, y, InputDevice.SOURCE_TOUCHSCREEN, TOUCH_DEVICE, MotionEvent.TOOL_TYPE_FINGER)
            }
            PointerTool.POINTER_TOOL_PEN ->
                contact(event, x, y, InputDevice.SOURCE_STYLUS, PEN_DEVICE, MotionEvent.TOOL_TYPE_STYLUS)
            PointerTool.POINTER_TOOL_ERASER ->
                contact(event, x, y, InputDevice.SOURCE_STYLUS, PEN_DEVICE, MotionEvent.TOOL_TYPE_ERASER)
            else -> log.warn("dropped pointer input with a tool the agent does not know (${event.toolValue})")
        }
    }

    /** Forgets the gestures of every task not in [taskIds], as tasks end. */
    fun retainTasks(taskIds: Set<Int>) {
        // The mouse over a task that ended leaves it: its press is called off and its hover
        // ends, so the framework does not hold the mouse down or hovering where nothing is.
        mouse.taskId?.let { taskId ->
            if (taskId !in taskIds) {
                cancelMousePress()
                endMouseHover()
                mouse.taskId = null
            }
        }
        navigationHeld.keys.retainAll(taskIds)
        mouse.finger?.let { taskId -> if (taskId !in taskIds) mouse.finger = null }
        touch?.let { gesture ->
            // A finger on a task that ended has nowhere to lift: the touch is called off, so
            // the next one begins cleanly.
            if (gesture.pointers.values.any { it.taskId !in taskIds }) {
                sendTouch(gesture, MotionEvent.ACTION_CANCEL, 0)
                touch = null
            }
        }
        penHover?.let { hover -> if (hover.taskId !in taskIds) endPenHover() }
        // A key map touch on a task that ended is called off on its own device.
        val ended = keyMapContacts.filterValues { it.taskId !in taskIds }
        for ((pointerId, contact) in ended) {
            keyMapContacts.remove(pointerId)
            sendKeyMap(pointerId, KeyMapTouchscreen.CANCEL, contact.x, contact.y)
        }
        unknownTasks.removeAll(taskIds)
    }

    /**
     * Sends a key map touch to the key map's touchscreen; true when it is the key map's and the
     * device took it. A touch the device did not take goes as a finger instead, from its down
     * to its lift, so the key map still works without the device.
     */
    private fun keyMapContact(event: PointerEvent, x: Float, y: Float): Boolean {
        if (keyMap == null || !isKeyMapPointer(event.pointerId)) return false
        val pointerId = event.pointerId
        val contact = keyMapContacts[pointerId]
        when (event.action) {
            PointerAction.POINTER_ACTION_DOWN -> {
                if (!sendKeyMap(pointerId, KeyMapTouchscreen.DOWN, x, y)) return false
                keyMapContacts[pointerId] = KeyMapContact(event.taskId, x, y)
            }
            PointerAction.POINTER_ACTION_MOVE -> {
                if (contact == null) return false
                contact.x = x
                contact.y = y
                sendKeyMap(pointerId, KeyMapTouchscreen.MOVE, x, y)
            }
            PointerAction.POINTER_ACTION_UP, PointerAction.POINTER_ACTION_CANCEL -> {
                if (contact == null) return false
                keyMapContacts.remove(pointerId)
                val action = if (event.action == PointerAction.POINTER_ACTION_UP) {
                    KeyMapTouchscreen.UP
                } else {
                    KeyMapTouchscreen.CANCEL
                }
                sendKeyMap(pointerId, action, x, y)
            }
            // A key map touch never hovers or scrolls.
            else -> return contact != null
        }
        return true
    }

    /** Sends one contact to the key map's touchscreen; false when it did not take it. */
    private fun sendKeyMap(pointerId: Int, action: Int, x: Float, y: Float): Boolean {
        val device = keyMap ?: return false
        val taken = try {
            device.touch(pointerId, action, x, y)
        } catch (e: Exception) {
            if (!keyMapFailing) log.warn("the key map's touchscreen refused a touch; the key map touches as fingers", e)
            keyMapFailing = true
            return false
        }
        if (!taken && !keyMapFailing) log.warn("the key map's touchscreen refused a touch; the key map touches as fingers")
        keyMapFailing = !taken
        return taken
    }

    /** A motion of the mouse at ([x], [y]) on the display. */
    private fun mouseMotion(
        action: Int,
        buttons: Int,
        x: Float,
        y: Float,
        pressure: Float = 0f,
        actionButton: Int = 0,
        vscroll: Float = 0f,
        hscroll: Float = 0f,
    ) = InjectedMotion(
        action = action,
        source = InputDevice.SOURCE_MOUSE,
        // The wheel comes from the guest's mouse; the rest is the injected stream's.
        deviceId = if (action == MotionEvent.ACTION_SCROLL) injector.wheelDevice() ?: MOUSE_DEVICE else MOUSE_DEVICE,
        downTime = if (mouse.down) mouse.downTime else injector.now(),
        buttonState = buttons,
        actionButton = actionButton,
        pointers = listOf(InjectedPointer(0, MotionEvent.TOOL_TYPE_MOUSE, x, y, pressure)),
        vscroll = vscroll,
        hscroll = hscroll,
        flags = if (action == MotionEvent.ACTION_CANCEL) FLAG_CANCELED else 0,
    )

    /** Ends the mouse's hover, where it last was, whichever window that was in. */
    private fun endMouseHover() {
        if (!mouse.hovering) return
        mouse.hovering = false
        inject(mouseMotion(MotionEvent.ACTION_HOVER_EXIT, 0, mouse.x, mouse.y))
    }

    /** Calls off a press of the mouse still open, where the mouse last was. */
    private fun cancelMousePress() {
        if (!mouse.down) return
        inject(mouseMotion(MotionEvent.ACTION_CANCEL, 0, mouse.x, mouse.y))
        mouse.down = false
        mouse.buttons = 0
    }

    private fun mouse(event: PointerEvent, x: Float, y: Float) {
        val taskId = event.taskId
        val pressure = event.pressure.coerceIn(0f, 1f)
        fun motion(action: Int, buttons: Int, actionButton: Int = 0, vscroll: Float = 0f, hscroll: Float = 0f) =
            mouseMotion(action, buttons, x, y, pressure, actionButton, vscroll, hscroll)
        fun send(action: Int, buttons: Int, actionButton: Int = 0, vscroll: Float = 0f, hscroll: Float = 0f) {
            inject(motion(action, buttons, actionButton, vscroll, hscroll))
        }
        val wanted = event.buttons and MOUSE_BUTTONS
        val held = navigationHeld[taskId] ?: 0
        val navigation = when (event.action) {
            PointerAction.POINTER_ACTION_UP, PointerAction.POINTER_ACTION_CANCEL -> 0
            PointerAction.POINTER_ACTION_SCROLL -> held
            else -> event.buttons and NAVIGATION_BUTTONS
        }
        for ((button, keyCode) in NAVIGATION_KEYS) {
            val before = held and button != 0
            val now = navigation and button != 0
            if (before != now) onNavigationKey(taskId, keyCode, now)
        }
        if (navigation == 0) navigationHeld.remove(taskId) else navigationHeld[taskId] = navigation
        // Whether the mouse's hover or press is in this event's window.
        val here = mouse.taskId == taskId
        fun begin() {
            // The mouse presses in one window at a time: a press still open in another window
            // lost its release, and a hover anywhere ends before the press. The fingers and the
            // pen are the same stream to the framework, so a touch of theirs is called off.
            cancelMousePress()
            endMouseHover()
            endPenHover()
            touch?.let { gesture ->
                sendTouch(gesture, MotionEvent.ACTION_CANCEL, 0)
                touch = null
            }
            mouse.finger = null
            mouse.taskId = taskId
            mouse.x = x
            mouse.y = y
            mouse.down = true
            mouse.downTime = injector.now()
            mouse.buttons = wanted
            injectRecovering(
                motion(MotionEvent.ACTION_DOWN, wanted),
                Owner.MOUSE,
                "the framework would not start a mouse press; ending the hover and the press it may still " +
                    "hold for the mouse and pressing again",
                listOf(
                    mouseMotion(MotionEvent.ACTION_HOVER_EXIT, 0, x, y),
                    mouseMotion(MotionEvent.ACTION_CANCEL, 0, x, y),
                ),
            )
            pressButtons(0, wanted) { button, state -> send(MotionEvent.ACTION_BUTTON_PRESS, state, button) }
        }
        fun end() {
            mouse.x = x
            mouse.y = y
            releaseButtons(mouse.buttons, 0) { button, state -> send(MotionEvent.ACTION_BUTTON_RELEASE, state, button) }
            send(MotionEvent.ACTION_UP, 0)
            mouse.down = false
            mouse.buttons = 0
        }
        // The press that begins with the primary button, as a finger: its down, moves and lift.
        fun finger(action: PointerAction) {
            val touchOf = event.toBuilder()
                .setAction(action)
                .setPointerId(MOUSE_FINGER)
                .setPressure(1f)
                .setButtons(0)
                .setTiltX(0f)
                .setTiltY(0f)
                .build()
            contact(touchOf, x, y, InputDevice.SOURCE_TOUCHSCREEN, TOUCH_DEVICE, MotionEvent.TOOL_TYPE_FINGER)
        }
        fun fingerDown() {
            // A finger left down in another window lost its release: it is called off first.
            mouse.finger?.let { finger(PointerAction.POINTER_ACTION_CANCEL) }
            mouse.finger = taskId
            mouse.spent = false
            // The touch ends the mouse's hover where it last was, then goes down here.
            finger(PointerAction.POINTER_ACTION_DOWN)
            mouse.taskId = taskId
            mouse.x = x
            mouse.y = y
        }
        fun fingerEnd(action: PointerAction) {
            finger(action)
            mouse.finger = null
        }
        val fingerTask = mouse.finger
        if (fingerTask != null) {
            when (event.action) {
                PointerAction.POINTER_ACTION_MOVE -> {
                    if (fingerTask != taskId) return
                    mouse.x = x
                    mouse.y = y
                    if (wanted and MotionEvent.BUTTON_PRIMARY != 0) {
                        finger(PointerAction.POINTER_ACTION_MOVE)
                    } else {
                        // The primary button went up first: the touch lifts, and what is
                        // still held is let go before the mouse presses again.
                        fingerEnd(PointerAction.POINTER_ACTION_UP)
                        mouse.spent = wanted != 0
                    }
                    return
                }
                PointerAction.POINTER_ACTION_UP -> {
                    if (fingerTask == taskId) fingerEnd(PointerAction.POINTER_ACTION_UP)
                    return
                }
                PointerAction.POINTER_ACTION_CANCEL -> {
                    if (fingerTask == taskId) fingerEnd(PointerAction.POINTER_ACTION_CANCEL)
                    return
                }
                PointerAction.POINTER_ACTION_DOWN -> {
                    if (fingerTask == taskId || wanted == 0) return
                    // A press in another window: the one here lost its release.
                    fingerEnd(PointerAction.POINTER_ACTION_CANCEL)
                }
                PointerAction.POINTER_ACTION_HOVER_MOVE -> {
                    // A hover of the window it presses in is late; one elsewhere means the
                    // press lost its release.
                    if (fingerTask == taskId) return
                    fingerEnd(PointerAction.POINTER_ACTION_CANCEL)
                }
                // A hover exit while it presses is late; a scroll goes on as the mouse's.
                PointerAction.POINTER_ACTION_HOVER_EXIT -> return
                else -> Unit
            }
        }
        if (mouse.spent) {
            if (event.action == PointerAction.POINTER_ACTION_MOVE) {
                // The buttons held after the touch lifted change; the last going up ends it.
                if (wanted == 0) mouse.spent = false
                return
            }
            if (event.action != PointerAction.POINTER_ACTION_SCROLL) mouse.spent = false
        }
        when (event.action) {
            PointerAction.POINTER_ACTION_HOVER_MOVE -> {
                if (mouse.down) {
                    if (here) return
                    // A press in another window whose release was lost: the mouse is here now.
                    cancelMousePress()
                }
                // The framework takes no hover while a finger or the pen touches: the mouse
                // hovers again once the touch ends.
                if (touch != null) return
                // The host's HOVER_EXIT for the window the mouse left may be lost or late. The
                // pen's hover is the same stream's, and ends too.
                if (!here) endMouseHover()
                endPenHover()
                mouse.taskId = taskId
                mouse.x = x
                mouse.y = y
                if (!mouse.hovering) {
                    mouse.hovering = true
                    injectRecovering(
                        motion(MotionEvent.ACTION_HOVER_ENTER, 0),
                        Owner.MOUSE,
                        "the framework would not start a mouse hover; ending the hover it may still hold for " +
                            "the mouse and hovering again",
                        listOf(mouseMotion(MotionEvent.ACTION_HOVER_EXIT, 0, x, y)),
                    )
                }
                send(MotionEvent.ACTION_HOVER_MOVE, 0)
            }
            // A HOVER_EXIT for a window the mouse has already left is late, and ends nothing.
            PointerAction.POINTER_ACTION_HOVER_EXIT -> if (here && !mouse.down && mouse.hovering) {
                mouse.x = x
                mouse.y = y
                endMouseHover()
            }
            PointerAction.POINTER_ACTION_DOWN -> {
                // Back or forward alone is a key, and presses nothing under the pointer.
                if (wanted == 0 || (mouse.down && here)) return
                if (wanted and MotionEvent.BUTTON_PRIMARY != 0) fingerDown() else begin()
            }
            PointerAction.POINTER_ACTION_MOVE -> {
                // The host's press began with back or forward: the pointer's own press starts
                // with the first other button, and ends when the last of them is let go.
                if (!mouse.down || !here) {
                    if (wanted and MotionEvent.BUTTON_PRIMARY != 0) {
                        fingerDown()
                    } else if (wanted != 0) {
                        begin()
                    }
                    return
                }
                mouse.x = x
                mouse.y = y
                if (wanted == 0) {
                    end()
                    return
                }
                val before = mouse.buttons
                if (before == wanted) {
                    send(MotionEvent.ACTION_MOVE, before)
                    return
                }
                mouse.buttons = wanted
                pressButtons(before, wanted) { button, state -> send(MotionEvent.ACTION_BUTTON_PRESS, state, button) }
                releaseButtons(before, wanted) { button, state -> send(MotionEvent.ACTION_BUTTON_RELEASE, state, button) }
            }
            PointerAction.POINTER_ACTION_UP -> {
                if (!mouse.down || !here) return
                end()
            }
            PointerAction.POINTER_ACTION_CANCEL -> {
                if (!mouse.down || !here) return
                send(MotionEvent.ACTION_CANCEL, 0)
                mouse.down = false
                mouse.buttons = 0
            }
            PointerAction.POINTER_ACTION_SCROLL -> {
                val buttons = if (mouse.down && here) mouse.buttons else 0
                send(MotionEvent.ACTION_SCROLL, buttons, vscroll = event.scrollY, hscroll = event.scrollX)
            }
            else -> log.warn("dropped pointer input with an action the agent does not know (${event.actionValue})")
        }
    }

    /** Calls [press] for each button in [after] and not in [before], with the buttons held after it. */
    private inline fun pressButtons(before: Int, after: Int, press: (Int, Int) -> Unit) {
        var held = before
        for (button in BUTTONS) {
            if (after and button != 0 && before and button == 0) {
                held = held or button
                press(button, held)
            }
        }
    }

    /** Calls [release] for each button in [before] and not in [after], with the buttons held after it. */
    private inline fun releaseButtons(before: Int, after: Int, release: (Int, Int) -> Unit) {
        var held = before
        for (button in BUTTONS) {
            if (before and button != 0 && after and button == 0) {
                held = held and button.inv()
                release(button, held)
            }
        }
    }

    private fun touchMotion(gesture: Touch, action: Int, buttons: Int) = InjectedMotion(
        action = action,
        source = gesture.source,
        deviceId = gesture.deviceId,
        downTime = gesture.downTime,
        buttonState = buttons,
        actionButton = 0,
        pointers = gesture.ordered(),
        flags = if (action == MotionEvent.ACTION_CANCEL) FLAG_CANCELED else 0,
    )

    private fun sendTouch(gesture: Touch, action: Int, buttons: Int) {
        inject(touchMotion(gesture, action, buttons))
    }

    /** Ends the pen's hover, where it last hovered, whichever window that was over. */
    private fun endPenHover() {
        val hover = penHover ?: return
        penHover = null
        inject(
            InjectedMotion(
                action = MotionEvent.ACTION_HOVER_EXIT,
                source = hover.source,
                deviceId = PEN_DEVICE,
                downTime = injector.now(),
                buttonState = hover.buttons,
                actionButton = 0,
                pointers = listOf(hover.pointer),
            ),
        )
    }

    private fun contact(event: PointerEvent, x: Float, y: Float, source: Int, deviceId: Int, toolType: Int) {
        val taskId = event.taskId
        val pressure = event.pressure.coerceIn(0f, 1f)
        val buttons = event.buttons and STYLUS_BUTTONS
        val gesture = touch
        val (tilt, orientation) =
            if (source == InputDevice.SOURCE_STYLUS) penTilt(event.tiltX, event.tiltY) else 0f to 0f
        fun pointer(id: Int, pressure: Float) = InjectedPointer(id, toolType, x, y, pressure, tilt, orientation)
        fun hoverMotion(action: Int) = InjectedMotion(
            action = action,
            source = source,
            deviceId = deviceId,
            downTime = injector.now(),
            buttonState = buttons,
            actionButton = 0,
            pointers = listOf(pointer(0, 0f)),
        )
        val pen = deviceId == PEN_DEVICE
        // The touch this event belongs to, and the contact it moves or lifts at its new place;
        // null when the pointer is not down.
        val held = gesture?.takeIf { it.source == source }?.let { current ->
            current.pointers[event.pointerId]?.let { contact ->
                current to Contact(contact.taskId, pointer(contact.pointer.id, pressure))
            }
        }
        when (event.action) {
            PointerAction.POINTER_ACTION_DOWN -> {
                if (gesture == null) {
                    // The pen touches down from its hover, wherever it hovered. A finger is the
                    // same stream to the framework, which takes no touch while anything hovers:
                    // the pen's and the mouse's hovers end first, and hover again later.
                    endPenHover()
                    endMouseHover()
                    if (mouse.down) cancelMousePress()
                    val started = Touch(source, deviceId, injector.now())
                    started.pointers[event.pointerId] = Contact(taskId, pointer(0, pressure))
                    touch = started
                    val clear = listOfNotNull(
                        if (pen) hoverMotion(MotionEvent.ACTION_HOVER_EXIT) else null,
                        touchMotion(started, MotionEvent.ACTION_CANCEL, buttons),
                    )
                    injectRecovering(
                        touchMotion(started, MotionEvent.ACTION_DOWN, buttons),
                        Owner.TOUCH,
                        if (pen) {
                            "the framework would not start a pen touch; ending the hover and the touch it may " +
                                "still hold for the pen and touching again"
                        } else {
                            "the framework would not start a touch; calling off the touch it may still hold " +
                                "and touching again"
                        },
                        clear,
                    )
                } else {
                    // One touch comes from one device; a pen while fingers are down waits.
                    if (gesture.source != source || event.pointerId in gesture.pointers) return
                    if (gesture.pointers.size >= MAX_POINTERS) return
                    gesture.pointers[event.pointerId] =
                        Contact(taskId, pointer(gesture.freeId(), pressure))
                    sendTouch(gesture, pointerAction(MotionEvent.ACTION_POINTER_DOWN, gesture, event.pointerId), buttons)
                }
            }
            PointerAction.POINTER_ACTION_MOVE -> {
                val (current, contact) = held ?: return
                current.pointers[event.pointerId] = contact
                sendTouch(current, MotionEvent.ACTION_MOVE, buttons)
            }
            PointerAction.POINTER_ACTION_UP -> {
                val (current, contact) = held ?: return
                current.pointers[event.pointerId] = contact
                if (current.pointers.size == 1) {
                    sendTouch(current, MotionEvent.ACTION_UP, buttons)
                    touch = null
                } else {
                    sendTouch(current, pointerAction(MotionEvent.ACTION_POINTER_UP, current, event.pointerId), buttons)
                    current.pointers.remove(event.pointerId)
                }
            }
            PointerAction.POINTER_ACTION_CANCEL -> {
                val (current, _) = held ?: return
                sendTouch(current, MotionEvent.ACTION_CANCEL, buttons)
                touch = null
            }
            PointerAction.POINTER_ACTION_HOVER_MOVE -> {
                if (gesture != null || !pen) return
                // The pen hovers over one window at a time; the host's HOVER_EXIT for the
                // window it left may be lost or late.
                if (penHover?.taskId != taskId) endPenHover()
                // The mouse is the same stream to the framework: its press keeps the pen out,
                // and its hover ends for the pen's.
                if (mouse.down) return
                endMouseHover()
                if (penHover == null) {
                    injectRecovering(
                        hoverMotion(MotionEvent.ACTION_HOVER_ENTER),
                        Owner.PEN,
                        "the framework would not start a pen hover; ending the hover it may still hold for " +
                            "the pen and hovering again",
                        listOf(hoverMotion(MotionEvent.ACTION_HOVER_EXIT)),
                    )
                }
                penHover = PenHover(taskId, source, buttons, pointer(0, 0f))
                inject(hoverMotion(MotionEvent.ACTION_HOVER_MOVE))
            }
            // A HOVER_EXIT for a window the pen has already left is late, and ends nothing.
            PointerAction.POINTER_ACTION_HOVER_EXIT -> if (pen && penHover?.taskId == taskId) {
                penHover = PenHover(taskId, source, buttons, pointer(0, 0f))
                endPenHover()
            }
            // A finger scrolls by moving; only a mouse's wheel is a scroll.
            PointerAction.POINTER_ACTION_SCROLL -> Unit
            else -> log.warn("dropped pointer input with an action the agent does not know (${event.actionValue})")
        }
    }

    /** [action] for the host's pointer [pointerId], with that pointer's index in the event. */
    private fun pointerAction(action: Int, touch: Touch, pointerId: Int): Int {
        val id = touch.pointers.getValue(pointerId).pointer.id
        val index = touch.ordered().indexOfFirst { it.id == id }
        return action or (index shl MotionEvent.ACTION_POINTER_INDEX_SHIFT)
    }

    /** Sends [motion]; false when the framework refused it. */
    private fun inject(motion: InjectedMotion): Boolean {
        val injected = try {
            injector.inject(motion)
        } catch (e: RuntimeException) {
            if (!failing) log.warn("the framework refused pointer input", e)
            failing = true
            refused(motion)
            return false
        }
        if (!injected) {
            if (!failing) log.warn("the framework refused pointer input")
            failing = true
            refused(motion)
        } else {
            failing = false
            took(motion)
        }
        return injected
    }

    /** Notes what the framework holds for the injected stream once it took [motion]. */
    private fun took(motion: InjectedMotion) {
        when (motion.action and MotionEvent.ACTION_MASK) {
            MotionEvent.ACTION_DOWN -> {
                heldDown = motion
                heldHover = null
            }
            MotionEvent.ACTION_POINTER_DOWN, MotionEvent.ACTION_MOVE -> heldDown = motion
            MotionEvent.ACTION_POINTER_UP -> {
                val index = (motion.action and MotionEvent.ACTION_POINTER_INDEX_MASK) shr
                    MotionEvent.ACTION_POINTER_INDEX_SHIFT
                heldDown = motion.copy(pointers = motion.pointers.filterIndexed { at, _ -> at != index })
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> heldDown = null
            MotionEvent.ACTION_HOVER_ENTER, MotionEvent.ACTION_HOVER_MOVE -> heldHover = motion
            MotionEvent.ACTION_HOVER_EXIT -> heldHover = null
        }
    }

    /**
     * The framework refused [motion]. A hover it refused has not begun to the framework, so
     * the next move starts it again and recovers then; a press it refused waits for the next.
     */
    private fun refused(motion: InjectedMotion) {
        if (motion.action and MotionEvent.ACTION_MASK != MotionEvent.ACTION_HOVER_MOVE) return
        if (motion.source == InputDevice.SOURCE_MOUSE) {
            mouse.hovering = false
        } else {
            penHover = null
        }
    }

    /** Whose hover or press [injectRecovering] starts: what of the agent's view it keeps. */
    private enum class Owner { MOUSE, TOUCH, PEN }

    /**
     * Sends [motion], which starts a hover or a press of [owner]. When the framework refuses
     * it, what the framework holds for the injected stream is ended and [motion] goes once
     * more, so the stream never stays stuck. What is ended, in turn, until [motion] is taken:
     *
     * 1. exactly what the framework took from this class: the pointers down and the hover;
     * 2. what it may hold from before the agent started: [clear];
     * 3. the pointer IDs this class gives out, lowest first, which is what a touch the agent
     *    left before it started holds, since each finger takes the lowest ID free.
     *
     * [what] says so, once for each kind.
     */
    private fun injectRecovering(motion: InjectedMotion, owner: Owner, what: String, clear: List<InjectedMotion>) {
        if (inject(motion)) return
        if (recoveries.add(what)) log.warn(what)
        val down = heldDown
        val hover = heldHover
        if (down != null || hover != null) {
            down?.let { held ->
                quietly(held.copy(action = MotionEvent.ACTION_CANCEL, actionButton = 0, flags = FLAG_CANCELED))
            }
            hover?.let { held -> quietly(held.copy(action = MotionEvent.ACTION_HOVER_EXIT, actionButton = 0)) }
            forgetOthers(owner)
            if (inject(motion)) return
        }
        // Each of these is refused when the framework holds nothing for it, which is fine.
        for (ending in clear) quietly(ending)
        if (inject(motion)) return
        // A touch left from before: the fingers took the lowest IDs, so the first of these
        // that the framework takes is the one it holds.
        val at = motion.pointers.first()
        for (count in 1..MAX_POINTERS) {
            val cancel = InjectedMotion(
                action = MotionEvent.ACTION_CANCEL,
                source = InputDevice.SOURCE_TOUCHSCREEN,
                deviceId = TOUCH_DEVICE,
                downTime = injector.now(),
                buttonState = 0,
                actionButton = 0,
                pointers = (0 until count).map { id -> InjectedPointer(id, MotionEvent.TOOL_TYPE_FINGER, at.x, at.y, 0f) },
                flags = FLAG_CANCELED,
            )
            if (quietly(cancel)) break
        }
        forgetOthers(owner)
        inject(motion)
    }

    /** Sends [motion], which the framework may well refuse, without saying so; true when taken. */
    private fun quietly(motion: InjectedMotion): Boolean = try {
        injector.inject(motion).also { taken -> if (taken) took(motion) }
    } catch (e: RuntimeException) {
        // Nothing to end, or nothing the framework takes now; the retry says which.
        false
    }

    /**
     * The framework holds nothing now for the stream but what [owner] starts: the agent's
     * view of the others' hovers and presses goes too, so none of them is ended twice.
     */
    private fun forgetOthers(owner: Owner) {
        if (owner != Owner.MOUSE) {
            mouse.down = false
            mouse.buttons = 0
            mouse.hovering = false
        }
        if (owner != Owner.TOUCH) {
            touch = null
            mouse.finger = null
        }
        if (owner != Owner.PEN) penHover = null
    }

    companion object {
        // The streams of events each kind of pointer makes, told apart from each other and
        // from the guest's own devices, which have small IDs.
        const val MOUSE_DEVICE = 0x44534101
        const val TOUCH_DEVICE = 0x44534102
        const val PEN_DEVICE = 0x44534103

        /**
         * The host's pointer IDs of the key map's touches: the key map gives its controls
         * IDs from 0x4b4d0000 up, far above any finger's.
         */
        const val KEY_MAP_POINTERS = 0x4b4d0000

        /**
         * The host's pointer ID this class gives the finger a press of the mouse's primary
         * button is: far from any finger's and from the key map's.
         */
        const val MOUSE_FINGER = 0x4d530000

        /** Whether the host's pointer [pointerId] is a touch of the key map. */
        fun isKeyMapPointer(pointerId: Int): Boolean = pointerId ushr 16 == KEY_MAP_POINTERS ushr 16

        /** MotionEvent.FLAG_CANCELED, which marks an ACTION_CANCEL as one. */
        const val FLAG_CANCELED = 0x20

        /** The most pointers one MotionEvent carries (the framework's MAX_POINTERS). */
        const val MAX_POINTERS = 16

        // The host's button bits are the framework's MotionEvent.BUTTON_* values.
        private val BUTTONS = intArrayOf(
            MotionEvent.BUTTON_PRIMARY,
            MotionEvent.BUTTON_SECONDARY,
            MotionEvent.BUTTON_TERTIARY,
        )
        private const val MOUSE_BUTTONS = MotionEvent.BUTTON_PRIMARY or MotionEvent.BUTTON_SECONDARY or
            MotionEvent.BUTTON_TERTIARY
        private const val NAVIGATION_BUTTONS = MotionEvent.BUTTON_BACK or MotionEvent.BUTTON_FORWARD

        /** The key each of a mouse's navigation buttons is. */
        private val NAVIGATION_KEYS = listOf(
            MotionEvent.BUTTON_BACK to android.view.KeyEvent.KEYCODE_BACK,
            MotionEvent.BUTTON_FORWARD to android.view.KeyEvent.KEYCODE_FORWARD,
        )
        private const val STYLUS_BUTTONS = MotionEvent.BUTTON_STYLUS_PRIMARY or MotionEvent.BUTTON_STYLUS_SECONDARY
    }
}
