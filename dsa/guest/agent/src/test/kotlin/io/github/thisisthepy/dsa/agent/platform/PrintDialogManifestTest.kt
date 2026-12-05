package io.github.thisisthepy.dsa.agent.platform

import java.io.File
import javax.xml.parsers.DocumentBuilderFactory
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.w3c.dom.Element

/**
 * An app that prints opens the agent's print screen, never the print spooler's, so the host's
 * print dialog is the only one the user sees.
 */
class PrintDialogManifestTest {
    private val android = "http://schemas.android.com/apk/res/android"

    private val manifest: Element = DocumentBuilderFactory.newInstance()
        .apply { isNamespaceAware = true }
        .newDocumentBuilder()
        .parse(File("src/main/AndroidManifest.xml"))
        .documentElement

    private fun Element.children(tag: String): List<Element> {
        val nodes = getElementsByTagName(tag)
        return (0 until nodes.length).map { nodes.item(it) as Element }
    }

    private fun Element.attr(name: String): String = getAttributeNS(android, name)

    @Test
    fun fr26_the_agent_takes_androids_print_dialog_so_only_the_hosts_opens() {
        val activity = manifest.children("activity").singleOrNull { activity ->
            activity.children("action").any { it.attr("name") == "android.print.PRINT_DIALOG" }
        }
        assertNotNull("no screen of the agent takes Android's print dialog", activity)
        assertEquals(".platform.HostPrintActivity", activity!!.attr("name"))
        val filter = activity.children("intent-filter").single()
        // The spooler's filter has no priority; a higher one wins for a privileged app.
        assertTrue("the agent's filter must outrank the spooler's", filter.attr("priority").toInt() > 0)
        assertEquals(
            listOf("android.intent.category.DEFAULT"),
            filter.children("category").map { it.attr("name") },
        )
        val data = filter.children("data").single()
        assertEquals("printjob", data.attr("scheme"))
        // Only the system opens it, as it opens the spooler's.
        assertEquals("android.permission.BIND_PRINT_SPOOLER_SERVICE", activity.attr("permission"))
        assertEquals("true", activity.attr("exported"))
        assertEquals("", activity.attr("process"))
    }

    @Test
    fun fr26_the_agent_may_record_its_print_jobs_in_the_spooler_as_the_spoolers_screen_does() {
        val permission = "android.permission.BIND_PRINT_SPOOLER_SERVICE"
        val requested = manifest.children("uses-permission").map { it.attr("name") }
        assertTrue("the manifest asks for $permission", permission in requested)
        val allowed = File("privapp-permissions-dsa-agent.xml").readText()
        assertTrue("the privileged allowlist has $permission", "\"$permission\"" in allowed)
    }

    @Test
    fun fr26_the_agent_offers_no_print_service_that_would_bring_androids_print_screen_back() {
        val services = manifest.children("service").filter { service ->
            service.children("action").any { it.attr("name") == "android.printservice.PrintService" }
        }
        assertEquals(emptyList<Element>(), services)
    }
}
