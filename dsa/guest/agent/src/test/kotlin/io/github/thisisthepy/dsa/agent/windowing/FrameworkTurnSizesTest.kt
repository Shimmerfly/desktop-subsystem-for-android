package io.github.thisisthepy.dsa.agent.windowing

import io.github.thisisthepy.dsa.agent.FakeActions
import io.github.thisisthepy.dsa.agent.RecordingLog
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class FrameworkTurnSizesTest {
    @Test
    fun fr30_the_framework_is_given_the_size_a_task_turns_to() {
        val actions = FakeActions().apply { turnSizes = true }
        val sizes = FrameworkTurnSizes(actions, RecordingLog())
        // 3DMark's portrait first screen: a landscape launcher that starts on it takes the
        // window's size on its side before it is first laid out.
        sizes.give(30, 1197, 671)
        // The window is maximized: no turn.
        sizes.give(30, 0, 0)
        assertEquals(listOf(Triple(30, 1197, 671), Triple(30, 0, 0)), actions.turned)
    }

    @Test
    fun fr30_an_image_without_the_change_is_not_asked() {
        val actions = FakeActions()
        val log = RecordingLog()
        val sizes = FrameworkTurnSizes(actions, log)
        sizes.give(30, 1197, 671)
        sizes.give(30, 671, 1197)
        assertTrue(actions.turned.isEmpty())
        assertEquals(1, log.lines.count { it.contains("cannot give a task its turned size") })
    }
}
