package io.github.thisisthepy.dsa.agent.windowing

import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.requests.TaskActions

/**
 * The title bar bands the agent gave the framework, for the tasks whose apps the host draws in
 * the title bar although they never asked (the title bar contract forced on them, [TitleBarContract]).
 *
 * Such an app marks no controls in the band, so its window finds them itself, in the app's own
 * process, from its views and their virtual views, once the framework tells it how high the band
 * over it is ([TaskActions.setCaptionBand]). The window reports them as its system gesture
 * exclusion inside the band, which the agent already hears for every app, so the controls of a
 * forced task come the same way as those of an app that asked for the transparent caption
 * itself. Nothing turns accessibility on.
 *
 * The window looks again only after a frame that changed a view in the band, so a page, a video
 * or anything else drawn below the band costs nothing. A task is given its band when it is first
 * forced and again only when the band's height changes (a new density, the host's own word, a
 * full screen that has none); nothing is asked while it stays the same.
 *
 * An image whose framework cannot do this says so ([available]); the agent then forces the
 * contract on no task, since the app's tabs could not be pressed in a band that only drags.
 *
 * Not thread safe: the agent calls it from one thread.
 */
class CaptionBands(private val actions: TaskActions, private val log: Log) {
    private var supported: Boolean? = null

    /** The height each task was last given, while it is not 0. */
    private val given = HashMap<Int, Int>()

    /**
     * Whether the framework finds a window's controls in its band. Asked once, the first time
     * it is needed: the framework does not change while the agent runs.
     */
    val available: Boolean
        get() = supported ?: actions.captionBandSupported().also { found ->
            supported = found
            log.info(
                if (found) {
                    "the framework finds the controls in the title bar band of a forced app's window"
                } else {
                    "the framework cannot find the controls in a title bar band; " +
                        "no app is drawn in the title bar unless it asks itself"
                },
            )
        }

    /**
     * Gives each task in [bands] its band's height (0 for none), when it differs from what it
     * was last given, and forgets the tasks not in it: a band ends with its task in the
     * framework too. A task that was given a band and is no longer in [bands] while it still
     * runs (in [running]) has it taken away.
     */
    fun update(bands: Map<Int, Int>, running: Set<Int>) {
        for (taskId in given.keys.toList()) {
            if (taskId in bands) continue
            if (taskId in running && actions.setCaptionBand(taskId, 0)) {
                log.info("task $taskId no longer finds controls in a title bar band")
            }
            given.remove(taskId)
        }
        for ((taskId, height) in bands) {
            val wanted = height.coerceAtLeast(0)
            if ((given[taskId] ?: 0) == wanted) continue
            if (actions.setCaptionBand(taskId, wanted)) {
                if (wanted == 0) given.remove(taskId) else given[taskId] = wanted
            } else {
                log.warn("the framework did not take the $wanted pixel title bar band of task $taskId")
            }
        }
    }
}
