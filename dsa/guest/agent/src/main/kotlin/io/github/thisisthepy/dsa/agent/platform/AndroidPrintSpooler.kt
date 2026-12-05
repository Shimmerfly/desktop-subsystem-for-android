package io.github.thisisthepy.dsa.agent.platform

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.graphics.drawable.Icon
import android.os.IBinder
import android.print.IPrintSpooler
import android.print.IPrintSpoolerCallbacks
import android.print.PrintJobInfo
import io.github.thisisthepy.dsa.agent.print.PrintEnd

/**
 * Records a print job the agent's print screen took in Android's print spooler, as the
 * spooler's own screen does: created when the app starts printing, then printed, canceled or
 * failed as the host ended it. The app's print job and its state listeners read the spooler, so
 * they see the job as on any phone. The spooler is bound only while the job is open, and its
 * calls are oneway. Every method runs on the main thread, as the spooler's answers do.
 */
class AndroidPrintSpooler(private val context: Context, private val job: PrintJobInfo) {
    private var spooler: IPrintSpooler? = null
    private val waiting = mutableListOf<(IPrintSpooler) -> Unit>()
    private var bound = false
    private var over = false

    private val connection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName?, binder: IBinder?) {
            val connected = binder?.let { IPrintSpooler.Stub.asInterface(it) } ?: return
            spooler = connected
            for (call in waiting) send(connected, call)
            waiting.clear()
            if (over) unbind()
        }

        override fun onServiceDisconnected(name: ComponentName?) {
            spooler = null
        }
    }

    /** The app started printing: the spooler has the job, in its created state. */
    fun created() {
        val intent = Intent().setComponent(ComponentName(SPOOLER_PACKAGE, SPOOLER_SERVICE))
        bound = try {
            context.bindService(intent, connection, Context.BIND_AUTO_CREATE)
        } catch (e: Exception) {
            false
        }
        if (bound) call { it.createPrintJob(job) }
    }

    /** The job is over: the spooler ends it the same way, and is let go. */
    fun ended(end: PrintEnd) {
        if (!bound || over) return
        over = true
        val (state, reason) = when (end) {
            is PrintEnd.Printed -> PrintJobInfo.STATE_COMPLETED to null
            is PrintEnd.Canceled -> PrintJobInfo.STATE_CANCELED to null
            is PrintEnd.Failed -> PrintJobInfo.STATE_FAILED to end.reason
        }
        call { it.setPrintJobState(job.id, state, reason, Answers, 0) }
        if (spooler != null) unbind()
    }

    private fun call(work: (IPrintSpooler) -> Unit) {
        val connected = spooler
        if (connected == null) waiting += work else send(connected, work)
    }

    private fun send(spooler: IPrintSpooler, work: (IPrintSpooler) -> Unit) {
        try {
            work(spooler)
        } catch (e: Exception) {
            // The spooler restarted; the job's record went with it.
        }
    }

    private fun unbind() {
        if (!bound) return
        bound = false
        spooler = null
        try {
            context.unbindService(connection)
        } catch (e: Exception) {
            // Already unbound.
        }
    }

    /** The spooler's answers, which the agent does not need. */
    private object Answers : IPrintSpoolerCallbacks.Stub() {
        override fun onGetPrintJobInfosResult(printJob: MutableList<PrintJobInfo>?, sequence: Int) = Unit

        override fun onCancelPrintJobResult(canceled: Boolean, sequence: Int) = Unit

        override fun onSetPrintJobStateResult(success: Boolean, sequence: Int) = Unit

        override fun onSetPrintJobTagResult(success: Boolean, sequence: Int) = Unit

        override fun onGetPrintJobInfoResult(printJob: PrintJobInfo?, sequence: Int) = Unit

        override fun onGetCustomPrinterIconResult(icon: Icon?, sequence: Int) = Unit

        override fun onCustomPrinterIconCached(sequence: Int) = Unit

        override fun customPrinterIconCacheCleared(sequence: Int) = Unit
    }

    private companion object {
        const val SPOOLER_PACKAGE = "com.android.printspooler"
        const val SPOOLER_SERVICE = "com.android.printspooler.model.PrintSpoolerService"
    }
}
