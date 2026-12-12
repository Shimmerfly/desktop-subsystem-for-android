package io.github.thisisthepy.dsa.agent.install

import io.github.thisisthepy.dsa.agent.RecordingLog
import io.github.thisisthepy.dsa.control.v1.Envelope
import io.github.thisisthepy.dsa.control.v1.InstallPolicyState
import io.github.thisisthepy.dsa.control.v1.InstallVerdict
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class InstallVerificationTest {
    private class FakePort : InstallPolicyPort {
        val answers = mutableListOf<Pair<Int, Boolean>>()
        var restrictedNow = false

        override fun answer(verificationId: Int, allow: Boolean) {
            answers += verificationId to allow
        }

        override fun restricted(): Boolean = restrictedNow

        override fun setRestricted(restricted: Boolean) {
            restrictedNow = restricted
        }
    }

    private val port = FakePort()
    private val sent = mutableListOf<Envelope>()
    private var connected = true
    private val verification = InstallVerification(
        port = port,
        send = { sent += it; connected },
        hostConnected = { connected },
        log = RecordingLog(),
    )

    private fun install(id: Int) = InstallToCheck(
        verificationId = id,
        packageName = "com.example.notes",
        versionCode = 41,
        label = "Notes",
        signers = listOf("ab".repeat(32)),
        installerPackage = "org.mozilla.firefox",
        installerSystem = false,
        installerSigners = listOf("cd".repeat(32)),
    )

    private fun verdict(requestId: Long, allowed: Boolean) = Envelope.newBuilder()
        .setInstallVerdict(InstallVerdict.newBuilder().setRequestId(requestId).setAllowed(allowed).setReason("the policy"))
        .build()

    @Test
    fun fr45_every_install_is_asked_of_the_host_and_answered_with_its_verdict() {
        verification.check(install(7))
        assertEquals(1, sent.size)
        val check = sent[0].installCheck
        assertEquals("com.example.notes", check.packageName)
        assertEquals("org.mozilla.firefox", check.installerPackage)
        assertEquals(listOf("ab".repeat(32)), check.signersList)
        assertTrue(port.answers.isEmpty())
        assertTrue(verification.handle(verdict(check.requestId, allowed = false)))
        assertEquals(listOf(7 to false), port.answers)
        assertEquals(0, verification.waiting)
    }

    @Test
    fun fr45_without_the_host_a_restricted_install_is_refused_and_an_open_one_goes_on() {
        connected = false
        verification.check(install(1))
        port.restrictedNow = true
        verification.check(install(2))
        assertEquals(listOf(1 to true, 2 to false), port.answers)
        assertTrue(sent.isEmpty())
    }

    @Test
    fun fr45_the_hosts_word_on_restriction_is_kept_by_android() {
        val state = Envelope.newBuilder()
            .setInstallPolicyState(InstallPolicyState.newBuilder().setRestricted(true))
            .build()
        assertTrue(verification.handle(state))
        assertTrue(port.restrictedNow)
    }

    @Test
    fun fr45_an_install_goes_on_at_once_while_nothing_can_be_refused() {
        // Android refuses an install the agent has not answered in time, so one the host would
        // allow anyway is not left waiting for the APK to be read and the host to answer.
        assertEquals(true, InstallVerification.answerAtOnce(restricted = false, agentRunning = true))
        assertEquals(true, InstallVerification.answerAtOnce(restricted = false, agentRunning = false))
    }

    @Test
    fun fr45_a_restricted_install_waits_for_the_host_or_is_refused_without_the_agent() {
        assertNull(InstallVerification.answerAtOnce(restricted = true, agentRunning = true))
        assertEquals(false, InstallVerification.answerAtOnce(restricted = true, agentRunning = false))
    }

    @Test
    fun fr45_an_install_the_last_host_did_not_answer_is_asked_again() {
        verification.check(install(3))
        val first = sent.single().installCheck.requestId
        verification.connected()
        assertEquals(2, sent.size)
        val again = sent[1].installCheck.requestId
        assertTrue(again != first)
        verification.handle(verdict(first, allowed = true))
        assertTrue("the old request is no longer waited for", port.answers.isEmpty())
        verification.handle(verdict(again, allowed = true))
        assertEquals(listOf(3 to true), port.answers)
    }
}
