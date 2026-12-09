package io.github.thisisthepy.dsa.agent.platform

import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.SystemClock
import io.github.thisisthepy.dsa.agent.Scheduler
import io.github.thisisthepy.dsa.agent.SlowWork
import io.github.thisisthepy.dsa.agent.WatchTimer
import io.github.thisisthepy.dsa.agent.WorkWatch

/** Runs the agent's work on one looper thread, and says when one piece of it runs long. */
class HandlerScheduler(looper: Looper) : Scheduler {
    private val handler = Handler(looper)

    private val watch = WorkWatch(
        slow = SlowWork(looper.thread.name, AndroidLog),
        timer = Watch,
        clock = SystemClock::uptimeMillis,
        stackOf = { looper.thread.stackTrace.map { "${it.className}.${it.methodName}" } },
    )

    override fun post(work: () -> Unit) {
        handler.post(guarded(work))
    }

    override fun postDelayed(delayMillis: Long, work: () -> Unit) {
        handler.postDelayed(guarded(work), delayMillis)
    }

    override fun postFirst(work: () -> Unit) {
        handler.postAtFrontOfQueue(guarded(work))
    }

    override fun postDelayed(delayMillis: Long, token: Any, work: () -> Unit) {
        handler.postDelayed(guarded(work), token, delayMillis)
    }

    override fun cancel(token: Any) {
        handler.removeCallbacksAndMessages(token)
    }

    // An exception that escaped would end the agent's process; it is logged instead.
    private fun guarded(work: () -> Unit) = Runnable {
        val started = watch.started(work)
        try {
            work()
        } catch (e: Exception) {
            AndroidLog.warn("the agent's work failed", e)
        } finally {
            watch.ended(work, started)
        }
    }

    /**
     * The one thread that watches every scheduler's work. It wakes only for a piece of work
     * that has run long, so one thread serves them all and sleeps while they are idle.
     */
    private object Watch : WatchTimer {
        private val handler by lazy { Handler(HandlerThread("dsa-watch").apply { start() }.looper) }

        override fun schedule(delayMillis: Long, task: Runnable) {
            handler.postDelayed(task, delayMillis)
        }

        override fun cancel(task: Runnable) {
            handler.removeCallbacks(task)
        }
    }
}
