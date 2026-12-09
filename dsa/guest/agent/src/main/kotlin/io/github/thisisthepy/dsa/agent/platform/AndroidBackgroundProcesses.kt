package io.github.thisisthepy.dsa.agent.platform

import android.app.ActivityManager
import android.app.IProcessObserver
import android.content.Context
import android.media.AudioManager
import android.media.AudioPlaybackConfiguration
import android.os.FileObserver
import android.os.ParcelFileDescriptor
import android.os.ServiceManager
import io.github.thisisthepy.dsa.agent.memory.AppProcess
import io.github.thisisthepy.dsa.agent.memory.BackgroundProcesses
import io.github.thisisthepy.dsa.agent.memory.ProcessPss
import io.github.thisisthepy.dsa.agent.memory.ProcessRecord
import io.github.thisisthepy.dsa.agent.memory.ProcessRecords
import java.io.File
import java.lang.reflect.Field
import java.lang.reflect.Method
import java.lang.reflect.Proxy
import java.util.concurrent.atomic.AtomicReference

/**
 * The app processes through the activity manager, for ending the ones that stay cached.
 *
 * The list of processes is `getRunningAppProcesses`, which answers for every process because
 * the agent holds REAL_GET_TASKS. Each entry's process state and flags (persistent, holds
 * activities) are fields the SDK hides; the agent is a platform app and reads them by
 * reflection. Without them the state is taken from the entry's importance and every cached
 * process counts as holding activities, so nothing is ended on a guess.
 *
 * The activity manager's records (which packages a process loaded code from, the score it
 * applied) are what `dumpsys activity processes` prints, read the same way through the
 * service's dump, which DUMP allows.
 *
 * Ending is `ActivityManager.killBackgroundProcesses`: it ends the package's processes at the
 * service level or below and leaves the package as it was. Unlike a force stop it cancels no
 * job, alarm or notification and does not mark the package stopped, so scheduled work and push
 * messages start the app again when they are due. For another app's package it takes
 * KILL_ALL_BACKGROUND_PROCESSES, which the agent holds as a privileged app.
 */
class AndroidBackgroundProcesses(context: Context) : BackgroundProcesses {
    private val activities = context.getSystemService(ActivityManager::class.java)
    private val audio: AudioManager? = context.getSystemService(AudioManager::class.java)
    private val packageManager = context.packageManager

    override fun running(): List<AppProcess> =
        activities.runningAppProcesses.orEmpty().map { info ->
            val flags = intField(FLAGS, info)
            val state = intField(PROCESS_STATE, info) ?: stateOf(info.importance)
            AppProcess(
                pid = info.pid,
                uid = info.uid,
                name = info.processName,
                packages = info.pkgList.orEmpty().toList(),
                state = state,
                persistent = flags != null && (flags and FLAG_PERSISTENT) != 0,
                hasActivities = if (flags != null) (flags and FLAG_HAS_ACTIVITIES) != 0 else state >= STATE_CACHED_ACTIVITY,
            )
        }

    override fun records(): List<ProcessRecord>? = dump("activity", "processes")?.let(ProcessRecords::parse)

    override fun memory(pids: List<Int>): List<ProcessPss> {
        if (pids.isEmpty()) return emptyList()
        val info = activities.getProcessMemoryInfo(pids.toIntArray())
        return pids.indices.mapNotNull { i ->
            val memory = info.getOrNull(i) ?: return@mapNotNull null
            ProcessPss(pid = pids[i], name = "", pssKb = memory.totalPss.toLong(), swapPssKb = SwapPss.of(memory))
        }
    }

    @Suppress("DEPRECATION")
    override fun foregroundServicePackages(): Set<String> =
        activities.getRunningServices(Int.MAX_VALUE).orEmpty()
            .filter { it.foreground }
            .map { it.service.packageName }
            .toSet()

