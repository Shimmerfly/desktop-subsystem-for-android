package io.github.thisisthepy.dsa.agent.platform

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.UserManager
import io.github.thisisthepy.dsa.agent.lock.UserStorage
import java.util.concurrent.atomic.AtomicBoolean

/**
 * The end of the boot and the user's unlock, from the broadcasts Android sends of them. The
 * first goes only to holders of RECEIVE_BOOT_COMPLETED.
 */
class AndroidUserStorage(private val context: Context) : UserStorage {
    // Without the service there is no user to wait for.
    override val open: Boolean
        get() = context.getSystemService(UserManager::class.java)?.isUserUnlocked ?: true

    override fun whenBooted(done: () -> Unit) {
        once(Intent.ACTION_LOCKED_BOOT_COMPLETED, already = { false }, done)
    }

    override fun whenOpen(ready: () -> Unit) {
        val users = context.getSystemService(UserManager::class.java)
        if (users == null || users.isUserUnlocked) {
            ready()
            return
        }
        // Unlocked while the receiver was being registered: the broadcast may have gone by
        // then. Android sends it once the user is unlocked, so one that comes later is heard.
        once(Intent.ACTION_USER_UNLOCKED, already = { users.isUserUnlocked }, ready)
    }

    /** Calls [work] at the first broadcast of [action], or now when [already] says it has been. */
    private fun once(action: String, already: () -> Boolean, work: () -> Unit) {
        val called = AtomicBoolean(false)
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) = first()

            fun first() {
                if (!called.compareAndSet(false, true)) return
                try {
                    context.unregisterReceiver(this)
                } catch (ignored: IllegalArgumentException) {
                    // Unregistered already.
                }
                work()
            }
        }
        // Only the system sends these, so no other app can make the agent act on them.
        context.registerReceiver(receiver, IntentFilter(action), Context.RECEIVER_NOT_EXPORTED)
        if (already()) receiver.first()
    }
}
