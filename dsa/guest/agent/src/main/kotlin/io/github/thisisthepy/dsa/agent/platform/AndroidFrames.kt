package io.github.thisisthepy.dsa.agent.platform

import android.view.Choreographer
import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.input.FrameSource

/**
 * The display's frames through the asking thread's Choreographer, which hands each frame
 * callback the vsync time the apps' frames start from. Each [next] asks SurfaceFlinger for one
 * vsync; none is asked for while nobody waits on a frame.
 *
 * The thread that asks must have a looper; the callback runs on it.
 */
class AndroidFrames(private val log: Log) : FrameSource {
    // A Choreographer belongs to its thread, so it is taken on the thread that first asks.
    private val choreographer by lazy(LazyThreadSafetyMode.NONE) { Choreographer.getInstance() }

    override fun next(onFrame: (frameTimeNanos: Long) -> Unit) {
        choreographer.postFrameCallback { frameTimeNanos ->
            // An exception that escaped would end the agent's process; it is logged instead.
            try {
                onFrame(frameTimeNanos)
            } catch (e: Exception) {
                log.warn("pacing the key map's touches on a frame failed", e)
            }
        }
    }
}
