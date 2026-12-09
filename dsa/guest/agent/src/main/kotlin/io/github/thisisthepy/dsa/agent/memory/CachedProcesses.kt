package io.github.thisisthepy.dsa.agent.memory

import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.Scheduler

/**
 * One app process as the activity manager lists it. [state] is the framework's process state
 * (the values of ActivityManager's PROCESS_STATE_* constants), [hasActivities] whether the
 * process holds any activity, and [persistent] whether the framework keeps it running.
 */
data class AppProcess(
    val pid: Int,
    val uid: Int,
    val name: String,
    val packages: List<String>,
    val state: Int,
    val persistent: Boolean = false,
    val hasActivities: Boolean = false,
)

/**
 * What the activity manager's own record of a process says, as `dumpsys activity processes`
 * prints it: the packages it runs ([packages]), the packages whose code it loaded
 * ([dependencies]), and the out-of-memory score it last applied ([setAdj]; null when the record
 * did not say).
 */
data class ProcessRecord(
    val pid: Int,
    val uid: Int,
    val name: String,
    val packages: Set<String>,
    val dependencies: Set<String>,
    val setAdj: Int?,
    val persistent: Boolean,
)

/** The guest's app processes, as far as ending idle cached ones needs them. */
interface BackgroundProcesses {
    /** The app processes running now, from the activity manager's list. */
    fun running(): List<AppProcess>

    /** The activity manager's records of every process; null when they could not be read. */
    fun records(): List<ProcessRecord>?

    /** The memory of [pids] (PSS and its swapped-out part); a process it cannot read is left out. */
    fun memory(pids: List<Int>): List<ProcessPss>

    /** The packages that run a foreground service now. */
    fun foregroundServicePackages(): Set<String>

    /**
     * The packages whose audio is playing now (an active player of theirs is started); null when
     * that cannot be read, and then no process that is still running a service is ended.
     */
    fun playingPackages(): Set<String>? = null

    /**
     * Has the activity manager end the background processes of [packageName], as
     * `ActivityManager.killBackgroundProcesses` does: those of its own and those that loaded
     * its code, whose score is at least the service level. Persistent processes are never among
     * them.
     */
    fun endBackground(packageName: String)

    /**
     * Calls [changed] from now on, from any thread, whenever an app process starts or ends, its
     * foreground activities or services change, or an app's uid moves across the service or the
     * perceptible level, with the uid concerned (-1 when not known). False when the activity
     * manager's changes cannot be followed, and then nothing calls it.
     */
    fun follow(changed: (uid: Int) -> Unit): Boolean = false

    /**
     * Calls the [follow] callback also when the process group of one of [processes] freezes or
     * thaws, which the activity manager does a few seconds after a process becomes cached:
     * for processes whose state the uid events do not show. Replaces the processes given last.
     */
    fun watchFreezes(processes: List<AppProcess>) = Unit
}

/**
 * Reads the records of `dumpsys activity processes`: each process's block starts with a line
 * `*APP* UID <uid> ProcessRecord{<hash> <pid>:<name>/<user>}` (`*PERS*` for a persistent
 * process) and holds `packageList={...}`, `packageDependencies={...}` and
 * `oom adj: ... set=<score>` lines. Null when no record is found, so text that changed shape
 * reads as unknown rather than as a guest without processes.
 */
object ProcessRecords {
    private val header = Regex("""^\s*\*(APP|PERS)\*\s+UID\s+(\d+)\s+ProcessRecord\{\S+\s+(\d+):([^/}\s]+)""")
    private val packageList = Regex("""^\s+packageList=\{([^}]*)\}""")
    private val dependencyList = Regex("""^\s+packageDependencies=\{([^}]*)\}""")
    private val oomAdj = Regex("""^\s+oom adj:.*\bset=(-?\d+)""")

