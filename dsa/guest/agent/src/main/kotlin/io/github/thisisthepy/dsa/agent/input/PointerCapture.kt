package io.github.thisisthepy.dsa.agent.input

import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.control.v1.CapturedPointer
import io.github.thisisthepy.dsa.control.v1.Envelope

/**
 * The framework's pointer capture, as the agent hears of it and asks of it.
 *
 * The framework's input manager tells the agent each time a window gains or loses pointer capture
 * (View.requestPointerCapture), with the window's input token and the uid of its app; the agent
 * gives the token back to end a capture the host lets go of.
 */
interface PointerCaptureWindows {
    /**
     * Calls [listener] each time a window gains or loses capture, on any thread, from now on.
     * False when the agent cannot hear of it.
     */
    fun watch(listener: CaptureListener): Boolean

    /**
     * Ends the capture of the window [token] names, as its app would by asking for
     * POINTER_CAPTURE_MODE_UNCAPTURED, so the app is told (View.onPointerCaptureChange). False
     * when the framework could not be asked.
     */
    fun release(token: Any): Boolean

    /** The uid an installed package's app runs as; null when it is not installed. */
    fun uidOf(packageName: String): Int?

    companion object {
        /** Hears of no capture, so no task ever holds one. */
        val NONE = object : PointerCaptureWindows {
            override fun watch(listener: CaptureListener) = false

            override fun release(token: Any) = false

            override fun uidOf(packageName: String): Int? = null
        }
    }
}

/** A window, named by its input token, gained ([captured]) or lost pointer capture. */
fun interface CaptureListener {
    fun changed(token: Any, captured: Boolean, uid: Int)
}

/**
 * Pointer capture of the guest's tasks, between the framework and the host.
 *
 * - The framework says a window gained capture ([changed]). Android grants it only to the focused
 *   window, so it is in the focused task, whose app runs as the uid that asked. The agent's word
 *   of the focus can trail the framework's by a moment, so when the task it takes as focused is
 *   another app's, the task of the asking app is the one, when the host was told of exactly one.
 *   The agent notes the window and the task, and tells the host PointerCapture with `captured`
 *   set. The host then hides its pointer over the task's
 *   window, keeps it there, and sends the mouse's own motion as CapturedPointer.
 * - The framework says the window lost capture: the app let go, or the guest's focus moved, which
 *   ends it in Android. The agent tells the host PointerCapture with `captured` clear and forgets
 *   the window.
 * - The host lets go ([hostReleased]): its window lost the focus, was minimized or closed. The
 *   agent ends the window's capture as Android does when a window loses the focus, so the app is
 *   told; the framework then says the window lost it, as above.
 * - The host's CapturedPointer ([handle]) is injected as the framework's input reader reports a
 *   captured mouse (CursorInputMapper in its relative mode): SOURCE_MOUSE_RELATIVE, with the
 *   motion in AXIS_RELATIVE_X and AXIS_RELATIVE_Y and in the pointer's x and y, no acceleration.
 *   A move is ACTION_MOVE, with or without a button; then each button released is
 *   ACTION_BUTTON_RELEASE, the first of the primary, secondary and middle buttons to go down is
 *   ACTION_DOWN and the last to go up ACTION_UP, each button pressed is ACTION_BUTTON_PRESS, and
 *   the wheel is ACTION_SCROLL with AXIS_VSCROLL and AXIS_HSCROLL. Each names the guest's mouse
 *   ([InputInjector.mouseDevice]) as its device, as a real mouse's captured events name it, so the
 *   app's MotionEvent.getDevice() is that mouse, which the reader lists with
 *   SOURCE_MOUSE_RELATIVE and the relative axes while capture is held. The back and forward buttons
 *   are also Back and Forward keys, as the reader makes them. The framework hands these events
 *   to the capturing view's onCapturedPointerEvent. A CapturedPointer for a task that does not
 *   hold capture is dropped.
 *
 * [changed] and [hostReleased] are called on the agent's thread, which reads the focused task;
 * [handle] on the input thread. What the two share is kept under one lock.
 */
