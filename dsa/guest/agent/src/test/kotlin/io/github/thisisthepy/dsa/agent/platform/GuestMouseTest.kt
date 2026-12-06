package io.github.thisisthepy.dsa.agent.platform

import android.view.InputDevice
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class GuestMouseTest {
    @Test
    fun fr5_the_guests_mouse_stays_its_captured_events_device_while_capture_is_held() {
        val name = AndroidInputInjector.GUEST_MOUSE
        // Before capture the reader lists the mouse with SOURCE_MOUSE and its wheel's range there.
        assertTrue(AndroidInputInjector.isGuestMouse(name, InputDevice.SOURCE_MOUSE) { it == InputDevice.SOURCE_MOUSE })
        // While a window holds capture it lists it with SOURCE_MOUSE_RELATIVE and the ranges
        // under that source: still the guest's mouse, which every captured event names.
        assertTrue(
            AndroidInputInjector.isGuestMouse(name, InputDevice.SOURCE_MOUSE_RELATIVE) {
                it == InputDevice.SOURCE_MOUSE_RELATIVE
            },
        )
        // Another device, or the mouse's name without a wheel, is not it.
        assertFalse(AndroidInputInjector.isGuestMouse("USB Mouse", InputDevice.SOURCE_MOUSE) { true })
        assertFalse(AndroidInputInjector.isGuestMouse(name, InputDevice.SOURCE_MOUSE) { false })
        assertFalse(AndroidInputInjector.isGuestMouse(name, InputDevice.SOURCE_KEYBOARD) { true })
    }
}
