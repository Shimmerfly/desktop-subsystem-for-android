package io.github.thisisthepy.dsa.agent.power

import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.control.v1.DeviceIdle
import io.github.thisisthepy.dsa.control.v1.DozeWakeEnded
import io.github.thisisthepy.dsa.control.v1.Envelope
import io.github.thisisthepy.dsa.control.v1.HostMemory
import io.github.thisisthepy.dsa.control.v1.HostSleep
import io.github.thisisthepy.dsa.control.v1.PowerState

/**
 * The guest's side of the lifecycle. The guest has no screen and no battery of its own, so
 * Doze never starts by itself: the host says when no task window is shown, and the agent
 * turns the display off and forces the device into deep idle. When the host says a window is
 * shown again, the agent lets the device out of idle and turns the display on, and keeps it on
 * until the host says no window is shown, even on battery, where Android's own timeout would
 * turn it off. The host's
 * battery saver becomes the guest's, and the display refreshes at the rate the host says,
 * which its battery saver caps at 60 Hz.
 *
 * The host's battery is not the agent's to follow. The guest's health HAL hears the same power
 * frames and is the device's battery, which Android's battery service follows; a host without
 * a battery is a full battery on AC power there. The HAL cannot turn battery saver on or off,
 * so that alone stays here.
 *
 * Battery saver is the host's alone: when the agent starts it has Android stop turning saver on
 * or off by itself (its automatic trigger and its sticky auto-disable, which posts a "battery
 * saver turned off" notice each time the device is charged enough).
 *
 * The agent tells the host whether the device is in deep idle whenever it changes, so the
 * host knows when the guest is dozing. The host takes it not to be when the agent connects.
 * It also tells the host each time a wake that began in deep idle (an alarm, a push) ends
 * there, as the guest's power manager says, so the host can take back the memory the wake
 * read again.
 *
 * Apps the user has closed stay as cached processes until the guest runs short of memory,
 * which an idle guest never does. So when it goes to sleep with no task open, the agent ends
 * them; the next start of such an app is a cold one. A minimized task's app is cached too, and
 * keeps its state, so nothing is ended while any task is open.
 *
 * When the host says it is short of memory, the cached apps are ended whether tasks are open
 * or not, as a phone's low memory killer would end them first.
 *
 * When the host stops Android, the agent has Android shut itself down, so that apps and the
 * system's services save what they hold and /data is unmounted before the device powers off.
 *
 * Every method runs on the agent's one thread.
 */
