package io.github.thisisthepy.dsa.agent.power

import io.github.thisisthepy.dsa.agent.AGENT
import io.github.thisisthepy.dsa.agent.Agent
import io.github.thisisthepy.dsa.agent.FakeActions
import io.github.thisisthepy.dsa.agent.FakeEndpoint
import io.github.thisisthepy.dsa.agent.FakeInjector
import io.github.thisisthepy.dsa.agent.FakeLocator
import io.github.thisisthepy.dsa.agent.FakeScheduler
import io.github.thisisthepy.dsa.agent.FakeTasks
import io.github.thisisthepy.dsa.agent.FakeWindowing
import io.github.thisisthepy.dsa.agent.RecordingLog
import io.github.thisisthepy.dsa.control.v1.DisplayRefresh
import io.github.thisisthepy.dsa.control.v1.Envelope
import io.github.thisisthepy.dsa.control.v1.HostMemory
import io.github.thisisthepy.dsa.control.v1.HostSleep
import io.github.thisisthepy.dsa.control.v1.PowerOff
import io.github.thisisthepy.dsa.control.v1.PowerState
import io.github.thisisthepy.dsa.control.v1.ScreenState
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** The framework's power controls: records what the agent asked of them. */
class FakePower : DevicePower {
    val calls = mutableListOf<String>()
    var idle = false
    var saver: Boolean? = null
    var failing = false
    private var onIdle: (() -> Unit)? = null

    override fun screenOff() {
        calls += "screenOff"
    }

    override fun screenOn() {
        calls += "screenOn"
    }

    override fun forceIdle() {
        calls += "forceIdle"
        if (failing) throw IllegalStateException("deviceidle force-idle failed")
        // The device idle controller enters deep idle at once and says so.
        idle = true
        onIdle?.invoke()
    }

    override fun unforceIdle() {
        calls += "unforceIdle"
        idle = false
        onIdle?.invoke()
    }

    var killedCached = 0

    override fun killCachedApps() {
        killedCached++
    }

    override fun isDeviceIdle() = idle

    override fun listenIdle(onChange: () -> Unit) {
        onIdle = onChange
    }

    private var onWakeEnded: (() -> Unit)? = null

    override fun listenDozeWakeEnded(onEnded: () -> Unit) {
        onWakeEnded = onEnded
    }

    /** The power manager let go of the last wake lock of a wake that began in deep idle. */
    fun dozeWakeEnded() {
        onWakeEnded?.invoke()
    }

    val times = mutableListOf<Long>()

    override fun setTime(unixTimeMillis: Long) {
        times += unixTimeMillis
    }

    override fun shutDown() {
        calls += "shutDown"
        if (failing) throw SecurityException("android.permission.REBOOT")
    }

    override fun setPowerSaver(on: Boolean) {
        saver = on
    }

    val refreshRates = mutableListOf<Int>()

    override fun setRefreshRate(hz: Int) {
        refreshRates += hz
    }

    /** The device leaves deep idle for a maintenance window, or enters it again. */
    fun idleChanged(idle: Boolean) {
        this.idle = idle
        onIdle?.invoke()
    }
}

class LifecycleTest {
    private val scheduler = FakeScheduler()
    private val locator = FakeLocator()
    private val daemon = FakeEndpoint()
    private val log = RecordingLog()
    private val power = FakePower()

    private fun started(): Agent {
        locator.up = daemon
        val agent = Agent(
            AGENT, FakeTasks(), FakeActions(), locator, FakeWindowing(), FakeInjector(), scheduler, log,
            power = power,
        )
        agent.start()
        scheduler.runDue()
        return agent
    }

    private fun screen(on: Boolean) {
        daemon.deliver(Envelope.newBuilder().setScreenState(ScreenState.newBuilder().setOn(on)).build().toByteArray())
        scheduler.runDue()
    }

    private fun idleReports(): List<Boolean> =
        daemon.sentMessages().filter { it.hasDeviceIdle() }.map { it.deviceIdle.idle }

    @Test
    fun nfr1_going_to_sleep_with_no_task_open_ends_cached_apps() {
        started()

        screen(false)

        assertEquals(1, power.killedCached)
    }

