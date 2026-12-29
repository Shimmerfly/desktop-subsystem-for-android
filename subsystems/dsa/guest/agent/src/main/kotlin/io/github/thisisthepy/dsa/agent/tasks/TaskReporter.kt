package io.github.thisisthepy.dsa.agent.tasks

import io.github.thisisthepy.dsa.agent.windowing.Size

/**
 * Keeps the host's picture of the guest's app tasks in step with the guest.
 *
 * Each [update] compares the running tasks with what the host was last told and sends only
 * the difference: TaskUpdated for a task that is new or whose bounds, package, label, focus,
 * density or smallest size changed, TaskRemoved for a task that is gone. Every TaskUpdated also carries the
 * display's size, the largest a task can be; when it changes, every task is sent again. A frame that could not be sent is not
 * recorded as told, so the next update tries again.
 *
 * With the first TaskUpdated of an app, the host is told the app's name and icon (AppInfo),
 * because the host's window for the app is a program carrying them: before it when they are at
 * hand, and otherwise as soon as they are read. Drawing the icons took up to 2.5 s, and the
 * task, and all else the agent does, would wait for that. The host opens the window by itself
 * when they take long. An app is told once while it has tasks, and again once it has had none,
 * so an updated app's new name and icon reach the host with its next task.
 *
 * Only app tasks are reported. The agent's own tasks, tasks of no package, and home, recents
 * and the like are left out: the host shows one window per app task and nothing else.
 *
 * Not thread safe: the agent calls it from one thread.
 */
class TaskReporter(
    private val ownPackage: String,
    private val apps: AppInfoSource = AppInfoSource.NONE,
    /**
     * Reads what an app is called and looks like with the first, where nobody waits behind it,
     * and gives it to the second on the reporter's thread; null when it could not be read. The
     * default does both at once.
     */
    private val aside: (read: () -> AppDetails?, then: (AppDetails?) -> Unit) -> Unit = { read, then -> then(read()) },
    /** Sends one control frame; false when it could not be sent. */
    private val send: (ByteArray) -> Boolean,
) {
    private val told = LinkedHashMap<Int, TaskSnapshot>()
    private val inherited = LinkedHashSet<Int>()
    private val toldApps = HashSet<String>()

    /** The apps whose name and icon are being read, which the host is told of once they are. */
    private val readingApps = HashSet<String>()
    private var stale = false
    private var display: Size? = null

    /** The tasks the host was told about and not yet told have ended. */
    val reported: Set<Int> get() = told.keys.toSet()

    fun isReported(taskId: Int): Boolean = taskId in told

    /** Where the host was last told the task is; null for a task it was not told about. */
    fun reportedBounds(taskId: Int): TaskBounds? = told[taskId]?.bounds

    /** The package of the task's root activity as the host was last told; null when unknown. */
    fun reportedPackage(taskId: Int): String? = told[taskId]?.packageName

    /** Whether the task held the input focus when the host was last told about it. */
    fun reportedFocused(taskId: Int): Boolean = told[taskId]?.focused == true

    /** The task that held the input focus when the host was last told about the tasks, if any. */
    fun focusedTask(): Int? = told.values.firstOrNull { it.focused }?.taskId

    /** Whether the host gets a window for [task]. */
    fun reportable(task: TaskSnapshot): Boolean =
        task.kind == TaskKind.APP && !task.packageName.isNullOrEmpty() && task.packageName != ownPackage

    /**
     * An agent before this one told the host of the task, and nobody has said since whether it
     * runs. The next [update] reports it as any task, or ends it when it is not there.
     */
    fun inherit(taskId: Int) {
        if (taskId !in told) inherited += taskId
    }

    fun update(tasks: List<TaskSnapshot>, display: Size? = this.display) {
        if (display != this.display) {
            this.display = display
            stale = true
        }
        val current = LinkedHashMap<Int, TaskSnapshot>()
        for (task in tasks) {
            // The host is not told a task's screen size in dp, so a change to it alone is no news.
            if (!reportable(task) || task.taskId in current) continue
            // A task stays the app's that owned it when the host was first told of it: a
            // permission dialog or another app's activity that the framework names as its root
            // once the app's own activities finish does not make it another app's window.
            val first = told[task.taskId]
            val owner = first?.packageName ?: task.packageName
            // The user ID is the owner's, so it stays with it.
            val uid = if (first != null && owner != task.packageName) first.uid else task.uid
            current[task.taskId] =
                task.copy(packageName = owner, uid = uid, screenDp = null, activityPackages = emptySet())
        }
        for (taskId in told.keys.toList()) {
            if (taskId !in current && send(Messages.taskRemoved(taskId))) told.remove(taskId)
        }
        inherited.removeAll { it in current || send(Messages.taskRemoved(it)) }
        var allSent = true
        for ((taskId, task) in current) {
            if (stale || told[taskId] != task || !isAnnounced(task.packageName!!)) {
                if (announce(task.packageName!!) && send(Messages.taskUpdated(task, display))) {
                    told[taskId] = task
                } else {
                    allSent = false
                }
            }
        }
        // An app with no task left is told again before its next one.
        val packages = told.values.mapNotNull { it.packageName }.toSet()
        toldApps.retainAll(packages)
        if (allSent && told.keys.all { it in current }) stale = false
    }

    /** Whether the host knows the app's name and icon, or is told of them as they are read. */
    private fun isAnnounced(packageName: String): Boolean = packageName in toldApps || packageName in readingApps

    /**
     * Tells the host the app's name and icon unless it was told already, at once when they are at
     * hand. False when they could not be sent.
     */
    private fun announce(packageName: String): Boolean {
        if (isAnnounced(packageName)) return true
        val known = try {
            apps.atHand(packageName)
        } catch (e: Exception) {
            null
        }
        if (known != null) return described(packageName, known)
        readingApps += packageName
        aside(
            {
                try {
                    apps.appInfo(packageName)
                } catch (e: Exception) {
                    null
                }
            },
            { details ->
                readingApps -= packageName
                described(packageName, details)
            },
        )
        return isAnnounced(packageName)
    }

    /** Sends the host an app's name and icon. An update later tries again what was not sent. */
    private fun described(packageName: String, details: AppDetails?): Boolean {
        // An app the agent cannot describe still gets its windows, under the task's label.
        if (details != null && !send(Messages.appInfo(packageName, details))) return false
        toldApps += packageName
        return true
    }

    /**
     * Treats what the host was told as unknown, for a new connection: the next [update]
     * sends every app and app task again, and still ends the tasks that ended in the
     * meantime.
     */
    fun resend() {
        stale = true
        toldApps.clear()
    }
}