class Lifecycle(
    private val power: DevicePower,
    private val send: (ByteArray) -> Boolean,
    private val log: Log,
    private val hasOpenTasks: () -> Boolean = { true },
    /** Told when the guest went into Doze or ended its cached apps, which changes its memory. */
    private val memoryChanged: () -> Unit = {},
    /** Told when the host's word turned the screen on or off. */
    private val screenChanged: (Boolean) -> Unit = {},
) {
    private var screenOn = true
    private var reported = false

    /**
     * What battery saver was last set to: the host's saver, and whether the host is on AC power.
     * Android's own state machine refuses to turn saver on while the device is plugged in and
     * turns a sticky one off when it is, so the saver is set again only when one of the two
     * changed, not on every power frame (the battery percentage changes them all the time).
     */
    private var saverApplied: Pair<Boolean, Boolean>? = null

    /** Starts following the device's idle state; [post] runs work on the agent's thread. */
    fun start(post: (() -> Unit) -> Unit) {
        attempt("leaving battery saver to the host") { power.holdBatterySaverToHost() }
        try {
            power.listenIdle { post(::report) }
        } catch (e: Exception) {
            log.warn("cannot follow the device's idle state; the host hears of it only when the screen changes", e)
        }
        try {
            power.listenDozeWakeEnded { post(::dozeWakeEnded) }
        } catch (e: Exception) {
            log.warn("cannot hear when a wake in Doze ends; the host does not hear of it", e)
        }
    }

    /**
     * The host takes the screen to be on and the device not to be idle when the agent
     * connects, so a screen left off by the last connection comes on, and an idle device is
     * reported.
     */
    fun connected() {
        reported = false
        if (!screenOn) {
            screen(true)
        } else {
            keepScreenOn(true)
            report()
        }
    }

    /**
     * Android's own screen-off timeout still runs while a window is shown. On a host on AC power
     * the guest's stay-on-while-plugged-in setting holds it off; on battery it would put the
     * device to sleep a minute after the last input, and the host's windows would stop drawing.
     */
    private fun keepScreenOn(on: Boolean) {
        val what = if (on) "keeping the screen on while a window is shown" else "letting the screen go off"
        attempt(what) { power.keepScreenOn(on) }
    }

    /** Acts on the frame if it is the host's word on the screen or its power. */
    fun handle(envelope: Envelope): Boolean {
        when (envelope.bodyCase) {
            Envelope.BodyCase.SCREEN_STATE -> screen(envelope.screenState.on)
            Envelope.BodyCase.POWER_STATE -> follow(envelope.powerState)
            Envelope.BodyCase.DISPLAY_REFRESH -> refresh(envelope.displayRefresh.hz)
            Envelope.BodyCase.HOST_MEMORY -> hostMemory(envelope.hostMemory)
            Envelope.BodyCase.HOST_SLEEP -> hostSleep(envelope.hostSleep)
            Envelope.BodyCase.POWER_OFF -> powerOff()
            Envelope.BodyCase.GUEST_DISK_SPACE_QUERY -> hostVolumeChanged()
            else -> return false
        }
        return true
    }

    private fun screen(on: Boolean) {
        if (on) {
            attempt("letting the device out of Doze") { power.unforceIdle() }
            attempt("turning the screen on") { power.screenOn() }
            keepScreenOn(true)
            log.info("screen on: a task window is shown")
        } else {
            keepScreenOn(false)
            attempt("turning the screen off") { power.screenOff() }
            attempt("putting the device into Doze") {
                power.forceIdle()
                log.info("putting the device into Doze: done")
            }
            if (!hasOpenTasks()) attempt("ending cached apps") { power.killCachedApps() }
            log.info("screen off: no task window is shown")
        }
        screenOn = on
        screenChanged(on)
        report()
        if (!on) attempt("reporting the guest's memory") { memoryChanged() }
    }

    private fun hostMemory(memory: HostMemory) {
        if (!memory.low) {
            log.info("the host has memory to spare again")
            return
        }
        log.info("the host is short of memory: ending cached apps")
        attempt("ending cached apps") { power.killCachedApps() }
        attempt("reporting the guest's memory") { memoryChanged() }
    }

    /** /data is as large as the host's volume and has free what that has, and that changed. */
    private fun hostVolumeChanged() {
        attempt("having Android look at its storage") { power.checkStorage() }
    }

    /**
     * The host sleeps, woke, or had its clock set. Its screen word comes separately, and the
     * control daemon writes the guest's data before it sleeps. Without `asleep` the message
     * carries the host's clock: on waking (the guest's stood still or drifted while the host
     * slept) and when the host's clock was set while it was awake. The guest's clock is set to
     * it; nothing else changes.
     */
    private fun hostSleep(sleep: HostSleep) {
        if (sleep.asleep) {
            log.info("the host is going to sleep")
            return
        }
        if (sleep.hostUnixTimeMs <= 0L) return
        log.info("setting the clock to the host's")
        attempt("setting the clock") { power.setTime(sleep.hostUnixTimeMs) }
    }

    /**
     * The host stops Android. If Android will not shut down, the host asks the control daemon
     * next, which has init do it.
     */
    private fun powerOff() {
        log.info("the host stops Android: shutting down")
        attempt("shutting Android down") { power.shutDown() }
    }

    /**
     * The host's display refresh rate: its fastest monitor's, at most 60 Hz while its battery
     * saver is on. A rate of 0 says nothing and changes nothing.
     */
    private fun refresh(hz: Int) {
        if (hz <= 0) return
        log.info("the display refreshes at $hz Hz")
        attempt("setting the display's refresh rate") { power.setRefreshRate(hz) }
    }

    /**
     * Follows the host's battery saver. The battery fields of the frame are the health HAL's:
     * setting them here as well would stop the battery service from following the HAL.
     */
    private fun follow(state: PowerState) {
        val wanted = state.powerSaver to state.acOnline
        if (wanted == saverApplied) return
        try {
            power.setPowerSaver(state.powerSaver)
            saverApplied = wanted
        } catch (e: Exception) {
            log.warn("setting battery saver failed", e)
        }
    }

    /** Tells the host whether the device is in deep idle, if that changed since it was told. */
    private fun report() {
        val idle = try {
            power.isDeviceIdle()
        } catch (e: Exception) {
            log.warn("reading the device's idle state failed", e)
            return
        }
        if (idle == reported) return
        val frame = Envelope.newBuilder().setDeviceIdle(DeviceIdle.newBuilder().setIdle(idle)).build().toByteArray()
        if (send(frame)) reported = idle
    }

    /**
     * A wake that began in deep idle ended there: an alarm or a push woke the guest, and the last
     * wake lock is gone. The host, with no app window open, takes back the memory the wake read
     * again. It is passed on as it comes, once per wake; nothing is sent while the guest sleeps.
     */
    private fun dozeWakeEnded() {
        send(Envelope.newBuilder().setDozeWakeEnded(DozeWakeEnded.getDefaultInstance()).build().toByteArray())
    }

    private fun attempt(what: String, action: () -> Unit) {
        try {
            action()
        } catch (e: Exception) {
            log.warn("$what failed", e)
        }
    }
}
