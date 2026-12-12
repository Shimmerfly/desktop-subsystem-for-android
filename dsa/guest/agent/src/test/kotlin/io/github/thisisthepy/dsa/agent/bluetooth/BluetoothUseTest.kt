package io.github.thisisthepy.dsa.agent.bluetooth

import io.github.thisisthepy.dsa.agent.RecordingLog
import io.github.thisisthepy.dsa.agent.decode
import io.github.thisisthepy.dsa.control.v1.BluetoothRadio
import io.github.thisisthepy.dsa.control.v1.Envelope
import io.github.thisisthepy.dsa.control.v1.HostBluetoothAdapter
import io.github.thisisthepy.dsa.control.v1.HostBluetoothDevice
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Android's Bluetooth runs only while an app that uses it is open: the agent asks the host for
 * its adapter, turns Android's on when the host's radio is on, bonds with the host's paired
 * devices, and turns it off again a while after the last such app closes.
 */
class BluetoothUseTest {
    private val log = RecordingLog()
    private val sent = mutableListOf<Envelope>()
    private var connected = true
    private var now = 0L
    private val delayed = mutableListOf<Pair<Long, () -> Unit>>()

    private class FakePort : BluetoothPort {
        var on = false
        val users = mutableSetOf(
            "com.example.scanner", "com.example.fitness", "com.example.watch", "com.example.music", "android",
        )
        val bonded = mutableSetOf<String>()
        val bondsStarted = mutableListOf<HostPaired>()
        var confirm: ((String) -> Boolean)? = null
        var permissionsChanged: (() -> Unit)? = null
        var scanningKeptOff = false
        override fun present() = true
        override fun enabled() = on
        override fun ready() = on
        var stateChanged: (() -> Unit)? = null
        // Android reports every change of the adapter, the agent's own too.
        override fun enable(): Boolean {
            on = true
            stateChanged?.invoke()
            return true
        }
        override fun disable(): Boolean {
            on = false
            stateChanged?.invoke()
            return true
        }

        /** The system turns the adapter on by itself, as it does at boot when it was left on. */
        fun systemTurnsOn() {
            on = true
            stateChanged?.invoke()
        }
        override fun followState(changed: () -> Unit) {
            stateChanged = changed
        }
        override fun keepScanningOff() {
            scanningKeptOff = true
        }
        override fun bonded() = bonded.toSet()
        override fun bonding() = false
        override fun bond(device: HostPaired): Boolean {
            bondsStarted += device
            bonded += device.address
            // Android says the bond changed, as it does once one ends.
            bondsChanged?.invoke()
            return true
        }
        var bondsChanged: (() -> Unit)? = null
        var servicesChanged: ((Int, Int, Int) -> Unit)? = null
        val servicesAtStart = mutableMapOf<Int, Pair<Int, Int>>()
        val packages = mutableMapOf(
            10_123 to listOf("com.example.fitness"),
            10_200 to listOf("com.example.notes"),
            10_300 to listOf("com.example.music"),
            1_000 to listOf("android", "com.android.phone"),
        )
        var companionsChanged: ((Set<String>) -> Unit)? = null
        override fun followForegroundServices(changed: (pid: Int, uid: Int, types: Int) -> Unit) {
            servicesChanged = changed
        }
        override fun foregroundServicesNow() = servicesAtStart.toMap()
        override fun packagesOf(uid: Int) = packages[uid].orEmpty()
        override fun followCompanions(changed: (packages: Set<String>) -> Unit) {
            companionsChanged = changed
            changed(emptySet())
        }
        /** How many times each package was asked about, each a call into Android's package manager. */
        val asked = mutableMapOf<String, Int>()
        override fun usesBluetooth(packageName: String): Boolean {
            asked[packageName] = (asked[packageName] ?: 0) + 1
            return packageName in users
        }
        override fun listen(
            confirm: (address: String) -> Boolean,
            permissionsChanged: () -> Unit,
            bondsChanged: () -> Unit,
        ) {
            this.confirm = confirm
            this.permissionsChanged = permissionsChanged
            this.bondsChanged = bondsChanged
        }
    }