    fun parse(text: String): List<ProcessRecord>? {
        val records = mutableListOf<ProcessRecord>()
        var current: ProcessRecord? = null
        for (line in text.lineSequence()) {
            val start = header.find(line)
            if (start != null) {
                current?.let { records.add(it) }
                val (kind, uid, pid, name) = start.destructured
                current = ProcessRecord(
                    pid = pid.toInt(),
                    uid = uid.toInt(),
                    name = name,
                    packages = emptySet(),
                    dependencies = emptySet(),
                    setAdj = null,
                    persistent = kind == "PERS",
                )
                continue
            }
            val record = current ?: continue
            // A record's lines are indented under its header; a line back at the section's
            // indent (the next section's title) ends the last one.
            if (line.isNotBlank() && !line.startsWith("    ")) {
                records += record
                current = null
                continue
            }
            packageList.find(line)?.let { current = record.copy(packages = names(it.groupValues[1])) }
            dependencyList.find(line)?.let { current = record.copy(dependencies = names(it.groupValues[1])) }
            oomAdj.find(line)?.let { current = record.copy(setAdj = it.groupValues[1].toIntOrNull()) }
        }
        current?.let { records.add(it) }
        return records.ifEmpty { null }
    }

    private fun names(list: String): Set<String> =
        list.split(',').map { it.trim() }.filter { it.isNotEmpty() }.toSet()
}

/**
 * Ends app processes that stay cached after their work is done, instead of keeping them until
 * the guest runs short of memory, which an idle guest never does.
 *
 * Google Play and other apps start processes for one-off work (a scheduled job, a bound
 * service another app used, an install check) and the activity manager keeps them cached when
 * the work ends. Its own limit ends only cached processes beyond its count, so a handful stays
 * for good: on a desktop that is memory the host never gets back. Here a cached process that
 * holds no activity and whose packages have no task is ended once it has stayed cached for
 * [idleMillis], whether Android dozes or windows are open. A process that comes back soon
 * after it was ended waits twice as long the next time, up to [MAX_IDLE_MILLIS], so work that
 * keeps restarting does not cost a process start every few seconds.
 *
 * Never ended: a persistent process, the system's own, the agent, Google Play services' main
 * processes ([KEPT_PROCESSES], which keep push messages arriving), a process whose packages
 * have a task (a shown or minimized window) or run a foreground service, and any process that
 * is not cached.
 *
 * The activity manager ends processes per package, not per process: ending one package's
 * background processes also ends every process that loaded the package's code and scores at
 * least the service level (500). So before a package's processes are ended, the activity
 * manager's own records are read, and the package is ended only when everything that call
 * would reach (with a margin, everything scoring [REACH_ADJ] or more) is a process this policy
 * would end anyway.
 * When something else would be reached, the process is kept and looked at again at the first
 * change of the processes after [BLOCKED_RETRY_MILLIS], or at once when its own uid changes.
 *
 * Nothing looks on a timer. The processes are looked at when the activity manager says they
 * changed ([BackgroundProcesses.follow]: a process started or ended, its foreground activities
 * or services changed, an app's uid crossed the service or the perceptible level), when a
 * process whose state no uid event shows froze or thawed ([BackgroundProcesses.watchFreezes]),
 * when the tasks change, on each connection, and at the moment the first process followed
 * becomes due to end. While nothing changes and nothing is due, nothing wakes. Only when the
 * activity manager's changes cannot be followed does it look every [FALLBACK_INTERVAL_MILLIS].
 *
 * Each process ended is logged with its memory: `ended cached <name> (pid N, cached T s, no
 * task window): PSS P MiB, R MiB resident and S MiB swapped out to zram`.
 *
 * An app process that is never cached because it keeps a started service running (an app that
 * targets an Android older than 8, whose background services the system does not stop; one
 * started by a broadcast at boot or by another app's audio session) stayed for good: the rule
 * above looks only at cached processes, and the window rule ([ClosedApps]) only at apps whose
 * window closed. So an app process (an app's own uid, not the system's) that holds no activity,
 * whose packages have no task, run no foreground service, play no audio, show no notification
 * and have no widget placed, and that has run only services (or receivers) for
 * [serviceIdleMillis], is ended the same way, as long as everything the end reaches scores at
 * the service level or below. An audio effect app ([AUDIO_EFFECT_PACKAGES]) is kept while any
 * app plays audio, since it holds the effects of the sessions that play. A service the system
 * restarts comes back, and waits twice as long each time, up to [MAX_SERVICE_IDLE_MILLIS].
 * Each is logged as `ended background <name> (pid N, only services for T s, no task window,
 * no foreground service, no playback): ...`.
 *
 * Not thread safe: every method runs on the agent's scheduler thread.
 */
