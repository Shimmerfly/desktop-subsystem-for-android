package io.github.thisisthepy.dsa.agent.platform

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageInfo
import android.content.pm.PackageManager
import android.os.Build
import android.provider.Settings
import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.bluetooth.BluetoothPort
import io.github.thisisthepy.dsa.agent.bluetooth.HostPaired

/**
 * Android's Bluetooth adapter, as the agent, a platform app holding Bluetooth's privileged
 * permission, drives it: on and off without asking the user, bonding with the host's paired
 * devices, and confirming a pairing the host has already agreed to (an ordered broadcast the
 * agent answers first, so Settings shows no dialog for it).
 */
@SuppressLint("MissingPermission")
class AndroidBluetooth(private val context: Context, private val log: Log) : BluetoothPort {
    private val adapter: BluetoothAdapter? =
        context.getSystemService(BluetoothManager::class.java)?.adapter

    /** What each package declares, which only an update changes. Read on the agent's thread. */
    private val declared = java.util.concurrent.ConcurrentHashMap<String, Pair<Int, Boolean>>()

    /** The devices the agent asked Android to bond with. */
    private val asked = mutableSetOf<String>()

    override fun present(): Boolean =
        adapter != null && context.packageManager.hasSystemFeature(PackageManager.FEATURE_BLUETOOTH)

    override fun enabled(): Boolean = adapter?.state.let {
        it == BluetoothAdapter.STATE_ON || it == BluetoothAdapter.STATE_TURNING_ON
    }

    override fun ready(): Boolean = adapter?.state == BluetoothAdapter.STATE_ON

    override fun enable(): Boolean = try {
        @Suppress("DEPRECATION")
        adapter?.enable() == true
    } catch (e: SecurityException) {
        log.warn("bluetooth: the agent may not turn the adapter on", e)
        false
    }

    override fun disable(): Boolean = try {
        @Suppress("DEPRECATION")
        adapter?.disable() == true
    } catch (e: SecurityException) {
        log.warn("bluetooth: the agent may not turn the adapter off", e)
        false
    }

    override fun keepScanningOff() {
        try {
            Settings.Global.putInt(context.contentResolver, BLE_SCAN_ALWAYS_AVAILABLE, 0)
        } catch (e: SecurityException) {
            log.warn("bluetooth: could not keep low energy scans off while the adapter is off", e)
        }
    }

    override fun bonded(): Set<String> = try {
        adapter?.bondedDevices?.map { it.address.uppercase() }?.toSet() ?: emptySet()
    } catch (e: SecurityException) {
        emptySet()
    }

    override fun bonding(): Boolean = try {
        asked.any { address -> adapter?.getRemoteDevice(address)?.bondState == BluetoothDevice.BOND_BONDING }
    } catch (e: SecurityException) {
        false
    } catch (e: IllegalArgumentException) {
        false
    }

    override fun bond(device: HostPaired): Boolean {
        val remote = try {
            adapter?.getRemoteDevice(device.address)
        } catch (e: IllegalArgumentException) {
            null
        } ?: return false
        return try {
            val started = if (device.le) bondOverLe(remote) else remote.createBond()
            if (started) asked += device.address
            started
        } catch (e: SecurityException) {
            log.warn("bluetooth: the agent may not bond with ${device.address}", e)
            false
        }
    }

    /**
     * Bonds with [remote] over LE. `createBond(int transport)` is a system API the public SDK
     * the agent compiles against does not show, so it is found at run time; the agent is a
     * privileged system app and may call it. Without it the bond falls back to the transport
     * Android picks itself.
     */
    private fun bondOverLe(remote: BluetoothDevice): Boolean {
        val withTransport = try {
            BluetoothDevice::class.java.getMethod("createBond", Int::class.javaPrimitiveType)
        } catch (e: NoSuchMethodException) {
            log.warn("bluetooth: this Android has no createBond(transport); bonding on its own transport", e)
            return remote.createBond()
        }
        return withTransport.invoke(remote, BluetoothDevice.TRANSPORT_LE) as Boolean
    }

    override fun usesBluetooth(packageName: String): Boolean {
        if (packageName == context.packageName || packageName == SETTINGS) return false
        val pm = context.packageManager
        for (permission in RUNTIME_PERMISSIONS) {
            if (pm.checkPermission(permission, packageName) == PackageManager.PERMISSION_GRANTED) return true
        }
        val (target, asksLegacy) = declared.getOrPut(packageName) {
            val info: PackageInfo = try {
                pm.getPackageInfo(packageName, PackageManager.GET_PERMISSIONS)
            } catch (e: PackageManager.NameNotFoundException) {
                return false
            }
            val target = info.applicationInfo?.targetSdkVersion ?: 0
            target to (info.requestedPermissions?.contains(LEGACY_PERMISSION) == true)
        }
        return target < Build.VERSION_CODES.S && asksLegacy
    }

