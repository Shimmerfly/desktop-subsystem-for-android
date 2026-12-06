package io.github.thisisthepy.dsa.agent.platform

import android.view.Choreographer
import io.github.thisisthepy.dsa.agent.FrameClock
import io.github.thisisthepy.dsa.agent.Scheduler

/**
 * The display's frames through the Choreographer of the agent's scheduler thread. A frame
 * callback asks for one vsync and is dropped after it, so the display wakes the agent only for
 * a frame something asked for. [nextFrame] is called on the scheduler thread, whose looper the
 * Choreographer belongs to, and the work goes through [scheduler] so a failure is logged as any
 * other work of the agent's is.
 */
class ChoreographerFrames(private val scheduler: Scheduler) : FrameClock {
    // Made on first use, on the scheduler thread: a Choreographer belongs to the looper of the
    // thread that asks for it.
    private val choreographer by lazy(LazyThreadSafetyMode.NONE) { Choreographer.getInstance() }

    override fun nextFrame(work: () -> Unit) {
        choreographer.postFrameCallback { scheduler.postFirst(work) }
    }
}
