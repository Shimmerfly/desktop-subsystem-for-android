package io.github.thisisthepy.dsa.agent

/** Runs a task once after a delay on the watch thread, and takes it back. */
interface WatchTimer {
    fun schedule(delayMillis: Long, task: Runnable)

    fun cancel(task: Runnable)
}

/**
 * Watches one thread's pieces of work from another thread, and only while a piece runs.
 *
 * When a piece has run for [SlowWork.SLOW_MILLIS], the watch reads where the thread is, so the
 * line that says it ran long also says where it spent the time. When it has run for
 * [SlowWork.STUCK_MILLIS], the watch says it is still in it: a piece that never ends is never
 * reported by the thread itself, and then nothing shows why the host's requests go unanswered.
 *
 * One task is armed when a piece starts and taken back when it ends, so an idle thread arms
 * nothing and the watch thread sleeps. The task decides what to do from how long the piece has
 * run, not from how often it fired, so a task that a piece's end could not take back in time
 * does nothing early for the next piece.
 */
class WorkWatch(
    private val slow: SlowWork,
    private val timer: WatchTimer,
    private val clock: () -> Long,
    private val stackOf: () -> List<String>,
) {
    // The piece of work the thread is in now: when it began (0 for none) and its class.
    @Volatile private var runningSince = 0L
    @Volatile private var running: Any? = null

    // Where the thread was once the piece had run for SlowWork.SLOW_MILLIS, and the start of
    // that piece. Read on the watch thread, once per piece that runs that long.
    @Volatile private var slowStack: List<String> = emptyList()
    @Volatile private var slowStackOf = 0L

    private val check = object : Runnable {
        override fun run() {
            val since = runningSince
            val work = running
            if (since == 0L || work == null) return
            val now = clock()
            val ran = now - since
            when {
                ran < SlowWork.SLOW_MILLIS -> timer.schedule(SlowWork.SLOW_MILLIS - ran, this)
                ran < SlowWork.STUCK_MILLIS -> {
                    if (slowStackOf != since) {
                        val stack = stackOf()
                        if (runningSince == since) {
                            slowStack = stack
                            slowStackOf = since
                        }
                    }
                    timer.schedule(SlowWork.STUCK_MILLIS - ran, this)
                }
                // Said once per piece; nothing is armed after it, as nothing more would be said.
                else -> slow.stuck(work, since, now, stackOf)
            }
        }
    }

    /** The thread begins [work]; returns when, to be handed back to [ended]. */
    fun started(work: Any): Long {
        val started = clock()
        running = work
        runningSince = started
        timer.schedule(SlowWork.SLOW_MILLIS, check)
        return started
    }

    /** The thread finished [work], which began at [started]. */
    fun ended(work: Any, started: Long) {
        runningSince = 0L
        running = null
        timer.cancel(check)
        val stack = if (slowStackOf == started) slowStack else emptyList()
        slow.ran(work, started, clock(), stack)
    }
}
