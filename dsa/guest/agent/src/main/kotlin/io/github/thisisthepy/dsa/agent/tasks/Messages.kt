package io.github.thisisthepy.dsa.agent.tasks

import com.google.protobuf.ByteString
import io.github.thisisthepy.dsa.agent.windowing.Size
import io.github.thisisthepy.dsa.control.v1.AppInfo
import io.github.thisisthepy.dsa.control.v1.AppShortcut
import io.github.thisisthepy.dsa.control.v1.AppShortcuts
import io.github.thisisthepy.dsa.control.v1.PinShortcutRequest
import io.github.thisisthepy.dsa.control.v1.Envelope
import io.github.thisisthepy.dsa.control.v1.InstalledApp
import io.github.thisisthepy.dsa.control.v1.InstalledApps
import io.github.thisisthepy.dsa.control.v1.Rect
import io.github.thisisthepy.dsa.control.v1.TaskRemoved
import io.github.thisisthepy.dsa.control.v1.TaskUpdated

/** The control frames the agent sends, each one encoded Envelope. */
object Messages {
    /** [task], with [display] as the largest size the guest can give it, when known. */
    fun taskUpdated(task: TaskSnapshot, display: Size? = null): ByteArray {
        val bounds = Rect.newBuilder()
            .setLeft(task.bounds.left)
            .setTop(task.bounds.top)
            .setRight(task.bounds.right)
            .setBottom(task.bounds.bottom)
        val update = TaskUpdated.newBuilder()
            .setTaskId(task.taskId)
            .setBounds(bounds)
            .setPackageName(task.packageName.orEmpty())
            .setLabel(task.label)
            .setFocused(task.focused)
            .setDensityDpi(maxOf(0, task.densityDpi))
        if (display != null && display.width > 0 && display.height > 0) {
            update.setMaxWidth(display.width).setMaxHeight(display.height)
        }
        update.setMinWidth(maxOf(0, task.minWidth)).setMinHeight(maxOf(0, task.minHeight))
        update.setStatusBarAppearance(
            when (task.statusBar) {
                StatusBarAppearance.LIGHT -> io.github.thisisthepy.dsa.control.v1.StatusBarAppearance.STATUS_BAR_APPEARANCE_LIGHT
                StatusBarAppearance.DARK -> io.github.thisisthepy.dsa.control.v1.StatusBarAppearance.STATUS_BAR_APPEARANCE_DARK
                StatusBarAppearance.UNKNOWN -> io.github.thisisthepy.dsa.control.v1.StatusBarAppearance.STATUS_BAR_APPEARANCE_UNSPECIFIED
            },
        )
        update.setStatusBarColor(task.statusBarColor)
        update.setOrientation(
            when (task.orientation) {
                TaskOrientation.PORTRAIT -> io.github.thisisthepy.dsa.control.v1.TaskOrientation.TASK_ORIENTATION_PORTRAIT
                TaskOrientation.LANDSCAPE -> io.github.thisisthepy.dsa.control.v1.TaskOrientation.TASK_ORIENTATION_LANDSCAPE
                TaskOrientation.UNSPECIFIED -> io.github.thisisthepy.dsa.control.v1.TaskOrientation.TASK_ORIENTATION_UNSPECIFIED
            },
        )
        update.setFullscreen(task.fullscreen)
        update.setFullscreenRequest(
            when (task.fullscreenRequest) {
                FullScreenRequest.EXPLICIT -> io.github.thisisthepy.dsa.control.v1.FullScreenRequest.FULL_SCREEN_REQUEST_EXPLICIT
                FullScreenRequest.BARS_HIDDEN -> io.github.thisisthepy.dsa.control.v1.FullScreenRequest.FULL_SCREEN_REQUEST_BARS_HIDDEN
                FullScreenRequest.NONE -> io.github.thisisthepy.dsa.control.v1.FullScreenRequest.FULL_SCREEN_REQUEST_NONE
            },
        )
        update.setPictureInPicture(task.pictureInPicture)
        update.setTransparentCaption(task.transparentCaption)
        update.setTitleBarContractForced(task.transparentCaption && task.titleBarContractForced)
        if (task.transparentCaption) {
            for (area in task.captionInteractive) {
                update.addCaptionInteractive(
                    Rect.newBuilder().setLeft(area.left).setTop(area.top).setRight(area.right).setBottom(area.bottom),
                )
            }
        }
        update.setCanGoBack(task.canGoBack)
        update.setHandlesDensityChange(task.handlesDensityChange)
        update.setForcedDensityAvailable(task.forcedDensityAvailable)
        update.setBelowTitleBar(task.belowTitleBar)
        return Envelope.newBuilder().setTaskUpdated(update).build().toByteArray()
    }

