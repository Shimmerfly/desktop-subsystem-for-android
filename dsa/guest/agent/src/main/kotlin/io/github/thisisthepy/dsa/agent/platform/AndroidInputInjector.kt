package io.github.thisisthepy.dsa.agent.platform

import android.content.Context
import android.hardware.input.InputManager
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.InputDevice
import android.view.InputEvent
import android.view.KeyEvent
import android.view.MotionEvent
import io.github.thisisthepy.dsa.agent.input.InjectedKey
import io.github.thisisthepy.dsa.agent.input.InjectedMotion
import io.github.thisisthepy.dsa.agent.input.InputInjector
import java.lang.reflect.InvocationTargetException
import java.lang.reflect.Method

/**
 * Puts motion and key events into the guest's input through InputManager.injectInputEvent, the call
 * behind `input tap`. The event goes through the input dispatcher like a real device's: to
 * the window under the pointer on the default display, which is the one freeform display.
 *
 * It needs INJECT_EVENTS, a signature permission the agent holds as a platform app.
 * injectInputEvent and MotionEvent.setActionButton are not in the SDK, and are called by
 * reflection; a platform app is exempt from the framework's limits on such calls.
 *
 * The other way in would be a uinput device. It would need /dev/uinput opened by a process
 * the SELinux policy allows, which an app is not, and a mouse there reports movement, not
 * places, so each event would need the pointer's position on the guest kept in step with
 * the host's. Injection takes the place, the source, the tool and the buttons of each event
 * as they are.
 *
 * The wheel's and the keys' devices are input devices of their own: the guest's mouse
 * ([GUEST_MOUSE]) and the guest's keyboard ([GUEST_KEYBOARD]), which the control daemon makes
 * on uinput at boot. Their IDs are read once here and again only when the framework says an
 * input device was added, changed or removed, on the main thread's looper, so nothing is
 * asked per event.
 */
class AndroidInputInjector(context: Context) : InputInjector, InputManager.InputDeviceListener {
    private val inputManager: InputManager = context.getSystemService(InputManager::class.java)

    /** The guest's mouse's input device ID; null while there is none. */
    @Volatile
    private var guestMouse: Int? = null

    /** The guest's keyboard's input device ID; null while there is none. */
    @Volatile
    private var guestKeyboard: Int? = null

    init {
        inputManager.registerInputDeviceListener(this, Handler(Looper.getMainLooper()))
        guestMouse = findGuestMouse()
        guestKeyboard = findGuestKeyboard()
    }

    /**
     * The guest's keyboard: the device of that name that is a physical (not virtual)
     * alphabetic keyboard.
     */
    private fun findGuestKeyboard(): Int? = inputManager.inputDeviceIds.firstOrNull { id ->
        val device = inputManager.getInputDevice(id) ?: return@firstOrNull false
        device.name == GUEST_KEYBOARD && !device.isVirtual &&
            device.supportsSource(InputDevice.SOURCE_KEYBOARD) &&
            device.keyboardType == InputDevice.KEYBOARD_TYPE_ALPHABETIC
    }

    /** The guest's mouse ([isGuestMouse]). */
    private fun findGuestMouse(): Int? = inputManager.inputDeviceIds.firstOrNull { id ->
        val device = inputManager.getInputDevice(id) ?: return@firstOrNull false
        isGuestMouse(device.name, device.sources) { source ->
            device.getMotionRange(MotionEvent.AXIS_VSCROLL, source) != null
        }
    }

    override fun onInputDeviceAdded(deviceId: Int) {
        if (guestMouse == null) guestMouse = findGuestMouse()
        if (guestKeyboard == null) guestKeyboard = findGuestKeyboard()
    }

    override fun onInputDeviceRemoved(deviceId: Int) {
        if (guestMouse == deviceId) guestMouse = findGuestMouse()
        if (guestKeyboard == deviceId) guestKeyboard = findGuestKeyboard()
    }

    override fun onInputDeviceChanged(deviceId: Int) {
        if (guestMouse == null || guestMouse == deviceId) guestMouse = findGuestMouse()
        if (guestKeyboard == null || guestKeyboard == deviceId) guestKeyboard = findGuestKeyboard()
    }

    override fun mouseDevice(): Int? = guestMouse

    override fun keyboardDevice(): Int? = guestKeyboard
    private val injectInputEvent: Method = InputManager::class.java
        .getMethod("injectInputEvent", InputEvent::class.java, Int::class.javaPrimitiveType)
    private val setActionButton: Method? = try {
        MotionEvent::class.java.getMethod("setActionButton", Int::class.javaPrimitiveType)
    } catch (e: NoSuchMethodException) {
        null
    }

