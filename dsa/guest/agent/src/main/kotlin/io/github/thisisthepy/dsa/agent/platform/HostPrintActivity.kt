package io.github.thisisthepy.dsa.agent.platform

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import android.print.IPrintDocumentAdapter
import android.print.PrintJobInfo
import android.window.OnBackInvokedDispatcher
import io.github.thisisthepy.dsa.agent.print.PrintEnd

/**
 * Takes the print dialog Android opens when an app prints, in place of the print spooler's own
 * screen, so the host's print dialog is the only one the user sees. Android resolves the
 * dialog by its action; the agent's filter outranks the spooler's, and like the spooler's it
 * only opens for the system, which starts it on the app's behalf.
 *
 * It shows nothing and stays over the app's window while the job is open, as a desktop print
 * dialog keeps its window from being used. The app's print document adapter goes to the agent
 * ([AndroidPrintDocument], [io.github.thisisthepy.dsa.agent.print.HostPrinter]), which tells
 * the host and lays the document out for the host's dialog. Going back, or the app closing,
 * ends the job, and the host's dialog closes; the host ending the job closes this screen.
 */
class HostPrintActivity : Activity() {
    private var document: AndroidPrintDocument? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val binder = intent.extras?.getBinder(EXTRA_PRINT_DOCUMENT_ADAPTER)
        if (binder == null) {
            finish()
            return
        }
        val adapter = IPrintDocumentAdapter.Stub.asInterface(binder)
        val info = intent.getParcelableExtra(EXTRA_PRINT_JOB, PrintJobInfo::class.java)
        val packageName = intent.getStringExtra(Intent.EXTRA_PACKAGE_NAME).orEmpty()
        // The spooler records the job, as its own screen does, so the app's print job shows it.
        val spooler = info?.let { AndroidPrintSpooler(this, it) }
        spooler?.created()
        val printing = AndroidPrintDocument(
            adapter = adapter,
            packageName = packageName,
            appLabel = appLabel(packageName),
            documentName = info?.label.orEmpty(),
            closed = { end ->
                spooler?.ended(end)
                finish()
            },
        )
        document = printing
        val agent = AgentApplication.agent
        if (agent == null) {
            // Nothing can reach the host: the app hears at once that printing is over.
            printing.finish(PrintEnd.Failed("DSA's agent is not running"))
            return
        }
        onBackInvokedDispatcher.registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT) {
            printing.leave()
        }
        agent.startPrint(printing)
    }

    override fun onDestroy() {
        // The job ends with this screen; a job already over ignores it.
        if (!isChangingConfigurations) document?.leave()
        super.onDestroy()
    }

    private fun appLabel(packageName: String): String = try {
        packageManager.getApplicationLabel(packageManager.getApplicationInfo(packageName, 0)).toString()
    } catch (e: Exception) {
        ""
    }

    private companion object {
        /** PrintManager's extras on the dialog's intent, which the SDK does not publish. */
        const val EXTRA_PRINT_DOCUMENT_ADAPTER = "android.print.intent.extra.EXTRA_PRINT_DOCUMENT_ADAPTER"
        const val EXTRA_PRINT_JOB = "android.print.intent.extra.EXTRA_PRINT_JOB"
    }
}
