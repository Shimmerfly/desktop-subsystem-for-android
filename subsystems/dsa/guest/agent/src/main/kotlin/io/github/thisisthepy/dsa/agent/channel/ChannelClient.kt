package io.github.thisisthepy.dsa.agent.channel

import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.Scheduler

/**
 * One registration of the guest's control daemon. Calls throw when the daemon is gone. Two
 * endpoints are equal when they are the same daemon.
 */
interface ChannelEndpoint {
    /** False once the daemon behind this endpoint has died. */
    val alive: Boolean

    /** Sends one control frame (one encoded Envelope) to the host. */
    fun send(frame: ByteArray)

    /** Delivers every frame for the agent to [onFrame], on any thread. */
    fun subscribe(onFrame: (ByteArray) -> Unit)

    /** Calls [onGone], on any thread, once the daemon behind this endpoint dies. */
    fun onGone(onGone: () -> Unit)

    /**
     * Gives the daemon's key map touchscreen one contact of the host's key map: [pointerId],
     * doing [action] (0 down, 1 move, 2 up, 3 cancel) at ([x], [y]) as fractions of the
     * display's width and height.
     */
    fun touch(pointerId: Int, action: Int, x: Float, y: Float)

    /**
     * Gives the daemon's mouse one call of the host's mouse: [kind] 0 moves the pointer to
     * ([x], [y]) in display pixels, 1 says the pointer is there, 2 moves it by ([x], [y]) under
     * pointer capture; [buttons] are the buttons down after it and [wheel] and [hwheel] the
     * wheels' turn in 120ths of a notch. Throws IllegalStateException when the daemon does not
     * know where the pointer is.
     */
    fun mouse(kind: Int, x: Float, y: Float, buttons: Int, wheel: Int, hwheel: Int)
}

/** The service manager, as far as the control daemon's service goes. */
fun interface ChannelLocator {
    /**
     * Calls [onRegistered], on any thread, with the daemon each time its service is registered:
     * at once if it already is, and again each time init starts the daemon. Throws when the
     * service manager refuses, as it does a process that may not look the service up.
     */
    fun watch(onRegistered: (ChannelEndpoint) -> Unit)
}

/**
 * Keeps the agent connected to the guest's control daemon.
 *
 * The daemon may start after the agent, and init restarts it when it exits. The client asks
 * the service manager to say each time the daemon's service is registered, and subscribes then
 * and calls [onConnected]. When the daemon dies it calls [onLost] and waits for the next
 * registration. Nothing is tried on a timer: a daemon that refused is tried again when it is
 * registered again. Frames for the agent reach [onFrame] on the scheduler's thread, unless
 * [intercept] takes them first.
 *
 * Every method runs on the scheduler's thread.
 */
class ChannelClient(
    private val locator: ChannelLocator,
    private val scheduler: Scheduler,
    private val log: Log,
    private val onFrame: (ByteArray) -> Unit,
    private val onConnected: () -> Unit,
    /**
     * Sees every frame first, on the thread the daemon delivers it on, so a frame that must
     * not wait behind the scheduler's work need not. True when it took the frame.
     */
    private val intercept: (ByteArray) -> Boolean = { false },
    /** Called once a connection [onConnected] reported is gone, before waiting for the next. */
    private val onLost: () -> Unit = {},
) {
    // Read from the input thread too ([touch]).
    @Volatile
    private var endpoint: ChannelEndpoint? = null
    private var generation = 0
    private var started = false

    val connected: Boolean get() = endpoint != null

    fun start() {
        if (started) return
        started = true
        try {
            locator.watch { found -> scheduler.post { registered(found) } }
        } catch (e: Exception) {
            // The service's name is refused to a process in the wrong SELinux domain, as for an
            // agent the package manager gave certificates from an older disk.
            log.warn("the service manager refused to report the control daemon's service; the host gets nothing from this agent. If the log shows SELinux denying this service, the data disk was made under an image signed with other keys", e)
        }
    }

    /** Sends a frame; false when there is no connection or the daemon did not take it. */
    fun send(frame: ByteArray): Boolean {
        val current = endpoint ?: return false
        return try {
            current.send(frame)
            true
        } catch (e: Exception) {
            if (current.alive) {
                log.warn("the control daemon did not take a frame", e)
            } else {
                log.warn("the control daemon died before it took a frame", e)
                lost(generation)
            }
            false
        }
    }

    /**
     * Sends a frame from any thread, for one that the daemon takes long over: it answers a
     * report of the memory only once it has read the mappings of the largest processes, which took
     * 0.6 to 1.1 s. False as [send] says. A daemon that died is heard of by the scheduler's thread.
     */
    fun sendAside(frame: ByteArray): Boolean {
        val current = endpoint ?: return false
        return try {
            current.send(frame)
            true
        } catch (e: Exception) {
            log.warn("the control daemon did not take a frame", e)
            false
        }
    }

    /**
     * Gives the daemon's key map touchscreen one contact; false when there is no connection.
     * Throws when the daemon did not take it, which the caller says once. Called on the input
     * thread: a daemon that died is heard of by the scheduler's thread, as for [send].
     */
    fun touch(pointerId: Int, action: Int, x: Float, y: Float): Boolean {
        val current = endpoint ?: return false
        current.touch(pointerId, action, x, y)
        return true
    }

    /**
     * Gives the daemon's mouse one call ([ChannelEndpoint.mouse]); false when there is no
     * connection. Throws when the daemon did not take it. Called on the input thread.
     */
    fun mouse(kind: Int, x: Float, y: Float, buttons: Int, wheel: Int, hwheel: Int): Boolean {
        val current = endpoint ?: return false
        current.mouse(kind, x, y, buttons, wheel, hwheel)
        return true
    }

    private fun registered(found: ChannelEndpoint) {
        // The service manager reports a daemon once when asked and once as it registers, which
        // can be the same one.
        if (found == endpoint) return
        // Init started the daemon again and it registered before its old self's death was heard.
        if (endpoint != null) lost(generation)
        val mine = ++generation
        try {
            found.onGone { scheduler.post { lost(mine) } }
            found.subscribe { frame ->
                if (!intercept(frame)) scheduler.post { if (mine == generation) onFrame(frame) }
            }
        } catch (e: Exception) {
            log.warn("subscribing to the control daemon failed; it is tried again when the daemon is registered again", e)
            return
        }
        endpoint = found
        log.info("connected to the control daemon")
        onConnected()
    }

    private fun lost(which: Int) {
        if (which != generation || endpoint == null) return
        endpoint = null
        generation++
        log.warn("the control daemon is gone; waiting for the service manager to report it again")
        onLost()
    }
}
