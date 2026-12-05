package io.github.thisisthepy.dsa.agent.print

import io.github.thisisthepy.dsa.agent.RecordingLog
import io.github.thisisthepy.dsa.control.v1.Envelope
import io.github.thisisthepy.dsa.control.v1.PrintDuplex
import io.github.thisisthepy.dsa.control.v1.PrintJobResult
import io.github.thisisthepy.dsa.control.v1.PrintLayout
import io.github.thisisthepy.dsa.control.v1.PrintOutcome
import io.github.thisisthepy.dsa.control.v1.PrintPageRange
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** An app's document that records what it was asked, and answers each layout when told to. */
class FakeAppPrintDocument : AppPrintDocument {
    override val packageName = "com.example.docs"
    override val appLabel = "Docs"
    override val documentName = "Report"
    val events = mutableListOf<String>()
    val layouts = mutableListOf<PrintLayoutRequest>()
    private val answers = mutableListOf<(WriteResult) -> Unit>()
    var gone: (() -> Unit)? = null

    override fun start(gone: () -> Unit) {
        events += "started"
        this.gone = gone
    }

    override fun layOut(layout: PrintLayoutRequest, done: (WriteResult) -> Unit) {
        layouts += layout
        answers += done
    }

    /** The app answers its [index]th layout. */
    fun answer(index: Int, result: WriteResult) = answers[index](result)

    override fun finish(end: PrintEnd) {
        events += when (end) {
            is PrintEnd.Printed -> "printed"
            is PrintEnd.Canceled -> "canceled"
            is PrintEnd.Failed -> "failed: ${end.reason}"
        }
    }
}

class HostPrinterTest {
    private val sent = mutableListOf<Envelope>()
    private val later = ArrayDeque<() -> Unit>()
    private var connected = true
    private var sendWorks = true
    private val printer = HostPrinter(
        send = { frame ->
            if (sendWorks) sent += Envelope.parseFrom(frame)
            sendWorks
        },
        log = RecordingLog(),
        isConnected = { connected },
        post = { work -> later.addLast(work) },
    )

    private fun runPosted() {
        while (later.isNotEmpty()) later.removeFirst()()
    }

    private fun result(id: Int, outcome: PrintOutcome, message: String = ""): Envelope =
        Envelope.newBuilder()
            .setPrintJobResult(PrintJobResult.newBuilder().setJobId(id).setOutcome(outcome).setMessage(message))
            .build()

    private fun layout(id: Int, layoutId: Int, preview: Boolean = true): Envelope =
        Envelope.newBuilder()
            .setPrintLayout(
                PrintLayout.newBuilder()
                    .setJobId(id)
                    .setLayoutId(layoutId)
                    .setMediaWidthMils(8268)
                    .setMediaHeightMils(11693)
                    .setLandscape(true)
                    .setColor(false)
                    .setDuplex(PrintDuplex.PRINT_DUPLEX_SHORT_EDGE)
                    .setDpi(600)
                    .setPreview(preview)
                    .addPages(PrintPageRange.newBuilder().setFirst(4).setLast(2)),
            )
            .build()

    /** Starts a job and returns the agent's number for it. */
    private fun start(document: FakeAppPrintDocument): Int {
        printer.started(document)
        return sent.last { it.hasPrintJob() }.printJob.jobId
    }

    @Test
    fun fr26_an_app_that_prints_opens_the_hosts_dialog_before_any_layout() {
        val document = FakeAppPrintDocument()
        val id = start(document)
        val job = sent.single().printJob
        assertEquals(id, job.jobId)
        assertEquals("Report", job.documentName)
        assertEquals("Docs", job.appLabel)
        assertEquals(listOf("started"), document.events)
        assertTrue("nothing is laid out until the host asks", document.layouts.isEmpty())
    }

    @Test
    fun fr26_the_hosts_choices_reach_the_apps_layout() {
        val document = FakeAppPrintDocument()
        val id = start(document)
        assertTrue(printer.handle(layout(id, 1, preview = false)))
        val asked = document.layouts.single()
        assertEquals(8268, asked.mediaWidthMils)
        assertEquals(11693, asked.mediaHeightMils)
        assertTrue(asked.landscape)
        assertFalse(asked.color)
        assertEquals(Duplex.SHORT_EDGE, asked.duplex)
        assertEquals(600, asked.dpi)
        assertFalse(asked.preview)
        assertEquals(listOf(2..4), asked.pages)
    }

