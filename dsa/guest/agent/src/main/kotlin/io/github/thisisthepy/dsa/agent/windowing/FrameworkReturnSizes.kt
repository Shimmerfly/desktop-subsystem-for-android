package io.github.thisisthepy.dsa.agent.windowing

import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.requests.TaskActions

/**
 * Gives DSA's framework the size each task returns to when the activity on top of it finishes
 * ([TaskActions.setReturnSize]). The framework gives the task that size while the activity
 * finishes, before the activity below resumes, so the activity below is not relaunched for a
 * size it no longer has. The agent learns that an activity finished only after the one below
 * resumed (the task stack listener hears of it a moment later), too late for that.
 *
 * An image whose framework lacks the change is not asked, and says so once; only there the
 * agent gives the task its size once it reads that the activity has gone
 * ([io.github.thisisthepy.dsa.agent.tasks.ReturnSizes]).
 *
 * Not thread safe: the agent calls it from one thread.
 */
class FrameworkReturnSizes(private val actions: TaskActions, private val log: Log) {
    private var supported: Boolean? = null

    /**
     * Whether the framework can return a task to a size. Asked once, the first time it is
     * needed: the framework does not change while the agent runs.
     */
    val available: Boolean
        get() = supported ?: actions.returnSizeSupported().also { found ->
            supported = found
            log.info(
                if (found) {
                    "the framework returns a task to its size before the activity below the one that finishes resumes"
                } else {
                    "the framework cannot return a task to a size as an activity finishes; the agent does it once it reads the activity has gone"
                },
            )
        }

    /** The host gave task [taskId] [width] x [height] to return to (0 by 0 for none). */
    fun give(taskId: Int, width: Int, height: Int) {
        if (!available) return
        if (!actions.setReturnSize(taskId, width, height)) {
            log.warn("the framework did not take the size task $taskId returns to")
        }
    }
}
