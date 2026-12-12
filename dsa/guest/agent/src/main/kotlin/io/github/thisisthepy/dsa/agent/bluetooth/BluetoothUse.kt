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
     * BLUETOOTH. Android's own Settings, its Bluetooth app and the agent do not count.
     */
    fun usesBluetooth(packageName: String): Boolean

    /**
     * Calls [confirm] for each pairing Android asks the user to confirm; when it returns true
     * the pairing is confirmed and no dialog shows. Calls [permissionsChanged] when an app is
     * granted or loses a permission, and [bondsChanged] when a device's bond with Android
     * changes (bonding starts, ends, or fails).
     */
    fun listen(
        confirm: (address: String) -> Boolean,
        permissionsChanged: () -> Unit,
        bondsChanged: () -> Unit,
    )

    /**
     * Calls [changed] whenever the adapter's state changes (on, turning on, turning off, off),
     * whoever changed it: the system turns the adapter on at boot when it was last left on, and
     * reports the low energy states it passes through first as off.
     */
    fun followState(changed: () -> Unit)

    /**
     * Calls [changed] whenever the types of the foreground services a process runs change
     * (`ServiceInfo.FOREGROUND_SERVICE_TYPE_*` bits, 0 for none), and with 0 when the process
     * ends. Android says so itself as it happens (the activity manager's process observer).
     */
    fun followForegroundServices(changed: (pid: Int, uid: Int, types: Int) -> Unit)

    /**
     * The processes that run foreground services now, by process ID: their user IDs and the
     * services' types. Read once as the agent starts.
     */
    fun foregroundServicesNow(): Map<Int, Pair<Int, Int>>

    /** The packages of a user ID. */
    fun packagesOf(uid: Int): List<String>

    /**
     * Calls [changed] with the packages that have a companion device association with a
     * Bluetooth device (`CompanionDeviceManager`), now and whenever the associations change.
     */
    fun followCompanions(changed: (packages: Set<String>) -> Unit)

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
            override fun listen(
                confirm: (address: String) -> Boolean,
                permissionsChanged: () -> Unit,
                bondsChanged: () -> Unit,
            ) = Unit
            override fun followState(changed: () -> Unit) = Unit
            override fun followForegroundServices(changed: (pid: Int, uid: Int, types: Int) -> Unit) = Unit
            override fun foregroundServicesNow() = emptyMap<Int, Pair<Int, Int>>()
            override fun packagesOf(uid: Int) = emptyList<String>()
            override fun followCompanions(changed: (packages: Set<String>) -> Unit) = Unit
        }
    }
}

