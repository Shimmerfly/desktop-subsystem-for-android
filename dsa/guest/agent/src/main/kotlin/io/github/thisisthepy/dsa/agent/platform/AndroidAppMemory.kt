package io.github.thisisthepy.dsa.agent.platform

import android.provider.DeviceConfig
import io.github.thisisthepy.dsa.agent.memory.AppMemoryPort

/**
 * The request property of the image's trim script (dsa-app-memory.rc), which init lets the
 * agent set (sepolicy/app-memory.cil); SystemProperties is not in the SDK and is called by
 * reflection. The script's answer comes from the control daemon, which waits on it.
 */
class AndroidAppMemory : AppMemoryPort {
    override fun requestTrim(value: String) {
        Class.forName("android.os.SystemProperties")
            .getMethod("set", String::class.java, String::class.java)
            .invoke(null, TRIM, value)
    }

    /**
     * Asks the activity manager's dsa-hidden-trim shell command, which DSA's framework adds, to
     * answer. A framework without that change answers "Unknown command", which [serviceShell]
     * turns into a failure.
     */
    override fun hiddenTrimSupported(): Boolean = try {
        serviceShell(ACTIVITY_SERVICE, HIDDEN_TRIM_COMMAND) == "supported"
    } catch (e: Exception) {
        false
    }

    /**
     * Sets the apps the host hides through the activity manager's dsa-hidden-trim shell command
     * (`cmd activity dsa-hidden-trim hidden [PACKAGE...]`), which needs the
     * MANAGE_ACTIVITY_TASKS permission the agent holds. The trim script, which runs as the
     * shell, then sends them their trims with `cmd activity dsa-hidden-trim send`.
     */
    override fun setHiddenApps(packages: Set<String>): Boolean = try {
        serviceShell(ACTIVITY_SERVICE, HIDDEN_TRIM_COMMAND, "hidden", *packages.sorted().toTypedArray())
        true
    } catch (e: Exception) {
        false
    }

    /**
     * The activity manager compacts a process only while its compaction is on (namespace
     * activity_manager, use_compaction), which is the default but a device configuration sync
     * may turn off; the agent holds WRITE_DEVICE_CONFIG.
     */
    override fun start() {
        try {
            if (DeviceConfig.getProperty(NAMESPACE, USE_COMPACTION) == "false") {
                DeviceConfig.setProperty(NAMESPACE, USE_COMPACTION, "true", false)
            }
        } catch (e: SecurityException) {
            // The compaction the trim asks for is skipped; the trim itself is not.
        }
    }

    private companion object {
        const val TRIM = "vendor.dsa.app.trim"
        const val NAMESPACE = "activity_manager"
        const val USE_COMPACTION = "use_compaction"

        // Context.ACTIVITY_SERVICE, the activity manager's binder, and the shell command DSA's
        // framework adds to it.
        const val ACTIVITY_SERVICE = "activity"
        const val HIDDEN_TRIM_COMMAND = "dsa-hidden-trim"
    }
}
