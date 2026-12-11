package io.github.thisisthepy.dsa.agent.platform

import android.annotation.SuppressLint
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.os.Handler
import io.github.thisisthepy.dsa.agent.memory.SpeedUndoPort
import java.io.File

/**
 * The records an earlier agent kept in its preferences of the apps it compiled with speed, and
 * the image's script that takes one back (app-compile.sh). Init runs the script when the agent
 * sets the request property; SystemProperties is not in the SDK and is called by reflection.
 * The script answers with a broadcast, taken on [handler]'s thread, the agent's.
 */
class AndroidSpeedUndo(private val context: Context, private val handler: Handler) : SpeedUndoPort {
    private val file = File(context.dataDir, "shared_prefs/$PREFERENCES.xml")
    private var receiver: BroadcastReceiver? = null

    private fun preferences() = context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE)

    /** Each line is "<opens>,<install or update compiled, 0 for none>,<result>,<when>". */
    override fun compiled(): Map<String, Long> {
        if (!file.exists()) return emptyMap()
        return preferences().all.mapNotNull { (packageName, value) ->
            val compiled = (value as? String)?.split(',')?.getOrNull(1)?.toLongOrNull() ?: 0L
            if (compiled > 0) packageName to compiled else null
        }.toMap()
    }

    override fun updatedAt(packageName: String): Long? = try {
        context.packageManager.getPackageInfo(packageName, 0).lastUpdateTime
    } catch (e: PackageManager.NameNotFoundException) {
        null
    }

    override fun ask(packageName: String, onAnswer: (packageName: String, result: String) -> Unit) {
        if (receiver == null) {
            val answers = object : BroadcastReceiver() {
                override fun onReceive(context: Context, intent: Intent) {
                    val answered = intent.getStringExtra("package") ?: return
                    onAnswer(answered, intent.getStringExtra("result").orEmpty())
                }
            }
            // The script runs as the shell, which holds DUMP; an app the user installs cannot.
            context.registerReceiver(
                answers,
                IntentFilter(ACTION_ANSWER),
                android.Manifest.permission.DUMP,
                handler,
                Context.RECEIVER_EXPORTED,
            )
            receiver = answers
        }
        Class.forName("android.os.SystemProperties")
            .getMethod("set", String::class.java, String::class.java)
            .invoke(null, REQUEST, packageName)
    }

    // On the disk before it returns, so a stop right after does not bring the record back.
    @SuppressLint("ApplySharedPref")
    override fun drop(packageName: String) {
        preferences().edit().remove(packageName).commit()
    }

    override fun finish() {
        receiver?.let { context.unregisterReceiver(it) }
        receiver = null
        if (file.exists()) context.deleteSharedPreferences(PREFERENCES)
    }

    private companion object {
        /** The file the earlier agent kept its records in. */
        const val PREFERENCES = "compiled-apps"
        const val REQUEST = "vendor.dsa.app.compile"

        /** The script's broadcast, with the extras "package" and "result". */
        const val ACTION_ANSWER = "io.github.thisisthepy.dsa.agent.SPEED_UNDO_ANSWER"
    }
}
