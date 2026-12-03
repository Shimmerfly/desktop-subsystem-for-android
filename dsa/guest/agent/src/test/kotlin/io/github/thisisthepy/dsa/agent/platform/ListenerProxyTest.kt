package io.github.thisisthepy.dsa.agent.platform

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * The agent follows apps' Bluetooth permissions through a listener interface it finds at run
 * time. The framework keeps that listener as a map key, so the proxy must work as one: before,
 * its hashCode threw, the listener was never added, and the agent logged that it could not
 * follow apps' permissions.
 */
class ListenerProxyTest {
    /** The shape of PackageManager.OnPermissionsChangedListener on Android 16 and 17. */
    interface OnPermissionsChanged {
        fun onPermissionsChanged(uid: Int)

        fun onPermissionsChanged(uid: Int, persistentDeviceId: String) {
            if (persistentDeviceId == "default:0") onPermissionsChanged(uid)
        }
    }

    @Test
    fun fr26_the_permission_listener_can_be_kept_as_a_map_key() {
        val listener = listenerProxy(OnPermissionsChanged::class.java, "onPermissionsChanged", "test") {}
        val listeners = HashMap<Any, String>()
        listeners[listener] = "delegate"
        assertEquals("delegate", listeners[listener])
        assertTrue(listener == listener)
        val other = listenerProxy(OnPermissionsChanged::class.java, "onPermissionsChanged", "test") {}
        assertFalse(listener == other)
        assertEquals("test", listener.toString())
    }

    @Test
    fun fr26_the_permission_listener_hears_both_forms_of_a_change() {
        var heard = 0
        val listener = listenerProxy(OnPermissionsChanged::class.java, "onPermissionsChanged", "test") { heard++ }
            as OnPermissionsChanged
        listener.onPermissionsChanged(10_123)
        listener.onPermissionsChanged(10_123, "default:0")
        assertEquals(2, heard)
    }
}
