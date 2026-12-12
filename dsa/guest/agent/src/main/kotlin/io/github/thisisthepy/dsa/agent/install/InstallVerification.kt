package io.github.thisisthepy.dsa.agent.install

import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.control.v1.Envelope
import io.github.thisisthepy.dsa.control.v1.InstallCheck

/**
 * What the verifier needs from Android: answering a verification, and the setting that makes
 * Android verify every install, adb's included. Android refuses an install the agent has not
 * answered in time whatever this port sets (its package manager is patched to), and gives any
 * other required verifier that does not answer in time its own default.
 */
interface InstallPolicyPort {
    /** Answers Android's verification [verificationId]: the install goes on, or it fails. */
    fun answer(verificationId: Int, allow: Boolean)

    /**
     * Whether any install may be refused now, as the host last said. Android keeps it (as the
     * user restriction [setRestricted] sets), so it holds after the agent or Android restarts.
     */
    fun restricted(): Boolean

    /**
     * While [restricted], has Android verify every install, adb's included (even one asked to
     * skip verification, and the shell cannot turn that off); otherwise gives Android its
     * default back.
     */
    fun setRestricted(restricted: Boolean)

    companion object {
        /** Answers nothing and restricts nothing; for tests and a guest without a verifier. */
        val NONE: InstallPolicyPort = object : InstallPolicyPort {
            override fun answer(verificationId: Int, allow: Boolean) = Unit
            override fun restricted(): Boolean = false
            override fun setRestricted(restricted: Boolean) = Unit
        }
    }
}

/** One install Android asks the verifier about, with what the host decides it by. */
data class InstallToCheck(
    /** Android's verification ID, which the answer names. */
    val verificationId: Int,
    val packageName: String,
    val versionCode: Long,
    /** The app's name as the APK gives it; empty when it gives none. */
    val label: String,
    /** The SHA-256 of the APK's signing certificates, as lower-case hex. */
    val signers: List<String>,
    /** The package that made the install; empty when Android names none (adb run as root). */
    val installerPackage: String,
    val installerSystem: Boolean,
    /** The SHA-256 of the installer's signing certificates, as lower-case hex. */
    val installerSigners: List<String>,
)

/**
 * The agent's part of Android's package verification. The agent is Android's required package
 * verifier, so every install, by any path, waits for its answer. It asks the host, which
 * decides by the computer's install policy, and answers Android with what the host said. While
 * the host cannot be asked, an install is refused if installs are restricted and let through if
 * not; an install the host has not answered when the connection is made again is asked again.
 * Android refuses an install the agent has not answered in time, so an install never goes
 * through because the agent or the host was slow. While no install can be refused, the host
 * would let every one through, so [answerAtOnce] lets it go on without asking: a streaming adb
 * install gives the agent only a few seconds, and Android would refuse it after them.
 *
 * Runs on the agent's thread.
 */
class InstallVerification(
    private val port: InstallPolicyPort,
    private val send: (Envelope) -> Boolean,
    private val hostConnected: () -> Boolean,
    private val log: Log,
) {
    private var nextId = 1L
    private val pending = LinkedHashMap<Long, InstallToCheck>()

    /** Asks the host about [install], or decides it alone while the host cannot be asked. */
    fun check(install: InstallToCheck) {
        val id = nextId++
        if (hostConnected() && send(envelopeOf(id, install))) {
            pending[id] = install
            return
        }
        val allow = !port.restricted()
        log.info(
            "install verification: the host cannot be asked about ${install.packageName}; " +
                if (allow) "installs are not restricted, so it goes on" else "installs are restricted, so it is refused",
        )
        port.answer(install.verificationId, allow)
    }

    /** Takes the host's verdicts and its word on whether installs are restricted. */
    fun handle(envelope: Envelope): Boolean {
        when (envelope.bodyCase) {
            Envelope.BodyCase.INSTALL_VERDICT -> {
                val verdict = envelope.installVerdict
                val install = pending.remove(verdict.requestId)
                if (install == null) {
                    log.info("install verification: the host answered request ${verdict.requestId}, which nothing waits for")
                    return true
                }
                if (!verdict.allowed) {
                    log.warn("install verification: refused ${install.packageName}: ${verdict.reason}")
                }
                port.answer(install.verificationId, verdict.allowed)
            }
            Envelope.BodyCase.INSTALL_POLICY_STATE -> {
                val restricted = envelope.installPolicyState.restricted
                if (restricted != port.restricted()) {
                    log.info("install verification: installs are ${if (restricted) "restricted" else "not restricted"} now")
                }
                port.setRestricted(restricted)
            }
            else -> return false
        }
        return true
    }

    /** A new connection: what the last host did not answer is asked of this one. */
    fun connected() {
        val again = pending.values.toList()
        pending.clear()
        again.forEach(::check)
    }

    /** How many installs wait for the host; for tests. */
    val waiting: Int get() = pending.size

    companion object {
        /**
         * The answer to give Android at once, before the APK is read or the host is asked, or
         * null when the host is to decide. While installs are not [restricted] (the host's last
         * word, which Android keeps), the host would allow any install, so it goes on at once.
         * While they are and the agent is not running, it is refused, as with no host.
         */
        fun answerAtOnce(restricted: Boolean, agentRunning: Boolean): Boolean? = when {
            !restricted -> true
            !agentRunning -> false
            else -> null
        }
    }

    private fun envelopeOf(id: Long, install: InstallToCheck): Envelope = Envelope.newBuilder()
        .setInstallCheck(
            InstallCheck.newBuilder()
                .setRequestId(id)
                .setPackageName(install.packageName)
                .setVersionCode(install.versionCode)
                .setLabel(install.label)
                .addAllSigners(install.signers)
                .setInstallerPackage(install.installerPackage)
                .setInstallerSystem(install.installerSystem)
                .addAllInstallerSigners(install.installerSigners),
        )
        .build()
}
