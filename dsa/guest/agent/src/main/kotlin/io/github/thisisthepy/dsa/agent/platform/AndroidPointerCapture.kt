package io.github.thisisthepy.dsa.agent.platform

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.hardware.input.InputManager
import android.os.IBinder
import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.input.CaptureListener
import io.github.thisisthepy.dsa.agent.input.PointerCaptureWindows
import java.lang.reflect.InvocationTargetException
import java.lang.reflect.Method

// The signature permission that guards input injection; the SDK hides its name.
private const val INJECT_EVENTS = "android.permission.INJECT_EVENTS"

/**
 * The framework's pointer capture. The guest's input manager (framework patch 0027) tells the
 * agent each time a window gains or loses capture with a broadcast to the agent's package that
 * only a holder of INJECT_EVENTS receives; the receiver takes it from the system alone (it is not
 * exported, and the sender must hold INJECT_EVENTS too). It carries whether the window holds
 * capture, the window's input token and the uid of its app.
 *
 * Ending a capture is InputManager.requestPointerCapture(token, UNCAPTURED), the call behind
 * View.releasePointerCapture, which is not in the SDK and is called by reflection. The input
 * manager grants it while the window has the focus, which a window holding capture always has.
 */
class AndroidPointerCapture(private val context: Context, private val log: Log) : PointerCaptureWindows {
    private val inputManager: InputManager = context.getSystemService(InputManager::class.java)

    private val requestPointerCapture: Method? = try {
        InputManager::class.java.getMethod(
            "requestPointerCapture",
            IBinder::class.java,
            Int::class.javaPrimitiveType,
        )
    } catch (e: NoSuchMethodException) {
        null
    }

    override fun watch(listener: CaptureListener): Boolean {
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                val token = intent.getBundleExtra(EXTRA_WINDOW)?.getBinder(EXTRA_TOKEN) ?: return
                listener.changed(
                    token,
                    intent.getBooleanExtra(EXTRA_CAPTURED, false),
                    intent.getIntExtra(EXTRA_UID, -1),
                )
            }
        }
        // The main thread's looper; the listener hands it on to the agent's thread.
        context.registerReceiver(
            receiver,
            IntentFilter(ACTION),
            INJECT_EVENTS,
            null,
            Context.RECEIVER_NOT_EXPORTED,
        )
        return true
    }

    override fun uidOf(packageName: String): Int? = try {
        context.packageManager.getPackageUid(packageName, 0)
    } catch (e: android.content.pm.PackageManager.NameNotFoundException) {
        null
    }

    override fun release(token: Any): Boolean {
        val window = token as? IBinder ?: return false
        val method = requestPointerCapture ?: run {
            log.warn("the framework has no InputManager.requestPointerCapture; a capture cannot be ended")
            return false
        }
        return try {
            method.invoke(inputManager, window, UNCAPTURED)
            true
        } catch (e: InvocationTargetException) {
            log.warn("the framework refused to end a pointer capture", e.cause)
            false
        } catch (e: ReflectiveOperationException) {
            log.warn("could not ask the framework to end a pointer capture", e)
            false
        }
    }

    private companion object {
        /** What framework patch 0027 sends, and its extras. */
        const val ACTION = "io.github.thisisthepy.dsa.agent.action.POINTER_CAPTURE"
        const val EXTRA_CAPTURED = "captured"
        const val EXTRA_UID = "uid"
        const val EXTRA_WINDOW = "window"
        const val EXTRA_TOKEN = "token"

        /** android.os.PointerCaptureMode.UNCAPTURED (View.POINTER_CAPTURE_MODE_UNCAPTURED). */
        const val UNCAPTURED = 0
    }
}