    @Test
    fun fr26_the_apps_document_goes_to_the_host_whole_in_pieces() {
        val document = FakeAppPrintDocument()
        val id = start(document)
        printer.handle(layout(id, 7))
        val pdf = ByteArray(HostPrinter.PIECE_BYTES * 2 + 5) { (it % 7).toByte() }
        document.answer(0, WriteResult.Written(pdf, pageCount = 9, written = listOf(2..4)))
        runPosted()
        val header = sent.single { it.hasPrintDocument() }.printDocument
        assertEquals(id, header.jobId)
        assertEquals(7, header.layoutId)
        assertEquals(pdf.size.toLong(), header.size)
        assertEquals(9, header.pageCount)
        assertEquals(2, header.writtenList.single().first)
        assertEquals(4, header.writtenList.single().last)
        val pieces = sent.filter { it.hasPrintJobChunk() }.map { it.printJobChunk }
        assertEquals(3, pieces.size)
        assertTrue(pieces.all { it.layoutId == 7 })
        assertEquals(listOf(0L, HostPrinter.PIECE_BYTES.toLong(), 2L * HostPrinter.PIECE_BYTES), pieces.map { it.offset })
        val joined = pieces.fold(ByteArray(0)) { all, piece -> all + piece.data.toByteArray() }
        assertArrayEquals(pdf, joined)
    }

    @Test
    fun fr26_only_the_newest_layouts_document_goes_to_the_host() {
        val document = FakeAppPrintDocument()
        val id = start(document)
        printer.handle(layout(id, 1))
        printer.handle(layout(id, 2))
        document.answer(0, WriteResult.Written(byteArrayOf(1), 1, emptyList()))
        document.answer(1, WriteResult.Written(byteArrayOf(2), 1, emptyList()))
        runPosted()
        assertEquals(listOf(2), sent.filter { it.hasPrintDocument() }.map { it.printDocument.layoutId })
    }

    @Test
    fun fr26_a_layout_the_app_cannot_make_reaches_the_host_and_the_job_stays_open() {
        val document = FakeAppPrintDocument()
        val id = start(document)
        printer.handle(layout(id, 3))
        document.answer(0, WriteResult.Failed("no pages to print"))
        runPosted()
        val failed = sent.single { it.hasPrintLayoutFailed() }.printLayoutFailed
        assertEquals(id, failed.jobId)
        assertEquals(3, failed.layoutId)
        assertEquals("no pages to print", failed.message)
        assertEquals(listOf("started"), document.events)
    }

    @Test
    fun fr26_the_hosts_answer_ends_the_job_with_the_app() {
        val outcomes = listOf(
            PrintOutcome.PRINT_OUTCOME_PRINTED to "printed",
            PrintOutcome.PRINT_OUTCOME_CANCELED to "canceled",
            PrintOutcome.PRINT_OUTCOME_FAILED to "failed: out of paper",
        )
        for ((outcome, end) in outcomes) {
            val document = FakeAppPrintDocument()
            val id = start(document)
            assertTrue(printer.handle(result(id, outcome, "out of paper")))
            assertEquals(listOf("started", end), document.events)
        }
    }

    @Test
    fun fr26_a_job_ended_in_android_closes_the_hosts_dialog() {
        val document = FakeAppPrintDocument()
        val id = start(document)
        document.gone!!()
        runPosted()
        assertEquals(id, sent.last().printJobCancel.jobId)
        assertEquals(listOf("started", "canceled"), document.events)
        // A late answer or layout changes nothing.
        printer.handle(result(id, PrintOutcome.PRINT_OUTCOME_PRINTED))
        printer.handle(layout(id, 4))
        assertEquals(listOf("started", "canceled"), document.events)
        assertTrue(document.layouts.isEmpty())
    }

