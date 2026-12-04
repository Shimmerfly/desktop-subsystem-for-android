package io.github.thisisthepy.dsa.agent

/**
 * Says when one piece of a thread's work ran long. Everything else on that thread waited for
 * it: on the agent's thread that is the host's requests, a window's new size among them, so a
 * resize that is slow for no reason the trace shows can be matched against what held the
 * thread. The line names the work's class and, when the thread's stack was read while it ran
 * long, where the thread was then. Each kind of work (its class) is said at most once every
 * [quietMillis], with how many more of that kind there were meanwhile, so one kind that is
 * often slow does not hide another that held a window's size.
 */
class SlowWork(
    private val thread: String,
    private val log: Log,
    private val slowMillis: Long = SLOW_MILLIS,
    private val quietMillis: Long = QUIET_MILLIS,
) {
    private val lastLogged = HashMap<String, Long>()
    private val unlogged = HashMap<String, Int>()

    /**
     * [work] (the work's class, which names where it was posted) ran from [startMillis] to
     * [endMillis]; [stack] is where the thread was while it ran long, empty when not read.
     */
    fun ran(work: Any, startMillis: Long, endMillis: Long, stack: List<String> = emptyList()) {
        val took = endMillis - startMillis
        if (took < slowMillis) return
        val kind = work.javaClass.name
        val last = lastLogged[kind]
        if (last != null && endMillis - last < quietMillis) {
            unlogged[kind] = (unlogged[kind] ?: 0) + 1
            return
        }
        val count = unlogged.remove(kind) ?: 0
        val more = if (count > 0) "; $count more since the last line" else ""
        val at = if (stack.isEmpty()) "" else ", at: ${stack.take(STACK_LINES).joinToString(" <- ")}"
        log.warn("the $thread thread spent $took ms on one piece of work ($kind)$at; what was posted after it waited$more")
        lastLogged[kind] = endMillis
    }

    private var stuckSince = Long.MIN_VALUE

    /**
     * A piece of work that began at [startMillis] has not ended at [nowMillis]. Said once for
     * that piece, with where the thread is ([stack], read only when it is said), because work
     * that never ends is never reported by [ran], and a thread that no longer answers the host
     * would otherwise leave nothing in the log.
     */
    fun stuck(work: Any, startMillis: Long, nowMillis: Long, stack: () -> List<String>) {
        if (nowMillis - startMillis < STUCK_MILLIS || stuckSince == startMillis) return
        stuckSince = startMillis
        val took = nowMillis - startMillis
        log.warn("the $thread thread has been in one piece of work for $took ms and is still in it (${work.javaClass.name}), at: ${stack().take(STACK_LINES).joinToString(" <- ")}")
    }

    companion object {
        const val STUCK_MILLIS = 3_000L
        const val STACK_LINES = 12
        const val SLOW_MILLIS = 250L
        const val QUIET_MILLIS = 10_000L
    }
}