    private val port = FakePort()
    private val use = BluetoothUse(
        send = { sent += decode(it); true },
        port = port,
        log = log,
        isConnected = { connected },
        schedule = { delay, work -> delayed += (now + delay) to work },
        clock = { now },
    )

    /**
     * The agent starts and hears from dsa-channeld, as it connects, what Android's stack
     * holds: here nothing.
     */
    private fun start() {
        use.start()
        stackHolds(false)
    }

    private fun advance(millis: Long) {
        now += millis
        while (true) {
            val due = delayed.filter { it.first <= now }
            if (due.isEmpty()) return
            delayed.removeAll(due)
            due.forEach { it.second() }
        }
    }

    private fun host(radio: BluetoothRadio, vararg paired: HostBluetoothDevice) {
        use.handle(
            Envelope.newBuilder().setHostBluetoothAdapter(
                HostBluetoothAdapter.newBuilder().setRadio(radio).addAllPaired(paired.toList()),
            ).build(),
        )
    }

    private val headphones = HostBluetoothDevice.newBuilder()
        .setAddress(0x001A7DDA7113L).setName("Headphones").setPaired(true).setClassic(true).build()
    private val sensor = HostBluetoothDevice.newBuilder()
        .setAddress(0xC47C8D6A3301uL.toLong()).setName("Sensor").setPaired(true).setLe(true).build()

    private fun usesRadio(): List<Boolean> =
        sent.filter { it.bodyCase == Envelope.BodyCase.BLUETOOTH_USE }.map { it.bluetoothUse.radio }

    @Test
    fun fr26_bluetooth_is_off_until_an_app_that_uses_it_opens() {
        port.on = true
        start()
        assertFalse("an adapter Android kept on goes off", port.on)
        assertTrue(port.scanningKeptOff)
        use.tasks(setOf("com.example.notes"))
        assertTrue(sent.isEmpty())
        assertFalse(port.on)
    }

    @Test
    fun fr26_an_app_that_uses_bluetooth_turns_the_adapter_on_when_the_host_radio_is_on() {
        start()
        use.tasks(setOf("com.example.scanner"))
        assertEquals(listOf(true), usesRadio())
        // Not before the host says its radio is on.
        assertFalse(port.on)
        host(BluetoothRadio.BLUETOOTH_RADIO_ON)
        assertTrue(port.on)
    }

    @Test
    fun fr26_the_adapter_goes_off_a_while_after_the_last_app_closes() {
        start()
        use.tasks(setOf("com.example.scanner"))
        host(BluetoothRadio.BLUETOOTH_RADIO_ON)
        use.tasks(emptySet())
        advance(BluetoothUse.GRACE_MS - 1)
        assertTrue("an app reopened at once finds it on", port.on)
        advance(1)
        assertFalse(port.on)
        assertEquals(listOf(true, false), usesRadio())
    }

    @Test
    fun fr26_an_app_reopened_within_the_grace_keeps_the_adapter_on() {
        start()
        use.tasks(setOf("com.example.scanner"))
        host(BluetoothRadio.BLUETOOTH_RADIO_ON)
        use.tasks(emptySet())
        advance(1_000)
        use.tasks(setOf("com.example.scanner"))
        advance(BluetoothUse.GRACE_MS)
        assertTrue(port.on)
    }

    @Test
    fun fr26_a_host_radio_that_is_off_or_denied_shows_as_an_adapter_that_is_off() {
        start()
        use.tasks(setOf("com.example.scanner"))
        host(BluetoothRadio.BLUETOOTH_RADIO_ON)
        assertTrue(port.on)
        for (radio in listOf(BluetoothRadio.BLUETOOTH_RADIO_OFF, BluetoothRadio.BLUETOOTH_RADIO_DENIED,
            BluetoothRadio.BLUETOOTH_RADIO_ABSENT)) {
            host(radio)
            assertFalse(radio.name, port.on)
            host(BluetoothRadio.BLUETOOTH_RADIO_ON)
            assertTrue(radio.name, port.on)
        }
    }

