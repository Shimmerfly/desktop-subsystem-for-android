package io.github.thisisthepy.dsa.agent.platform

import java.lang.reflect.Proxy

/**
 * An implementation of the listener interface [type], which the agent finds at run time because
 * the SDK it compiles against does not show it. Each call of a method named [method] calls
 * [called] with its arguments; every other method of the interface does nothing.
 *
 * The proxy answers hashCode, equals and toString as an object does. The framework keeps
 * listeners in maps and sets keyed by the listener, and a proxy that answered null there threw
 * when it was added, so it was never added.
 */
fun listenerProxy(type: Class<*>, method: String, description: String, called: (Array<out Any?>?) -> Unit): Any =
    Proxy.newProxyInstance(type.classLoader, arrayOf(type)) { proxy, invoked, args ->
        when (invoked.name) {
            method -> {
                called(args)
                null
            }
            "hashCode" -> System.identityHashCode(proxy)
            "equals" -> proxy === args?.getOrNull(0)
            "toString" -> description
            else -> null
        }
    }
