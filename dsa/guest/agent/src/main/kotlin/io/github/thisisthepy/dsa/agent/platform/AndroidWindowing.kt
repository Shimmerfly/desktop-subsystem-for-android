package io.github.thisisthepy.dsa.agent.platform

import android.content.ContentResolver
import android.content.Context
import android.database.ContentObserver
import android.graphics.Point
import android.hardware.display.DisplayManager
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.view.Display
import io.github.thisisthepy.dsa.agent.windowing.Size
import io.github.thisisthepy.dsa.agent.windowing.WindowingControl

/**
 * The window manager settings behind freeform windows.
 *
 * The two global settings are the ones the developer options write; the window manager
 * observes them. The display's windowing mode is set through the window manager service
 * (IWindowManager.setWindowingMode), which is not in the SDK and is called by reflection.
 */
class AndroidWindowing(private val context: Context) : WindowingControl {
    override fun enableFreeform() {
        val resolver = context.contentResolver
        Settings.Global.putInt(resolver, ENABLE_FREEFORM_SUPPORT, 1)
        Settings.Global.putInt(resolver, FORCE_RESIZABLE_ACTIVITIES, 1)
    }

    /**
     * Writes the user rotation 0 and auto-rotation off whenever either setting says otherwise,
     * now and each time one changes. The window manager reads both from Settings.System and
     * observes them; with the display fixed to the user rotation it turns the display to
     * whatever user_rotation says.
     */
    override fun keepDisplayUnturned() {
        val resolver = context.contentResolver
        unturn(resolver)
        val observer = object : ContentObserver(Handler(Looper.getMainLooper())) {
            override fun onChange(selfChange: Boolean) {
                try {
                    unturn(resolver)
                } catch (e: Exception) {
                    // Thrown here it would end the agent's main thread; the next change tries again.
                }
            }
        }
        for (name in listOf(Settings.System.USER_ROTATION, Settings.System.ACCELEROMETER_ROTATION)) {
            resolver.registerContentObserver(Settings.System.getUriFor(name), false, observer)
        }
    }

    private fun unturn(resolver: ContentResolver) {
        // Written only when different, so the agent's own write does not call it again.
        if (Settings.System.getInt(resolver, Settings.System.USER_ROTATION, NATURAL_ROTATION) != NATURAL_ROTATION) {
            Settings.System.putInt(resolver, Settings.System.USER_ROTATION, NATURAL_ROTATION)
        }
        if (Settings.System.getInt(resolver, Settings.System.ACCELEROMETER_ROTATION, 0) != 0) {
            Settings.System.putInt(resolver, Settings.System.ACCELEROMETER_ROTATION, 0)
        }
    }

    override fun displayWindowingMode(): Int {
        return windowManagerInterface().getMethod("getWindowingMode", Int::class.javaPrimitiveType)
            .invoke(windowManager(), Display.DEFAULT_DISPLAY) as Int
    }

    override fun setDisplayWindowingMode(mode: Int) {
        windowManagerInterface()
            .getMethod("setWindowingMode", Int::class.javaPrimitiveType, Int::class.javaPrimitiveType)
            .invoke(windowManager(), Display.DEFAULT_DISPLAY, mode)
    }

    /**
     * The display's logical size, which task bounds are measured in. getRealSize includes the
     * whole display; the guest has no system bars to take away.
     */
    override fun displaySize(): Size {
        val display = context.getSystemService(DisplayManager::class.java).getDisplay(Display.DEFAULT_DISPLAY)
            ?: error("the default display is not up")
        val size = Point()
        @Suppress("DEPRECATION")
        display.getRealSize(size)
        return Size(size.x, size.y)
    }

    /**
     * The display manager calls on the main thread when the default display changes: its
     * size grows when the hwcomposer reports it connected again at a larger size.
     */
    override fun listenToDisplay(onChange: () -> Unit) {
        val listener = object : DisplayManager.DisplayListener {
            override fun onDisplayAdded(displayId: Int) {}

            override fun onDisplayRemoved(displayId: Int) {}

            override fun onDisplayChanged(displayId: Int) {
                if (displayId == Display.DEFAULT_DISPLAY) onChange()
            }
        }
        context.getSystemService(DisplayManager::class.java)
            .registerDisplayListener(listener, Handler(Looper.getMainLooper()))
    }

    // The methods are looked up on the interface: the proxy class that implements it is private.
    private fun windowManagerInterface(): Class<*> = Class.forName("android.view.IWindowManager")

    private fun windowManager(): Any =
        Class.forName("android.view.WindowManagerGlobal").getMethod("getWindowManagerService").invoke(null)
            ?: error("the window manager service is not up")

    private companion object {
        // Settings.Global.DEVELOPMENT_ENABLE_FREEFORM_WINDOWS_SUPPORT
        const val ENABLE_FREEFORM_SUPPORT = "enable_freeform_support"

        // Settings.Global.DEVELOPMENT_FORCE_RESIZABLE_ACTIVITIES
        const val FORCE_RESIZABLE_ACTIVITIES = "force_resizable_activities"

        // Surface.ROTATION_0.
        const val NATURAL_ROTATION = 0
    }
}
