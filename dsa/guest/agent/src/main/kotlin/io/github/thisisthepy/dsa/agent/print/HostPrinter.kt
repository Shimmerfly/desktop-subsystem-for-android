package io.github.thisisthepy.dsa.agent.print

import com.google.protobuf.ByteString
import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.control.v1.Envelope
import io.github.thisisthepy.dsa.control.v1.PrintDocument
import io.github.thisisthepy.dsa.control.v1.PrintDuplex
import io.github.thisisthepy.dsa.control.v1.PrintJob
import io.github.thisisthepy.dsa.control.v1.PrintJobCancel
import io.github.thisisthepy.dsa.control.v1.PrintJobChunk
import io.github.thisisthepy.dsa.control.v1.PrintLayout
import io.github.thisisthepy.dsa.control.v1.PrintLayoutFailed
import io.github.thisisthepy.dsa.control.v1.PrintOutcome
import io.github.thisisthepy.dsa.control.v1.PrintPageRange

/** How the printer prints on both sides of the paper. */
enum class Duplex { NONE, LONG_EDGE, SHORT_EDGE }

/**
 * What the host's print dialog asks the app to lay out: the paper the user picked, as it stands
 * upright in thousandths of an inch, and how it is turned; colour, duplex, the printer's
 * resolution (0 when unknown); whether the document is for the preview or for the printer; and
 * the pages to write, numbered from 0 (none for every page); and the slot of the memory the host
 * shares where the document goes, when it named one.
 */
data class PrintLayoutRequest(
    val mediaWidthMils: Int,
    val mediaHeightMils: Int,
    val landscape: Boolean,
    val color: Boolean,
    val duplex: Duplex,
    val dpi: Int,
    val preview: Boolean,
    val pages: List<IntRange>,
    val slot: DocumentSlot? = null,
)

/** How a print job ended, as the app's print job then shows it. */
sealed interface PrintEnd {
    /** The host printed it. */
    object Printed : PrintEnd

    /** The user canceled it, on the host or in Android, or the app went away. */
    object Canceled : PrintEnd

    /** It could not be printed, for [reason]. */
    class Failed(val reason: String) : PrintEnd
}

/** What came of laying the document out and writing it. */
sealed interface WriteResult {
    /**
     * The app wrote [pdf], in the layout's slot or in memory. [pageCount] is how many pages the
     * whole document has (0 when the app did not say); [written] are the pages of the whole
     * document the PDF holds, in order, and none when it holds every page.
     */
    class Written(val pdf: Pdf, val pageCount: Int, val written: List<IntRange>) : WriteResult {
        constructor(bytes: ByteArray, pageCount: Int, written: List<IntRange>) :
            this(Pdf.Bytes(bytes), pageCount, written)
    }

    /** The app could not lay the document out or write it, for [reason]. */
    class Failed(val reason: String) : WriteResult

    /** A newer layout replaced this one before the app finished it. */
    object Canceled : WriteResult
}

/**
 * One app's document, as its print document adapter lays it out and writes it: the platform's
 * drives the app over binder, a test's records the calls.
 */
interface AppPrintDocument {
    val packageName: String
    val appLabel: String
    val documentName: String

    /**
     * Starts the app's adapter. [gone] runs, on any thread and at most once, when the app's
     * activity or its process goes away, or the user leaves the job in Android.
     */
    fun start(gone: () -> Unit)

    /**
     * Lays the document out for [layout] and writes its pages, into the layout's slot when it
     * names one. [done] runs once, on any thread. A newer call cancels this one in the app, and
     * this one's [done] then gets [WriteResult.Canceled]. Whatever [done] gets, nothing more is
     * written to the slot once it runs.
     */
    fun layOut(layout: PrintLayoutRequest, done: (WriteResult) -> Unit)

    /**
     * Printing is over: the app is told, its print job ends as [end] says, and the job's screen
     * in Android closes. Nothing more is written to any slot of the job once it returns.
     */
    fun finish(end: PrintEnd)
}

/**
 * Prints the guest's documents as a desktop app prints. When an app starts printing, the job
 * comes here instead of Android's print screen, and the host is told at once: it opens its own
 * print dialog. Each time the user's choices in it change what the app lays out, the host asks
 * for a layout, which the app's adapter makes and writes. When the host shares memory for print
 * documents, the layout names a slot of it: the app's PDF is read into the slot and the host reads
 * it there, so it is written once and sent nowhere. Otherwise, or when it is larger than its slot,
 * the PDF goes to the host in pieces. The host says what became of the job, and the app is told
 * printing is over.
 *
 * A slot is the guest's until the agent says it writes it no more: each layout that named one is
 * answered once (with its document, with why it failed, or as replaced by a newer layout), and a
 * job's end is sent once the app's document writes nothing more, which gives back every slot of
 * the job.
 *
 * A job the host cannot be told of ends at once, so the app never waits for nothing. A job the
 * app or the user ends in Android is withdrawn on the host. When the agent connects again, the
 * jobs the last connection carried end: the host that had them is gone.
 *
 * Every method runs on the agent's one thread.
 */
