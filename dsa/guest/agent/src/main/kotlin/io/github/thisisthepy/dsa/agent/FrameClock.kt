package io.github.thisisthepy.dsa.agent

/**
 * The display's frames, for work that follows what an app draws: the events of one frame are
 * answered once, at the next frame, instead of once per event or on a timer.
 *
 * A frame is asked for only when there is work for it, so while nothing changes nothing wakes.
 */
fun interface FrameClock {
    /** Runs [work] once, on the agent's scheduler thread, at the display's next frame. */
    fun nextFrame(work: () -> Unit)

    companion object {
        /** Runs the work as soon as the scheduler gets to it: for tests and hosts with no display. */
        fun immediate(scheduler: Scheduler): FrameClock = FrameClock { work -> scheduler.post(work) }
    }
}