    @Test
    fun fr26_the_hosts_paired_devices_become_androids_bonded_devices() {
        start()
        use.tasks(setOf("com.example.scanner"))
        host(BluetoothRadio.BLUETOOTH_RADIO_ON, headphones, sensor)
        // The next bond starts when Android says the last one changed, not on a timer.
        advance(0)
        assertTrue(delayed.isEmpty())
        assertEquals(
            listOf(HostPaired("00:1A:7D:DA:71:13", le = false), HostPaired("C4:7C:8D:6A:33:01", le = true)),
            port.bondsStarted,
        )
        // Android's side of those pairings is confirmed for the user; another device's is not.
        assertTrue(port.confirm!!("00:1a:7d:da:71:13"))
        assertFalse(port.confirm!!("11:22:33:44:55:66"))
    }

    @Test
    fun fr26_an_app_granted_bluetooth_while_open_turns_it_on() {
        port.users.clear()
        start()
        use.tasks(setOf("com.example.scanner"))
        assertTrue(usesRadio().isEmpty())
        port.users += "com.example.scanner"
        port.permissionsChanged!!()
        advance(0)
        assertEquals(listOf(true), usesRadio())
    }

    @Test
    fun fr4_following_the_open_apps_asks_android_about_each_app_once_until_its_permissions_change() {
        // The tasks are followed on every change, each new size of a window among them, on the
        // agent's thread, which the next size waits for.
        start()
        repeat(5) { use.tasks(setOf("com.example.scanner", "com.example.notes")) }
        assertEquals(mapOf("com.example.scanner" to 1, "com.example.notes" to 1), port.asked)

        // Android says permissions changed: the open apps are asked again, once.
        port.permissionsChanged!!()
        advance(0)
        use.tasks(setOf("com.example.scanner", "com.example.notes"))
        assertEquals(mapOf("com.example.scanner" to 2, "com.example.notes" to 2), port.asked)

        // An app that closes and opens again is asked again.
        use.tasks(setOf("com.example.scanner"))
        use.tasks(setOf("com.example.scanner", "com.example.notes"))
        assertEquals(mapOf("com.example.scanner" to 2, "com.example.notes" to 3), port.asked)
    }

    @Test
    fun fr26_a_host_that_connects_again_hears_an_app_uses_bluetooth() {
        connected = false
        start()
        use.tasks(setOf("com.example.scanner"))
        assertTrue(sent.isEmpty())
        connected = true
        use.connected()
        assertEquals(listOf(true), usesRadio())
    }

    @Test
    fun fr26_the_adapter_the_system_turns_on_after_start_goes_off_while_no_app_uses_it() {
        // At boot the system's enable is still in its low energy states, which read as off,
        // when the agent starts, so the first look finds nothing to turn off.
        start()
        assertFalse(port.on)
        port.systemTurnsOn()
        advance(0)
        assertFalse("an adapter no app uses goes off", port.on)
        assertTrue(sent.isEmpty())
    }

    @Test
    fun fr26_the_adapter_the_system_turns_on_while_an_app_uses_it_stays_on() {
        start()
        use.tasks(setOf("com.example.scanner"))
        port.systemTurnsOn()
        advance(0)
        assertTrue(port.on)
        host(BluetoothRadio.BLUETOOTH_RADIO_ON)
        advance(0)
        assertTrue(port.on)
    }

    @Test
    fun fr26_the_adapter_the_system_turns_on_within_the_grace_stays_on_until_it_ends() {
        start()
        use.tasks(setOf("com.example.scanner"))
        host(BluetoothRadio.BLUETOOTH_RADIO_ON)
        use.tasks(emptySet())
        port.disable()
        advance(1_000)
        port.systemTurnsOn()
        advance(0)
        assertTrue("an app reopened at once finds it on", port.on)
        advance(BluetoothUse.GRACE_MS)
        assertFalse(port.on)
    }

