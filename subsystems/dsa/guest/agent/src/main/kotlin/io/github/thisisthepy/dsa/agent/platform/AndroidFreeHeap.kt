package io.github.thisisthepy.dsa.agent.platform

import android.os.Process

/** Has the agent's own process give back what its heaps have free. */
object AndroidFreeHeap {
    /**
     * In this order: the garbage is collected, the finalizers and cleaners free what it held in the
     * native heap, and the native heap gives back its free pages. It waits for each step, so never
     * call it on a thread that the host or an app waits for. The calling thread is about to end and
     * goes on at the priority of ART's own thread that collects (nice 4), behind an app that starts.
     */
    fun letGo() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_DEFAULT + 4 * Process.THREAD_PRIORITY_LESS_FAVORABLE)
        Runtime.getRuntime().gc()
        @Suppress("DEPRECATION") System.runFinalization()
        // ActivityThread's own way to the allocator's purge, which the SDK does not have.
        val type = Class.forName("android.app.ActivityThread")
        val current = type.getMethod("currentActivityThread").invoke(null) ?: return
        type.getDeclaredMethod("nPurgePendingResources").apply { isAccessible = true }.invoke(current)
    }
}
