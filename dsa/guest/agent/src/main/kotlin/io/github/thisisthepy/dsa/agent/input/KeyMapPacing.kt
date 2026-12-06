package io.github.thisisthepy.dsa.agent.input

import io.github.thisisthepy.dsa.control.v1.PointerAction
import io.github.thisisthepy.dsa.control.v1.PointerEvent

/** The display's frames, as the thread that asks sees them. */
fun interface FrameSource {
    /**
     * Calls [onFrame] once, on the caller's thread, at the display's next frame, with the time
     * of that frame's vsync on [System.nanoTime]'s clock. Each call asks for one frame.
     */
    fun next(onFrame: (frameTimeNanos: Long) -> Unit)
}

/**
 * Holds each key map contact's later events back until the app has had the event before them
 * in an input frame of its own.
 *
 * The host's key map sends a tap's press and lift together, and a joystick's press and first
 * move together. A game that reads its touches once a frame, as engines do, sees a press and a
 * lift that arrive in one of its frames as nothing at all, and a press and a move as a touch
 * that began where it moved to. So every event of a contact after its press or lift waits:
 *
 * - An app takes its input at the start of each of its frames, which the display's vsync
 *   starts (Choreographer runs CALLBACK_INPUT first in doFrame, and ViewRootImpl consumes the
 *   batched input there). A press written before a vsync is the app's in the frame that vsync
 *   starts; an event written at the vsync after that one lands in a later frame.
 * - So the events after a press or a lift go out at the second frame of the display whose
 *   vsync came after that press or lift was written, all together up to the next press or
 *   lift, which waits again. The frames are asked for only while a contact waits, one at a
 *   time, so nothing wakes while no key map touch is moving.
 * - Each contact waits on its own: another contact's events go at once.
 * - What waits is kept short. Moves that wait in a row are one move, to the newest place: the
 *   app would take them in one frame anyway. A press that comes while another press of the
 *   same contact still waits takes its place, with what followed it: the app could not have
 *   told the two apart, since each tap takes four frames (press, the app's frame, lift, the
 *   app's frame) and a repeat that taps faster than that is faster than the app reads. So a
 *   contact holds at most a move, a lift, a press, a move and a lift, however fast its keys go.
 * - A cancel goes at once and drops what waited: the touch is called off, so its moves and
 *   lift mean nothing. A contact whose task ended drops what waited ([retainTasks]); the agent
 *   going away takes it with it, and the control daemon calls off what it had down.
 *
 * Not thread safe: [handle], [retainTasks] and the frames run on one thread.
 */
class KeyMapPacing(
    private val frames: FrameSource,
    private val clock: () -> Long = System::nanoTime,
    /** Sends one event of a key map contact, at ([x], [y]) on the display. */
    private val send: (event: PointerEvent, x: Float, y: Float) -> Unit,
) {
    private class Held(val event: PointerEvent, val x: Float, val y: Float)

    /** A contact whose last press or lift the app may not have had yet. */
    private class Contact(val taskId: Int) {
        /** When its last press or lift was written, on [clock]. */
        var since = 0L

        /** The display's frames whose vsync came after [since]. */
        var frames = 0

        /** Whether its last press or lift was a press. */
        var down = false
        val held = ArrayDeque<Held>()

        /** Whether the contact is down once what is held has gone. */
        fun downAfterHeld(): Boolean {
            var down = this.down
            for (entry in held) {
                when (entry.event.action) {
                    PointerAction.POINTER_ACTION_DOWN -> down = true
                    PointerAction.POINTER_ACTION_UP -> down = false
                    else -> Unit
                }
            }
            return down
        }
    }

    /** The contacts that wait, by the host's pointer ID. */
    private val waiting = LinkedHashMap<Int, Contact>()
    private var frameAsked = false

    /** One event of a key map contact, at ([x], [y]) on the display. */
    fun handle(event: PointerEvent, x: Float, y: Float) {
        val pointerId = event.pointerId
        val contact = waiting[pointerId]
        when (event.action) {
            PointerAction.POINTER_ACTION_CANCEL -> {
                waiting.remove(pointerId)
                send(event, x, y)
            }
            PointerAction.POINTER_ACTION_DOWN, PointerAction.POINTER_ACTION_MOVE, PointerAction.POINTER_ACTION_UP ->
                if (contact == null) {
                    send(event, x, y)
                    if (event.action != PointerAction.POINTER_ACTION_MOVE) {
                        wrote(Contact(event.taskId).also { waiting[pointerId] = it }, event)
                    }
                } else {
                    hold(contact, Held(event, x, y))
                }
            // A key map touch never hovers or scrolls; whatever else comes is not held.
            else -> send(event, x, y)
        }
    }

    /** Drops what the contacts of every task not in [taskIds] held back, as tasks end. */
    fun retainTasks(taskIds: Set<Int>) {
        waiting.values.removeAll { it.taskId !in taskIds }
    }

    /** The contact's press or lift [event] was just written: it waits for the app's frames. */
    private fun wrote(contact: Contact, event: PointerEvent) {
        contact.since = clock()
        contact.frames = 0
        contact.down = event.action == PointerAction.POINTER_ACTION_DOWN
        askFrame()
    }

    private fun hold(contact: Contact, entry: Held) {
        val held = contact.held
        when (entry.event.action) {
            PointerAction.POINTER_ACTION_MOVE -> when {
                held.lastOrNull()?.event?.action == PointerAction.POINTER_ACTION_MOVE -> held[held.lastIndex] = entry
                contact.downAfterHeld() -> held.addLast(entry)
                // A move of a contact that is not down moves nothing.
            }
            PointerAction.POINTER_ACTION_UP -> if (contact.downAfterHeld()) held.addLast(entry)
            PointerAction.POINTER_ACTION_DOWN -> {
                // A press that still waits gives its place, and what followed it, to this one.
                val press = held.indexOfLast { it.event.action == PointerAction.POINTER_ACTION_DOWN }
                if (press >= 0) {
                    while (held.size > press) held.removeLast()
                }
                held.addLast(entry)
            }
            else -> Unit
        }
    }

    private fun askFrame() {
        if (frameAsked) return
        frameAsked = true
        frames.next(::frame)
    }

    private fun frame(frameTimeNanos: Long) {
        frameAsked = false
        for ((pointerId, contact) in waiting.entries.toList()) {
            if (frameTimeNanos > contact.since) contact.frames++
            if (contact.frames < FRAMES_TO_WAIT) continue
            // The app has had the press or lift: what waited behind it goes, up to the next
            // press or lift, which waits in turn.
            var wroteAgain = false
            while (contact.held.isNotEmpty()) {
                val next = contact.held.removeFirst()
                send(next.event, next.x, next.y)
                if (next.event.action != PointerAction.POINTER_ACTION_MOVE) {
                    wrote(contact, next.event)
                    wroteAgain = true
                    break
                }
            }
            if (!wroteAgain && waiting[pointerId] === contact) waiting.remove(pointerId)
        }
        if (waiting.isNotEmpty()) askFrame()
    }

    private companion object {
        /**
         * The frames after a press or lift before what follows it goes: the app takes the
         * press in the first, and what follows is written at the second.
         */
        const val FRAMES_TO_WAIT = 2
    }
}