    @Test
    fun fr26_an_adapter_turned_on_while_the_host_radio_is_off_goes_off() {
        start()
        use.tasks(setOf("com.example.scanner"))
        host(BluetoothRadio.BLUETOOTH_RADIO_OFF)
        port.systemTurnsOn()
        advance(0)
        assertFalse(port.on)
    }

    private fun stackHolds(busy: Boolean) {
        use.handle(
            Envelope.newBuilder().setBluetoothUse(
                io.github.thisisthepy.dsa.control.v1.BluetoothUse.newBuilder()
                    .setRadio(true).setHal(true).setBusy(busy),
            ).build(),
        )
    }

    private val connectedDevice = BluetoothUse.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE

    /** ServiceInfo's media playback and data sync types. */
    private val mediaPlayback = 0x02
    private val dataSync = 0x01

    @Test
    fun fr26_a_background_app_keeps_using_bluetooth() {
        start()
        // A fitness app's foreground service of the connected device type starts with no
        // window open, in its process 501.
        port.servicesChanged!!(501, 10_123, connectedDevice or dataSync)
        advance(0)
        assertEquals(listOf(true), usesRadio())
        host(BluetoothRadio.BLUETOOTH_RADIO_ON)
        assertTrue(port.on)
        // A note app that does not use Bluetooth, and the system's own processes, count for
        // nothing.
        port.servicesChanged!!(502, 10_200, connectedDevice)
        port.servicesChanged!!(503, 1_000, connectedDevice)
        advance(0)
        assertEquals(listOf(true), usesRadio())

        // Its service stops, but Android's stack still holds its background scan or connection
        // (a JobScheduler job's, say): Bluetooth stays on, and its GATT notifications keep
        // coming.
        stackHolds(true)
        port.servicesChanged!!(501, 10_123, dataSync)
        advance(BluetoothUse.GRACE_MS * 2)
        assertTrue(port.on)

        // The stack lets it go: the adapter goes off after the grace, and its memory is given
        // back.
        stackHolds(false)
        advance(BluetoothUse.GRACE_MS - 1)
        assertTrue(port.on)
        advance(1)
        assertFalse(port.on)
        assertEquals(listOf(true, false), usesRadio())
    }

    @Test
    fun fr26_an_agent_that_starts_again_leaves_bluetooth_on_under_a_scan_the_stack_holds() {
        // The agent's process ended and a new one starts while Android's stack holds an app's
        // background scan: the adapter is on, and no app of the agent's uses Bluetooth.
        port.on = true
        use.start()
        assertTrue("the adapter stays on before dsa-channeld says what the stack holds", port.on)
        // The system turning the adapter on is no reason to turn it off either.
        port.systemTurnsOn()
        advance(0)
        assertTrue(port.on)

        // dsa-channeld says, as the agent connects, that the stack holds the scan.
        stackHolds(true)
        assertTrue(port.on)
        assertEquals(listOf(true), usesRadio())
        host(BluetoothRadio.BLUETOOTH_RADIO_ON)
        advance(BluetoothUse.GRACE_MS * 2)
        assertTrue("the scan goes on", port.on)
    }

    @Test
    fun fr26_an_agent_that_starts_again_turns_bluetooth_off_once_the_stack_holds_nothing() {
        port.on = true
        use.start()
        assertTrue(port.on)
        // dsa-channeld says, as the agent connects, that the stack holds nothing.
        stackHolds(false)
        assertFalse("an adapter nothing uses goes off", port.on)
        assertTrue(sent.isEmpty())
    }

