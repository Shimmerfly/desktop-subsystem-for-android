package io.github.thisisthepy.dsa.agent.memory

import io.github.thisisthepy.dsa.agent.FakeScheduler
import io.github.thisisthepy.dsa.agent.RecordingLog
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** The records of an earlier agent, the installed packages, and what the script was asked. */
private class FakeSpeedUndoPort(vararg compiled: Pair<String, Long>) : SpeedUndoPort {
    val records = linkedMapOf(*compiled)
    val installed = linkedMapOf(*compiled)
    val asked = mutableListOf<String>()
    var finished = 0
    var answer: (String, String) -> Unit = { _, _ -> }

    override fun compiled(): Map<String, Long> = LinkedHashMap(records)

    override fun updatedAt(packageName: String): Long? = installed[packageName]

    override fun ask(packageName: String, onAnswer: (packageName: String, result: String) -> Unit) {
        asked += packageName
        answer = onAnswer
    }

    override fun drop(packageName: String) {
        records.remove(packageName)
    }

    override fun finish() {
        finished++
    }
}

class SpeedUndoTest {
    private val scheduler = FakeScheduler()

    private fun agent(port: SpeedUndoPort) = SpeedUndo(port, scheduler, RecordingLog(), clock = { scheduler.now })

    private fun idle(undo: SpeedUndo) {
        undo.screen(false)
        scheduler.advance(SpeedUndo.QUIET_MILLIS)
    }

    @Test
    fun nfr1_each_app_compiled_with_speed_goes_back_once_one_at_a_time() {
        val port = FakeSpeedUndoPort(MUSIC to 100L, NOTES to 200L)
        val undo = agent(port)
        idle(undo)
        assertEquals(listOf(MUSIC), port.asked)
        // While the script runs, nothing waits on a clock and nothing else is asked.
        assertEquals(0, scheduler.waiting)
        scheduler.advance(60 * 60_000L)
        assertEquals(listOf(MUSIC), port.asked)
        // The next is asked for before the answer returns, which the script waits for.
        port.answer(MUSIC, "lowered")
        assertEquals(listOf(MUSIC, NOTES), port.asked)
        assertEquals(setOf(NOTES), port.records.keys.toSet())
        // Something else had compiled it since: the script left it alone, and it is done too.
        port.answer(NOTES, "kept")
        assertTrue(port.records.isEmpty())
        assertEquals(1, port.finished)
        // Never again, in this run of the agent or the next.
        undo.screen(true)
        idle(undo)
        idle(agent(port))
        assertEquals(listOf(MUSIC, NOTES), port.asked)
    }

    @Test
    fun nfr1_a_new_install_asks_for_nothing_and_waits_for_nothing() {
        val port = FakeSpeedUndoPort()
        val undo = agent(port)
        undo.screen(false)
        undo.power(acOnline = false, batteryPresent = true, powerSaver = false)
        undo.power(acOnline = true, batteryPresent = true, powerSaver = false)
        assertEquals(0, scheduler.waiting)
        scheduler.advance(60 * 60_000L)
        assertTrue(port.asked.isEmpty())
    }

    @Test
    fun nfr1_the_way_back_waits_for_no_window_for_5_minutes_and_for_ac_power() {
        val port = FakeSpeedUndoPort(MUSIC to 100L)
        val undo = agent(port)
        scheduler.advance(60 * 60_000L)
        undo.screen(false)
        scheduler.advance(SpeedUndo.QUIET_MILLIS - 1)
        // A window opens just before the time is up, and the time starts again after it.
        undo.screen(true)
        assertEquals(0, scheduler.waiting)
        undo.screen(false)
        scheduler.advance(SpeedUndo.QUIET_MILLIS - 1)
        assertTrue(port.asked.isEmpty())
        undo.power(acOnline = false, batteryPresent = true, powerSaver = false)
        scheduler.advance(60 * 60_000L)
        undo.power(acOnline = true, batteryPresent = true, powerSaver = true)
        scheduler.advance(60 * 60_000L)
        assertTrue(port.asked.isEmpty())
        // A desktop without a battery counts as on AC power.
        undo.power(acOnline = false, batteryPresent = false, powerSaver = false)
        scheduler.runDue()
        assertEquals(listOf(MUSIC), port.asked)
    }

    @Test
    fun nfr1_an_answer_while_a_window_is_shown_asks_for_the_next_only_once_idle_again() {
        val port = FakeSpeedUndoPort(MUSIC to 100L, NOTES to 200L)
        val undo = agent(port)
        idle(undo)
        undo.screen(true)
        port.answer(MUSIC, "lowered")
        scheduler.advance(60 * 60_000L)
        assertEquals(listOf(MUSIC), port.asked)
        idle(undo)
        assertEquals(listOf(MUSIC, NOTES), port.asked)
    }

    @Test
    fun nfr1_an_app_updated_or_removed_since_and_the_google_apps_are_dropped_unasked() {
        val port = FakeSpeedUndoPort(MUSIC to 100L, NOTES to 200L, STORE to 300L)
        port.installed[MUSIC] = 900L
        port.installed.remove(NOTES)
        idle(agent(port))
        assertTrue(port.asked.isEmpty())
        assertTrue(port.records.isEmpty())
        assertEquals(1, port.finished)
    }

    @Test
    fun nfr1_a_compile_that_failed_or_was_cut_short_goes_on_when_the_agent_starts_again() {
        val port = FakeSpeedUndoPort(MUSIC to 100L, NOTES to 200L)
        val undo = agent(port)
        idle(undo)
        // The first fails: the next goes, and it is not asked for again in this run.
        port.answer(MUSIC, "failed")
        assertEquals(listOf(MUSIC, NOTES), port.asked)
        undo.screen(true)
        idle(undo)
        assertEquals(listOf(MUSIC, NOTES), port.asked)
        // The second never answers: the guest stopped. Both are kept, and asked for next time.
        assertEquals(setOf(MUSIC, NOTES), port.records.keys.toSet())
        assertEquals(0, port.finished)
        idle(agent(port))
        port.answer(MUSIC, "lowered")
        port.answer(NOTES, "kept")
        assertEquals(listOf(MUSIC, NOTES, MUSIC, NOTES), port.asked)
        assertTrue(port.records.isEmpty())
        assertEquals(1, port.finished)
    }

    private companion object {
        const val MUSIC = "com.spotify.music"
        const val NOTES = "org.example.notes"
        const val STORE = "com.android.vending"
    }
}
