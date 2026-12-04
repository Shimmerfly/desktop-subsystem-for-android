package io.github.thisisthepy.dsa.agent.bluetooth

import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.control.v1.BluetoothRadio
import io.github.thisisthepy.dsa.control.v1.BluetoothUse as BluetoothUseMessage
import io.github.thisisthepy.dsa.control.v1.Envelope
import io.github.thisisthepy.dsa.control.v1.HostBluetoothAdapter

/** A device the host has paired, as Android names it. */
data class HostPaired(val address: String, val le: Boolean)

/** Android's Bluetooth adapter and the apps that use it, as the agent drives them. */
interface BluetoothPort {
    /** Whether Android has a Bluetooth adapter at all (the image declares Bluetooth). */
    fun present(): Boolean

    /** Whether the adapter is on or turning on. */
    fun enabled(): Boolean

    /** Whether the adapter is on and takes requests. */
    fun ready(): Boolean

    /** Turns the adapter on; false when Android refused. */
    fun enable(): Boolean

    /** Turns the adapter off; false when Android refused. */
    fun disable(): Boolean

    /**
     * Keeps Android from running Bluetooth by itself: no low energy scans while the adapter is
     * off ("scanning always available"), which would keep the Bluetooth app running.
     */
    fun keepScanningOff()

    /** The addresses Android has bonded with. */
    fun bonded(): Set<String>

    /** Whether Android is bonding with a device now. */
    fun bonding(): Boolean

    /** Starts Android's bonding with a device the host has paired; false when it did not start. */
    fun bond(device: HostPaired): Boolean

    /**
     * Whether [packageName] uses Bluetooth: it holds Bluetooth's runtime permissions
     * (BLUETOOTH_CONNECT or BLUETOOTH_SCAN), or targets an Android before them and asks for
     * BLUETOOTH. Android's own Settings and the agent do not count.
     */
    fun usesBluetooth(packageName: String): Boolean

    /**
     * Calls [confirm] for each pairing Android asks the user to confirm; when it returns true
     * the pairing is confirmed and no dialog shows. Calls [permissionsChanged] when an app is
     * granted or loses a permission.
     */
    fun listen(confirm: (address: String) -> Boolean, permissionsChanged: () -> Unit)

    /**
     * Calls [changed] whenever the adapter's state changes (on, turning on, turning off, off),
     * whoever changed it: the system turns the adapter on at boot when it was last left on, and
     * reports the low energy states it passes through first as off.
     */
    fun followState(changed: () -> Unit)

    companion object {
        val NONE = object : BluetoothPort {
            override fun present() = false
            override fun enabled() = false
            override fun ready() = false
            override fun enable() = false
            override fun disable() = false
            override fun keepScanningOff() = Unit
            override fun bonded() = emptySet<String>()
            override fun bonding() = false
            override fun bond(device: HostPaired) = false
            override fun usesBluetooth(packageName: String) = false
            override fun listen(confirm: (address: String) -> Boolean, permissionsChanged: () -> Unit) = Unit
            override fun followState(changed: () -> Unit) = Unit
        }
    }
}

/**
 * Android's Bluetooth while apps use it, and only then.
 *
 * Android's adapter is the host's Bluetooth, lent through the guest's Bluetooth HAL. The agent
 * keeps it off while no open app uses Bluetooth, so neither the Bluetooth app nor the HAL runs:
 * an app that uses Bluetooth opening says so to the host (`BluetoothUse`, which dsa-channeld
 * joins with what the HAL says), the host answers with its adapter (`HostBluetoothAdapter`),
 * and the agent turns Android's adapter on when the host's radio is on. When the last such app
 * closes, the adapter goes off after [GRACE_MS], so an app reopened at once finds it on. A radio
 * the host turned off, lacks or denies DSA turns Android's adapter off too, so apps see it off.
 *
 * The devices the host has paired become Android's bonded devices: the agent bonds with each,
 * one at a time, and confirms Android's side of that pairing, which the host has already
 * agreed to. A pairing an app asks for goes the same way: the HAL has the host pair first, with
 * its own prompt, and tells the agent of the new pairing before Android asks for confirmation.
 *
 * Everything runs on the agent's thread except [confirm], which reads only what was last set.
 */