    @Test
    fun fr26_a_job_without_the_host_ends_at_once() {
        connected = false
        val document = FakeAppPrintDocument()
        printer.started(document)
        assertTrue(sent.isEmpty())
        assertEquals(listOf("failed: DSA's host is not connected"), document.events)
    }

    @Test
    fun fr26_a_document_that_cannot_be_sent_ends_the_job() {
        val document = FakeAppPrintDocument()
        val id = start(document)
        printer.handle(layout(id, 1))
        sendWorks = false
        document.answer(0, WriteResult.Written(byteArrayOf(1), 1, emptyList()))
        runPosted()
        assertEquals(listOf("started", "failed: the document could not reach DSA's host"), document.events)
    }

    @Test
    fun fr26_jobs_of_a_lost_connection_end_when_the_agent_connects_again() {
        val document = FakeAppPrintDocument()
        start(document)
        printer.connected()
        assertEquals(listOf("started", "failed: DSA's host restarted before it printed the document"), document.events)
    }

    private fun slotted(id: Int, layoutId: Int): Envelope =
        Envelope.newBuilder()
            .setPrintLayout(
                layout(id, layoutId).printLayout.toBuilder()
                    .setRegionId(0x1122334455667788L)
                    .setSlotOffset(65536)
                    .setSlotLength(4L * 1024 * 1024),
            )
            .build()

    @Test
    fun nfr3_a_document_in_its_slot_reaches_the_host_without_pieces() {
        val document = FakeAppPrintDocument()
        val id = start(document)
        printer.handle(slotted(id, 1))
        assertEquals(DocumentSlot(0x1122334455667788L, 65536, 4L * 1024 * 1024), document.layouts.single().slot)
        document.answer(0, WriteResult.Written(Pdf.InSlot(1000), pageCount = 3, written = emptyList()))
        runPosted()
        val header = sent.last { it.hasPrintDocument() }.printDocument
        assertTrue(header.inSlot)
        assertEquals(1000L, header.size)
        assertEquals(3, header.pageCount)
        assertTrue("the document is read where it lies: no piece is sent", sent.none { it.hasPrintJobChunk() })
    }

    @Test
    fun fr26_a_document_larger_than_its_slot_goes_in_pieces_and_answers_the_slot() {
        val document = FakeAppPrintDocument()
        val id = start(document)
        printer.handle(slotted(id, 1))
        document.answer(0, WriteResult.Written(ByteArray(10) { 7 }, 1, emptyList()))
        runPosted()
        val header = sent.last { it.hasPrintDocument() }.printDocument
        assertFalse(header.inSlot)
        assertEquals(10L, header.size)
        assertEquals(1, sent.count { it.hasPrintJobChunk() })
    }

    @Test
    fun fr26_a_slotted_layout_a_newer_one_replaced_is_answered_so_its_slot_comes_back() {
        val document = FakeAppPrintDocument()
        val id = start(document)
        printer.handle(slotted(id, 1))
        printer.handle(slotted(id, 2))
        document.answer(0, WriteResult.Canceled)
        runPosted()
        val failed = sent.last { it.hasPrintLayoutFailed() }.printLayoutFailed
        assertEquals(1, failed.layoutId)
        assertEquals(HostPrinter.REPLACED, failed.message)
        // A layout without a slot that was replaced says nothing, as before.
        printer.handle(layout(id, 3))
        printer.handle(layout(id, 4))
        document.answer(2, WriteResult.Canceled)
        runPosted()
        assertEquals(1, sent.count { it.hasPrintLayoutFailed() })
    }

    @Test
    fun fr26_a_job_the_host_answered_gives_its_slots_back_once_the_app_is_done() {
        val document = FakeAppPrintDocument()
        val id = start(document)
        printer.handle(slotted(id, 1))
        printer.handle(result(id, PrintOutcome.PRINT_OUTCOME_PRINTED))
        assertEquals(listOf("started", "printed"), document.events)
        // Sent after finish returned: the document writes no slot any more.
        assertEquals(id, sent.last().printJobCancel.jobId)
    }

    @Test
    fun fr26_other_frames_are_not_the_printers() {
        assertEquals(false, printer.handle(Envelope.getDefaultInstance()))
    }
}
