package io.github.thisisthepy.dsa.agent.platform

import android.os.Bundle
import android.os.Handler
import android.os.IBinder
import android.os.ICancellationSignal
import android.os.Looper
import android.os.MessageQueue
import android.os.ParcelFileDescriptor
import android.print.ILayoutResultCallback
import android.print.IPrintDocumentAdapter
import android.print.IPrintDocumentAdapterObserver
import android.print.IWriteResultCallback
import android.print.PageRange
import android.print.PrintAttributes
import android.print.PrintDocumentAdapter
import android.print.PrintDocumentInfo
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import io.github.thisisthepy.dsa.agent.print.AppPrintDocument
import io.github.thisisthepy.dsa.agent.print.Duplex
import io.github.thisisthepy.dsa.agent.print.HostPrinter
import io.github.thisisthepy.dsa.agent.print.PrintEnd
import io.github.thisisthepy.dsa.agent.print.PrintLayoutRequest
import io.github.thisisthepy.dsa.agent.print.WriteResult
import java.io.ByteArrayOutputStream
import java.io.FileDescriptor

/**
 * An app's document, driven through the binder of its print document adapter as Android's print
 * spooler drives it: start, a layout for each set of choices, a write after each layout, and
 * finish. The adapter writes into a pipe, as it does for the spooler, which the main thread
 * reads whenever the pipe has data (the looper's file descriptor events), so no thread waits on
 * it. [closed] runs once printing is over, with how it ended, and closes the job's screen.
 */
