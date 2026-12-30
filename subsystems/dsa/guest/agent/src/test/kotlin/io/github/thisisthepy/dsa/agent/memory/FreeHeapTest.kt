package io.github.thisisthepy.dsa.agent.memory

import io.github.thisisthepy.dsa.agent.RecordingLog
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.CountDownLatch
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit

class FreeHeapTest {
    private val gone = LinkedBlockingQueue<String>()
    private val free = FreeHeap(RecordingLog()) { gone += Thread.currentThread().name }

    @Test
    fun nfr1_the_heap_goes_back_once_as_the_thread_of_the_reads_ends() {
        val reads = ThreadPoolExecutor(0, 1, 50, TimeUnit.MILLISECONDS, LinkedBlockingQueue()) { work ->
            Thread(free.after(work), "reads")
        }
        val held = CountDownLatch(1)
        reads.execute { held.await() }
        repeat(3) { reads.execute { } }
        assertTrue(gone.isEmpty())
        held.countDown()
        // On the thread that ends, which nobody waits for.
        assertEquals("reads", gone.poll(10, TimeUnit.SECONDS))
        assertEquals(null, gone.poll(200, TimeUnit.MILLISECONDS))
        // And after the next reads again.
        reads.execute { }
        assertEquals("reads", gone.poll(10, TimeUnit.SECONDS))
        reads.shutdown()
    }

    @Test
    fun nfr1_the_last_of_two_threads_gives_it_back() {
        val ends = CountDownLatch(1)
        val begun = CountDownLatch(1)
        val long = Thread(free.after { begun.countDown(); ends.await() }, "long")
        long.start()
        begun.await()
        Thread(free.after { }, "short").apply { start() }.join()
        assertTrue(gone.isEmpty())
        ends.countDown()
        long.join()
        assertEquals(listOf("long"), gone.toList())
    }

    @Test
    fun nfr5_a_heap_that_cannot_go_back_ends_nothing() {
        val failed = LinkedBlockingQueue<Throwable>()
        val thread = Thread(FreeHeap(RecordingLog()) { throw ClassNotFoundException("no such class") }.after { })
        thread.setUncaughtExceptionHandler { _, e -> failed += e }
        thread.start()
        thread.join()
        assertFalse("$failed", failed.isNotEmpty())
    }
}