class CachedProcesses(
    private val processes: BackgroundProcesses,
    private val scheduler: Scheduler,
    private val log: Log,
    private val clock: () -> Long,
    private val isConnected: () -> Boolean,
    private val ownPackage: String,
    private val idleMillis: Long = IDLE_MILLIS,
    /** The packages the user sees: a notification shown, or a widget placed on the desktop. */
    private val shownPackages: () -> Set<String> = { emptySet() },
    private val serviceIdleMillis: Long = SERVICE_IDLE_MILLIS,
) {
    private class Cached(val name: String, val since: Long)

    private class Ended(var at: Long, var streak: Int)

    /** Packages with a task, as the agent last read the tasks. */
    private var withTasks: Set<String> = emptySet()

    /** Since when each cached process (by pid) has been cached, as far as this has seen. */
    private val cached = HashMap<Int, Cached>()

    /** Since when each app process (by pid) has run only services or receivers, no activity. */
    private val serving = HashMap<Int, Cached>()

    private var playbackUnknown = false

    /** When each process name was last ended, and how many times in a row it came back soon. */
    private val ended = HashMap<String, Ended>()

    /** Processes kept because ending them would reach others, and when to look at them again. */
    private val blocked = HashMap<Int, Long>()

    private var unreadable = false

    /** Whether the activity manager tells of the processes' changes. */
    private var following = false

    /** Whether boot has settled, after which changes are looked at. */
    private var settled = false

    /** Whether a look is posted for changes and has not run yet. */
    private var lookPosted = false

    /** When the look posted for the first process due to end runs, if one is posted. */
    private var dueAt: Long? = null

    /** The app processes as the last look listed them. */
    private var lastRunning: List<AppProcess> = emptyList()

    /**
     * Follows the processes' changes from now on, and looks at them for the first time after
     * [firstDelayMillis], when boot has settled; after that, at each change and when a process
     * falls due.
     */
    fun start(firstDelayMillis: Long = FIRST_DELAY_MILLIS) {
        following = try {
            processes.follow { uid -> scheduler.post { changed(uid) } }
        } catch (e: Exception) {
            log.warn("could not follow the activity manager's process changes", e)
            false
        }
        val looks = if (following) {
            "a look at each change of the processes and when one falls due"
        } else {
            "a look every ${FALLBACK_INTERVAL_MILLIS / 1000} s, since the processes' changes cannot be followed"
        }
        log.info(
            "ending app processes left cached (after ${idleMillis / 1000} s) or running only services " +
                "(after ${serviceIdleMillis / 1000} s) with no task window: $looks, " +
                "the first in ${firstDelayMillis / 1000} s",
        )
        scheduler.postDelayed(firstDelayMillis) {
            settled = true
            look()
        }
    }

    /** The agent connected: which processes have a window is known again. */
    fun connected() = lookSoon()

    /** The activity manager says [uid]'s processes changed (any, when -1). */
    private fun changed(uid: Int) {
        // A process kept because its app ran a foreground service or played is looked at again
        // when its own uid changes, which is when that can have ended.
        if (uid >= 0) {
            val pids = lastRunning.filter { it.uid == uid }.map { it.pid }.toSet()
            blocked.keys.removeAll(pids)
        }
        lookSoon()
    }

    /** Looks once, right after whatever else is waiting; changes in a burst share one look. */
    private fun lookSoon() {
        if (!settled || !following || lookPosted) return
        lookPosted = true
        scheduler.post {
            lookPosted = false
            look()
        }
    }

    /** Looks at the processes, then sets the next look: the first process due, if any. */
    private fun look() {
        try {
            check()
        } catch (e: Exception) {
            log.warn("looking for idle cached processes failed", e)
        }
        val now = clock()
        if (following) {
            try {
                processes.watchFreezes(hidden(lastRunning))
            } catch (e: Exception) {
                log.warn("could not watch the process groups of processes the uid events do not show", e)
            }
        }
        val next = if (following) nextDue(now) else now + FALLBACK_INTERVAL_MILLIS
        val posted = dueAt
        if (next == null) {
            // A look posted for a process that is gone does nothing when its time comes.
            dueAt = null
            return
        }
        if (posted != null && posted in (now + 1)..next) return
        dueAt = next
        scheduler.postDelayed(next - now) {
            // A look set for later than one posted since does nothing.
            if (dueAt != next) return@postDelayed
            dueAt = null
            look()
        }
    }

    /**
     * When the first process followed falls due to end: one cached or running only services,
     * not kept for now, whose time comes after [now]. Null when none does, or without the host.
     * One whose time has passed and that was not ended is looked at again on the next change.
     */
    private fun nextDue(now: Long): Long? {
        if (!isConnected()) return null
        var next: Long? = null
        for (process in lastRunning) {
            if ((blocked[process.pid] ?: Long.MIN_VALUE) > now) continue
            val at = when {
                endable(process) -> cached[process.pid]?.let { it.since + idleFor(process.name, now) }
                serviceEndable(process) -> serving[process.pid]?.let {
                    it.since + idleFor(process.name, now, serviceIdleMillis, MAX_SERVICE_IDLE_MILLIS)
                }
                else -> null
            } ?: continue
            if (at > now && (next == null || at < next)) next = at
        }
        return next
    }

    /**
     * The processes the policy could come to end whose state the uid events do not show: another
     * process of the same uid is at least as important, so the uid's state stays when this one's
     * falls, and processes between the service level and the cached states, whose fall into the
     * cached states crosses neither level the uid events are asked at.
     */
    private fun hidden(running: List<AppProcess>): List<AppProcess> = running.filter { process ->
        process.state < STATE_CACHED_ACTIVITY &&
            !process.persistent &&
            process.packages.isNotEmpty() &&
            process.name != SYSTEM_PROCESS &&
            process.name !in KEPT_PROCESSES &&
            process.packages.none { it == ownPackage || it in withTasks } &&
            (process.state > STATE_SERVICE ||
                running.any { it.pid != process.pid && it.uid == process.uid && it.state <= process.state })
    }

    /** Takes the packages that have a task now. */
    fun tasks(packages: Set<String>) {
        if (packages == withTasks) return
        withTasks = packages
        lookSoon()
    }

    /** Looks at the processes once, and ends those that have been cached long enough. */
    fun check() {
        // Without the host the agent does not hear of the tasks, so which processes have a
        // window is not known.
        if (!isConnected()) return
        val now = clock()
        val running = try {
            processes.running()
        } catch (e: Exception) {
            warnOnce("could not list the app processes", e)
            return
        }
        lastRunning = running
        follow(running, now)
        val idleCached = running.filter { endable(it) && cachedFor(it, now) >= idleFor(it.name, now) }
        val idleServing = running.filter {
            serviceEndable(it) && servingFor(it, now) >= idleFor(it.name, now, serviceIdleMillis, MAX_SERVICE_IDLE_MILLIS)
        }
        val idle = (idleCached + idleServing).filter { (blocked[it.pid] ?: Long.MIN_VALUE) <= now }
        if (idle.isEmpty()) return
        val foreground = try {
            processes.foregroundServicePackages()
        } catch (e: Exception) {
            warnOnce("could not read which apps run a foreground service", e)
            return
        }
        // Only a process still running a service needs these: a cached one plays nothing, and
        // its notifications and widgets live in the system, not in it.
        val playing = if (idleServing.isEmpty()) emptySet() else playing()
        val shown = if (idleServing.isEmpty()) emptySet() else try {
            shownPackages()
        } catch (e: Exception) {
            null
        }
        val inUse = { process: AppProcess -> servingInUse(process, playing, shown) }
        val ready = idle.filter { process ->
            process.packages.none { it in foreground } && (process !in idleServing || !inUse(process))
        }
        // An app with a foreground service keeps all its processes; it is looked at again later.
        for (process in idle - ready.toSet()) {
            if (process.pid !in blocked && process in idleServing) {
                val why = if (process.packages.any { it in foreground }) {
                    "its app runs a foreground service"
                } else {
                    "its app plays audio, shows a notification or has a widget"
                }
                log.info("kept background ${process.name} (pid ${process.pid}): $why; looked at again when its app changes")
            }
            blocked[process.pid] = now + BLOCKED_RETRY_MILLIS
        }
        if (ready.isEmpty()) return
        val records = try {
            processes.records()
        } catch (e: Exception) {
            null
        }
        if (records == null) {
            warnOnce("could not read the activity manager's process records")
            return
        }
        unreadable = false
        val byPid = running.associateBy { it.pid }
        // Every process this policy may end now, idle long enough or not: ending one of them
        // a little early along with another is no harm, ending anything else is.
        val endableNow = running.filter { process ->
            val score = records.firstOrNull { it.pid == process.pid }?.setAdj
            process.packages.none { it in foreground } && score != null && (
                (endable(process) && score >= CACHED_ADJ) ||
                    (serviceEndable(process) && !inUse(process) && score >= SERVICE_ADJ)
                )
        }.associateBy { it.pid }
        val gone = HashSet<Int>()
        for (process in ready.sortedBy { it.pid }) {
            if (process.pid in gone || process.pid !in endableNow) continue
            var blocker: ProcessRecord? = null
            val packageName = process.packages.firstOrNull { candidate ->
                val reached = reach(candidate, process.uid, records)
                val other = reached.firstOrNull { it.pid !in endableNow }
                if (other != null && blocker == null) blocker = other
                other == null && reached.any { it.pid == process.pid }
            }
            if (packageName == null) {
                blocked[process.pid] = now + BLOCKED_RETRY_MILLIS
                val other = blocker
                val reason = if (other == null) {
                    "the activity manager's record of it names none of its packages"
                } else {
                    "ending it would also end ${other.name} (pid ${other.pid}, score ${other.setAdj ?: "unknown"})"
                }
                log.info("kept cached ${process.name} (pid ${process.pid}): $reason")
                continue
            }
            val reached = reach(packageName, process.uid, records).map { it.pid }
            val memory = try {
                processes.memory(reached).associateBy { it.pid }
            } catch (e: Exception) {
                emptyMap<Int, ProcessPss>()
            }
            try {
                processes.endBackground(packageName)
            } catch (e: Exception) {
                log.warn("could not end the cached processes of $packageName", e)
                blocked[process.pid] = now + BLOCKED_RETRY_MILLIS
                continue
            }
            for (pid in reached) {
                gone += pid
                val target = byPid[pid] ?: continue
                noteEnded(target.name, now)
                log.info(line(target, memory[pid], now))
                cached.remove(pid)
                serving.remove(pid)
            }
        }
    }

    /** Notes since when each process has been cached, and forgets the ones gone. */
    private fun follow(running: List<AppProcess>, now: Long) {
        val present = running.associateBy { it.pid }
        cached.keys.retainAll(present.keys)
        serving.keys.retainAll(present.keys)
        blocked.keys.retainAll(present.keys)
        for (process in running) {
            if (process.state >= STATE_CACHED_ACTIVITY) {
                val seen = cached[process.pid]
                if (seen == null || seen.name != process.name) cached[process.pid] = Cached(process.name, now)
                serving.remove(process.pid)
            } else if (process.state >= STATE_SERVICE) {
                // A process that becomes cached from here starts the cached count from then;
                // one that only serves keeps its own count while it does.
                cached.remove(process.pid)
                val seen = serving[process.pid]
                if (seen == null || seen.name != process.name) {
                    serving[process.pid] = Cached(process.name, now)
                    if (serviceEndable(process)) {
                        val after = idleFor(process.name, now, serviceIdleMillis, MAX_SERVICE_IDLE_MILLIS) / 1000
                        log.info(
                            "watching ${process.name} (pid ${process.pid}): it runs only services with no task window; " +
                                "it is ended after $after s unless it plays audio, shows a notification or has a widget",
                        )
                    }
                }
            } else {
                cached.remove(process.pid)
                serving.remove(process.pid)
                blocked.remove(process.pid)
            }
        }
    }

    /**
     * Whether the policy may end [process] for running only services with no window: an app's
     * own process (not the system's uid), not persistent, with no activity, no task and not one
     * the policy always keeps. Whether its app is in use (audio, a notification, a widget) is
     * [servingInUse].
     */
    private fun serviceEndable(process: AppProcess): Boolean =
        process.state >= STATE_SERVICE && process.state < STATE_CACHED_ACTIVITY &&
            appId(process.uid) >= FIRST_APPLICATION_UID &&
            !process.persistent &&
            !process.hasActivities &&
            process.packages.isNotEmpty() &&
            process.name !in KEPT_PROCESSES &&
            process.packages.none { it == ownPackage || it in withTasks }

    /**
     * Whether a process that runs only services is still in use: its app plays audio, shows a
     * notification or has a widget placed, or it is an audio effect app while anything plays.
     * Unknown ([playing] or [shown] null) counts as in use.
     */
    private fun servingInUse(process: AppProcess, playing: Set<String>?, shown: Set<String>?): Boolean {
        if (playing == null || shown == null) return true
        if (process.packages.any { it in playing || it in shown }) return true
        return playing.isNotEmpty() && process.packages.any { it in AUDIO_EFFECT_PACKAGES }
    }

    private fun playing(): Set<String>? {
        val playing = try {
            processes.playingPackages()
        } catch (e: Exception) {
            null
        }
        if (playing == null && !playbackUnknown) {
            playbackUnknown = true
            log.warn("could not read which apps play audio; apps that only run services stay")
        } else if (playing != null) {
            playbackUnknown = false
        }
        return playing
    }

    private fun servingFor(process: AppProcess, now: Long): Long =
        serving[process.pid]?.let { now - it.since } ?: 0L

    /** Whether the policy may end [process] at all, however long it has been cached. */
    private fun endable(process: AppProcess): Boolean =
        process.state >= STATE_CACHED_ACTIVITY &&
            !process.persistent &&
            !process.hasActivities &&
            process.packages.isNotEmpty() &&
            process.name != SYSTEM_PROCESS &&
            process.name !in KEPT_PROCESSES &&
            process.packages.none { it == ownPackage || it in withTasks }

    private fun cachedFor(process: AppProcess, now: Long): Long =
        cached[process.pid]?.let { now - it.since } ?: 0L

    /** How long [name] must stay cached before it is ended: longer when it keeps coming back. */
    private fun idleFor(
        name: String,
        now: Long,
        base: Long = idleMillis,
        max: Long = MAX_IDLE_MILLIS,
    ): Long {
        val last = ended[name] ?: return base
        if (now - last.at >= CHURN_WINDOW_MILLIS) return base
        return (base shl last.streak.coerceAtMost(MAX_STREAK)).coerceAtMost(max.coerceAtLeast(base))
    }

    private fun noteEnded(name: String, now: Long) {
        val last = ended[name]
        if (last != null && now - last.at < CHURN_WINDOW_MILLIS) {
            last.streak++
            last.at = now
        } else {
            ended[name] = Ended(now, 1)
        }
    }

    /**
     * The processes that ending [packageName]'s background processes could reach: those that
     * run it (in its app's uid) or loaded its code, and that are not persistent, at [REACH_ADJ]
     * or above. A record without a score counts as reached.
     */
    private fun reach(packageName: String, uid: Int, records: List<ProcessRecord>): List<ProcessRecord> =
        records.filter { record ->
            !record.persistent &&
                (record.setAdj == null || record.setAdj >= REACH_ADJ) &&
                ((packageName in record.packages && appId(record.uid) == appId(uid)) || packageName in record.dependencies)
        }

    private fun line(process: AppProcess, memory: ProcessPss?, now: Long): String {
        val head = if (process.pid in serving) {
            val seconds = servingFor(process, now) / 1000
            "ended background ${process.name} (pid ${process.pid}, only services for $seconds s, no task window, " +
                "no foreground service, no playback)"
        } else {
            val seconds = cachedFor(process, now) / 1000
            "ended cached ${process.name} (pid ${process.pid}, cached $seconds s, no task window)"
        }
        if (memory == null) return "$head: memory unknown"
        val pss = memory.pssKb / 1024
        val swapped = memory.swappedOutKb / 1024
        val resident = (memory.pssKb - memory.swappedOutKb).coerceAtLeast(0) / 1024
        return "$head: PSS $pss MiB, $resident MiB resident and $swapped MiB swapped out to zram"
    }

    private fun warnOnce(message: String, error: Throwable? = null) {
        if (unreadable) return
        unreadable = true
        log.warn("$message; idle cached processes stay until memory runs short", error)
    }

    companion object {
        /**
         * How often the processes are looked at when the activity manager's changes cannot be
         * followed: with nothing to wake on, a look on the clock is all that finds an idle one.
         */
        const val FALLBACK_INTERVAL_MILLIS = 15_000L

        /**
         * How long a process stays cached before it is ended: past the quiet spell after a
         * job or a bound call ends, in which the same work often comes back.
         */
        const val IDLE_MILLIS = 30_000L

        /** The longest a process that keeps coming back waits before it is ended again. */
        const val MAX_IDLE_MILLIS = 8 * 60_000L

        /** A process that comes back within this long of being ended counts as coming back soon. */
        const val CHURN_WINDOW_MILLIS = 15 * 60_000L

        private const val MAX_STREAK = 8

        /** How long a process kept because ending it would reach others waits to be looked at again. */
        const val BLOCKED_RETRY_MILLIS = 5 * 60_000L

        /** Boot starts and caches many processes at once; the first look waits until it settles. */
        const val FIRST_DELAY_MILLIS = 2 * 60_000L

        /**
         * How long an app process runs only services, with no window and nothing the user
         * sees or hears, before it is ended: long past a download or a sync a service does
         * after its window closed, short enough that its memory is back within minutes.
         */
        const val SERVICE_IDLE_MILLIS = 5 * 60_000L

        /** The longest a service process the system keeps restarting waits before it is ended again. */
        const val MAX_SERVICE_IDLE_MILLIS = 60 * 60_000L

        /**
         * ActivityManager.PROCESS_STATE_SERVICE: from here to the cached states a process runs
         * a started service or a receiver, or was the last activity, and nothing more
         * important.
         */
        const val STATE_SERVICE = 10

        /** ActivityManager.PROCESS_STATE_CACHED_ACTIVITY: from here on a process is cached. */
        const val STATE_CACHED_ACTIVITY = 16

        /**
         * The activity manager's score of a process running a started service (SERVICE_ADJ):
         * the lowest a process that only serves is ended at, which is also the lowest the
         * activity manager's own end of background processes reaches.
         */
        const val SERVICE_ADJ = 500

        /** Process.FIRST_APPLICATION_UID: below it are the system's own uids. */
        const val FIRST_APPLICATION_UID = 10_000

        /**
         * Apps that hold the audio effects of the sessions other apps play (equalizer, bass
         * boost): started by a playing app's session, kept while anything plays.
         */
        val AUDIO_EFFECT_PACKAGES = setOf("com.android.musicfx")

        /** The activity manager's lowest score of a cached process (CACHED_APP_MIN_ADJ). */
        const val CACHED_ADJ = 900

        /**
         * The score from which a process counts as reachable when a package's background
         * processes are ended. The activity manager itself goes down to the service level
         * (500); this goes down to the perceptible level's lowest (250), so a process whose
         * score is moving at that moment is not caught either.
         */
        const val REACH_ADJ = 250

        /** The system server's process. */
        const val SYSTEM_PROCESS = "system"

        /**
         * Google Play services' main processes: they hold the push connection that delivers
         * every app's messages, and the work other apps start through them.
         */
        val KEPT_PROCESSES = setOf(
            "com.google.android.gms",
            "com.google.android.gms.persistent",
            "com.google.process.gapps",
        )

        private const val PER_USER_RANGE = 100_000

        private fun appId(uid: Int): Int = uid % PER_USER_RANGE
    }
}