class BluetoothUse(
    private val send: (ByteArray) -> Boolean,
    private val port: BluetoothPort,
    private val log: Log,
    private val isConnected: () -> Boolean,
    private val schedule: (delayMillis: Long, work: () -> Unit) -> Unit,
    private val clock: () -> Long,
) {
    /** The open apps that use Bluetooth. */
    private var users: Set<String> = emptySet()

    /**
     * Whether each open app uses Bluetooth, as Android last answered. The tasks are followed on
     * every change, a window's new size among them, and each answer was two or three calls
     * into the package manager on the agent's thread, which the next size waited behind. An
     * app is asked again when Android says permissions changed, and when it opens anew.
     */
    private val usesBluetooth = HashMap<String, Boolean>()

    /** Whether the host has been told an app uses Bluetooth. */
    private var told = false

    /** When the last app that used Bluetooth closed, while the adapter waits to go off. */
    private var lastUserGone: Long? = null

    /** The host's radio as it last said, or null before it says. */
    private var radio: BluetoothRadio? = null

    /** The host's paired devices as it last said. */
    @Volatile
    private var hostPaired: Map<String, HostPaired> = emptyMap()

    /** The devices the agent tried to bond with since the host's radio came on. */
    private val tried = mutableSetOf<String>()

    private var started = false

    /** Whether Android has a Bluetooth adapter, which does not change while it runs. */
    private val present: Boolean by lazy { port.present() }

    /** Whether an app that uses Bluetooth is open now. */
    val wanted: Boolean get() = users.isNotEmpty()

    /** Starts following the apps' permissions and Android's pairings. */
    fun start() {
        if (started || !present) return
        started = true
        port.keepScanningOff()
        // Followed before the first look below, so a boot-time enable that is still in its
        // low energy states now (which read as off) is caught when it reaches on. Called on
        // another thread: looked at on the agent's.
        port.followState { schedule(0) { adapterChanged() } }
        // Called on another thread: looked at again on the agent's.
        port.listen(::confirm) { schedule(0) { recheck() } }
        // Android may have kept the adapter on from before: off until an app uses it.
        if (port.enabled()) {
            log.info("bluetooth: no app uses Bluetooth yet; turning the adapter off")
            port.disable()
        }
    }

    /**
     * The adapter's state changed. On while no open app uses Bluetooth, and not in the grace
     * after the last one closed, it goes off: the system turns it on by itself at boot when it
     * was left on. On while an app uses it, it follows the host's radio as before.
     */
    private fun adapterChanged() {
        if (!started || !port.enabled()) return
        when {
            wanted -> follow()
            lastUserGone != null -> Unit
            else -> {
                log.info("bluetooth: Android turned the adapter on while no app uses Bluetooth; turning it off")
                port.disable()
            }
        }
    }

    /** The packages whose windows are open now. */
    fun openApps(packages: Set<String>) {
        if (!present) return
        usesBluetooth.keys.retainAll(packages)
        val now = packages.filterTo(mutableSetOf()) { packageName ->
            usesBluetooth.getOrPut(packageName) { port.usesBluetooth(packageName) }
        }
        if (now == users) return
        val before = users
        users = now
        if (before.isEmpty() && now.isNotEmpty()) {
            lastUserGone = null
            log.info("bluetooth: ${now.sorted().joinToString()} uses Bluetooth; asking the host for its adapter")
            tell(true)
            follow()
        } else if (before.isNotEmpty() && now.isEmpty()) {
            val gone = clock()
            lastUserGone = gone
            schedule(GRACE_MS) { if (lastUserGone == gone) stop() }
        }
    }

    /** The open apps' permissions may have changed: the same apps are asked about again. */
    private fun recheck() {
        usesBluetooth.clear()
        openApps(pendingOpen)
    }

    /** The packages last given, for a permission change to look at again. */
    private var pendingOpen: Set<String> = emptySet()

    /** Remembers the open packages for [recheck], and follows them. */
    fun tasks(packages: Set<String>) {
        pendingOpen = packages
        openApps(packages)
    }

    private fun stop() {
        lastUserGone = null
        if (wanted) return
        log.info("bluetooth: no open app uses Bluetooth; the adapter goes off")
        tell(false)
        if (port.enabled()) port.disable()
        tried.clear()
        refused.clear()
    }

    private fun tell(radioWanted: Boolean) {
        told = radioWanted
        if (!isConnected()) return
        val envelope = Envelope.newBuilder()
            .setBluetoothUse(BluetoothUseMessage.newBuilder().setRadio(radioWanted))
            .build()
        send(envelope.toByteArray())
    }

    /** The host's connection came (back): it hears again whether an app uses Bluetooth. */
    fun connected() {
        if (told) tell(true)
    }

    /** Takes the host's adapter; false for a message that is not one. */
    fun handle(envelope: Envelope): Boolean {
        if (envelope.bodyCase != Envelope.BodyCase.HOST_BLUETOOTH_ADAPTER) return false
        adapter(envelope.hostBluetoothAdapter)
        return true
    }

    private fun adapter(state: HostBluetoothAdapter) {
        val was = radio
        radio = state.radio
        hostPaired = state.pairedList
            .map { HostPaired(addressText(it.address), le = it.le && !it.classic) }
            .associateBy { it.address }
        if (state.radio != was) {
            log.info("bluetooth: the host's Bluetooth is ${describe(state.radio)}" +
                if (state.detail.isNotEmpty()) " (${state.detail})" else "")
        }
        follow()
    }

    /** Makes Android's adapter follow the host's radio while an app uses Bluetooth. */
    private fun follow() {
        if (!present) return
        val on = radio == BluetoothRadio.BLUETOOTH_RADIO_ON
        if (wanted && on) {
            if (!port.enabled()) {
                log.info("bluetooth: turning the adapter on")
                if (!port.enable()) log.warn("bluetooth: Android did not turn the adapter on")
            }
            bondNext()
        } else if (radio != null && !on && port.enabled()) {
            log.info("bluetooth: the host's radio is not on; turning the adapter off")
            port.disable()
            tried.clear()
        }
    }

    /**
     * Bonds with the next device the host has paired and Android has not, one at a time, once
     * the adapter is on; tries again a little later while one is under way or Android refused.
     */
    private fun bondNext() {
        if (!wanted || radio != BluetoothRadio.BLUETOOTH_RADIO_ON) return
        val bonded = port.bonded()
        val next = hostPaired.values.firstOrNull { it.address !in bonded && it.address !in tried } ?: return
        if (port.ready() && !port.bonding()) {
            if (port.bond(next)) {
                tried += next.address
                log.info("bluetooth: bonding with ${next.address}, which the host has paired")
            } else if (refused.add(next.address)) {
                log.warn("bluetooth: Android did not start bonding with ${next.address}; trying again")
            }
        }
        if (!retrying) {
            retrying = true
            schedule(BOND_RETRY_MS) {
                retrying = false
                bondNext()
            }
        }
    }

    /** The devices Android refused to start bonding with, logged once each. */
    private val refused = mutableSetOf<String>()

    /** Whether a later look at the bonds is scheduled. */
    private var retrying = false

    /**
     * Whether Android's pairing with [address] is to be confirmed for the user: the host has
     * paired the device, with the user's consent there.
     */
    fun confirm(address: String): Boolean = address.uppercase() in hostPaired

    companion object {
        /** How long the adapter stays on after the last app that used Bluetooth closed. */
        const val GRACE_MS = 30_000L

        /** How often bonding with the host's paired devices goes on while one is under way. */
        const val BOND_RETRY_MS = 3_000L

        /** A 48-bit address, the first octet most significant, as Android prints it. */
        fun addressText(address: Long): String =
            (5 downTo 0).joinToString(":") { "%02X".format((address ushr (8 * it)) and 0xFF) }

        private fun describe(radio: BluetoothRadio) = when (radio) {
            BluetoothRadio.BLUETOOTH_RADIO_ON -> "on"
            BluetoothRadio.BLUETOOTH_RADIO_OFF -> "turned off"
            BluetoothRadio.BLUETOOTH_RADIO_ABSENT -> "not there"
            BluetoothRadio.BLUETOOTH_RADIO_DENIED -> "turned off for DSA in the privacy settings"
            else -> "unknown"
        }
    }
}
