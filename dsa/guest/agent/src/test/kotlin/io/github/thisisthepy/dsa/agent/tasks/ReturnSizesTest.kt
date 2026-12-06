package io.github.thisisthepy.dsa.agent.tasks

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** 3DMark's task 30: its first screen, the landscape launcher above it, the workload above that. */
class ReturnSizesTest {
    private val first = "com.futuremark.dmandroid.application/.Main"
    private val launcher = "com.futuremark.dmandroid.application/.BenchmarkLauncherActivity"
    private val workload = "com.futuremark.dmandroid.application/com.futuremark.dmarkan.workload.workload.WorkloadActivity"

    private fun task(width: Int, height: Int, activities: Int, top: String) = TaskSnapshot(
        taskId = 30,
        kind = TaskKind.APP,
        packageName = "com.futuremark.dmandroid.application",
        label = "3DMark",
        bounds = TaskBounds(100, 50, 100 + width, 50 + height),
        focused = true,
        stack = TaskStack(activities = activities, top = top),
    )

    @Test
    fun fr30_a_finished_activity_gives_its_task_back_the_size_the_host_said() {
        val sizes = ReturnSizes()
        // The host's size comes for the activity on top, so the task's stack must be read first.
        assertFalse(sizes.hostSays(30, 1197, 671))
        // The workload asks to fill the screen over the launcher: the host says the launcher's
        // landscape size to return to.
        sizes.apply(listOf(task(1197, 671, 3, workload)))
        assertTrue(sizes.hostSays(30, 1197, 671))
        assertTrue(sizes.apply(listOf(task(4090, 2300, 3, workload))).isEmpty())
        // The workload finishes where the framework did not see it: the task gets its size back.
        assertEquals(
            listOf(ReturnTo(30, 1197, 671)),
            sizes.apply(listOf(task(4090, 2300, 2, launcher))),
        )
        // Given once.
        assertTrue(sizes.apply(listOf(task(4090, 2300, 2, launcher))).isEmpty())
    }

    @Test
    fun fr30_a_task_the_framework_already_returned_is_asked_nothing() {
        val sizes = ReturnSizes()
        sizes.apply(listOf(task(1197, 671, 3, workload)))
        sizes.hostSays(30, 1197, 671)
        sizes.apply(listOf(task(4090, 2300, 3, workload)))
        // DSA's framework gave the task its size before the launcher resumed.
        assertTrue(sizes.apply(listOf(task(1197, 671, 2, launcher))).isEmpty())
    }

    @Test
    fun fr30_an_activity_covered_by_another_keeps_its_size_until_it_finishes_itself() {
        val sizes = ReturnSizes()
        // The launcher turned the window: the task returns to the portrait size when it finishes.
        sizes.apply(listOf(task(1197, 671, 2, launcher)))
        sizes.hostSays(30, 671, 1197)
        // The workload above it and its end change nothing of the launcher's size.
        sizes.apply(listOf(task(1197, 671, 3, workload)))
        assertTrue(sizes.apply(listOf(task(1197, 671, 2, launcher))).isEmpty())
        // The launcher finishes: the first screen comes back at its portrait size.
        assertEquals(
            listOf(ReturnTo(30, 671, 1197)),
            sizes.apply(listOf(task(1197, 671, 1, first))),
        )
    }

    @Test
    fun fr30_a_size_taken_away_or_a_task_gone_returns_nothing() {
        val sizes = ReturnSizes()
        sizes.apply(listOf(task(1197, 671, 2, launcher)))
        sizes.hostSays(30, 671, 1197)
        sizes.hostSays(30, 0, 0)
        assertTrue(sizes.apply(listOf(task(1197, 671, 1, first))).isEmpty())
        sizes.apply(listOf(task(1197, 671, 2, launcher)))
        sizes.hostSays(30, 671, 1197)
        assertTrue(sizes.apply(emptyList()).isEmpty())
        assertTrue(sizes.apply(listOf(task(1197, 671, 1, first))).isEmpty())
    }
}
