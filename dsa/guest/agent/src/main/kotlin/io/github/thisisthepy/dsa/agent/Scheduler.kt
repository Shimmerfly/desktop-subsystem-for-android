package io.github.thisisthepy.dsa.agent

/** Runs the agent's work on its one thread, in order. */
interface Scheduler {
    fun post(work: () -> Unit)

    fun postDelayed(delayMillis: Long, work: () -> Unit)

    /**
     * Runs [work] before everything already waiting: for what a person is waiting on, such as
     * a window's new size, which must not queue behind the agent's slower work.
     */
    fun postFirst(work: () -> Unit) = post(work)

    /**
     * Runs [work] after [delayMillis] unless [cancel] is called with [token] first: for a time
     * limit that the event it waits for usually ends, so the limit does not wake anything once
     * the event came. A scheduler that cannot cancel runs it anyway, and [work] must then do
     * nothing.
     */
    fun postDelayed(delayMillis: Long, token: Any, work: () -> Unit) = postDelayed(delayMillis, work)

    /** Drops the work posted with [token] that has not run yet. */
    fun cancel(token: Any) = Unit
}

/** Where the agent's messages go: the guest's log on the guest, a list in tests. */
interface Log {
    fun info(message: String)

    fun warn(message: String, error: Throwable? = null)
}
