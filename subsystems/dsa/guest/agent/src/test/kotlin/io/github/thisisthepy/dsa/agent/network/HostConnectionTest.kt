package io.github.thisisthepy.dsa.agent.network

import com.google.protobuf.ByteString
import io.github.thisisthepy.dsa.agent.AGENT
import io.github.thisisthepy.dsa.agent.Agent
import io.github.thisisthepy.dsa.agent.FakeActions
import io.github.thisisthepy.dsa.agent.FakeEndpoint
import io.github.thisisthepy.dsa.agent.FakeInjector
import io.github.thisisthepy.dsa.agent.FakeLocator
import io.github.thisisthepy.dsa.agent.FakeScheduler
import io.github.thisisthepy.dsa.agent.FakeTasks
import io.github.thisisthepy.dsa.agent.FakeWindowing
import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.control.v1.ConnectionAddress
import io.github.thisisthepy.dsa.control.v1.ConnectionCarrier
import io.github.thisisthepy.dsa.control.v1.Envelope
import io.github.thisisthepy.dsa.control.v1.ScreenState
import java.net.InetAddress
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import io.github.thisisthepy.dsa.control.v1.HostConnection as Word

private class FakeDevice : DeviceNetworkPort {
    val calls = mutableListOf<Pair<String, DeviceNetwork?>>()
    val reachedAnew = mutableListOf<Boolean>()
    var fails = false

    override fun connect(network: DeviceNetwork) {
        if (fails) throw IllegalStateException("no framework yet")
        calls += "connect" to network
    }

    override fun update(network: DeviceNetwork, reachedAnew: Boolean) {
        this.reachedAnew += reachedAnew
        calls += "update" to network
    }

    override fun disconnect() {
        calls += "disconnect" to null
    }
}

private object Quiet : Log {
    override fun info(message: String) {}

    override fun warn(message: String, error: Throwable?) {}
}

class HostConnectionTest {
    private val device = FakeDevice()
    private val connection = HostConnection(device, Quiet)

    private fun hear(word: Word.Builder) =
        assertTrue(connection.handle(Envelope.newBuilder().setHostConnection(word).build()))

    private fun wifi(ssid: String, bars: Int, metered: Boolean = false) = Word.newBuilder()
        .setCarrier(ConnectionCarrier.CONNECTION_CARRIER_WIFI)
        .setSsid(ssid)
        .setSignalKnown(true)
        .setBars(bars)
        .setMetered(metered)

    private fun kinds() = device.calls.map { it.first }

    @Test
    fun fr28_android_shows_the_host_connection_type() {
        hear(
            Word.newBuilder()
                .setCarrier(ConnectionCarrier.CONNECTION_CARRIER_WIRED)
                .setMtu(1500)
                .addAddresses(
                    ConnectionAddress.newBuilder()
                        .setAddress(ByteString.copyFrom(byteArrayOf(10, 0, 0, 7)))
                        .setPrefix(24)
                        .setGateway(ByteString.copyFrom(byteArrayOf(10, 0, 0, 1))),
                ),
        )
        val address = DeviceAddress(InetAddress.getByName("10.0.0.7"), 24, InetAddress.getByName("10.0.0.1"))
        val wired = DeviceNetwork(Carrier.WIRED, null, null, false, false, listOf(address), 1500)
        assertEquals(listOf("connect" to wired), device.calls)
    }

    @Test
    fun fr28_the_same_wifi_changes_in_place_and_another_one_takes_its_place() {
        hear(wifi("home", 3))
        hear(wifi("home", 3))
        hear(wifi("home", 4, metered = true))
        assertEquals(listOf("connect", "update"), kinds())
        assertEquals(4, device.calls.last().second?.bars)
        assertEquals(true, device.calls.last().second?.metered)
        hear(wifi("cafe", 2))
        assertEquals(listOf("connect", "update", "disconnect", "connect"), kinds())
        assertEquals("cafe", device.calls.last().second?.ssid)
    }

    @Test
    fun fr28_a_host_that_goes_offline_takes_the_network_away_until_it_is_back() {
        hear(wifi("home", 3))
        hear(Word.newBuilder())
        hear(Word.newBuilder())
        hear(wifi("home", 3))
        assertEquals(listOf("connect", "disconnect", "connect"), kinds())
    }

    @Test
    fun fr28_a_network_the_framework_did_not_take_is_given_to_it_again() {
        device.fails = true
        hear(wifi("home", 3))
        device.fails = false
        hear(wifi("home", 3))
        assertEquals(listOf("connect"), kinds())
    }

    @Test
    fun fr28_a_network_the_host_reaches_through_a_proxy_says_so_and_changes_in_place() {
        hear(wifi("home", 3))
        hear(wifi("home", 3).setProxied(true))
        hear(wifi("home", 3).setProxied(false))
        assertEquals(listOf("connect", "update", "update"), kinds())
        assertEquals(listOf(false, true, false), device.calls.map { it.second?.proxied })
    }

    @Test
    fun fr28_the_network_reaches_the_internet_and_says_what_it_costs() {
        val home = DeviceNetwork(Carrier.WIFI, "home", 3, metered = false, roaming = false, emptyList(), 0)
        assertEquals(listOf(12, 21, 20, 28, 11, 18), home.capabilities())
        val paid = home.copy(metered = true, roaming = true)
        assertEquals(listOf(12, 21, 20, 28), paid.capabilities())
    }

