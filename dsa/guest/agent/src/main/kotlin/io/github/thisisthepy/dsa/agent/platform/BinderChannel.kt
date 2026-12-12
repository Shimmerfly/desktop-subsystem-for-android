package io.github.thisisthepy.dsa.agent.platform

import android.os.Binder
import android.os.IBinder
import android.os.Parcel
import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.channel.ChannelEndpoint
import io.github.thisisthepy.dsa.agent.channel.ChannelLocator
import io.github.thisisthepy.dsa.channel.IChannel
import io.github.thisisthepy.dsa.channel.IChannelListener
import java.lang.reflect.InvocationTargetException

/**
 * Hears from the service manager each time the control daemon's binder service is registered.
 * ServiceManager.registerForNotifications and IServiceCallback are not in the SDK, so they are
 * reached by reflection and the callback is a plain Binder that reads IServiceCallback's one
 * call. The service manager answers only a process that may look the service up, the same
 * check as checkService, and calls back at once if the service is already registered.
 */
class BinderChannelLocator(private val log: Log) : ChannelLocator {
    private val stub = Class.forName("android.os.IServiceCallback\$Stub")
    private val register = Class.forName("android.os.ServiceManager")
        .getMethod("registerForNotifications", String::class.java, Class.forName("android.os.IServiceCallback"))

    // Kept for as long as the agent runs; the service manager holds it to call back.
    private var callback: Binder? = null

    override fun watch(onRegistered: (ChannelEndpoint) -> Unit) {
        val binder = RegistrationCallback(transaction()) { service ->
            onRegistered(BinderChannel(service, IChannel.Stub.asInterface(service), log))
        }
        callback = binder
        try {
            register.invoke(null, SERVICE, stub.getMethod("asInterface", IBinder::class.java).invoke(null, binder))
        } catch (e: InvocationTargetException) {
            throw e.targetException ?: e
        }
    }

    /** onRegistration's number: the stub's constant, else the first, as the only call. */
    private fun transaction(): Int = try {
        stub.getDeclaredField("TRANSACTION_onRegistration").apply { isAccessible = true }.getInt(null)
    } catch (e: ReflectiveOperationException) {
        IBinder.FIRST_CALL_TRANSACTION
    }

    private companion object {
        const val SERVICE = "io.github.thisisthepy.dsa.channel.IChannel/default"
    }
}

/** IServiceCallback: onRegistration(String name, IBinder binder), a one-way call. */
private class RegistrationCallback(
    private val onRegistration: Int,
    private val onRegistered: (IBinder) -> Unit,
) : Binder() {
    init {
        attachInterface(null, DESCRIPTOR)
    }

    override fun onTransact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean {
        if (code != onRegistration) return super.onTransact(code, data, reply, flags)
        data.enforceInterface(DESCRIPTOR)
        data.readString()
        val service = data.readStrongBinder() ?: return true
        onRegistered(service)
        return true
    }

    private companion object {
        const val DESCRIPTOR = "android.os.IServiceCallback"
    }
}

private class BinderChannel(
    private val binder: IBinder,
    private val channel: IChannel,
    private val log: Log,
) : ChannelEndpoint {
    // Held so the daemon's reference keeps working for as long as this connection lasts.
    private var listener: IChannelListener.Stub? = null
    private var death: IBinder.DeathRecipient? = null

    override val alive: Boolean get() = binder.isBinderAlive

    override fun send(frame: ByteArray) {
        channel.send(frame)
    }

    override fun touch(pointerId: Int, action: Int, x: Float, y: Float) {
        channel.touch(pointerId, action, x, y)
    }

    override fun subscribe(onFrame: (ByteArray) -> Unit, onProperty: (String, String) -> Unit) {
        val stub = object : IChannelListener.Stub() {
            override fun onFrame(frame: ByteArray?) {
                if (frame == null) {
                    log.warn("the control daemon delivered an empty frame")
                    return
                }
                onFrame(frame)
            }

            override fun onProperty(name: String?, value: String?) {
                if (name == null) return
                onProperty(name, value.orEmpty())
            }

            override fun getInterfaceVersion(): Int = IChannelListener.VERSION
        }
        listener = stub
        channel.subscribe(stub)
    }

    override fun onGone(onGone: () -> Unit) {
        val recipient = IBinder.DeathRecipient { onGone() }
        binder.linkToDeath(recipient, 0)
        death = recipient
    }

    // The same remote object comes back as the same proxy, so one daemon is one endpoint.
    override fun equals(other: Any?): Boolean = other is BinderChannel && other.binder == binder

    override fun hashCode(): Int = binder.hashCode()
}