    override fun now(): Long = SystemClock.uptimeMillis()

    override fun inject(motion: InjectedMotion): Boolean {
        val properties = motion.pointers.map { pointer ->
            MotionEvent.PointerProperties().apply {
                id = pointer.id
                toolType = pointer.toolType
            }
        }.toTypedArray()
        val coords = motion.pointers.map { pointer ->
            MotionEvent.PointerCoords().apply {
                x = pointer.x
                y = pointer.y
                pressure = pointer.pressure
                size = 1f
                orientation = pointer.orientation
                if (pointer.tilt != 0f) setAxisValue(MotionEvent.AXIS_TILT, pointer.tilt)
                if (motion.vscroll != 0f) setAxisValue(MotionEvent.AXIS_VSCROLL, motion.vscroll)
                if (motion.hscroll != 0f) setAxisValue(MotionEvent.AXIS_HSCROLL, motion.hscroll)
                if (motion.relativeX != 0f) setAxisValue(MotionEvent.AXIS_RELATIVE_X, motion.relativeX)
                if (motion.relativeY != 0f) setAxisValue(MotionEvent.AXIS_RELATIVE_Y, motion.relativeY)
            }
        }.toTypedArray()
        val event = MotionEvent.obtain(
            motion.downTime,
            now(),
            motion.action,
            properties.size,
            properties,
            coords,
            0,
            motion.buttonState,
            1f,
            1f,
            motion.deviceId,
            0,
            motion.source,
            motion.flags,
        )
        return try {
            if (motion.actionButton != 0) setActionButton?.invoke(event, motion.actionButton)
            injectInputEvent.invoke(inputManager, event, INJECT_INPUT_EVENT_MODE_ASYNC) as Boolean
        } catch (e: InvocationTargetException) {
            throw (e.cause as? RuntimeException) ?: IllegalStateException(e.cause)
        } finally {
            event.recycle()
        }
    }

    /**
     * Puts a key event into the guest's input. The input dispatcher sends it to the focused
     * window of the display it names. InputEvent.setDisplayId is not in the SDK either; on a
     * framework without it the event goes to the focused display, which is the same one.
     */
    override fun injectKey(key: InjectedKey): Boolean {
        val event = KeyEvent(
            key.downTime,
            key.eventTime,
            key.action,
            key.keyCode,
            key.repeatCount,
            KeyEvent.normalizeMetaState(key.metaState),
            key.deviceId,
            0,
            key.flags,
            key.source,
        )
        return try {
            setDisplayId?.invoke(event, key.displayId)
            injectInputEvent.invoke(inputManager, event, INJECT_INPUT_EVENT_MODE_ASYNC) as Boolean
        } catch (e: InvocationTargetException) {
            throw (e.cause as? RuntimeException) ?: IllegalStateException(e.cause)
        }
    }

    private val setDisplayId: Method? = try {
        InputEvent::class.java.getMethod("setDisplayId", Int::class.javaPrimitiveType)
    } catch (e: NoSuchMethodException) {
        null
    }

    companion object {
        /** The name the control daemon gives the guest's mouse (its guest_mouse module). */
        const val GUEST_MOUSE = "DSA mouse"

        /**
         * Whether a device named [name] with [sources] is the guest's mouse: the device of that
         * name that is a mouse with a vertical wheel ([hasWheel] of the mouse's source). The
         * input reader lists a mouse with SOURCE_MOUSE, and with SOURCE_MOUSE_RELATIVE and its
         * ranges under that source while a window holds pointer capture. It says the device
         * changed each time, and the mouse is the same device all the while: its captured events
         * name it too.
         */
        fun isGuestMouse(name: String, sources: Int, hasWheel: (source: Int) -> Boolean): Boolean {
            if (name != GUEST_MOUSE) return false
            return listOf(InputDevice.SOURCE_MOUSE, InputDevice.SOURCE_MOUSE_RELATIVE).any { source ->
                sources and source == source && hasWheel(source)
            }
        }

        /** The name the control daemon gives the guest's keyboard (its guest_keyboard module). */
        const val GUEST_KEYBOARD = "DSA keyboard"

        // InputManager.INJECT_INPUT_EVENT_MODE_ASYNC: return once the event is queued, without
        // waiting for an app to handle it, so a slow app never holds up the next event.
        const val INJECT_INPUT_EVENT_MODE_ASYNC = 0
    }
}
