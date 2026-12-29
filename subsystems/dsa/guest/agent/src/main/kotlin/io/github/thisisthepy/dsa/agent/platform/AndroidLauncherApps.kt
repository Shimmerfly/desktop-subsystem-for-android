package io.github.thisisthepy.dsa.agent.platform

import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.app.usage.StorageStatsManager
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.os.Process
import android.os.UserManager
import android.os.storage.StorageManager
import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.tasks.AppList
import io.github.thisisthepy.dsa.agent.tasks.KeptDrawings
import io.github.thisisthepy.dsa.agent.tasks.LauncherApp
import io.github.thisisthepy.dsa.agent.tasks.LauncherApps
import io.github.thisisthepy.dsa.agent.tasks.UnlistedApp
import io.github.thisisthepy.dsa.agent.tasks.changesAppList

/**
 * The installed apps a launcher lists: those with an activity in the launcher category, from
 * the package manager. An app with several such activities is listed once, by the first, which
 * is the one the agent starts when the host launches the app.
 *
 * Every other installed app is named too, without an activity to open.
 *
 * The package manager's broadcasts say when a package is added, replaced, changed (an
 * activity turned on or off) or removed; a change of language renames apps, so it counts too.
 *
 * Each icon is drawn once and kept in [kept]: the whole list is read each time any app changes.
 * [forget] is told of the apps that are installed whenever that could be read whole.
 */
