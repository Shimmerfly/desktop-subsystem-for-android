package io.github.thisisthepy.dsa.agent

import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Each of the agent's threads was watched by a thread of its own that woke every second, with
 * work or without. The watch is now armed when a piece of work starts and taken back when it
 * ends, on one thread for every scheduler, and it says the same things as before.
 */
class WorkWatchTest {
    /** A watch thread whose time moves only when the test moves it. */
    private class FakeTimer {
        var now = 1_000L
        val armed = mutableListOf<Pair<Long, Runnable>>()

        val timer = object : WatchTimer {
            override fun schedule(delayMillis: Long, task: Runnable) {
                armed += (now + delayMillis) to task
            }

            override fun cancel(task: Runnable) {
                armed.removeAll { it.second === task }
            }
        }

        /** Moves time to [to], running every task that falls due on the way, in order. */
        fun advanceTo(to: Long) {
            while (true) {
                val next = armed.filter { it.first <= to }.minByOrNull { it.first } ?: break
                armed.remove(next)
                now = next.first
                next.second.run()
            }
            now = to
        }
    }

    private val log = RecordingLog()
    private val clock = FakeTimer()
    private val stack = listOf("android.os.BinderProxy.transact", "a.b.Agent.refresh")
    private var stackReads = 0
    private val watch = WorkWatch(SlowWork("dsa-agent", log), clock.timer, { clock.now }) {
        stackReads++
        stack
    }
    private val work = Runnable {}

    @Test
    fun nfr3_the_watch_is_not_armed_while_the_thread_is_idle() {
        assertTrue("nothing is armed before any work", clock.armed.isEmpty())

        val started = watch.started(work)
        assertEquals(1, clock.armed.size)
        clock.advanceTo(started + 100)
        watch.ended(work, started)
        assertTrue("quick work takes its watch back when it ends", clock.armed.isEmpty())

        // An hour idle: nothing wakes, nothing is read, nothing is said.
        clock.advanceTo(clock.now + 3_600_000)
        assertTrue(clock.armed.isEmpty())
        assertEquals(0, stackReads)
        assertTrue(log.lines.isEmpty())
    }

    @Test
    fun nfr3_slow_work_still_says_where_the_thread_spent_the_time() {
        val started = watch.started(work)
        clock.advanceTo(started + 900)
        watch.ended(work, started)

        assertEquals(1, stackReads)
        val line = log.lines.single()
        assertTrue(line, line.startsWith("warn: the dsa-agent thread spent 900 ms on one piece of work ("))
        assertTrue(line, line.contains(", at: android.os.BinderProxy.transact <- a.b.Agent.refresh;"))
        assertTrue(clock.armed.isEmpty())
    }

    @Test
    fun nfr3_work_that_does_not_end_is_still_reported_as_stuck_and_only_once() {
        val started = watch.started(work)
        clock.advanceTo(started + SlowWork.STUCK_MILLIS - 1)
        assertTrue(log.lines.isEmpty())

        clock.advanceTo(started + SlowWork.STUCK_MILLIS)
        val line = log.lines.single()
        assertTrue(line, line.startsWith("warn: the dsa-agent thread has been in one piece of work for ${SlowWork.STUCK_MILLIS} ms and is still in it ("))
        assertTrue(line, line.contains("android.os.BinderProxy.transact <- a.b.Agent.refresh"))
        assertTrue("nothing more is armed once it is said", clock.armed.isEmpty())

        clock.advanceTo(started + 60_000)
        assertEquals(1, log.lines.size)
        watch.ended(work, started)
        assertTrue(log.lines[1], log.lines[1].startsWith("warn: the dsa-agent thread spent 60000 ms on one piece of work ("))
    }

    @Test
    fun nfr3_a_check_left_from_the_last_piece_does_nothing_early_for_the_next() {
        val first = watch.started(work)
        clock.advanceTo(first + 260)
        // The first piece ends while its check was about to be armed again: the check is left
        // armed for its stuck time, and the next piece begins at once.
        val stale = clock.armed.single().second
        watch.ended(work, first)
        val second = watch.started(work)
        stale.run()
        assertEquals("the second piece's stack is not read before it has run long", 1, stackReads)

        clock.advanceTo(second + 100)
        watch.ended(work, second)
        // Only the first piece, which ran 260 ms, is said, with the stack read for it.
        val line = log.lines.single()
        assertTrue(line, line.startsWith("warn: the dsa-agent thread spent 260 ms on one piece of work ("))
        assertTrue(line, line.contains(", at: android.os.BinderProxy.transact"))
        assertTrue(clock.armed.isEmpty())
    }

    @Test
    fun nfr1_every_scheduler_shares_one_watch_thread() {
        val source = File("src/main/kotlin/io/github/thisisthepy/dsa/agent/platform/HandlerScheduler.kt").readText()
        assertEquals("one HandlerThread, in the shared watch", 1, Regex("""HandlerThread\(""").findAll(source).count())
        assertTrue(source.contains("private object Watch : WatchTimer"))
    }
}