class PointerCapture(
    private val injector: InputInjector,
    private val windows: PointerCaptureWindows,
    /** The task that has the guest's input focus; null when none. Read on the agent's thread. */
    private val focusedTask: () -> Int?,
    /** The tasks the host was told about. Read on the agent's thread. */
    private val tasks: () -> Collection<Int> = { emptyList() },
    /** The package of a task the host was told about. Read on the agent's thread. */
    private val packageOf: (Int) -> String? = { null },
    private val send: (ByteArray) -> Unit,
    private val log: Log,
    /**
     * A captured mouse's back or forward button went down or up in task `taskId`: the key code
     * (KEYCODE_BACK or KEYCODE_FORWARD) and whether it is down. Called on the input thread.
     */
    private val onNavigationKey: (taskId: Int, keyCode: Int, down: Boolean) -> Unit = { _, _, _ -> },
) {
    /** The window that holds capture, its task and its app's uid. */
    private class Held(val token: Any, val taskId: Int, val uid: Int)

    private val lock = Any()

    /** Guarded by [lock]. */
    private var held: Held? = null

    /**
     * How many captures began, guarded by [lock]: the input thread starts its buttons afresh
     * with each.
     */
    private var generation = 0

    // The input thread's own: the captured mouse's buttons as last injected, and since when the
    // primary, secondary or middle button has been down.
    private var injectedGeneration = -1
    private var buttons = 0
    private var downTime = 0L

    /** The task that holds capture; null when none. */
    fun captureTask(): Int? = synchronized(lock) { held?.taskId }

    /** Starts hearing of captures; each is handed to [post], for the agent's thread. */
    fun start(post: (() -> Unit) -> Unit) {
        val listening = try {
            windows.watch { token, captured, uid -> post { changed(token, captured, uid) } }
        } catch (e: Exception) {
            log.warn("could not follow pointer capture; a game's view cannot turn with the mouse", e)
            false
        }
        if (!listening) log.info("the framework does not report pointer capture; it stays with Android")
    }

    /** The framework says the window [token] gained or lost capture. Called on the agent's thread. */
    fun changed(token: Any, captured: Boolean, uid: Int) {
        if (captured) {
            val taskId = taskOf(uid)
            if (taskId == null) {
                log.info("a window of uid $uid took pointer capture in no task the host shows")
                return
            }
            val before = synchronized(lock) {
                val before = held
                if (before != null && before.token == token && before.taskId == taskId) return
                held = Held(token, taskId, uid)
                generation++
                before
            }
            if (before != null && before.taskId != taskId) tell(before.taskId, false)
            log.info("task $taskId took pointer capture")
            tell(taskId, true)
        } else {
            val lost = synchronized(lock) {
                val lost = held?.takeIf { it.token == token } ?: return
                held = null
                generation++
                lost
            }
            log.info("task ${lost.taskId} let pointer capture go")
            tell(lost.taskId, false)
        }
    }

    /**
     * The task of the window that took capture, whose app runs as [uid]: the focused task, or,
     * when that is another app's or there is none, the one task of the app the host was told
     * about; null when there is no such one task.
     */
    private fun taskOf(uid: Int): Int? {
        val focused = focusedTask()
        val uidOf = { taskId: Int -> packageOf(taskId)?.let(windows::uidOf) }
        if (focused != null && uidOf(focused).let { it == null || it == uid }) return focused
        // Never another app's task: a capture no one task can be named for locks no window.
        return tasks().filter { uidOf(it) == uid }.singleOrNull()
    }

    /**
     * The host let the capture of [taskId] go. The window's capture is ended; the framework then
     * says so ([changed]). Called on the agent's thread.
     */
    fun hostReleased(taskId: Int) {
        val window = synchronized(lock) { held?.takeIf { it.taskId == taskId } } ?: return
        val asked = try {
            windows.release(window.token)
        } catch (e: Exception) {
            log.warn("could not end the pointer capture of task $taskId", e)
            false
        }
        if (asked) return
        // The framework will not say the capture ended, so the host is told here that the task
        // holds none, and a later capture starts afresh.
        synchronized(lock) {
            if (held === window) {
                held = null
                generation++
            }
        }
        tell(taskId, false)
    }

    /** Tells the host again which task holds capture, after it connected again. */
    fun resend() {
        val taskId = captureTask() ?: return
        tell(taskId, true)
    }

    /** Injects the host's captured mouse. Called on the input thread. */
    fun handle(event: CapturedPointer) {
        val generationNow = synchronized(lock) {
            if (held?.taskId != event.taskId) return
            generation
        }
        if (generationNow != injectedGeneration) {
            injectedGeneration = generationNow
            buttons = 0
            downTime = 0L
        }
        val taskId = event.taskId
        val now = injector.now()
        val last = buttons
        val current = event.buttons and KNOWN_BUTTONS
        buttons = current
        val wasDown = last and DOWN_BUTTONS != 0
        val down = current and DOWN_BUTTONS != 0
        if (!wasDown && down) downTime = now
        val downChanged = wasDown != down
        val released = last and current.inv()
        val pressed = current and last.inv()
        val dx = finite(event.dx)
        val dy = finite(event.dy)
        val vscroll = finite(event.scrollY)
        val hscroll = finite(event.scrollX)
        val moved = dx != 0f || dy != 0f
        val scrolled = vscroll != 0f || hscroll != 0f

        if (moved || scrolled) {
            inject(MotionEvent.ACTION_MOVE, 0, last, dx, dy, if (wasDown) 1f else 0f, relative = true)
        }
        navigationKeys(taskId, pressed, down = true)
        if (downChanged || scrolled || released != 0 || pressed != 0) {
            val pressure = if (down) 1f else 0f
            var state = last
            for (bit in bits(released)) {
                state = state and bit.inv()
                inject(MotionEvent.ACTION_BUTTON_RELEASE, bit, state, 0f, 0f, pressure)
            }
            if (downChanged) {
                inject(if (down) MotionEvent.ACTION_DOWN else MotionEvent.ACTION_UP, 0, current, 0f, 0f, pressure)
            }
            for (bit in bits(pressed)) {
                state = state or bit
                inject(MotionEvent.ACTION_BUTTON_PRESS, bit, state, 0f, 0f, pressure)
            }
            if (scrolled) {
                inject(MotionEvent.ACTION_SCROLL, 0, current, 0f, 0f, pressure, vscroll = vscroll, hscroll = hscroll)
            }
        }
        navigationKeys(taskId, released, down = false)
    }

    private fun inject(
        action: Int,
        actionButton: Int,
        buttonState: Int,
        x: Float,
        y: Float,
        pressure: Float,
        relative: Boolean = false,
        vscroll: Float = 0f,
        hscroll: Float = 0f,
    ) {
        val motion = InjectedMotion(
            action = action,
            source = InputDevice.SOURCE_MOUSE_RELATIVE,
            deviceId = injector.mouseDevice() ?: PointerInput.MOUSE_DEVICE,
            downTime = downTime,
            buttonState = buttonState,
            actionButton = actionButton,
            pointers = listOf(InjectedPointer(0, MotionEvent.TOOL_TYPE_MOUSE, x, y, pressure)),
            vscroll = vscroll,
            hscroll = hscroll,
            relativeX = if (relative) x else 0f,
            relativeY = if (relative) y else 0f,
        )
        if (!injector.inject(motion)) log.warn("the framework refused a captured mouse event (action $action)")
    }

    /** The Back and Forward keys of the back and forward buttons among [changedButtons]. */
    private fun navigationKeys(taskId: Int, changedButtons: Int, down: Boolean) {
        if (changedButtons and MotionEvent.BUTTON_BACK != 0) onNavigationKey(taskId, KeyEvent.KEYCODE_BACK, down)
        if (changedButtons and MotionEvent.BUTTON_FORWARD != 0) onNavigationKey(taskId, KeyEvent.KEYCODE_FORWARD, down)
    }

    private fun tell(taskId: Int, captured: Boolean) {
        send(
            Envelope.newBuilder()
                .setPointerCapture(
                    io.github.thisisthepy.dsa.control.v1.PointerCapture.newBuilder()
                        .setTaskId(taskId)
                        .setCaptured(captured),
                )
                .build()
                .toByteArray(),
        )
    }

    private companion object {
        /** The buttons whose first press is ACTION_DOWN and whose last release is ACTION_UP. */
        const val DOWN_BUTTONS = MotionEvent.BUTTON_PRIMARY or MotionEvent.BUTTON_SECONDARY or
            MotionEvent.BUTTON_TERTIARY

        /** Every button the host sends a captured mouse with, as the guest's own bits. */
        const val KNOWN_BUTTONS = DOWN_BUTTONS or MotionEvent.BUTTON_BACK or MotionEvent.BUTTON_FORWARD

        /** The set bits of [mask], lowest first, as the input reader takes them. */
        fun bits(mask: Int): List<Int> = (0 until Int.SIZE_BITS).map { 1 shl it }.filter { mask and it != 0 }

        fun finite(value: Float): Float = if (value.isFinite()) value else 0f
    }
}