class AndroidLauncherApps(
    private val context: Context,
    private val log: Log,
    private val kept: KeptDrawings,
    private val forget: (installed: Set<String>) -> Unit,
) : LauncherApps {
    override fun list(): AppList {
        val pm = context.packageManager
        // Asked before the apps are read: storage unlocked in between only makes the list say
        // less than it holds, and the unlock's broadcast has it read again.
        val complete = context.getSystemService(UserManager::class.java)?.isUserUnlocked ?: false
        val launcher = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER)
        val activities = pm.queryIntentActivities(launcher, PackageManager.ResolveInfoFlags.of(0))
        val apps = LinkedHashMap<String, LauncherApp>()
        for (activity in activities) {
            val packageName = activity.activityInfo?.packageName ?: continue
            if (packageName in apps) continue
            val label = activity.loadLabel(pm).toString().ifEmpty { packageName }
            val icon = drawnOnce(pm, packageName, "${activity.activityInfo.name} ${activity.iconResource}") {
                val iconRes = if (activity.resolvePackageName == null) activity.iconResource else 0
                sharpIconPng(pm, activity.activityInfo.applicationInfo, iconRes) { activity.loadIcon(pm) }
            }
            apps[packageName] = details(pm, packageName, label, icon)
        }
        val unlisted = unlisted(pm, apps.keys)
        if (complete) forget(apps.keys + unlisted.map { it.packageName })
        return AppList(apps.values.toList(), unlisted, complete) { icon(pm, it) }
    }

    /** The icon [draw] makes of [what] of the app, or the one it made before; empty when it cannot. */
    private fun drawnOnce(pm: PackageManager, packageName: String, what: String, draw: () -> ByteArray): ByteArray =
        try {
            val info = pm.getPackageInfo(packageName, PackageManager.PackageInfoFlags.of(ALL))
            val stamp = drawingStamp(context, info, what)
            kept.read(packageName, stamp) ?: draw().also { kept.keep(packageName, stamp, it) }
        } catch (e: Exception) {
            log.warn("could not draw the icon of $packageName", e)
            ByteArray(0)
        }

    /**
     * The installed apps that are not among [listed], those the user turned off too: they are
     * still installed, so what the user chose for them stays. A program that runs as one of
     * Android's own users is no app, and neither is a package that only changes how others look:
     * it has nothing that could run.
     */
    private fun unlisted(pm: PackageManager, listed: Set<String>): List<UnlistedApp> =
        pm.getInstalledPackages(PackageManager.PackageInfoFlags.of(ALL)).mapNotNull { info ->
            val application = info.applicationInfo ?: return@mapNotNull null
            val app = info.packageName !in listed && Process.isApplicationUid(application.uid) && runs(pm, application)
            if (!app) return@mapNotNull null
            val label = application.loadLabel(pm).toString().ifEmpty { info.packageName }
            UnlistedApp(info.packageName, label, application.uid, info.lastUpdateTime)
        }

    /** Whether [application] has code of its own, or an activity that runs the platform's. */
    private fun runs(pm: PackageManager, application: ApplicationInfo): Boolean {
        if (application.flags and ApplicationInfo.FLAG_HAS_CODE != 0) return true
        val flags = PackageManager.PackageInfoFlags.of(ALL or PackageManager.GET_ACTIVITIES.toLong())
        return try {
            !pm.getPackageInfo(application.packageName, flags).activities.isNullOrEmpty()
        } catch (e: PackageManager.NameNotFoundException) {
            false
        }
    }

    /** The icon of an app no launcher lists; empty when it names none, or it cannot be drawn. */
    private fun icon(pm: PackageManager, packageName: String): ByteArray =
        try {
            val application = pm.getApplicationInfo(packageName, PackageManager.ApplicationInfoFlags.of(ALL))
            if (application.icon == 0) {
                ByteArray(0)
            } else {
                drawnOnce(pm, packageName, "${application.icon}") {
                    sharpIconPng(pm, application, application.icon) { application.loadIcon(pm) }
                }
            }
        } catch (e: Exception) {
            log.warn("could not draw the icon of $packageName", e)
            ByteArray(0)
        }

    /**
     * The app with its version, dates and sizes. What cannot be read stays empty, so the app is
     * still listed: the sizes need the usage stats permission, which a broken grant could take.
     */
    private fun details(pm: PackageManager, packageName: String, label: String, icon: ByteArray): LauncherApp {
        val info = try {
            pm.getPackageInfo(packageName, PackageManager.PackageInfoFlags.of(0))
        } catch (e: PackageManager.NameNotFoundException) {
            return LauncherApp(packageName, label, icon)
        }
        val flags = info.applicationInfo?.flags ?: 0
        val system = flags and (ApplicationInfo.FLAG_SYSTEM or ApplicationInfo.FLAG_UPDATED_SYSTEM_APP) != 0
        var appBytes = 0L
        var dataBytes = 0L
        var cacheBytes = 0L
        try {
            val stats = context.getSystemService(StorageStatsManager::class.java)
                .queryStatsForPackage(StorageManager.UUID_DEFAULT, packageName, Process.myUserHandle())
            appBytes = stats.appBytes
            cacheBytes = stats.cacheBytes
            // The data the stats report includes the cache; the host shows them apart.
            dataBytes = maxOf(0L, stats.dataBytes - stats.cacheBytes)
        } catch (e: Exception) {
            if (!warnedSizes) {
                warnedSizes = true
                log.warn("could not read the apps' storage sizes; they are reported as zero", e)
            }
        }
        val application = info.applicationInfo
        // Deprecated for apps to declare from Android 13, but still what the package manager
        // groups an installed app's uid by.
        @Suppress("DEPRECATION")
        val sharedUserId = info.sharedUserId.orEmpty()
        return LauncherApp(
            packageName = packageName,
            label = label,
            iconPng = icon,
            versionName = info.versionName.orEmpty(),
            versionCode = info.longVersionCode,
            firstInstallTimeMs = info.firstInstallTime,
            lastUpdateTimeMs = info.lastUpdateTime,
            systemApp = system,
            appBytes = appBytes,
            dataBytes = dataBytes,
            cacheBytes = cacheBytes,
            primaryAbi = application?.let { AndroidApks.primaryAbi(it) }.orEmpty(),
            nativeLibraries = application?.let { apks.libraries(it) }.orEmpty(),
            sharedUserId = sharedUserId,
            game = application?.let(::isGame) ?: false,
            uid = application?.uid ?: 0,
        )
    }

    /**
     * Whether the app says it is a game: its category is CATEGORY_GAME, or it sets the older
     * android:isGame, which the package manager keeps as FLAG_IS_GAME and still reports for
     * apps that have no category.
     */
    @Suppress("DEPRECATION")
    private fun isGame(application: ApplicationInfo): Boolean =
        application.category == ApplicationInfo.CATEGORY_GAME ||
            application.flags and ApplicationInfo.FLAG_IS_GAME != 0

    private val apks = AndroidApks()

    private var warnedSizes = false

    override fun listen(onChange: () -> Unit) {
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                if (intent.action != Intent.ACTION_PACKAGE_CHANGED || changesList(context.packageManager, intent)) onChange()
            }
        }
        val packages = IntentFilter().apply {
            addAction(Intent.ACTION_PACKAGE_ADDED)
            addAction(Intent.ACTION_PACKAGE_REPLACED)
            addAction(Intent.ACTION_PACKAGE_CHANGED)
            addAction(Intent.ACTION_PACKAGE_REMOVED)
            addDataScheme("package")
        }
        // The agent starts before the user's storage is unlocked, when only the apps that run
        // that early are listed; the rest appear once it is.
        val system = IntentFilter().apply {
            addAction(Intent.ACTION_LOCALE_CHANGED)
            addAction(Intent.ACTION_USER_UNLOCKED)
        }
        // Only the system sends these, so no other app can make the agent read the list.
        context.registerReceiver(receiver, packages, Context.RECEIVER_NOT_EXPORTED)
        context.registerReceiver(receiver, system, Context.RECEIVER_NOT_EXPORTED)
    }

    /** Whether the list may say something else after what [changed] tells was turned on or off. */
    private fun changesList(pm: PackageManager, changed: Intent): Boolean {
        val packageName = changed.data?.schemeSpecificPart
        val components = changed.getStringArrayExtra(Intent.EXTRA_CHANGED_COMPONENT_NAME_LIST)
        return changesAppList(packageName, components?.asList()) { name ->
            try {
                pm.getActivityInfo(ComponentName(packageName.orEmpty(), name), PackageManager.ComponentInfoFlags.of(ALL))
                true
            } catch (e: PackageManager.NameNotFoundException) {
                false
            }
        }
    }

    private companion object {
        /** Apps the user turned off, and those whose storage is still locked, count too. */
        const val ALL: Long = (PackageManager.MATCH_DISABLED_COMPONENTS or PackageManager.MATCH_DIRECT_BOOT_AWARE or
            PackageManager.MATCH_DIRECT_BOOT_UNAWARE).toLong()
    }
}