    override fun listen(confirm: (address: String) -> Boolean, permissionsChanged: () -> Unit) {
        val pairing = object : BroadcastReceiver() {
            override fun onReceive(receiverContext: Context, intent: Intent) {
                val device = intent.getParcelableExtra(BluetoothDevice.EXTRA_DEVICE, BluetoothDevice::class.java)
                    ?: return
                val variant = intent.getIntExtra(BluetoothDevice.EXTRA_PAIRING_VARIANT, -1)
                if (variant != PAIRING_VARIANT_PASSKEY_CONFIRMATION && variant != PAIRING_VARIANT_CONSENT) return
                if (!confirm(device.address.uppercase())) return
                try {
                    device.setPairingConfirmation(true)
                    if (isOrderedBroadcast) abortBroadcast()
                    log.info("bluetooth: confirmed Android's pairing with ${device.address}, which the host paired")
                } catch (e: SecurityException) {
                    log.warn("bluetooth: the agent may not confirm the pairing with ${device.address}", e)
                }
            }
        }
        val filter = IntentFilter(BluetoothDevice.ACTION_PAIRING_REQUEST).apply {
            priority = IntentFilter.SYSTEM_HIGH_PRIORITY - 1
        }
        context.registerReceiver(pairing, filter, Context.RECEIVER_EXPORTED)
        // An app granted Bluetooth's permission while its window is open turns the adapter on
        // at once. PackageManager's listener for that is a system call, outside the SDK.
        try {
            val listenerClass = Class.forName("android.content.pm.PackageManager\$OnPermissionsChangedListener")
            // PermissionManager keeps each listener as a key of an ArrayMap, which asks it for
            // its hashCode (listenerProxy answers it). Android calls
            // onPermissionsChanged(uid, deviceId), which the proxy takes in place of the
            // interface's default method, as well as the older onPermissionsChanged(uid).
            val listener = listenerProxy(
                listenerClass,
                "onPermissionsChanged",
                "the agent's Bluetooth permission listener",
            ) { permissionsChanged() }
            PackageManager::class.java
                .getMethod("addOnPermissionsChangeListener", listenerClass)
                .invoke(context.packageManager, listener)
        } catch (e: ReflectiveOperationException) {
            log.warn("bluetooth: the agent cannot follow apps' permissions; it looks at them as windows open", e)
        } catch (e: SecurityException) {
            log.warn("bluetooth: the agent cannot follow apps' permissions; it looks at them as windows open", e)
        }
        val updates = object : BroadcastReceiver() {
            override fun onReceive(receiverContext: Context, intent: Intent) {
                intent.data?.schemeSpecificPart?.let { declared.remove(it) }
                permissionsChanged()
            }
        }
        context.registerReceiver(
            updates,
            IntentFilter(Intent.ACTION_PACKAGE_REPLACED).apply { addDataScheme("package") },
            Context.RECEIVER_EXPORTED,
        )
    }

    override fun followState(changed: () -> Unit) {
        val states = object : BroadcastReceiver() {
            override fun onReceive(receiverContext: Context, intent: Intent) {
                changed()
            }
        }
        context.registerReceiver(
            states,
            IntentFilter(BluetoothAdapter.ACTION_STATE_CHANGED),
            Context.RECEIVER_EXPORTED,
        )
    }

    private companion object {
        const val SETTINGS = "com.android.settings"
        const val LEGACY_PERMISSION = "android.permission.BLUETOOTH"
        val RUNTIME_PERMISSIONS = listOf(
            "android.permission.BLUETOOTH_CONNECT",
            "android.permission.BLUETOOTH_SCAN",
        )
        /** Settings.Global.BLE_SCAN_ALWAYS_AVAILABLE, which is not in the SDK. */
        const val BLE_SCAN_ALWAYS_AVAILABLE = "ble_scan_always_enabled"
        /** BluetoothDevice's pairing variants, which are not in the SDK. */
        const val PAIRING_VARIANT_PASSKEY_CONFIRMATION = 2
        const val PAIRING_VARIANT_CONSENT = 3
    }
}
