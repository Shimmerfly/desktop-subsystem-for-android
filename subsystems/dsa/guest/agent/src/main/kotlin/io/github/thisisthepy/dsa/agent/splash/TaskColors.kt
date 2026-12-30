package io.github.thisisthepy.dsa.agent.splash

/** The surface calls [TaskColors] makes: [L] is a task's surface, [C] a layer of one color in it. */
interface ColorSurfaces<L, C> {
    /** Fills [leash] with [argb], under everything else in it. */
    fun fill(leash: L, argb: Int): C

    fun remove(layer: C)
}

/**
 * The color behind each task's starting window, as a layer that has a color and no picture.
 *
 * A window that draws its background needs a buffer as large as the task, which the agent writes
 * and the composer copies to the host, page by page: 33 MB for a window over a 4K monitor. A layer
 * of one color has no buffer, and the host's GPU fills it. SurfaceFlinger clips it to the task's
 * surface, so it follows the task's size by itself.
 *
 * The window manager asks for a starting window before it hands over a new task's surface, so a
 * color can come before the surface it goes in, and waits for it.
 */
class TaskColors<L, C : Any>(private val surfaces: ColorSurfaces<L, C>) {
    private class Entry<L, C>(var leash: L? = null, var argb: Int? = null, var layer: C? = null)

    private val tasks = mutableMapOf<Int, Entry<L, C>>()

    /** The task's surface is [leash] from now on. */
    fun appeared(taskId: Int, leash: L) {
        val entry = tasks.getOrPut(taskId) { Entry() }
        takeOut(entry)
        entry.leash = leash
        putIn(entry)
    }

    /** The task and its surface are gone, and its color with them. */
    fun vanished(taskId: Int) {
        tasks.remove(taskId)?.let(::takeOut)
    }

    /** Shows [argb] behind everything of the task, until [hide]. */
    fun show(taskId: Int, argb: Int) {
        val entry = tasks.getOrPut(taskId) { Entry() }
        if (entry.argb == argb && entry.layer != null) return
        val old = entry.layer
        entry.layer = null
        entry.argb = argb
        // The new one first, so nothing shows through between the two.
        try {
            putIn(entry)
        } catch (e: RuntimeException) {
            entry.argb = null
            throw e
        } finally {
            old?.let(surfaces::remove)
        }
    }

    fun hide(taskId: Int) {
        val entry = tasks[taskId] ?: return
        entry.argb = null
        if (entry.leash == null) tasks.remove(taskId)
        takeOut(entry)
    }

    private fun putIn(entry: Entry<L, C>) {
        val leash = entry.leash ?: return
        val argb = entry.argb ?: return
        entry.layer = surfaces.fill(leash, argb)
    }

    private fun takeOut(entry: Entry<L, C>) {
        val layer = entry.layer ?: return
        entry.layer = null
        surfaces.remove(layer)
    }
}