    @Test
    fun fr10_waking_from_host_sleep_sets_the_guests_clock_to_the_hosts() {
        val lifecycle = Lifecycle(power, { true }, log)
        fun sleep(asleep: Boolean, ms: Long) =
            Envelope.newBuilder().setHostSleep(HostSleep.newBuilder().setAsleep(asleep).setHostUnixTimeMs(ms)).build()

        // Going to sleep changes neither the clock nor the screen: the screen has its own word.
        assertTrue(lifecycle.handle(sleep(true, 0)))
        assertEquals(emptyList<Long>(), power.times)
        assertEquals(emptyList<String>(), power.calls)

        assertTrue(lifecycle.handle(sleep(false, 1_700_000_000_000)))
        assertEquals(listOf(1_700_000_000_000L), power.times)
        assertEquals(emptyList<String>(), power.calls)
    }

    @Test
    fun fr2_the_host_stopping_android_shuts_it_down() {
        val lifecycle = Lifecycle(power, { true }, log)
        val stop = Envelope.newBuilder().setPowerOff(PowerOff.getDefaultInstance()).build()

        assertTrue(lifecycle.handle(stop))
        assertEquals(listOf("shutDown"), power.calls)

        // A shutdown the framework refuses does not end the agent: the host asks another way.
        power.failing = true
        assertTrue(lifecycle.handle(stop))
        assertEquals(listOf("shutDown", "shutDown"), power.calls)
    }

    @Test
    fun nfr2_a_host_short_of_memory_ends_cached_apps_even_with_tasks_open() {
        val lifecycle = Lifecycle(power, { true }, log, hasOpenTasks = { true })

        assertTrue(lifecycle.handle(Envelope.newBuilder().setHostMemory(HostMemory.newBuilder().setLow(true)).build()))
        assertEquals(1, power.killedCached)

        // The end of the shortage ends nothing more, and the screen is left as it was.
        assertTrue(lifecycle.handle(Envelope.newBuilder().setHostMemory(HostMemory.newBuilder().setLow(false)).build()))
        assertEquals(1, power.killedCached)
        assertEquals(emptyList<String>(), power.calls)
    }

    @Test
    fun nfr1_a_minimized_task_keeps_cached_apps_alive() {
        val lifecycle = Lifecycle(power, { true }, log, hasOpenTasks = { true })

        lifecycle.handle(Envelope.newBuilder().setScreenState(ScreenState.newBuilder().setOn(false)).build())

        assertEquals(0, power.killedCached)
        assertTrue(power.calls.contains("forceIdle"))
    }

    @Test
    fun fr10_screen_off_from_the_host_turns_the_display_off_and_forces_doze() {
        started()
        // Nothing is said while the device is awake, as the host takes it to be.
        assertEquals(emptyList<Boolean>(), idleReports())

        screen(false)

        assertEquals(listOf("screenOff", "forceIdle"), power.calls)
        assertEquals(listOf(true), idleReports())
    }

    @Test
    fun fr10_doze_that_took_hold_is_logged_and_reported_in_the_same_turn() {
        started()
        screen(false)
        assertTrue(log.lines.any { it.contains("putting the device into Doze: done") })
        assertEquals(listOf(true), idleReports())
    }

    @Test
    fun fr10_screen_on_from_the_host_lets_the_device_out_of_doze_and_wakes_it() {
        started()
        screen(false)
        power.calls.clear()

        screen(true)

        assertEquals(listOf("unforceIdle", "screenOn"), power.calls)
        assertEquals(listOf(true, false), idleReports())
    }

    @Test
    fun fr10_maintenance_windows_in_doze_are_reported_as_they_happen() {
        started()
        screen(false)
        power.idleChanged(false)
        scheduler.runDue()
        power.idleChanged(true)
        scheduler.runDue()
        assertEquals(listOf(true, false, true), idleReports())
    }

    @Test
    fun nfr1_each_wake_that_ends_in_doze_is_told_to_the_host_once() {
        started()
        screen(false)
        fun wakesEnded() = daemon.sentMessages().count { it.hasDozeWakeEnded() }

        // No wake, nothing told.
        scheduler.runDue()
        assertEquals(0, wakesEnded())

        // Two alarms, each ending its wake: one message each, on the agent's thread.
        power.dozeWakeEnded()
        assertEquals(0, wakesEnded())
        scheduler.runDue()
        assertEquals(1, wakesEnded())
        power.dozeWakeEnded()
        scheduler.runDue()
        assertEquals(2, wakesEnded())

        // Nothing else is said for it: the Doze the host knows of stays as it was.
        assertEquals(listOf(true), idleReports())
    }

