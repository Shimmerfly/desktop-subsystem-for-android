package io.github.thisisthepy.dsa.agent.platform

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.PowerManager
import android.os.SystemClock
import android.provider.Settings
import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.power.DevicePower

/**
 * The framework's power controls, all behind the DEVICE_POWER permission the platform key
 * gives the agent.
 *
 * The screen goes off and on through PowerManager.goToSleep and wakeUp, and battery saver
 * through setPowerSaveModeEnabled; none is in the SDK, so they are called by reflection.
 * The device idle controller has no binder method that forces deep idle, so the agent runs
 * its shell commands (`deviceidle force-idle`, and `activity kill-all`) over binder, as
 * `dumpsys` and `cmd` do. They work on a user build: they check the caller's permission, not
 * that it is the shell. The guest's SELinux policy lets system_server use the descriptors such
 * a call hands it.
 *
 * The battery is never set here: the health HAL reports it, and the battery service follows the
 * HAL only until something runs its `battery set` command.
 */
class AndroidDevicePower(private val context: Context, private val log: Log) : DevicePower {
    private val powerManager = context.getSystemService(PowerManager::class.java)

    override fun screenOff() {
        PowerManager::class.java.getMethod("goToSleep", Long::class.javaPrimitiveType)
            .invoke(powerManager, SystemClock.uptimeMillis())
    }

    override fun screenOn() {
        val now = SystemClock.uptimeMillis()
        try {
            PowerManager::class.java
                .getMethod("wakeUp", Long::class.javaPrimitiveType, Int::class.javaPrimitiveType, String::class.java)
                .invoke(powerManager, now, WAKE_REASON_APPLICATION, WAKE_DETAILS)
        } catch (e: NoSuchMethodException) {
            PowerManager::class.java.getMethod("wakeUp", Long::class.javaPrimitiveType).invoke(powerManager, now)
        }
    }

    override fun forceIdle() {
        // Deep idle may be off on a device with no battery; `force-idle` then only prints
        // that it cannot and exits 0, so it is turned on first and the result is checked.
        shell("deviceidle", "enable", "deep")
        shell("deviceidle", "force-idle", "deep")
        val deadline = SystemClock.uptimeMillis() + IDLE_WAIT_MILLIS
        while (!isDeviceIdle()) {
            if (SystemClock.uptimeMillis() >= deadline) {
                error("deviceidle force-idle deep was accepted but the device is not idle after $IDLE_WAIT_MILLIS ms")
            }
            Thread.sleep(100)
        }
        log.info("device is in deep idle")
    }

    override fun unforceIdle() {
        shell("deviceidle", "unforce")
    }

    override fun killCachedApps() {
        shell("activity", "kill-all")
    }

    override fun isDeviceIdle(): Boolean = powerManager.isDeviceIdleMode

    override fun listenIdle(onChange: () -> Unit) {
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) = onChange()
        }
        context.registerReceiver(
            receiver,
            IntentFilter(PowerManager.ACTION_DEVICE_IDLE_MODE_CHANGED),
            Context.RECEIVER_NOT_EXPORTED,
        )
    }

    /**
     * The guest's power manager (framework patch 0029) tells the agent each time a wake that
     * began in deep idle ends there, with a broadcast to the agent's package that only a holder of
     * DEVICE_POWER receives. The receiver takes it from the system alone: it is not exported, and
     * the sender must hold DEVICE_POWER too. On a framework without the patch nothing comes.
     */
    override fun listenDozeWakeEnded(onEnded: () -> Unit) {
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) = onEnded()
        }
        context.registerReceiver(
            receiver,
            IntentFilter(ACTION_DOZE_WAKE_ENDED),
            DEVICE_POWER,
            null,
            Context.RECEIVER_NOT_EXPORTED,
        )
    }

    override fun setPowerSaver(on: Boolean) {
        PowerManager::class.java.getMethod("setPowerSaveModeEnabled", Boolean::class.javaPrimitiveType)
            .invoke(powerManager, on)
    }

    /**
     * Sets the lowest and highest refresh rate the framework may choose (the settings the
     * "smooth display" switch of a phone writes) both to [hz]. The display manager follows
     * them at once and has SurfaceFlinger switch the display to the hwcomposer's configuration
     * at that rate. They are hidden system settings, which WRITE_SECURE_SETTINGS lets the
     * agent write.
     */
    override fun setRefreshRate(hz: Int) {
        val resolver = context.contentResolver
        val rate = hz.toFloat()
        // Each step keeps the lowest at or below the highest: going down the lowest moves
        // first, going up the highest.
        if (rate < currentRate(resolver, MIN_REFRESH_RATE)) {
            Settings.System.putFloat(resolver, MIN_REFRESH_RATE, rate)
            Settings.System.putFloat(resolver, PEAK_REFRESH_RATE, rate)
        } else {
            Settings.System.putFloat(resolver, PEAK_REFRESH_RATE, rate)
            Settings.System.putFloat(resolver, MIN_REFRESH_RATE, rate)
        }
    }

    private fun currentRate(resolver: android.content.ContentResolver, name: String): Float =
        Settings.System.getFloat(resolver, name, 0f)

    /**
     * Sets the guest's wall clock through the alarm manager (SET_TIME), which also moves the
     * kernel's clock and tells apps the time changed, so their alarms are right again.
     */
    override fun setTime(unixTimeMillis: Long) {
        context.getSystemService(android.app.AlarmManager::class.java).setTime(unixTimeMillis)
    }

    /**
     * Through PowerManager.shutdown, which is not in the SDK, and which REBOOT lets the agent
     * call: nobody is asked, and it does not wait. It is given no reason: init checks /data's
     * file system before it powers off when the reason says a person asked, which after a
     * clean unmount only makes the stop longer.
     */
    override fun shutDown() {
        PowerManager::class.java
            .getMethod("shutdown", Boolean::class.javaPrimitiveType, String::class.java, Boolean::class.javaPrimitiveType)
            .invoke(powerManager, false, null, false)
    }

    /**
     * Runs a system service's shell command, as `cmd <service> <args>` would, and throws with
     * what it printed when it fails.
     */
    private fun shell(service: String, vararg args: String) {
        val output = serviceShell(service, *args)
        if (output.isNotEmpty()) log.info("$service ${args.joinToString(" ")}: $output")
    }

    private companion object {
        // PowerManager.WAKE_REASON_APPLICATION
        const val WAKE_REASON_APPLICATION = 2
        const val WAKE_DETAILS = "io.github.thisisthepy.dsa.agent:window shown"
        const val IDLE_WAIT_MILLIS = 3000L
        /** What framework patch 0029 sends, and the permission its receiver must hold. */
        const val ACTION_DOZE_WAKE_ENDED = "io.github.thisisthepy.dsa.agent.action.DOZE_WAKE_ENDED"
        const val DEVICE_POWER = "android.permission.DEVICE_POWER"
        // Settings.System.MIN_REFRESH_RATE and PEAK_REFRESH_RATE, hidden from the SDK.
        const val MIN_REFRESH_RATE = "min_refresh_rate"
        const val PEAK_REFRESH_RATE = "peak_refresh_rate"
    }
}
