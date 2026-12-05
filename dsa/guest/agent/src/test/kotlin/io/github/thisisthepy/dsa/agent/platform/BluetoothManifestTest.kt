package io.github.thisisthepy.dsa.agent.platform

import java.io.File
import javax.xml.parsers.DocumentBuilderFactory
import org.junit.Assert.assertTrue
import org.junit.Test
import org.w3c.dom.Element

/**
 * The agent turns Android's Bluetooth adapter on and off, bonds with the host's paired devices
 * and confirms Android's side of a pairing the host agreed to: the manifest asks for
 * Bluetooth's runtime permissions, which the default permissions grant from the first boot,
 * and for its privileged ones, which the privileged permission list names.
 */
class BluetoothManifestTest {
    private fun names(path: String, tag: String): Set<String> {
        val document = DocumentBuilderFactory.newInstance()
            .apply { isNamespaceAware = true }
            .newDocumentBuilder()
            .parse(File(path))
        val nodes = document.getElementsByTagName(tag)
        return (0 until nodes.length).map { (nodes.item(it) as Element) }
            .map { element ->
                element.getAttributeNS("http://schemas.android.com/apk/res/android", "name")
                    .ifEmpty { element.getAttribute("name") }
            }
            .toSet()
    }

    @Test
    fun fr26_the_agent_may_drive_bluetooth() {
        val manifest = names("src/main/AndroidManifest.xml", "uses-permission")
        val runtime = listOf("android.permission.BLUETOOTH_CONNECT", "android.permission.BLUETOOTH_SCAN")
        val privileged = listOf(
            "android.permission.BLUETOOTH_PRIVILEGED",
            "android.permission.OBSERVE_GRANT_REVOKE_PERMISSIONS",
            "android.permission.MANAGE_COMPANION_DEVICES",
            // The process observer, which says when an app's foreground service of the
            // connected device type starts and stops.
            "android.permission.SET_ACTIVITY_WATCHER",
        )
        for (permission in runtime + privileged) assertTrue(permission, permission in manifest)
        val granted = names("default-permissions-dsa-agent.xml", "permission")
        for (permission in runtime) assertTrue(permission, permission in granted)
        val listed = names("privapp-permissions-dsa-agent.xml", "permission")
        for (permission in privileged) assertTrue(permission, permission in listed)
    }
}