    @Test
    fun fr10_a_reconnecting_agent_turns_the_screen_it_left_off_back_on() {
        started()
        screen(false)
        locator.up = null
        daemon.die()
        scheduler.runDue()
        power.calls.clear()

        val restarted = FakeEndpoint()
        locator.up = restarted
        scheduler.advance(1000)

        // The host takes the screen to be on after a new connection.
        assertEquals(listOf("unforceIdle", "screenOn"), power.calls)
        assertEquals(emptyList<Boolean>(), restarted.sentMessages().filter { it.hasDeviceIdle() }.map { it.deviceIdle.idle })
    }

    private fun hostPower(state: PowerState.Builder) {
        daemon.deliver(Envelope.newBuilder().setPowerState(state).build().toByteArray())
        scheduler.runDue()
    }

    /**
     * The host's power in each case the guest's battery takes: a battery that discharges, one
     * that charges, one held on AC, one full on AC, and no battery (with the AC line known and
     * not known, since Windows may not know it on a computer without a battery).
     */
    private val hostPowers = mapOf(
        "a battery, discharging" to battery(ac = false, percent = 57),
        "a battery, charging" to battery(ac = true, percent = 40).setCharging(true),
        "a battery on AC, not charging" to battery(ac = true, percent = 80),
        "a battery on AC, full" to battery(ac = true, percent = 100),
        "no battery, on AC" to PowerState.newBuilder().setAcOnline(true).setBatteryPresent(false),
        "no battery, AC line not known" to PowerState.newBuilder().setAcOnline(false).setBatteryPresent(false),
    )

    private fun battery(ac: Boolean, percent: Int): PowerState.Builder =
        PowerState.newBuilder().setAcOnline(ac).setBatteryPresent(true).setBatteryPercent(percent)

    @Test
    fun fr10_the_hosts_battery_saver_becomes_the_guests_in_every_battery_case() {
        started()
        for ((case, state) in hostPowers) {
            for (saver in listOf(true, false)) {
                hostPower(state.clone().setPowerSaver(saver))
                assertEquals("$case, battery saver $saver", saver, power.saver)
            }
        }
    }

    @Test
    fun fr10_the_agent_leaves_the_battery_to_the_health_hal() {
        // The battery service follows the health HAL until something sets the battery itself
        // (its `battery set` command), so the agent's whole answer to the host's power, in every
        // battery case, is battery saver: nothing else on the device is touched.
        started()
        val before = log.lines.size
        for ((_, state) in hostPowers) hostPower(state.clone())

        assertEquals(emptyList<String>(), power.calls)
        assertEquals(0, power.killedCached)
        assertEquals(emptyList<Long>(), power.times)
        assertEquals(emptyList<Int>(), power.refreshRates)
        assertEquals(false, power.saver)
        assertTrue(log.lines.drop(before).none { it.startsWith("warn:") })
    }

    @Test
    fun fr10_battery_saver_caps_the_guest_refresh_rate() {
        started()
        fun refresh(hz: Int) {
            daemon.deliver(
                Envelope.newBuilder().setDisplayRefresh(DisplayRefresh.newBuilder().setHz(hz)).build().toByteArray(),
            )
            scheduler.runDue()
        }

        // A 120 Hz monitor, its battery saver on, then off: the display follows each rate.
        refresh(120)
        refresh(60)
        refresh(120)
        // A rate of 0 says nothing.
        refresh(0)

        assertEquals(listOf(120, 60, 120), power.refreshRates)
    }

    @Test
    fun nfr5_a_power_control_that_fails_is_logged_and_the_agent_goes_on() {
        started()
        power.failing = true

        screen(false)

        assertTrue(log.lines.any { it.startsWith("warn: putting the device into Doze failed") })
        assertEquals(emptyList<Boolean>(), idleReports())
        // The agent still acts on the next word from the host.
        screen(true)
        assertEquals("screenOn", power.calls.last())
    }
}
