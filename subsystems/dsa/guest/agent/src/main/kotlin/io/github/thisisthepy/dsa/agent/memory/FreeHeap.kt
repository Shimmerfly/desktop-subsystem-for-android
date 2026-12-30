package io.github.thisisthepy.dsa.agent.memory

import io.github.thisisthepy.dsa.agent.Log
import java.util.concurrent.atomic.AtomicInteger

/**
 * Gives back what the agent's own heaps have free once its slow reads are over.
 *
 * Reading the apps, their icons and the memory of every process takes megabytes for a moment. The
 * activity manager has a process give back what it has free as it goes to the background or as the
 * screen goes off. The agent never goes to the background, and it reads after the screen went off as
 * well: it ends processes then and reports the memory. So what a read had used stayed with it.
 *
 * The threads for those reads end by themselves once nothing came for a while. The last one of them
 * to end calls [letGo] first, so this has no thread and no timer of its own, and none of the
 * agent's other threads waits for it.
 */
class FreeHeap(private val log: Log, private val letGo: () -> Unit) {
    private val running = AtomicInteger()

    /** [work] of a thread that reads, which returns when the thread ends. */
    fun after(work: Runnable) = Runnable {
        running.incrementAndGet()
        try {
            work.run()
        } finally {
            if (running.decrementAndGet() == 0) {
                try {
                    letGo()
                } catch (e: Exception) {
                    log.warn("could not give back what the agent's heaps have free", e)
                }
            }
        }
    }
}
