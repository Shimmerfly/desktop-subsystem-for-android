package io.github.thisisthepy.dsa.agent.windowing

import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.requests.TaskActions

/**
 * Gives DSA's framework the size each task takes when an activity that declares a fixed
 * orientation the task's size does not have starts on it ([TaskActions.setTurnSize]), as the
 * host says: the task's window turned on its side, or none while the window may not turn. The
 * framework gives the task that size before the activity is first laid out, so the activity
 * starts at it and is not relaunched when the host's window turns to the size the agent
 * reports. The agent hears of the activity only after it started, too late for that.
 *
 * An image whose framework lacks the change is not asked, and says so once; there the host
 * turns the window when the agent reports the activity, and the task takes the turned size
 * after the activity has started.
 *
 * Not thread safe: the agent calls it from one thread.
 */
class FrameworkTurnSizes(private val actions: TaskActions, private val log: Log) {
    private var supported: Boolean? = null

    /**
     * Whether the framework can give a task its turned size. Asked once, the first time it is
     * needed: the framework does not change while the agent runs.
     */
    val available: Boolean
        get() = supported ?: actions.turnSizeSupported().also { found ->
            supported = found
            log.info(
                if (found) {
                    "the framework gives a task its turned size before an activity of another orientation is first laid out"
                } else {
                    "the framework cannot give a task its turned size; an activity of another orientation takes it after it started"
                },
            )
        }

    /** The host gave task [taskId] [width] x [height] to turn to (0 by 0 for none). */
    fun give(taskId: Int, width: Int, height: Int) {
        if (!available) return
        if (!actions.setTurnSize(taskId, width, height)) {
            log.warn("the framework did not take the size task $taskId turns to")
        }
    }
}