class HostPrinter(
    private val send: (ByteArray) -> Boolean,
    private val log: Log,
    private val isConnected: () -> Boolean,
    private val post: (() -> Unit) -> Unit,
) {
    /**
     * One open job: its document, the newest layout the host asked for, and the layouts that
     * named a slot and are not answered yet, with their slots.
     */
    private class Job(val document: AppPrintDocument) {
        var latestLayout = 0
        val slotted = mutableMapOf<Int, DocumentSlot>()
    }

    /** The open jobs, by the agent's number for them. */
    private val jobs = linkedMapOf<Int, Job>()
    private var lastId = 0

    /** An app started printing [document]: the host opens its print dialog for it. */
    fun started(document: AppPrintDocument) {
        if (!isConnected()) {
            log.info("an app printed while DSA's host is not connected; the job ends")
            document.finish(PrintEnd.Failed(NOT_CONNECTED))
            return
        }
        lastId = if (lastId == Int.MAX_VALUE) 1 else lastId + 1
        val id = lastId
        jobs[id] = Job(document)
        document.start { post { ended(id) } }
        val message = PrintJob.newBuilder()
            .setJobId(id)
            .setPackageName(document.packageName.take(MAX_NAME_CHARS))
            .setAppLabel(document.appLabel.take(MAX_NAME_CHARS))
            .setDocumentName(document.documentName.take(MAX_NAME_CHARS))
        if (!send(Envelope.newBuilder().setPrintJob(message).build().toByteArray())) {
            log.info("the print job could not reach DSA's host; it ends")
            jobs.remove(id)
            document.finish(PrintEnd.Failed(UNREACHABLE))
        }
    }

    /**
     * The job ended in Android (the app or the user ended it, or it failed there): the host
     * closes its dialog.
     */
    private fun ended(id: Int, end: PrintEnd = PrintEnd.Canceled) {
        val job = jobs.remove(id) ?: return
        // The document writes no slot once finish returns; only then are they given back.
        job.document.finish(end)
        sendCancel(id)
    }

    private fun sendCancel(id: Int) {
        send(Envelope.newBuilder().setPrintJobCancel(PrintJobCancel.newBuilder().setJobId(id)).build().toByteArray())
    }

    /** A new connection: the host that had the last connection's jobs is gone. */
    fun connected() {
        val lost = jobs.values.toList()
        jobs.clear()
        for (job in lost) job.document.finish(PrintEnd.Failed("DSA's host restarted before it printed the document"))
    }

    /** Acts on a print dialog's layout or a job's outcome, if the frame is one. */
    fun handle(envelope: Envelope): Boolean = when (envelope.bodyCase) {
        Envelope.BodyCase.PRINT_LAYOUT -> {
            layOut(envelope.printLayout)
            true
        }
        Envelope.BodyCase.PRINT_JOB_RESULT -> {
            result(envelope.printJobResult.jobId, envelope.printJobResult.outcome, envelope.printJobResult.message)
            true
        }
        else -> false
    }

    private fun layOut(message: PrintLayout) {
        val id = message.jobId
        val job = jobs[id]
        if (job == null) {
            log.info("the host asked for a layout of print job $id, which Android no longer has")
            return
        }
        val layoutId = message.layoutId
        job.latestLayout = layoutId
        val request = PrintLayoutRequest(
            mediaWidthMils = message.mediaWidthMils,
            mediaHeightMils = message.mediaHeightMils,
            landscape = message.landscape,
            color = message.color,
            duplex = when (message.duplex) {
                PrintDuplex.PRINT_DUPLEX_LONG_EDGE -> Duplex.LONG_EDGE
                PrintDuplex.PRINT_DUPLEX_SHORT_EDGE -> Duplex.SHORT_EDGE
                else -> Duplex.NONE
            },
            dpi = message.dpi,
            preview = message.preview,
            pages = message.pagesList.take(MAX_RANGES).map { minOf(it.first, it.last)..maxOf(it.first, it.last) },
            slot = if (message.slotLength > 0) {
                DocumentSlot(message.regionId, message.slotOffset, message.slotLength)
            } else {
                null
            },
        )
        request.slot?.let { job.slotted[layoutId] = it }
        job.document.layOut(request) { result -> post { written(id, layoutId, result) } }
    }

    /**
     * The app answered a layout: the document goes to the host, or why it could not be made. A
     * layout that named a slot is answered even when a newer one replaced it, since its answer
     * gives the slot back; a job that is gone gave back its slots when it ended.
     */
    private fun written(id: Int, layoutId: Int, result: WriteResult) {
        val job = jobs[id] ?: return
        val slot = job.slotted.remove(layoutId)
        if (job.latestLayout != layoutId || result is WriteResult.Canceled) {
            if (slot != null) layoutFailed(id, layoutId, REPLACED)
            return
        }
        when (result) {
            is WriteResult.Canceled -> Unit
            is WriteResult.Failed -> layoutFailed(id, layoutId, result.reason.ifBlank { "the app could not lay out the document" })
            is WriteResult.Written -> {
                val size = when (val pdf = result.pdf) {
                    is Pdf.Bytes -> pdf.bytes.size.toLong()
                    is Pdf.InSlot -> pdf.size
                }
                val inSlot = result.pdf is Pdf.InSlot
                if (size <= 0 || size > MAX_DOCUMENT_BYTES || (inSlot && (slot == null || size > slot.length))) {
                    layoutFailed(id, layoutId, "the app wrote a document of $size bytes; the host prints documents of 1 byte to ${MAX_DOCUMENT_BYTES / MIB} MiB")
                    return
                }
                val header = PrintDocument.newBuilder()
                    .setJobId(id)
                    .setLayoutId(layoutId)
                    .setSize(size)
                    .setPageCount(result.pageCount.coerceAtLeast(0))
                    .addAllWritten(result.written.take(MAX_RANGES).map { range(it) })
                    .setInSlot(inSlot)
                if (!send(Envelope.newBuilder().setPrintDocument(header).build().toByteArray())) {
                    fail(id, "the document could not reach DSA's host")
                    return
                }
                val pdf = result.pdf
                if (pdf is Pdf.Bytes) sendPiece(id, layoutId, pdf.bytes, 0)
            }
        }
    }

    private fun layoutFailed(id: Int, layoutId: Int, reason: String) {
        val failed = PrintLayoutFailed.newBuilder().setJobId(id).setLayoutId(layoutId).setMessage(reason.take(1024))
        send(Envelope.newBuilder().setPrintLayoutFailed(failed).build().toByteArray())
    }

    /** Sends one piece, and the next one after other work on the agent's thread. */
    private fun sendPiece(id: Int, layoutId: Int, pdf: ByteArray, offset: Int) {
        val job = jobs[id] ?: return
        // A newer layout's document replaces this one; the host drops the rest of it.
        if (job.latestLayout != layoutId) return
        val end = minOf(pdf.size, offset + PIECE_BYTES)
        val piece = PrintJobChunk.newBuilder()
            .setJobId(id)
            .setLayoutId(layoutId)
            .setOffset(offset.toLong())
            .setData(ByteString.copyFrom(pdf, offset, end - offset))
        if (!send(Envelope.newBuilder().setPrintJobChunk(piece).build().toByteArray())) {
            fail(id, "the document could not reach DSA's host")
            return
        }
        if (end < pdf.size) post { sendPiece(id, layoutId, pdf, end) }
    }

    /** The job cannot go on: the host closes its dialog, and the app is told printing is over. */
    private fun fail(id: Int, reason: String) {
        log.info("print job $id ends: $reason")
        ended(id, PrintEnd.Failed(reason))
    }

    /** The host's answer: the job is over. */
    private fun result(id: Int, outcome: PrintOutcome, message: String) {
        val job = jobs.remove(id)
        if (job == null) {
            log.info("the host answered print job $id, which Android no longer has")
            return
        }
        val end = when (outcome) {
            PrintOutcome.PRINT_OUTCOME_PRINTED -> PrintEnd.Printed
            PrintOutcome.PRINT_OUTCOME_CANCELED -> PrintEnd.Canceled
            else -> PrintEnd.Failed(message.ifEmpty { "DSA's host could not print the document" })
        }
        log.info("print job $id ended on the host: ${end.javaClass.simpleName}")
        try {
            job.document.finish(end)
        } catch (e: Exception) {
            log.warn("ending a print job failed", e)
        }
        // The document writes no slot of the job now: the host may hand them out again.
        sendCancel(id)
    }

    private fun range(pages: IntRange): PrintPageRange =
        PrintPageRange.newBuilder().setFirst(pages.first).setLast(pages.last).build()

    companion object {
        private const val MIB = 1024L * 1024L

        /** The host takes no larger document. */
        const val MAX_DOCUMENT_BYTES = 128L * MIB

        /** Each piece crosses the binder to the channel daemon, whose transactions are small. */
        const val PIECE_BYTES = 256 * 1024

        const val MAX_NAME_CHARS = 256

        /** The most page ranges a layout carries. */
        const val MAX_RANGES = 64

        private const val NOT_CONNECTED = "DSA's host is not connected"

        private const val UNREACHABLE = "the document could not reach DSA's host"

        /** The answer to a layout a newer one replaced, which gives its slot back. */
        const val REPLACED = "a newer layout replaced this one"
    }
}
