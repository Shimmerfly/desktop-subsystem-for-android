package io.github.thisisthepy.dsa.agent.lock

/**
 * When Android has finished booting, and when user 0's credential encrypted storage opens.
 * Without a lock it opens as part of the boot; with one, once the lock's credential was given
 * ([HostLock]), which can be long after.
 */
interface UserStorage {
    /** Calls [done] once, on any thread, when Android finishes booting; never when it already has. */
    fun whenBooted(done: () -> Unit)

    /** Whether the user is unlocked now, so that every app runs and the storage is there. */
    val open: Boolean

    /**
     * Calls [ready] once the user is unlocked, so that every app runs and the storage is there:
     * before this returns when it is so already, on any thread otherwise.
     */
    fun whenOpen(ready: () -> Unit)

    companion object {
        /** A storage that has always been open. */
        val OPEN = object : UserStorage {
            override val open = true
            override fun whenBooted(done: () -> Unit) = Unit
            override fun whenOpen(ready: () -> Unit) = ready()
        }
    }
}
