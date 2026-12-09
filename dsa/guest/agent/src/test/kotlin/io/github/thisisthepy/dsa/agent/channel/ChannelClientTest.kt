package io.github.thisisthepy.dsa.agent.channel

import io.github.thisisthepy.dsa.agent.FakeEndpoint
import io.github.thisisthepy.dsa.agent.FakeLocator
import io.github.thisisthepy.dsa.agent.FakeScheduler
import io.github.thisisthepy.dsa.agent.RecordingLog
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ChannelClientTest {
    private val scheduler = FakeScheduler()
    private val locator = FakeLocator()
    private val frames = mutableListOf<String>()
    private val properties = mutableListOf<Pair<String, String>>()
    private var connections = 0
    private var losses = 0
    private val log = RecordingLog()
    private val client = ChannelClient(
        locator = locator,
        scheduler = scheduler,
        log = log,
        onFrame = { frames += String(it) },
        onConnected = { connections++ },
        onLost = { losses++ },
        onProperty = { name, value -> properties += name to value },
    )

    @Test
    fun nfr3_each_property_value_the_daemon_tells_reaches_the_agent_once_on_its_thread() {
        scheduler.post { client.start() }
        val daemon = FakeEndpoint()
        locator.up = daemon
        scheduler.runDue()
        // Nothing is waiting while the daemon tells nothing.
        assertEquals(0, scheduler.waiting)
        assertEquals(emptyList<Pair<String, String>>(), properties)

        daemon.property("vendor.dsa.app.trim.done", "7 sent")
        assertEquals("on the scheduler's thread, not the binder's", emptyList<Pair<String, String>>(), properties)
        scheduler.runDue()
        assertEquals(listOf("vendor.dsa.app.trim.done" to "7 sent"), properties)
        assertEquals(0, scheduler.waiting)

        // A value an old connection told after the daemon died is not taken.
        daemon.die()
        scheduler.runDue()
        daemon.property("vendor.dsa.app.trim.done", "8 sent")
        scheduler.runDue()
        assertEquals(1, properties.size)
    }

    @Test
    fun fr3_the_agent_waits_for_the_control_daemon() {
        scheduler.post { client.start() }
        scheduler.runDue()
        assertFalse(client.connected)
        assertFalse(client.send("early".toByteArray()))

        val daemon = FakeEndpoint()
        locator.up = daemon
        scheduler.runDue()

        assertTrue(client.connected)
        assertEquals(1, connections)
        assertTrue(client.send("frame".toByteArray()))
        assertEquals(listOf("frame"), daemon.sent.map { String(it) })
        daemon.deliver("from the host".toByteArray())
        scheduler.runDue()
        assertEquals(listOf("from the host"), frames)
    }

    @Test
    fun fr26_the_agent_connects_when_the_daemon_is_registered_and_wakes_on_no_timer() {
        scheduler.post { client.start() }
        scheduler.runDue()
        assertEquals(1, locator.watches)

        // Nothing is waiting to run while the daemon is not there: no timer looks for it.
        assertEquals(0, scheduler.waiting)
        scheduler.advance(120_000)
        assertFalse(client.connected)
        assertEquals(1, locator.watches)

        // The service manager reports it: the agent connects at once, without time passing.
        val daemon = FakeEndpoint()
        locator.up = daemon
        scheduler.runDue()
        assertTrue(client.connected)
        assertEquals(1, connections)

        // The same daemon reported again is the connection the agent has.
        locator.reportAgain(daemon)
        scheduler.runDue()
        assertEquals(1, connections)
        assertEquals(0, losses)
    }

    @Test
    fun fr2_an_agent_the_service_manager_refuses_says_so_once_in_its_log() {
        locator.refusal = SecurityException("SELinux denied for service.")
        scheduler.post { client.start() }
        scheduler.advance(120_000)
        assertFalse(client.connected)
        assertEquals(1, log.lines.count { it.contains("SELinux") })
    }

    @Test
    fun fr3_the_agent_subscribes_again_when_the_daemon_restarts() {
        val first = FakeEndpoint()
        locator.up = first
        scheduler.post { client.start() }
        scheduler.runDue()
        assertEquals(1, connections)

        assertEquals(0, losses)
        first.die()
        scheduler.runDue()
        assertFalse(client.connected)
        // The agent hears the daemon is gone, once, for what it learns only from the daemon.
        assertEquals(1, losses)

        val second = FakeEndpoint()
        locator.up = second
        scheduler.runDue()

        assertTrue(client.connected)
        assertEquals(2, connections)
        assertNotNull(second.subscriber)
        // A frame the dead connection still delivers is not taken for one of the new connection.
        first.subscriber!!.invoke("stale".toByteArray())
        second.deliver("fresh".toByteArray())
        scheduler.runDue()
        assertEquals(listOf("fresh"), frames)
    }

    @Test
    fun fr26_a_daemon_registered_before_the_old_ones_death_is_heard_replaces_it() {
        val first = FakeEndpoint()
        locator.up = first
        scheduler.post { client.start() }
        scheduler.runDue()

        // Init started the daemon again; its registration comes before the old one's death.
        first.dead = true
        val second = FakeEndpoint()
        locator.up = second
        scheduler.runDue()
        assertTrue(client.connected)
        assertEquals(2, connections)
        // The agent forgets what it heard from the old daemon before it hears the new one.
        assertEquals(1, losses)

        // The late death of the old daemon leaves the new connection alone.
        first.die()
        scheduler.runDue()
        assertTrue(client.connected)
        assertEquals(1, losses)
        assertTrue(client.send("frame".toByteArray()))
        assertEquals(1, second.sent.size)
    }

    @Test
    fun fr3_a_send_to_a_dead_daemon_waits_for_it_to_be_registered_again() {
        val first = FakeEndpoint()
        locator.up = first
        scheduler.post { client.start() }
        scheduler.runDue()

        first.dead = true
        assertFalse(client.send("lost".toByteArray()))
        assertFalse(client.connected)
        assertEquals(1, losses)

        locator.up = FakeEndpoint()
        scheduler.runDue()
        assertTrue(client.connected)
        assertEquals(2, connections)
    }

    @Test
    fun fr3_a_daemon_that_dies_while_subscribing_is_subscribed_to_when_registered_again() {
        locator.up = FakeEndpoint().apply { dead = true }
        scheduler.post { client.start() }
        scheduler.runDue()
        assertFalse(client.connected)
        // Not tried again on a timer.
        assertEquals(0, scheduler.waiting)
        scheduler.advance(120_000)
        assertFalse(client.connected)

        locator.up = FakeEndpoint()
        scheduler.runDue()
        assertTrue(client.connected)
    }
}