class AndroidPrintDocument(
    private val adapter: IPrintDocumentAdapter,
    override val packageName: String,
    override val appLabel: String,
    override val documentName: String,
    private val closed: (PrintEnd) -> Unit,
) : AppPrintDocument {
    private val main = Handler(Looper.getMainLooper())
    private val lock = Any()

    /** The number of the newest layout; each layout and write carries its own. */
    private var sequence = 0

    /** The attributes of the last layout the app finished, which the next one starts from. */
    private var attributes: PrintAttributes? = null

    /** Cancels what the app is doing for the newest layout, once it said it started. */
    private var cancellation: ICancellationSignal? = null

    /** The answer the newest layout is waiting to give. */
    private var pending: Once? = null

    private var finished = false
    private var gone: (() -> Unit)? = null
    private val death = IBinder.DeathRecipient { goneOnce() }

    /** Gives a layout's answer at most once. */
    private class Once(private val done: (WriteResult) -> Unit) {
        private var given = false

        fun give(result: WriteResult) {
            synchronized(this) {
                if (given) return
                given = true
            }
            done(result)
        }
    }

    private fun goneOnce() {
        val tell = synchronized(lock) {
            val tell = gone
            gone = null
            tell
        }
        tell?.invoke()
    }

    /** The user left the job in Android, or its screen closed: the job ends. */
    fun leave() = goneOnce()

    override fun start(gone: () -> Unit) {
        synchronized(lock) { this.gone = gone }
        try {
            adapter.asBinder().linkToDeath(death, 0)
            adapter.setObserver(object : IPrintDocumentAdapterObserver.Stub() {
                override fun onDestroy() = goneOnce()
            })
            adapter.start()
        } catch (e: Exception) {
            goneOnce()
        }
    }

    override fun layOut(layout: PrintLayoutRequest, done: (WriteResult) -> Unit) {
        val once = Once(done)
        val (number, old, superseded) = synchronized(lock) {
            if (finished) {
                once.give(WriteResult.Canceled)
                return
            }
            val superseded = Pair(cancellation, pending)
            cancellation = null
            pending = once
            sequence += 1
            Triple(sequence, attributes, superseded)
        }
        cancel(superseded.first)
        superseded.second?.give(WriteResult.Canceled)
        val new = attributesFor(layout)
        val metadata = Bundle().apply { putBoolean(PrintDocumentAdapter.EXTRA_PRINT_PREVIEW, layout.preview) }
        val callback = object : ILayoutResultCallback.Stub() {
            override fun onLayoutStarted(cancellation: ICancellationSignal?, sequence: Int) =
                started(cancellation, sequence)

            override fun onLayoutFinished(info: PrintDocumentInfo?, changed: Boolean, sequence: Int) {
                if (!isNewest(sequence) || info == null) {
                    once.give(if (info == null) WriteResult.Failed("the app laid out no document") else WriteResult.Canceled)
                    return
                }
                synchronized(lock) { attributes = new }
                write(layout, info, sequence, once)
            }

            override fun onLayoutFailed(error: CharSequence?, sequence: Int) =
                once.give(WriteResult.Failed(error?.toString().orEmpty()))

            override fun onLayoutCanceled(sequence: Int) = once.give(WriteResult.Canceled)
        }
        try {
            // The first layout starts from no attributes, as the spooler's does.
            adapter.layout(old ?: PrintAttributes.Builder().build(), new, callback, metadata, number)
        } catch (e: Exception) {
            once.give(WriteResult.Failed("the app that prints went away"))
        }
    }

    /** The app started the newest layout or write: keep its cancellation, or use it at once. */
    private fun started(signal: ICancellationSignal?, number: Int) {
        val newest = synchronized(lock) {
            val newest = number == sequence && !finished
            if (newest) cancellation = signal
            newest
        }
        if (!newest) cancel(signal)
    }

    private fun isNewest(number: Int): Boolean = synchronized(lock) { number == sequence && !finished }

    private fun cancel(signal: ICancellationSignal?) {
        try {
            signal?.cancel()
        } catch (e: Exception) {
            // The app is gone; there is nothing left to cancel.
        }
    }

    /** Asks the app to write the laid-out document's pages into a pipe, and reads it. */
    private fun write(layout: PrintLayoutRequest, info: PrintDocumentInfo, number: Int, once: Once) {
        val pages = if (layout.pages.isEmpty()) {
            arrayOf(PageRange.ALL_PAGES)
        } else {
            layout.pages.map { PageRange(it.first, it.last) }.toTypedArray()
        }
        val pipe = try {
            ParcelFileDescriptor.createPipe()
        } catch (e: Exception) {
            once.give(WriteResult.Failed("no pipe could be made for the document"))
            return
        }
        val (source, sink) = pipe[0] to pipe[1]
        val reading = PipeReading(source, info, once)
        val callback = object : IWriteResultCallback.Stub() {
            override fun onWriteStarted(cancellation: ICancellationSignal?, sequence: Int) =
                started(cancellation, sequence)

            override fun onWriteFinished(pages: Array<out PageRange>?, sequence: Int) {
                main.post { reading.written(pages) }
            }

            override fun onWriteFailed(error: CharSequence?, sequence: Int) {
                main.post { reading.end(WriteResult.Failed(error?.toString().orEmpty())) }
            }

            override fun onWriteCanceled(sequence: Int) {
                main.post { reading.end(WriteResult.Canceled) }
            }
        }
        main.post { reading.listen() }
        try {
            adapter.write(pages, sink, callback, number)
        } catch (e: Exception) {
            main.post { reading.end(WriteResult.Failed("the app that prints went away")) }
        } finally {
            // The app has its own copy now; the pipe ends when the app closes it.
            sink.close()
        }
    }

    /**
     * Reads the app's document from the pipe on the main thread, a piece each time the looper
     * says the pipe has data, until the app closes it; the answer is given once both the pipe
     * has ended and the app said what it wrote.
     */
    private inner class PipeReading(
        private val source: ParcelFileDescriptor,
        private val info: PrintDocumentInfo,
        private val once: Once,
    ) : MessageQueue.OnFileDescriptorEventListener {
        private val document = ByteArrayOutputStream()
        private val buffer = ByteArray(64 * 1024)
        private var ended = false
        private var pages: Array<out PageRange>? = null
        private var done = false

        fun listen() {
            if (done) return
            Looper.getMainLooper().queue.addOnFileDescriptorEventListener(source.fileDescriptor, EVENTS, this)
        }

        /**
         * The pipe has data, or the app closed it. One read never blocks here: the pipe is
         * readable, so it returns what is there, or 0 once the app closed its end.
         */
        override fun onFileDescriptorEvents(fd: FileDescriptor, events: Int): Int {
            if (done) return 0
            val read = try {
                Os.read(fd, buffer, 0, buffer.size)
            } catch (e: ErrnoException) {
                if (e.errno == OsConstants.EINTR || e.errno == OsConstants.EAGAIN) return EVENTS
                end(WriteResult.Failed("the document's pipe broke"))
                return 0
            }
            if (read <= 0) {
                ended = true
                stopListening()
                answer()
                return 0
            }
            if (document.size() + read > HostPrinter.MAX_DOCUMENT_BYTES) {
                end(WriteResult.Failed("the app's document is larger than ${HostPrinter.MAX_DOCUMENT_BYTES / (1024 * 1024)} MiB"))
                return 0
            }
            document.write(buffer, 0, read)
            return EVENTS
        }

        /** The app said which pages it wrote. */
        fun written(pages: Array<out PageRange>?) {
            this.pages = pages ?: emptyArray()
            answer()
        }

        private fun answer() {
            val pages = pages ?: return
            if (!ended || done) return
            done = true
            closeSource()
            val count = info.pageCount.takeIf { it != PrintDocumentInfo.PAGE_COUNT_UNKNOWN } ?: 0
            val whole = pages.isEmpty() || pages.any { it == PageRange.ALL_PAGES }
            val written = if (whole) emptyList() else pages.map { it.start..it.end }
            once.give(WriteResult.Written(document.toByteArray(), count, written))
        }

        /** Ends the reading without a document. */
        fun end(result: WriteResult) {
            if (done) return
            done = true
            stopListening()
            closeSource()
            once.give(result)
        }

        private fun stopListening() {
            Looper.getMainLooper().queue.removeOnFileDescriptorEventListener(source.fileDescriptor)
        }

        private fun closeSource() {
            try {
                source.close()
            } catch (e: Exception) {
                // Already closed.
            }
        }
    }

    override fun finish(end: PrintEnd) {
        val (signal, waiting) = synchronized(lock) {
            if (finished) return
            finished = true
            gone = null
            val out = Pair(cancellation, pending)
            cancellation = null
            pending = null
            out
        }
        cancel(signal)
        waiting?.give(WriteResult.Canceled)
        try {
            adapter.asBinder().unlinkToDeath(death, 0)
        } catch (e: Exception) {
            // Not linked, or the app is gone.
        }
        try {
            adapter.setObserver(null)
            adapter.finish()
        } catch (e: Exception) {
            // The app is gone; it has nothing left to finish.
        }
        main.post { closed(end) }
    }

    companion object {
        /** The adapter's attributes for a layout the host asked for. */
        fun attributesFor(layout: PrintLayoutRequest): PrintAttributes {
            val width = layout.mediaWidthMils.coerceAtLeast(1)
            val height = layout.mediaHeightMils.coerceAtLeast(1)
            val upright = PrintAttributes.MediaSize(
                "dsa-${width}x$height",
                "${width / 1000.0} x ${height / 1000.0} in",
                minOf(width, height),
                maxOf(width, height),
            )
            val dpi = layout.dpi.takeIf { it > 0 } ?: DEFAULT_DPI
            return PrintAttributes.Builder()
                .setMediaSize(if (layout.landscape) upright.asLandscape() else upright.asPortrait())
                .setResolution(PrintAttributes.Resolution("dsa-$dpi", "$dpi dpi", dpi, dpi))
                .setMinMargins(PrintAttributes.Margins.NO_MARGINS)
                .setColorMode(if (layout.color) PrintAttributes.COLOR_MODE_COLOR else PrintAttributes.COLOR_MODE_MONOCHROME)
                .setDuplexMode(
                    when (layout.duplex) {
                        Duplex.NONE -> PrintAttributes.DUPLEX_MODE_NONE
                        Duplex.LONG_EDGE -> PrintAttributes.DUPLEX_MODE_LONG_EDGE
                        Duplex.SHORT_EDGE -> PrintAttributes.DUPLEX_MODE_SHORT_EDGE
                    },
                )
                .build()
        }

        /** The resolution an app lays out for when the host does not know the printer's. */
        private const val DEFAULT_DPI = 300

        /** The pipe has data, or its writer closed it. */
        private const val EVENTS = MessageQueue.OnFileDescriptorEventListener.EVENT_INPUT or
            MessageQueue.OnFileDescriptorEventListener.EVENT_ERROR
    }
}