    /**
     * The audio playing now: the active players' configurations, each with its app's uid and
     * whether it is started. Both are system APIs the SDK hides, read by reflection; the
     * configurations carry the uid only for a caller holding MODIFY_AUDIO_ROUTING, which the
     * agent holds as a privileged app. Null when they cannot be read.
     */
    override fun playingPackages(): Set<String>? {
        val configurations = audio?.activePlaybackConfigurations ?: return null
        val uidOf = CLIENT_UID ?: return null
        val stateOf = PLAYER_STATE ?: return null
        val packages = HashSet<String>()
        for (configuration in configurations) {
            val uid = runCatching { uidOf.invoke(configuration) as Int }.getOrNull() ?: return null
            val state = runCatching { stateOf.invoke(configuration) as Int }.getOrNull() ?: return null
            if (state != PLAYER_STATE_STARTED || uid < 0) continue
            packageManager.getPackagesForUid(uid)?.let { packages += it }
        }
        return packages
    }

    override fun endBackground(packageName: String) {
        activities.killBackgroundProcesses(packageName)
    }

    /** What [follow] was given, for the freezes [watchFreezes] hears. */
    @Volatile
    private var changed: ((Int) -> Unit)? = null

    /** The process groups watched for a freeze, by pid and uid. */
    private val watches = HashMap<Pair<Int, Int>, FileObserver>()

    private var groupsUnreadable = false

    /**
     * Follows the activity manager's process callbacks (`registerProcessObserver`: a process
     * started or died, its foreground activities or services changed; SET_ACTIVITY_WATCHER,
     * which the platform-signed agent holds) and two of its uid importance listeners
     * (`addOnUidImportanceListener`, a system API the SDK hides, under PACKAGE_USAGE_STATS):
     * one for an app's uid crossing the perceptible level, one for crossing the service level,
     * which is how an app's processes become ones that only serve or cached ones. No callback
     * tells of a single process's state: the uid's state is its most important process's.
     */
    override fun follow(changed: (uid: Int) -> Unit): Boolean {
        this.changed = changed
        val observer = object : IProcessObserver.Stub() {
            override fun onProcessStarted(
                pid: Int,
                processUid: Int,
                packageUid: Int,
                packageName: String?,
                processName: String?,
            ) = changed(processUid)

            override fun onForegroundActivitiesChanged(pid: Int, uid: Int, foregroundActivities: Boolean) =
                changed(uid)

            override fun onForegroundServicesChanged(pid: Int, uid: Int, serviceTypes: Int) = changed(uid)

            override fun onProcessDied(pid: Int, uid: Int) = changed(uid)
        }
        val manager = ActivityManager::class.java.getMethod("getService").invoke(null)
            ?: throw IllegalStateException("the activity manager is not there")
        manager.javaClass
            .getMethod("registerProcessObserver", IProcessObserver::class.java)
            .invoke(manager, observer)
        val listenerClass = Class.forName("android.app.ActivityManager\$OnUidImportanceListener")
        val add = ActivityManager::class.java.getMethod(
            "addOnUidImportanceListener",
            listenerClass,
            Int::class.javaPrimitiveType,
        )
        for (cutpoint in listOf(
            ActivityManager.RunningAppProcessInfo.IMPORTANCE_PERCEPTIBLE,
            ActivityManager.RunningAppProcessInfo.IMPORTANCE_SERVICE,
        )) {
            // Each cutpoint needs a listener of its own: the activity manager keys them by the
            // listener.
            val listener = Proxy.newProxyInstance(listenerClass.classLoader, arrayOf(listenerClass)) { proxy, method, args ->
                when (method.name) {
                    "onUidImportance" -> {
                        changed(args?.getOrNull(0) as? Int ?: -1)
                        null
                    }
                    "equals" -> proxy === args?.getOrNull(0)
                    "hashCode" -> System.identityHashCode(proxy)
                    "toString" -> "dsa-agent uid importance at $cutpoint"
                    else -> null
                }
            }
            add.invoke(activities, listener, cutpoint)
        }
        return true
    }

