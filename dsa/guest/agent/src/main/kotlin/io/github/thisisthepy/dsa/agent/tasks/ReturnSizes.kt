package io.github.thisisthepy.dsa.agent.tasks

/** Task [taskId] is to be given [width] x [height]: the activity it was sized for has finished. */
data class ReturnTo(val taskId: Int, val width: Int, val height: Int)

/**
 * The size each task returns to when an activity on top of it finishes, as the host gave it
 * (SetTaskReturnSize): the size its window had before it took another for that activity (a
 * clear request to fill the screen, or the fixed orientation the activity declares). The
 * activity below then comes back at the size it had, and Android does not relaunch it.
 *
 * DSA's framework gives the task the size itself while the activity finishes, before the one
 * below resumes (the window manager's dsa-return-size, given the same sizes). This is the same
 * rule from the agent's side, for whatever the framework does not see: an image without that
 * change, or an activity that leaves by another way than finishing on its own. The agent reads
 * that the activity has gone only after the one below resumed, so the task takes the size
 * late there, and it is the same size. Where the framework did it, the task has the size
 * already and nothing is asked.
 *
 * Each size belongs to the activity on top when the host gave it, and to how deep the task's
 * stack was then: the activity has finished once the stack is less deep and another activity
 * is on top. An activity that another one covers keeps its size until it finishes itself.
 *
 * Not thread safe: the agent calls it from one thread.
 */
class ReturnSizes {
    private data class Entry(val activity: String?, val depth: Int, val width: Int, val height: Int)

    private val entries = HashMap<Int, MutableList<Entry>>()

    /** Each task's stack as last read. */
    private val stacks = HashMap<Int, TaskStack>()

    /**
     * The host gave task [taskId] [width] x [height] to return to when the activity on top of it
     * now finishes; 0 by 0 takes that activity's size away. False when the task's stack has not
     * been read, so no activity can be named.
     */
    fun hostSays(taskId: Int, width: Int, height: Int): Boolean {
        val stack = stacks[taskId] ?: return false
        val sizes = entries.getOrPut(taskId) { mutableListOf() }
        sizes.removeAll { it.activity == stack.top && it.depth == stack.activities }
        if (width > 0 && height > 0) sizes += Entry(stack.top, stack.activities, width, height)
        if (sizes.isEmpty()) entries.remove(taskId)
        return true
    }

    /**
     * Reads the tasks as they are now, and returns the tasks to give their size back to: an
     * activity with a size to return to has finished, and the task does not have that size. The
     * size is the one from before the lowest such activity, which came first.
     */
    fun apply(tasks: List<TaskSnapshot>): List<ReturnTo> {
        val present = tasks.map { it.taskId }.toSet()
        entries.keys.retainAll(present)
        stacks.keys.retainAll(present)
        val due = mutableListOf<ReturnTo>()
        for (task in tasks) {
            val stack = task.stack ?: continue
            stacks[task.taskId] = stack
            val sizes = entries[task.taskId] ?: continue
            val finished = sizes.filter { stack.activities < it.depth && stack.top != it.activity }
            if (finished.isEmpty()) continue
            sizes.removeAll(finished)
            if (sizes.isEmpty()) entries.remove(task.taskId)
            val back = finished.minBy { it.depth }
            val width = task.bounds.right - task.bounds.left
            val height = task.bounds.bottom - task.bounds.top
            if (width != back.width || height != back.height) {
                due += ReturnTo(task.taskId, back.width, back.height)
            }
        }
        return due
    }
}
