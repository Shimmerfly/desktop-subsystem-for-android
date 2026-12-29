package io.github.thisisthepy.dsa.agent.tasks

/** An installed app a launcher lists, as the host's start menu and its list of apps show it. */
class LauncherApp(
    val packageName: String,
    /** The app's name, as a launcher shows it. */
    val label: String,
    /** The launcher icon as a square PNG image; empty when the app has none to draw. */
    val iconPng: ByteArray,
    /** The installed version, as the package manager reports it. */
    val versionName: String = "",
    val versionCode: Long = 0,
    /** When the app was first installed and last updated, in milliseconds since the Unix epoch. */
    val firstInstallTimeMs: Long = 0,
    val lastUpdateTimeMs: Long = 0,
    /** Whether the app is part of the Android image, which cannot be uninstalled. */
    val systemApp: Boolean = false,
    /** The storage the app takes, in bytes: its code, its data and its cache. */
    val appBytes: Long = 0,
    val dataBytes: Long = 0,
    val cacheBytes: Long = 0,
    /** The ABI the app's native code runs as (the package manager's primary CPU ABI); empty for none. */
    val primaryAbi: String = "",
    /** The native libraries of the app's APKs on the device, base and splits together: ABI to names. */
    val nativeLibraries: Map<String, List<String>> = emptyMap(),
    /**
     * The user ID the app shares with other apps (its manifest's `android:sharedUserId`); empty
     * for an app with a user ID of its own. Apps that share one run under one uid, so the host
     * treats them as one group for root elevation and shows them together.
     */
    val sharedUserId: String = "",
    /**
     * Whether the app says it is a game: its ApplicationInfo.category is CATEGORY_GAME, or it
     * sets the older android:isGame. The host lists games first on its Games page.
     */
    val game: Boolean = false,
    /** The Linux user ID the app runs as, by which the host tells whose a port is; 0 when unknown. */
    val uid: Int = 0,
) {
    /** Whether the host would show [other] exactly as this. */
    fun sameAs(other: LauncherApp): Boolean =
        packageName == other.packageName &&
            label == other.label &&
            iconPng.contentEquals(other.iconPng) &&
            versionName == other.versionName &&
            versionCode == other.versionCode &&
            firstInstallTimeMs == other.firstInstallTimeMs &&
            lastUpdateTimeMs == other.lastUpdateTimeMs &&
            systemApp == other.systemApp &&
            appBytes == other.appBytes &&
            dataBytes == other.dataBytes &&
            cacheBytes == other.cacheBytes &&
            primaryAbi == other.primaryAbi &&
            nativeLibraries == other.nativeLibraries &&
            sharedUserId == other.sharedUserId &&
            game == other.game &&
            uid == other.uid
}

/** An installed app that no launcher lists. */
data class UnlistedApp(
    val packageName: String,
    val label: String,
    val uid: Int,
    /** When the app was last updated, in milliseconds since the Unix epoch: its icon is another only then. */
    val lastUpdateTimeMs: Long = 0,
)

/** The installed apps, as read at one time. */
class AppList(
    /** The apps a launcher lists. */
    val apps: List<LauncherApp>,
    /** The others, whose processes and ports the host shows under their names too. */
    val unlisted: List<UnlistedApp>,
    /**
     * Whether these are all of them: not while the user's storage is locked, when only the apps
     * that run that early can be read. The host forgets what the user chose for an app that a
     * complete list lacks.
     */
    val complete: Boolean,
    /**
     * The icon of one of [unlisted] as a square PNG image, by its package; empty when it has none.
     * Drawn as it is asked for, which takes a while: [missingIcons] asks for those the host needs.
     */
    private val unlistedIcon: (String) -> ByteArray = { ByteArray(0) },
) {
    /**
     * Draws the icons of [unlisted] that the host lacks, by package: [has] are those it has
     * ([InstalledAppReporter.icons]). The agent's own app, [ownPackage], is never reported. From the
     * thread that read the list.
     */
    fun missingIcons(has: Map<String, Long>, ownPackage: String): Map<String, ByteArray> =
        unlisted.filter { it.packageName != ownPackage && has[it.packageName] != it.lastUpdateTimeMs }
            .associate { it.packageName to unlistedIcon(it.packageName) }
}