/**
 * Android's Bluetooth while apps use it, and only then.
 *
 * Android's adapter is the host's Bluetooth, lent through the guest's Bluetooth HAL. An app
 * uses Bluetooth as Android itself counts it: with a window open; from a foreground service of
 * the connected device type, the type Android asks of a service that keeps a Bluetooth device
 * connected; through a companion device association; or through something Android's stack
 * holds for it, which is how a JobScheduler job or any background work holds Bluetooth (a
 * background scan with a `PendingIntent`, a connection it keeps or waits for, an
 * advertisement, a GATT server's centrals), as the Bluetooth HAL says through dsa-channeld
 * (`BluetoothUse.busy`). Any other foreground service, a music player's or Google Play
 * services', does not keep Bluetooth on, whatever permissions its app holds. Each of these is
 * learned from Android's own events, never by looking again on a timer.
 *
 * While any app uses Bluetooth the agent says so to the host (`BluetoothUse`), the host
 * answers with its adapter (`HostBluetoothAdapter`), and the agent turns Android's adapter on
 * when the host's radio is on. When none does, the adapter goes off after [GRACE_MS], so an
 * app reopened at once finds it on; the Bluetooth app and the HAL then stop and give their
 * memory back. A radio the host turned off, lacks or denies DSA turns Android's adapter off
 * too, so apps see it off. Nothing else turns the adapter off until dsa-channeld has said
 * what the stack holds, which it does as the agent connects: an agent that starts again while
 * the stack holds an app's background scan leaves the adapter on under it.
 *
 * The devices the host has paired become Android's bonded devices: the agent bonds with each,
 * one at a time, the next when Android says the last bond changed, and confirms Android's side
 * of that pairing, which the host has already agreed to. A pairing an app asks for goes the
 * same way: the HAL has the host pair first, with its own prompt, and tells the agent of the
 * new pairing before Android asks for confirmation.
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
    private var windows: Set<String> = emptySet()

    /** The apps that use Bluetooth and run a foreground service of the connected device type now. */
    private var serving: Set<String> = emptySet()

    /** The processes that run such a service now, with their user IDs, as Android last said. */
    private val deviceServices = mutableMapOf<Int, Int>()

    /**
     * The same processes, as the threads Android calls with their changes see them, ahead of
     * the agent's thread: a change of any other process's services wakes nothing.
     */
    private val deviceServicePids = java.util.concurrent.ConcurrentHashMap<Int, Int>()

    /** The apps with a companion device association with a Bluetooth device. */
    private var companions: Set<String> = emptySet()

    /** Whether Android's stack holds something an app asked for, as the HAL last said. */
    private var busy = false

    /**
     * Whether dsa-channeld has said what Android's stack holds since the agent last connected
     * to it. Until then nothing turns the adapter off for want of a use: an agent that started
     * again while the stack holds an app's background scan would turn it off under that scan.
     * dsa-channeld says it to every agent as it connects, nothing held included.
     */
    private var stackKnown = false

    /**
     * Whether each app uses Bluetooth, as Android last answered. The tasks are followed on
     * every change, a window's new size among them, and each answer was two or three calls
     * into the package manager on the agent's thread, which the next size waited behind. An
     * app is asked again when Android says permissions changed, and when it opens anew.
     */
    private val usesBluetooth = HashMap<String, Boolean>()

    /** Whether the host has been told an app uses Bluetooth. */
    private var told = false

    /** When the last use ended, while the adapter waits to go off. */
    private var lastUserGone: Long? = null

    /** The host's radio as it last said, or null before it says. */
    private var radio: BluetoothRadio? = null

    /** The host's paired devices as it last said. */
    @Volatile
    private var hostPaired: Map<String, HostPaired> = emptyMap()

    /** The devices the agent tried to bond with since the host's radio came on. */
    private val tried = mutableSetOf<String>()

    /** The devices Android refused to start bonding with, logged once each. */
    private val refused = mutableSetOf<String>()

    private var started = false

    /** Whether Android has a Bluetooth adapter, which does not change while it runs. */
    private val present: Boolean by lazy { port.present() }

    /** Whether an app uses Bluetooth now, in any of the ways above. */
    val wanted: Boolean
        get() = windows.isNotEmpty() || serving.isNotEmpty() || companions.isNotEmpty() || busy

    /** Starts following the apps' permissions, their device services, their companions and Android's pairings. */
    fun start() {
        if (started || !present) return
        started = true
        port.keepScanningOff()
        // Followed before the first look below, so a boot-time enable that is still in its
        // low energy states now (which read as off) is caught when it reaches on. Called on
        // other threads: looked at on the agent's.
        port.followState { schedule(0) { adapterChanged() } }
        port.listen(::confirm, { schedule(0) { recheck() } }, { schedule(0) { bondNext() } })
        port.followForegroundServices { pid, uid, types ->
            // Only a change that can matter wakes the agent's thread: a process starting a
            // device service, or one that ran one stopping it or ending. Which processes run
            // one is kept here, on the thread Android calls, so an end that comes before the
            // agent's thread took the start is not lost.
            if (uid < FIRST_APPLICATION_UID) return@followForegroundServices
            val running = types and FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE != 0
            val changes = if (running) deviceServicePids.put(pid, uid) != uid else deviceServicePids.remove(pid) != null
            if (changes) schedule(0) { deviceServiceChanged(pid, uid, running) }
        }
        for ((pid, running) in port.foregroundServicesNow()) {
            val (uid, types) = running
            if (types and FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE != 0) deviceServices[pid] = uid
        }
        deviceServicePids.putAll(deviceServices)
        serving = servingApps()
        port.followCompanions { packages -> schedule(0) { companionsChanged(packages) } }
        // Android may have kept the adapter on from before: off until an app uses it, once
        // dsa-channeld has said the stack holds nothing for one either.
        offWhileUnused("bluetooth: no app uses Bluetooth yet; turning the adapter off")
        changed()
    }

    /**
     * Turns an adapter that is on off when no app uses Bluetooth and the grace after the last
     * use is not running, logging [why] first. Before dsa-channeld has said what Android's
     * stack holds, it is left on: the stack may hold an app's background scan, and the first
     * word from dsa-channeld decides it ([stackHolds]).
     */
    private fun offWhileUnused(why: String) {
        if (!port.enabled() || wanted || lastUserGone != null) return
        if (!stackKnown) {
            log.info("bluetooth: no app of the agent's uses Bluetooth, but the adapter stays on until dsa-channeld says what Android's stack holds")
            return
        }
        log.info(why)
        port.disable()
    }

    /**
     * The adapter's state changed. On while no app uses Bluetooth, and not in the grace after
     * the last use ended, it goes off: the system turns it on by itself at boot when it was
     * left on. On while an app uses it, it follows the host's radio as before, and bonding
     * goes on.
     */
    private fun adapterChanged() {
        if (!started || !port.enabled()) return
        if (wanted) {
            follow()
            bondNext()
        } else {
            offWhileUnused("bluetooth: Android turned the adapter on while no app uses Bluetooth; turning it off")
        }
    }

    /** The packages whose windows are open now. */
    fun openApps(packages: Set<String>) {
        if (!present) return
        usesBluetooth.keys.retainAll(packages + serving)
        val now = packages.filterTo(mutableSetOf()) { packageName -> uses(packageName) }
        if (now == windows) return
        val opened = now - windows
        windows = now
        if (opened.isNotEmpty()) log.info("bluetooth: ${opened.sorted().joinToString()} uses Bluetooth with a window open")
        changed()
    }

    /** The packages last given, for a permission change to look at again. */
    private var pendingOpen: Set<String> = emptySet()

    /** Remembers the open packages for [recheck], and follows them. */
    fun tasks(packages: Set<String>) {
        pendingOpen = packages
        openApps(packages)
    }

    /** The apps' permissions may have changed: the same apps are asked about again. */
    private fun recheck() {
        usesBluetooth.clear()
        serving = servingApps()
        windows = emptySet()
        openApps(pendingOpen)
        changed()
    }

    private fun uses(packageName: String): Boolean =
        usesBluetooth.getOrPut(packageName) { port.usesBluetooth(packageName) }

    /** The apps that use Bluetooth among those that run a foreground service of the connected device type now. */
    private fun servingApps(): Set<String> =
        deviceServices.values
            .toSet()
            .filter { it >= FIRST_APPLICATION_UID }
            .flatMap { port.packagesOf(it) }
            .filterTo(mutableSetOf()) { uses(it) }

    private fun deviceServiceChanged(pid: Int, uid: Int, running: Boolean) {
        if (uid < FIRST_APPLICATION_UID) return
        val changedNow = if (running) deviceServices.put(pid, uid) != uid else deviceServices.remove(pid) != null
        if (!changedNow) return
        val now = servingApps()
        if (now == serving) return
        val began = now - serving
        serving = now
        if (began.isNotEmpty()) {
            log.info("bluetooth: ${began.sorted().joinToString()} keeps a device connected from a foreground service")
        }
        changed()
    }

    private fun companionsChanged(packages: Set<String>) {
        if (packages == companions) return
        companions = packages
        if (packages.isNotEmpty()) {
            log.info("bluetooth: ${packages.sorted().joinToString()} keeps a companion device")
        }
        changed()
    }

    /** What some use of Bluetooth changed: Bluetooth starts, stays, or goes off after the grace. */
    private fun changed() {
        if (!started) return
        if (wanted) {
            lastUserGone = null
            if (!told) {
                log.info("bluetooth: an app uses Bluetooth; asking the host for its adapter")
                tell(true)
            }
            follow()
        } else if (told && lastUserGone == null) {
            val gone = clock()
            lastUserGone = gone
            schedule(GRACE_MS) { if (lastUserGone == gone) stop() }
        }
    }

    private fun stop() {
        lastUserGone = null
        if (wanted) return
        tell(false)
        offWhileUnused("bluetooth: no app uses Bluetooth; the adapter goes off")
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

    /**
     * The connection to dsa-channeld came (back): the host hears again whether an app uses
     * Bluetooth, and what Android's stack holds is not known again until dsa-channeld says it,
     * which it does at once.
     */
    fun connected() {
        stackKnown = false
        if (told) tell(true)
    }

    /**
     * The connection to dsa-channeld is gone: what Android's stack holds is not heard while it
     * is, so nothing turns the adapter off for want of a use until it is back and has said.
     */
    fun disconnected() {
        stackKnown = false
    }

    /**
     * Takes the host's adapter, and what the guest's processes use of Bluetooth together (from
     * dsa-channeld, which carries the HAL's word on what the stack holds); false for a message
     * that is neither.
     */
    fun handle(envelope: Envelope): Boolean {
        when (envelope.bodyCase) {
            Envelope.BodyCase.HOST_BLUETOOTH_ADAPTER -> adapter(envelope.hostBluetoothAdapter)
            Envelope.BodyCase.BLUETOOTH_USE -> stackHolds(envelope.bluetoothUse.busy)
            else -> return false
        }
        return true
    }

    private fun stackHolds(now: Boolean) {
        val first = !stackKnown
        stackKnown = true
        if (now != busy) {
            busy = now
            log.info(
                if (now) "bluetooth: Android's stack holds a scan, a connection or an advertisement for an app"
                else "bluetooth: Android's stack holds nothing for an app any more",
            )
            changed()
        }
        // The decision left until now: an adapter on while nothing uses Bluetooth goes off.
        if (first && started) offWhileUnused("bluetooth: neither an app nor Android's stack uses Bluetooth; turning the adapter off")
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
        bondNext()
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
        } else if (radio != null && !on && port.enabled()) {
            log.info("bluetooth: the host's radio is not on; turning the adapter off")
            port.disable()
            tried.clear()
        }
    }

    /**
     * Bonds with the next device the host has paired and Android has not, one at a time, once
     * the adapter is ready. It goes on when Android says a bond changed or the adapter came on,
     * never on a timer; a device Android refused to start bonding with is tried again then.
     */
    private fun bondNext() {
        if (!wanted || radio != BluetoothRadio.BLUETOOTH_RADIO_ON) return
        if (!port.ready() || port.bonding()) return
        val bonded = port.bonded()
        val next = hostPaired.values.firstOrNull { it.address !in bonded && it.address !in tried } ?: return
        if (port.bond(next)) {
            tried += next.address
            log.info("bluetooth: bonding with ${next.address}, which the host has paired")
        } else if (refused.add(next.address)) {
            log.warn("bluetooth: Android did not start bonding with ${next.address}; trying again when a bond changes")
        }
    }

    /**
     * Whether Android's pairing with [address] is to be confirmed for the user: the host has
     * paired the device, with the user's consent there.
     */
    fun confirm(address: String): Boolean = address.uppercase() in hostPaired

    companion object {
        /** How long the adapter stays on after the last use of Bluetooth ended. */
        const val GRACE_MS = 30_000L

        /** Android's first user ID of an app; those below are the system's own. */
        const val FIRST_APPLICATION_UID = 10_000

        /**
         * `ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE`: the type Android asks of a
         * foreground service that keeps a Bluetooth device connected or reaches it.
         */
        const val FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE = 0x10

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