    @Test
    fun fr26_bluetooth_stays_on_while_dsa_channeld_is_gone() {
        start()
        use.tasks(setOf("com.example.scanner"))
        host(BluetoothRadio.BLUETOOTH_RADIO_ON)
        // dsa-channeld dies, and with it the word on what the stack holds; the app closes.
        connected = false
        use.disconnected()
        use.tasks(emptySet())
        advance(BluetoothUse.GRACE_MS)
        assertTrue("the stack may hold a scan nobody hears of now", port.on)

        // It is back, and says the stack holds nothing: the adapter goes off.
        connected = true
        use.connected()
        assertTrue(port.on)
        stackHolds(false)
        assertFalse(port.on)
    }

    @Test
    fun fr26_a_background_app_keeps_using_bluetooth_through_a_companion_device() {
        start()
        port.companionsChanged!!(setOf("com.example.watch"))
        advance(0)
        host(BluetoothRadio.BLUETOOTH_RADIO_ON)
        assertTrue(port.on)
        advance(BluetoothUse.GRACE_MS * 2)
        assertTrue("a companion device keeps Bluetooth on with no window", port.on)
        port.companionsChanged!!(emptySet())
        advance(0)
        advance(BluetoothUse.GRACE_MS)
        assertFalse(port.on)
    }

    @Test
    fun fr26_an_app_working_when_the_agent_starts_turns_bluetooth_on() {
        port.servicesAtStart[501] = 10_123 to connectedDevice
        start()
        assertEquals(listOf(true), usesRadio())
    }

    @Test
    fun fr26_another_foreground_service_does_not_keep_bluetooth_on() {
        // A music app that holds Bluetooth's permissions plays from a foreground service of
        // the media playback type: Android does not count that as using Bluetooth, nor does
        // the agent, so Bluetooth and its memory stay off.
        port.servicesAtStart[601] = 10_300 to mediaPlayback
        start()
        port.servicesChanged!!(602, 10_300, mediaPlayback or dataSync)
        advance(0)
        assertTrue(usesRadio().isEmpty())
        assertFalse(port.on)
        // When it keeps a device connected from one, it does.
        port.servicesChanged!!(602, 10_300, mediaPlayback or connectedDevice)
        advance(0)
        assertEquals(listOf(true), usesRadio())
        // Its process ends: the use ends with it, once the grace after the agent hears of it
        // has passed.
        port.servicesChanged!!(602, 10_300, 0)
        advance(0)
        assertEquals(listOf(true), usesRadio())
        advance(BluetoothUse.GRACE_MS)
        assertEquals(listOf(true, false), usesRadio())
    }

    @Test
    fun fr26_a_device_service_that_ends_at_once_leaves_bluetooth_off() {
        start()
        advance(0)
        // The service starts and its process ends before the agent's thread hears of either.
        port.servicesChanged!!(801, 10_123, connectedDevice)
        port.servicesChanged!!(801, 10_123, 0)
        advance(BluetoothUse.GRACE_MS)
        assertFalse(use.wanted)
        assertFalse(port.on)
    }

    @Test
    fun nfr3_other_processes_foreground_services_wake_nothing() {
        start()
        advance(0)
        // Services of other types, and processes that never ran a device service ending, are
        // not even handed to the agent's thread.
        port.servicesChanged!!(701, 10_300, mediaPlayback)
        port.servicesChanged!!(702, 10_200, 0)
        // Nor do the system's own processes.
        port.servicesChanged!!(704, 1_000, connectedDevice)
        assertTrue(delayed.isEmpty())
        // A device service is, and so is the end of the process that ran it.
        port.servicesChanged!!(703, 10_123, connectedDevice)
        assertEquals(1, delayed.size)
        advance(0)
        port.servicesChanged!!(703, 10_123, 0)
        assertEquals(1, delayed.count { it.first <= now })
    }

    @Test
    fun fr26_addresses_print_as_android_prints_them() {
        assertEquals("00:1A:7D:DA:71:13", BluetoothUse.addressText(0x001A7DDA7113L))
    }
}
