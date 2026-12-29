package io.github.thisisthepy.dsa.agent.power

/**
 * The framework's power controls the agent uses: the screen, Doze and battery saver.
 *
 * The battery itself is not among them. The guest's health HAL (dsa-power) is the device's
 * battery: it reports the host's power to Android's battery service, which follows it. A second
 * writer would stop the battery service from following the HAL (its `battery set` command does).
 */
interface DevicePower {
    /** Turns the display off, as the power button does. */
    fun screenOff()

    /** Turns the display on and wakes the device. */
    fun screenOn()

    /**
     * Keeps the display on while [on], so Android's own screen-off timeout does not turn it off
     * under a shown window; it otherwise runs on a host on battery. Taking it twice, or letting
     * go of it twice, changes nothing.
     */
    fun keepScreenOn(on: Boolean)

    /** Puts the device into Doze's deep idle state now, whatever its battery says. */
    fun forceIdle()

    /** Lets the device leave the idle state it was forced into. */
    fun unforceIdle()

    /** Ends the cached processes of apps, which start again when something needs them. */
    fun killCachedApps()

    /**
     * Has Android look at its storage now, not at its next look, up to a minute later: it frees
     * caches when little is free, and says that storage is low, or no longer is.
     */
    fun checkStorage()

    /** Whether the device is in Doze's deep idle state now. */
    fun isDeviceIdle(): Boolean

    /** Calls [onChange], on any thread, whenever the device enters or leaves deep idle. */
    fun listenIdle(onChange: () -> Unit)

    /**
     * Calls [onEnded], on any thread, each time a wake that began while the device was in deep
     * idle ends there: the power manager let go of the last wake lock that kept the CPU up. It is
     * called once per such wake, never while the device sleeps.
     */
    fun listenDozeWakeEnded(onEnded: () -> Unit)

    /** Turns battery saver on or off. */
    fun setPowerSaver(on: Boolean)

    /**
     * Has Android leave battery saver to [setPowerSaver]: no automatic turn-on at a low charge,
     * and no turn-off, nor a notice of it, when the device is charged enough while plugged in.
     */
    fun holdBatterySaverToHost()

    /**
     * Holds the display at [hz]: the framework's refresh rate range becomes that one rate, so
     * the display switches to it at once, without a restart.
     */
    fun setRefreshRate(hz: Int)

    /** Sets the device's wall clock to [unixTimeMillis], in milliseconds since the Unix epoch. */
    fun setTime(unixTimeMillis: Long)

    /**
     * Shuts Android down and powers the device off, as a phone's power menu does but without
     * asking: apps and the system's services are told and save what they hold, and /data is
     * unmounted. It returns at once; the shutdown goes on by itself.
     */
    fun shutDown()

    companion object {
        /** For an agent without power controls, as in tests that do not look at power. */
        val NONE = object : DevicePower {
            override fun screenOff() = Unit
            override fun screenOn() = Unit
            override fun keepScreenOn(on: Boolean) = Unit
            override fun forceIdle() = Unit
            override fun unforceIdle() = Unit
            override fun killCachedApps() = Unit
            override fun checkStorage() = Unit
            override fun isDeviceIdle() = false
            override fun listenIdle(onChange: () -> Unit) = Unit
            override fun listenDozeWakeEnded(onEnded: () -> Unit) = Unit
            override fun setPowerSaver(on: Boolean) = Unit
            override fun holdBatterySaverToHost() = Unit
            override fun setRefreshRate(hz: Int) = Unit
            override fun setTime(unixTimeMillis: Long) = Unit
            override fun shutDown() = Unit
        }
    }
}