    /**
     * Watches each of [processes]' process group's `cgroup.events` with inotify
     * ([FileObserver]), which changes when the group freezes or thaws: the activity manager
     * freezes a process a few seconds after it becomes cached. Android makes the groups as
     * `/sys/fs/cgroup[/apps|/system]/uid_<uid>/pid_<pid>`.
     */
    override fun watchFreezes(processes: List<AppProcess>) {
        val wanted = processes.associateBy { it.pid to it.uid }
        val stale = watches.keys - wanted.keys
        for (key in stale) watches.remove(key)?.stopWatching()
        for ((key, process) in wanted) {
            if (key in watches) continue
            val events = GROUP_ROOTS
                .map { File("$it/uid_${process.uid}/pid_${process.pid}/cgroup.events") }
                .firstOrNull { it.exists() }
            if (events == null) {
                if (!groupsUnreadable) {
                    groupsUnreadable = true
                    android.util.Log.w(
                        "dsa-agent",
                        "the process group of ${process.name} (pid ${process.pid}) was not found; " +
                            "it is looked at again when another process changes",
                    )
                }
                continue
            }
            val uid = process.uid
            val observer = object : FileObserver(events, FileObserver.MODIFY) {
                override fun onEvent(event: Int, path: String?) {
                    changed?.invoke(uid)
                }
            }
            observer.startWatching()
            watches[key] = observer
        }
    }

    /**
     * What the [service]'s dump prints for [args], as `dumpsys` shows it; null when the service
     * is not up or the dump does not finish within [DUMP_WAIT_MILLIS]. The dump is asked for
     * one way and read on a thread of its own, so a dump larger than the pipe holds never waits
     * on this thread, and a service that does not answer holds nothing up.
     */
    private fun dump(service: String, vararg args: String): String? {
        val binder = ServiceManager.getService(service) ?: return null
        val (read, write) = ParcelFileDescriptor.createPipe()
        val text = AtomicReference<String?>(null)
        val reader = Thread({
            try {
                ParcelFileDescriptor.AutoCloseInputStream(read).use { text.set(it.readBytes().decodeToString()) }
            } catch (e: java.io.IOException) {
                // Closed after the wait below ran out: the dump counts as unread.
            }
        }, "dsa-process-records")
        reader.isDaemon = true
        reader.start()
        try {
            binder.dumpAsync(write.fileDescriptor, arrayOf(*args))
        } finally {
            // The service has its own copy of the descriptor; the text ends when it closes it.
            write.close()
        }
        reader.join(DUMP_WAIT_MILLIS)
        if (reader.isAlive) {
            runCatching { read.close() }
            return null
        }
        return text.get()
    }

    private companion object {
        const val DUMP_WAIT_MILLIS = 3000L

        /** Where Android makes the process groups, in the cgroup v2 hierarchy. */
        val GROUP_ROOTS = listOf("/sys/fs/cgroup", "/sys/fs/cgroup/apps", "/sys/fs/cgroup/system")

        // RunningAppProcessInfo.FLAG_PERSISTENT and FLAG_HAS_ACTIVITIES, hidden from the SDK.
        const val FLAG_PERSISTENT = 1 shl 1
        const val FLAG_HAS_ACTIVITIES = 1 shl 2

        // ActivityManager.PROCESS_STATE_SERVICE, PROCESS_STATE_CACHED_ACTIVITY and
        // PROCESS_STATE_TOP, hidden from the SDK.
        const val STATE_SERVICE = 10
        const val STATE_CACHED_ACTIVITY = 16
        const val STATE_TOP = 2

        val FLAGS: Field? = field("flags")
        val PROCESS_STATE: Field? = field("processState")

        // AudioPlaybackConfiguration.getClientUid, getPlayerState and PLAYER_STATE_STARTED,
        // system APIs the SDK hides.
        const val PLAYER_STATE_STARTED = 2
        val CLIENT_UID: Method? = method("getClientUid")
        val PLAYER_STATE: Method? = method("getPlayerState")

        fun method(name: String): Method? = runCatching {
            AudioPlaybackConfiguration::class.java.getMethod(name)
        }.getOrNull()

        fun field(name: String): Field? = runCatching {
            ActivityManager.RunningAppProcessInfo::class.java.getField(name)
        }.getOrNull()

        fun intField(field: Field?, info: ActivityManager.RunningAppProcessInfo): Int? =
            field?.let { runCatching { it.getInt(info) }.getOrNull() }

        /** The process state an importance stands for, at its most important. */
        fun stateOf(importance: Int): Int = when {
            importance >= ActivityManager.RunningAppProcessInfo.IMPORTANCE_CACHED -> STATE_CACHED_ACTIVITY
            importance >= ActivityManager.RunningAppProcessInfo.IMPORTANCE_SERVICE -> STATE_SERVICE
            else -> STATE_TOP
        }
    }
}
