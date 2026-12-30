package io.github.thisisthepy.dsa.agent.platform

import android.content.Context
import android.net.ConnectivityManager
import android.net.IpPrefix
import android.net.LinkAddress
import android.net.LinkProperties
import android.net.NetworkAgent
import android.net.NetworkAgentConfig
import android.net.NetworkCapabilities
import android.net.NetworkScore
import android.net.ProxyInfo
import android.net.RouteInfo
import android.net.TransportInfo
import android.net.wifi.SupplicantState
import android.net.wifi.WifiInfo
import android.os.Looper
import io.github.thisisthepy.dsa.agent.network.Carrier
import io.github.thisisthepy.dsa.agent.network.DeviceNetwork
import io.github.thisisthepy.dsa.agent.network.DeviceNetworkPort
import io.github.thisisthepy.dsa.agent.network.capabilities
import java.net.Inet4Address
import java.net.InetAddress
import java.net.NetworkInterface

/**
 * A network the framework is told of through its NetworkAgent, as the Wi-Fi and the Ethernet
 * service tell it of theirs. The agent may because it holds NETWORK_FACTORY as a platform app.
 * The network has no device in the guest's kernel: the framework notes that it cannot set one up
 * and goes on, and an app's connection needs none.
 */
@Suppress("DEPRECATION")
class AndroidDeviceNetwork(private val context: Context, private val looper: Looper) : DeviceNetworkPort {
    private var agent: NetworkAgent? = null

    override fun connect(network: DeviceNetwork) {
        // One the framework took only half.
        disconnect()
        val (type, name) = when (network.carrier) {
            Carrier.WIRED -> ConnectivityManager.TYPE_ETHERNET to "Ethernet"
            Carrier.WIFI -> ConnectivityManager.TYPE_WIFI to "WIFI"
            Carrier.CELLULAR -> ConnectivityManager.TYPE_MOBILE to "MOBILE"
        }
        val config = NetworkAgentConfig.Builder().setLegacyType(type).setLegacyTypeName(name)
        network.ssid?.let { config.setLegacyExtraInfo("\"$it\"") }
        val score = NetworkScore.Builder().setLegacyInt(SCORE).build()
        val added = object : NetworkAgent(
            context, looper, "DsaHostNetwork", capabilities(network), link(network), score, config.build(), null,
        ) {}
        agent = added
        added.register()
        added.markConnected()
    }

    override fun update(network: DeviceNetwork, reachedAnew: Boolean) {
        if (reachedAnew) agent?.sendLinkProperties(link(network))
        agent?.sendNetworkCapabilities(capabilities(network))
    }

    override fun disconnect() {
        agent?.unregister()
        agent = null
    }

    private fun capabilities(network: DeviceNetwork): NetworkCapabilities {
        val type = Class.forName("android.net.NetworkCapabilities\$Builder")
        val builder = type.getConstructor().newInstance()
        val addCapability = type.getMethod("addCapability", Int::class.java)
        for (capability in network.capabilities()) addCapability.invoke(builder, capability)
        val transport = when (network.carrier) {
            Carrier.WIRED -> NetworkCapabilities.TRANSPORT_ETHERNET
            Carrier.WIFI -> NetworkCapabilities.TRANSPORT_WIFI
            Carrier.CELLULAR -> NetworkCapabilities.TRANSPORT_CELLULAR
        }
        type.getMethod("addTransportType", Int::class.java).invoke(builder, transport)
        network.dbm?.let { type.getMethod("setSignalStrength", Int::class.java).invoke(builder, it) }
        if (network.carrier == Carrier.WIFI) {
            network.ssid?.let { type.getMethod("setSsid", String::class.java).invoke(builder, "\"$it\"") }
            type.getMethod("setTransportInfo", TransportInfo::class.java).invoke(builder, wifi(network))
        }
        return type.getMethod("build").invoke(builder) as NetworkCapabilities
    }

    /**
     * The Wi-Fi as the Wi-Fi service describes one it joined. Its name, access point and number are
     * taken out by the framework for an app that may not know the location.
     */
    private fun wifi(network: DeviceNetwork): WifiInfo {
        val builder = WifiInfo.Builder().setNetworkId(NETWORK_ID)
        network.ssid?.let { builder.setSsid(it.toByteArray()) }
        network.link.bssid?.let { builder.setBssid(it) }
        network.dbm?.let { builder.setRssi(it) }
        val wifi = builder.build()
        fun set(name: String, value: Int) {
            if (value > 0) WifiInfo::class.java.getMethod(name, Int::class.java).invoke(wifi, value)
        }
        set("setFrequency", network.link.mhz)
        set("setLinkSpeed", network.link.txMbps)
        set("setTxLinkSpeedMbps", network.link.txMbps)
        set("setRxLinkSpeedMbps", network.link.rxMbps)
        WifiInfo::class.java.getMethod("setSupplicantState", SupplicantState::class.java)
            .invoke(wifi, SupplicantState.COMPLETED)
        network.addresses.firstOrNull { it.address is Inet4Address }?.let {
            WifiInfo::class.java.getMethod("setInetAddress", InetAddress::class.java).invoke(wifi, it.address)
        }
        return wifi
    }

    private fun link(network: DeviceNetwork) = LinkProperties().apply {
        val known = network.addresses.firstNotNullOfOrNull { NetworkInterface.getByInetAddress(it.address)?.name }
        val name = known ?: when (network.carrier) {
            Carrier.WIRED -> "eth0"
            Carrier.WIFI -> "wlan0"
            Carrier.CELLULAR -> "rmnet0"
        }
        interfaceName = name
        val address = LinkAddress::class.java.getConstructor(InetAddress::class.java, Int::class.java)
        setLinkAddresses(network.addresses.map { address.newInstance(it.address, it.prefix) })
        val route = RouteInfo::class.java.getConstructor(
            IpPrefix::class.java, InetAddress::class.java, String::class.java, Int::class.java,
        )
        for (gateway in network.addresses.mapNotNull { it.gateway }.distinct()) {
            val everywhere = InetAddress.getByAddress(ByteArray(if (gateway is Inet4Address) 4 else 16))
            addRoute(route.newInstance(IpPrefix(everywhere, 0), gateway, name, RouteInfo.RTN_UNICAST))
        }
        // What is asked here the host's resolver answers: the guest's kernel hands it over.
        setDnsServers(listOf(InetAddress.getByAddress(byteArrayOf(127, 0, 0, 1))))
        if (network.mtu > 0) mtu = network.mtu
        // The guest's kernel hands what is sent there to the app's own process on the host. What
        // is for the guest itself stays in it: the host refuses a way to its own address.
        if (network.proxied) httpProxy = ProxyInfo.buildDirectProxy("127.0.0.1", PROXY_PORT, HERE)
    }

    private companion object {
        /** Where the host's proxy is on the guest's own address. */
        const val PROXY_PORT = 3128

        /** The guest's own names and addresses, which no proxy is asked for. */
        val HERE = listOf("localhost", "127.0.0.1", "::1")

        /** The number of the one network the Wi-Fi service knows. */
        const val NETWORK_ID = 0

        /** What the framework gives a Wi-Fi that works. */
        const val SCORE = 60
    }
}