/**
 * Whether the list of installed apps may be another once [components] of the app [packageName]
 * were turned on or off, as Android's broadcast names them: when the app itself was, which goes by
 * the package's name, or an activity ([isActivity]). Libraries turn receivers and services of their
 * apps on and off as those start, and the list says nothing of them. True when it is not said what.
 */
fun changesAppList(packageName: String?, components: List<String>?, isActivity: (String) -> Boolean): Boolean {
    if (packageName.isNullOrEmpty() || components.isNullOrEmpty()) return true
    return components.any { it == packageName || isActivity(it) }
}

/** The installed apps a launcher lists, and word of every change to them. */
interface LauncherApps {
    /** The apps installed now, or null when they cannot be read, so nothing is reported. */
    fun list(): AppList?

    /** Calls [onChange], from any thread, whenever an app is installed, updated or removed. */
    fun listen(onChange: () -> Unit)

    companion object {
        /** Lists nothing, so the host is never told which apps are installed. */
        val NONE = object : LauncherApps {
            override fun list(): AppList? = null
            override fun listen(onChange: () -> Unit) = Unit
        }
    }
}

/**
 * Keeps the host's list of installed apps in step with the guest.
 *
 * Each [update] sends InstalledApp for every app the host has not been told about on this
 * connection, or whose name, icon, version or size changed, then InstalledApps naming every
 * app, when the apps or what the host knows of them changed. Of an app no launcher lists, the
 * icon goes before the list, once for each version of the app, and the rest is in the list. A
 * forced update (the host asked for a fresh list and waits for it) sends InstalledApps even when
 * nothing changed. Each app goes in a frame of its own, so no frame carries every icon. A frame
 * that could not be sent is not recorded as told, so the next update tries again. The agent's
 * own package is never listed: it has nothing to open.
 *
 * Not thread safe: the agent calls it from one thread.
 */
class InstalledAppReporter(
    private val ownPackage: String,
    /** Sends one control frame; false when it could not be sent. */
    private val send: (ByteArray) -> Boolean,
) {
    private val told = HashMap<String, LauncherApp>()
    /** The apps no launcher lists whose icon the host has, with the time it is of. */
    private val toldIcons = HashMap<String, Long>()
    private var toldList: Told? = null
    private var listOwed = false

    /** What the last InstalledApps said. */
    private data class Told(val names: List<String>, val unlisted: List<UnlistedApp>, val complete: Boolean)

    /** The icons of apps no launcher lists that the host has now, by package, with the time each is of. */
    fun icons(): Map<String, Long> = HashMap(toldIcons)

    /** [icons] are those of the list's that the host lacked as it was read ([AppList.missingIcons]). */
    fun update(list: AppList, icons: Map<String, ByteArray>, force: Boolean = false) {
        val current = sortedMapOf<String, LauncherApp>()
        for (app in list.apps) {
            if (app.packageName.isNotEmpty() && app.packageName != ownPackage && app.packageName !in current) {
                current[app.packageName] = app
            }
        }
        for ((packageName, app) in current) {
            val before = told[packageName]
            if (before != null && before.sameAs(app)) continue
            if (!send(Messages.installedApp(app))) return
            told[packageName] = app
            // The host takes what changed only with the list that follows.
            listOwed = true
        }
        val unlisted = list.unlisted
            .filter { it.packageName.isNotEmpty() && it.packageName != ownPackage && it.packageName !in current }
            .sortedBy { it.packageName }
        for (app in unlisted) {
            if (toldIcons[app.packageName] == app.lastUpdateTimeMs) continue
            // The host connected again since the list was read and lacks them all. A new
            // connection has the apps read again, and that list has this icon.
            val icon = icons[app.packageName] ?: return
            if (!send(Messages.unlistedAppIcon(app.packageName, icon, app.lastUpdateTimeMs))) return
            toldIcons[app.packageName] = app.lastUpdateTimeMs
            listOwed = true
        }
        val now = Told(current.keys.toList(), unlisted, list.complete)
        if (!force && !listOwed && now == toldList) return
        if (send(Messages.installedApps(now.names, now.unlisted, now.complete))) {
            toldList = now
            listOwed = false
            told.keys.retainAll(current.keys)
            toldIcons.keys.retainAll(unlisted.mapTo(HashSet()) { it.packageName })
        }
    }

    /** Treats what the host was told as unknown, for a new connection. */
    fun resend() {
        told.clear()
        toldIcons.clear()
        toldList = null
        listOwed = false
    }
}