    @Test
    fun fr28_the_wifi_is_described_as_the_host_tells_of_it() {
        hear(
            wifi("home", 4).setBssid("02:1a:2b:3c:4d:5e").setRssiDbm(-57).setFrequencyMhz(5180)
                .setTxMbps(866).setRxMbps(780),
        )
        // Another access point of the same network.
        hear(wifi("home", 3).setBssid("02:1a:2b:3c:4d:5f").setRssiDbm(-66).setFrequencyMhz(2437))
        assertEquals(listOf("connect", "update"), kinds())
        assertEquals(WifiLink("02:1a:2b:3c:4d:5e", -57, 5180, 866, 780), device.calls[0].second?.link)
        assertEquals(-57, device.calls[0].second?.dbm)
        assertEquals(WifiLink("02:1a:2b:3c:4d:5f", -66, 2437), device.calls[1].second?.link)
    }

    @Test
    fun fr28_what_the_host_does_not_tell_of_the_wifi_is_not_made_up() {
        hear(wifi("home", 4))
        assertEquals(WifiLink(), device.calls.last().second?.link)
        // The bars still say about how strong the signal is.
        assertEquals(-60, device.calls.last().second?.dbm)
        hear(
            Word.newBuilder().setCarrier(ConnectionCarrier.CONNECTION_CARRIER_WIRED)
                .setBssid("02:1a:2b:3c:4d:5e").setRssiDbm(-57),
        )
        assertEquals(WifiLink(), device.calls.last().second?.link)
        assertEquals(null, device.calls.last().second?.dbm)
    }

    private fun address(last: Int) = ConnectionAddress.newBuilder()
        .setAddress(ByteString.copyFrom(byteArrayOf(10, 0, 0, last.toByte()))).setPrefix(24)

    @Test
    fun nfr1_how_the_network_is_reached_is_told_again_only_when_that_changed() {
        hear(wifi("home", 3).addAddresses(address(7)))
        hear(wifi("home", 4).addAddresses(address(7)))
        hear(wifi("home", 4, metered = true).addAddresses(address(7)))
        hear(wifi("home", 4, metered = true).addAddresses(address(8)))
        hear(wifi("home", 4, metered = true).addAddresses(address(8)).setMtu(1400))
        hear(wifi("home", 4, metered = true).addAddresses(address(8)).setMtu(1400).setProxied(true))
        assertEquals(listOf(false, false, true, true, true), device.reachedAnew)
    }

    @Test
    fun nfr1_with_the_screen_off_the_signal_waits_until_it_is_on() {
        hear(wifi("home", 3).setRssiDbm(-66).setTxMbps(400))
        connection.screen(false)
        hear(wifi("home", 2).setRssiDbm(-75).setTxMbps(200))
        hear(wifi("home", 4).setRssiDbm(-57).setTxMbps(866))
        assertEquals(listOf("connect"), kinds())
        connection.screen(true)
        assertEquals(listOf("connect", "update"), kinds())
        assertEquals(-57, device.calls.last().second?.dbm)
        connection.screen(false)
        connection.screen(true)
        assertEquals("told once", listOf("connect", "update"), kinds())
    }

    @Test
    fun nfr1_a_signal_that_is_as_before_when_the_screen_is_on_again_is_no_news() {
        hear(wifi("home", 3))
        connection.screen(false)
        hear(wifi("home", 2))
        hear(wifi("home", 3))
        connection.screen(true)
        assertEquals(listOf("connect"), kinds())
    }

    @Test
    fun fr28_with_the_screen_off_all_but_the_signal_is_told_at_once_and_the_signal_with_it() {
        hear(wifi("home", 3))
        connection.screen(false)
        hear(wifi("home", 2))
        hear(wifi("home", 2, metered = true))
        assertEquals(listOf("connect", "update"), kinds())
        assertEquals(2, device.calls.last().second?.bars)
        hear(wifi("home", 1, metered = true))
        hear(wifi("cafe", 4))
        hear(Word.newBuilder())
        assertEquals(listOf("connect", "update", "disconnect", "connect", "disconnect"), kinds())
        connection.screen(true)
        assertEquals("nothing is left of the network that is gone", 5, device.calls.size)
    }

    @Test
    fun nfr1_the_agent_holds_the_signal_back_while_the_host_shows_no_window() {
        val scheduler = FakeScheduler()
        val daemon = FakeEndpoint()
        val locator = FakeLocator().apply { up = daemon }
        Agent(
            AGENT, FakeTasks(), FakeActions(), locator, FakeWindowing(), FakeInjector(), scheduler, Quiet,
            deviceNetwork = device,
        ).start()
        scheduler.runDue()
        fun said(envelope: Envelope.Builder) {
            daemon.deliver(envelope.build().toByteArray())
            scheduler.runDue()
        }
        said(Envelope.newBuilder().setHostConnection(wifi("home", 3)))
        said(Envelope.newBuilder().setScreenState(ScreenState.newBuilder().setOn(false)))
        said(Envelope.newBuilder().setHostConnection(wifi("home", 2)))
        assertEquals(listOf("connect"), kinds())
        said(Envelope.newBuilder().setScreenState(ScreenState.newBuilder().setOn(true)))
        assertEquals(listOf("connect", "update"), kinds())
    }

    @Test
    fun fr28_other_frames_are_left_to_others() {
        assertFalse(connection.handle(Envelope.getDefaultInstance()))
    }
}
