package io.github.thisisthepy.dsa.agent.memory

import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.Scheduler
import io.github.thisisthepy.dsa.agent.gapps.GoogleAppsCompile

/** The guest's side of [SpeedUndo]. */
interface SpeedUndoPort {
    /**
     * The apps an earlier agent compiled with speed, each with when the install or update it
     * compiled was made. Empty where no earlier agent kept any.
     */
    fun compiled(): Map<String, Long>

    /** When the package was last installed or updated, or null when it is not installed. */
    fun updatedAt(packageName: String): Long?

    /**
     * Asks the image's script to compile the package back from speed. The script's answer, the
     * package and a result, is handed to [onAnswer] on the agent's thread.
     */
    fun ask(packageName: String, onAnswer: (packageName: String, result: String) -> Unit)

    /** Drops what was kept of the package, for good. */
    fun drop(packageName: String)

    /** Nothing is left: drops all that was kept, and listens for no answer any more. */
    fun finish()

    companion object {
        /** No earlier agent compiled anything. */
        val NONE = object : SpeedUndoPort {
            override fun compiled(): Map<String, Long> = emptyMap()
            override fun updatedAt(packageName: String): Long? = null
            override fun ask(packageName: String, onAnswer: (packageName: String, result: String) -> Unit) = Unit
            override fun drop(packageName: String) = Unit
            override fun finish() = Unit
        }
    }
}

/**
 * Takes the apps an earlier version of the agent compiled with ART's speed filter back to
 * speed-profile, once.
 *
 * That version compiled the apps the user opened with speed, which costs an open app hundreds
 * of MiB, and kept a record of each. Android never takes an app back by itself: it compiles
 * again only for a better filter than the app has, and speed is better than speed-profile. So
 * each app in the record is compiled again while the guest is idle: no window shown for
 * [QUIET_MILLIS], AC power (or no battery), the battery saver off; one at a time. Its record is
 * then dropped, and once none is left nothing here runs again. A new install has no record, so
 * on it nothing is asked, posted or listened for.
 *
 * An app updated or removed since is dropped from the record unasked: its update was compiled
 * Android's way. The script leaves an app alone that something else has compiled since. One
 * whose compile fails, or is cut short, keeps its record and is asked for again the next time
 * the agent starts. Google Play services and the Play Store are gapps-compile.sh's, which
 * compiles them without an app image.
 *
 * This and all that only it uses (AndroidSpeedUndo, app-compile.sh, its init service and its
 * property) can be deleted once no install of 1.1.1 or earlier is updated any more.
 *
 * Not thread safe: every method runs on the agent's scheduler thread.
 */
class SpeedUndo(
    private val port: SpeedUndoPort,
    private val scheduler: Scheduler,
    private val log: Log,
    private val clock: () -> Long,
) {
    /** The apps still to take back, read the first time no window is shown. */
    private val left: MutableMap<String, Long> by lazy {
        try {
            port.compiled().toMutableMap().also { if (it.isEmpty()) port.finish() }
        } catch (e: Exception) {
            log.warn("could not read which apps were compiled with speed; they are looked at again when the agent starts", e)
            mutableMapOf()
        }
    }
    private var screenOn = true
    private var screenOffAt = 0L
    private var powerAllows = true

    /** The app the script was asked for and has not answered for. */
    private var inFlight: String? = null

    /** The apps asked for since the agent started, or that could not be. */
    private val tried = HashSet<String>()

    /** What the wait for the quiet time is posted with, to cancel it. */
    private val quiet = Any()

    /** Takes whether the host shows any task window. */
    fun screen(on: Boolean) {
        if (on == screenOn) return
        screenOn = on
        if (!on) screenOffAt = clock()
        waitForQuiet()
    }

    /** Takes the host's power: a compile waits for AC power and the battery saver off. */
    fun power(acOnline: Boolean, batteryPresent: Boolean, powerSaver: Boolean) {
        val allows = (acOnline || !batteryPresent) && !powerSaver
        if (allows == powerAllows) return
        powerAllows = allows
        waitForQuiet()
    }

    private fun waitForQuiet() {
        scheduler.cancel(quiet)
        if (screenOn || !powerAllows || left.keys.all { it in tried }) return
        val wait = (QUIET_MILLIS - (clock() - screenOffAt)).coerceAtLeast(0)
        scheduler.postDelayed(wait, quiet) { next() }
    }

    private fun idle(): Boolean = !screenOn && powerAllows && clock() - screenOffAt >= QUIET_MILLIS

    /** Asks for the next app, if the guest is idle and none is being compiled. */
    private fun next() {
        if (inFlight != null || !idle()) return
        while (true) {
            val (packageName, compiled) = left.entries.firstOrNull { it.key !in tried } ?: return
            tried += packageName
            try {
                if (packageName in GoogleAppsCompile.PACKAGES || port.updatedAt(packageName) != compiled) {
                    drop(packageName)
                    continue
                }
                inFlight = packageName
                port.ask(packageName, ::answered)
                log.info("compiling $packageName back from speed while the guest is idle")
                return
            } catch (e: Exception) {
                inFlight = null
                log.warn("could not have $packageName compiled back from speed; it is tried again when the agent starts", e)
            }
        }
    }

    private fun answered(packageName: String, result: String) {
        log.info("compiling $packageName back from speed ended: $result")
        if (packageName == inFlight) inFlight = null
        if (result == LOWERED || result == KEPT) drop(packageName)
        // The script waits until this returns before it looks for another request, so the next
        // is asked for here and not later.
        if (idle()) next() else waitForQuiet()
    }

    private fun drop(packageName: String) {
        if (left.remove(packageName) == null) return
        try {
            port.drop(packageName)
            if (left.isEmpty()) port.finish()
        } catch (e: Exception) {
            log.warn("could not drop the record of $packageName's speed compile", e)
        }
    }

    companion object {
        /** How long no window must have been shown before a compile starts. */
        const val QUIET_MILLIS = 5 * 60_000L

        /** The script's answers (app-compile.sh) after which an app is done with. */
        const val LOWERED = "lowered"
        const val KEPT = "kept"
    }
}