    fun appInfo(packageName: String, details: AppDetails): ByteArray {
        val info = AppInfo.newBuilder()
            .setPackageName(packageName)
            .setLabel(details.label)
            .setIconPng(ByteString.copyFrom(details.iconPng))
            .setCaptionIconPng(ByteString.copyFrom(details.captionIconPng))
            .setMultipleWindows(details.multipleWindows)
        return Envelope.newBuilder().setAppInfo(info).build().toByteArray()
    }

    fun installedApp(app: LauncherApp): ByteArray {
        val info = InstalledApp.newBuilder()
            .setPackageName(app.packageName)
            .setLabel(app.label)
            .setIconPng(ByteString.copyFrom(app.iconPng))
            .setVersionName(app.versionName)
            .setVersionCode(app.versionCode)
            .setFirstInstallTimeMs(maxOf(0L, app.firstInstallTimeMs))
            .setLastUpdateTimeMs(maxOf(0L, app.lastUpdateTimeMs))
            .setSystemApp(app.systemApp)
            .setAppBytes(maxOf(0L, app.appBytes))
            .setDataBytes(maxOf(0L, app.dataBytes))
            .setCacheBytes(maxOf(0L, app.cacheBytes))
            .setPrimaryAbi(app.primaryAbi)
            .addAllNativeLibraries(io.github.thisisthepy.dsa.agent.install.NativeLibraries.messages(app.nativeLibraries))
            .setSharedUserId(app.sharedUserId)
            .setGame(app.game)
        return Envelope.newBuilder().setInstalledApp(info).build().toByteArray()
    }

    fun installedApps(packageNames: List<String>): ByteArray =
        Envelope.newBuilder()
            .setInstalledApps(InstalledApps.newBuilder().addAllPackageNames(packageNames))
            .build()
            .toByteArray()

    /** [shortcut] as the host reads it. */
    fun shortcut(shortcut: LauncherShortcut): AppShortcut =
        AppShortcut.newBuilder()
            .setId(shortcut.id)
            .setShortLabel(shortcut.shortLabel)
            .setLongLabel(shortcut.longLabel)
            .setIconPng(ByteString.copyFrom(shortcut.iconPng))
            .setRank(maxOf(0, shortcut.rank))
            .setManifest(shortcut.manifest)
            .setDynamic(shortcut.dynamic)
            .setPinned(shortcut.pinned)
            .build()

    fun appShortcuts(packageName: String, shortcuts: List<LauncherShortcut>): ByteArray =
        Envelope.newBuilder()
            .setAppShortcuts(
                AppShortcuts.newBuilder()
                    .setPackageName(packageName)
                    .addAllShortcuts(shortcuts.map { shortcut(it) }),
            )
            .build()
            .toByteArray()

    fun pinShortcutRequest(requestId: Int, packageName: String, appLabel: String, pinned: LauncherShortcut): ByteArray =
        Envelope.newBuilder()
            .setPinShortcutRequest(
                PinShortcutRequest.newBuilder()
                    .setRequestId(requestId)
                    .setPackageName(packageName)
                    .setAppLabel(appLabel)
                    .setShortcut(shortcut(pinned)),
            )
            .build()
            .toByteArray()

    fun taskRemoved(taskId: Int): ByteArray =
        Envelope.newBuilder().setTaskRemoved(TaskRemoved.newBuilder().setTaskId(taskId)).build().toByteArray()
}
