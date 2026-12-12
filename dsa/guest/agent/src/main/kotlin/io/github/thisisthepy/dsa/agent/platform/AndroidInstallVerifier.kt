package io.github.thisisthepy.dsa.agent.platform

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.os.UserManager
import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.install.InstallPolicyPort
import io.github.thisisthepy.dsa.agent.install.InstallToCheck
import io.github.thisisthepy.dsa.agent.install.InstallVerification
import java.security.MessageDigest

// PackageManager's extras for a package verifier. The SDK hides them (only a system verifier
// receives them), so the agent names their values.
private const val EXTRA_VERIFICATION_PACKAGE_NAME = "android.content.pm.extra.VERIFICATION_PACKAGE_NAME"
private const val EXTRA_VERIFICATION_LONG_VERSION_CODE = "android.content.pm.extra.VERIFICATION_LONG_VERSION_CODE"
private const val EXTRA_VERIFICATION_INSTALLER_PACKAGE = "android.content.pm.extra.VERIFICATION_INSTALLER_PACKAGE"
private const val EXTRA_VERIFICATION_INSTALLER_UID = "android.content.pm.extra.VERIFICATION_INSTALLER_UID"

/**
 * Android's side of the install verifier: answering a verification, and the setting that makes
 * Android verify every install.
 *
 * While installs are restricted, the user restriction `ensure_verify_apps` is set: Android then
 * verifies every install, adb's too, even one that asks to skip verification, and the shell
 * cannot turn the verification of adb installs off. Android keeps it, so it holds from the
 * first install after a restart, before the host is reached, and it is the agent's own record
 * of whether installs are restricted. It does not decide what an unanswered verification
 * becomes: the patched package manager refuses an install the agent has not answered in time,
 * and leaves this restriction out of the default it gives any other required verifier, such as
 * Google Play's. While installs are not restricted, it is cleared.
 */
class AndroidInstallPolicyPort(private val context: Context, private val log: Log) : InstallPolicyPort {
    private val users = context.getSystemService(UserManager::class.java)

    override fun answer(verificationId: Int, allow: Boolean) {
        try {
            context.packageManager.verifyPendingInstall(
                verificationId,
                if (allow) PackageManager.VERIFICATION_ALLOW else PackageManager.VERIFICATION_REJECT,
            )
        } catch (e: RuntimeException) {
            log.warn("install verification: answering verification $verificationId failed", e)
        }
    }

    override fun restricted(): Boolean = try {
        users.hasUserRestriction(UserManager.ENSURE_VERIFY_APPS)
    } catch (e: RuntimeException) {
        log.warn("install verification: the restriction cannot be read; taking installs as restricted", e)
        true
    }

    override fun setRestricted(restricted: Boolean) {
        try {
            @Suppress("DEPRECATION")
            users.setUserRestriction(UserManager.ENSURE_VERIFY_APPS, restricted)
        } catch (e: RuntimeException) {
            log.warn("install verification: setting ensure_verify_apps to $restricted failed", e)
        }
    }
}

/**
 * Receives Android's `PACKAGE_NEEDS_VERIFICATION` for every install, as its required package
 * verifier. Only the system can send it (the receiver asks for `BIND_PACKAGE_VERIFIER`, which
 * only the platform holds). The broadcast's extras are read here; the APK's and the installer's
 * signers are read on the agent's thread for slow reads, and the agent asks the host.
 */
class InstallVerificationReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_PACKAGE_NEEDS_VERIFICATION) return
        val verificationId = intent.getIntExtra(PackageManager.EXTRA_VERIFICATION_ID, -1)
        // A negative ID is the package manager's own test of several verifiers, not an install.
        if (verificationId < 0) return
        val log = AndroidLog
        val path = intent.data?.path.orEmpty()
        val packageName = intent.getStringExtra(EXTRA_VERIFICATION_PACKAGE_NAME).orEmpty()
        val versionCode = intent.getLongExtra(EXTRA_VERIFICATION_LONG_VERSION_CODE, 0)
        val installerPackage = intent.getStringExtra(EXTRA_VERIFICATION_INSTALLER_PACKAGE).orEmpty()
        val installerUid = intent.getIntExtra(EXTRA_VERIFICATION_INSTALLER_UID, -1)
        val agent = AgentApplication.agent
        val port = AndroidInstallPolicyPort(context, log)
        // Not restricted: the host allows it, so it goes on at once. Restricted while the agent
        // is not running yet: refused, as with no host.
        val atOnce = InstallVerification.answerAtOnce(port.restricted(), agent != null)
        if (atOnce != null || agent == null) {
            port.answer(verificationId, atOnce ?: false)
            return
        }
        val pending = goAsync()
        agent.verifyInstall {
            try {
                read(context, verificationId, path, packageName, versionCode, installerPackage, installerUid)
            } finally {
                pending.finish()
            }
        }
    }

    private fun read(
        context: Context,
        verificationId: Int,
        path: String,
        packageName: String,
        versionCode: Long,
        installerPackage: String,
        installerUid: Int,
    ): InstallToCheck {
        val pm = context.packageManager
        val archive = if (path.isEmpty()) {
            null
        } else {
            try {
                pm.getPackageArchiveInfo(path, PackageManager.GET_SIGNING_CERTIFICATES)
            } catch (e: RuntimeException) {
                AndroidLog.warn("install verification: $path cannot be read", e)
                null
            }
        }
        val label = archive?.applicationInfo?.let { info ->
            info.sourceDir = path
            info.publicSourceDir = path
            try {
                info.loadLabel(pm).toString()
            } catch (e: RuntimeException) {
                ""
            }
        }.orEmpty()
        val installer = installerOf(pm, installerPackage, installerUid)
        val installerInfo = if (installer.isEmpty() || installer == SHELL_PACKAGE) {
            null
        } else {
            try {
                pm.getPackageInfo(installer, PackageManager.GET_SIGNING_CERTIFICATES)
            } catch (e: PackageManager.NameNotFoundException) {
                null
            }
        }
        return InstallToCheck(
            verificationId = verificationId,
            packageName = packageName.ifEmpty { archive?.packageName.orEmpty() },
            versionCode = versionCode,
            label = if (label == packageName) "" else label,
            signers = signersOf(archive?.signingInfo),
            installerPackage = installer,
            installerSystem = installerInfo?.applicationInfo?.let {
                it.flags and ApplicationInfo.FLAG_SYSTEM != 0
            } ?: false,
            installerSigners = signersOf(installerInfo?.signingInfo),
        )
    }

    private companion object {
        const val SHELL_PACKAGE = "com.android.shell"

        /** Android's uids of the shell (adb) and of root. */
        const val SHELL_UID = 2000
        const val ROOT_UID = 0

        /**
         * Who made the install, by the uid Android checked rather than by a name the installer
         * may have given itself: adb (the shell or root) is the shell whatever installer name it
         * passed, and a package whose uid is not the installer's is no one's.
         */
        fun installerOf(pm: PackageManager, named: String, uid: Int): String {
            if (uid == SHELL_UID || uid == ROOT_UID) return SHELL_PACKAGE
            if (named.isEmpty() || uid < 0) return named
            val owner = try {
                pm.getPackageUid(named, 0)
            } catch (e: PackageManager.NameNotFoundException) {
                -1
            }
            return if (owner == uid) named else "uid:$uid"
        }

        /** The SHA-256 of each current signing certificate, as lower-case hex. */
        fun signersOf(signing: android.content.pm.SigningInfo?): List<String> {
            if (signing == null) return emptyList()
            // One signer's history runs from the first certificate to the current one.
            val signatures = if (signing.hasMultipleSigners()) {
                signing.apkContentsSigners
            } else {
                signing.signingCertificateHistory?.takeLast(1)?.toTypedArray()
            }
            return signatures.orEmpty().map { signature ->
                MessageDigest.getInstance("SHA-256").digest(signature.toByteArray())
                    .joinToString("") { "%02x".format(it) }
            }
        }
    }
}
