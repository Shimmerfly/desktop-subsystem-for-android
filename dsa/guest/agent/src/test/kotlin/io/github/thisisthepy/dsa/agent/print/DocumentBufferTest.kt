package io.github.thisisthepy.dsa.agent.print

import java.nio.ByteBuffer
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** A pipe that hands out [pieces] one read at a time, then its end. */
private class FakePipe(private val pieces: List<ByteArray>) {
    private var next = 0
    private var within = 0
    val targets = mutableListOf<ByteBuffer>()

    /** As `read(2)` into [into]: what the pipe holds, up to the room there; 0 at its end. */
    fun read(into: ByteBuffer): Int {
        targets += into
        if (next == pieces.size) return 0
        val piece = pieces[next]
        val take = minOf(piece.size - within, into.remaining())
        into.put(piece, within, take)
        within += take
        if (within == piece.size) {
            next++
            within = 0
        }
        return take
    }
}

class DocumentBufferTest {
    private val pdf = "%PDF-1.7 one page".toByteArray() + ByteArray(5000) { (it % 251).toByte() } + "%%EOF".toByteArray()

    private fun pieces(bytes: ByteArray, size: Int): List<ByteArray> = bytes.toList().chunked(size).map { it.toByteArray() }

    @Test
    fun nfr3_a_document_is_written_once_straight_into_its_slot() {
        // The slot stands for the agent's mapping of the memory the host reads.
        val region = ByteBuffer.allocate(64 * 1024)
        val slot = region.duplicate().apply { position(4096); limit(4096 + 16 * 1024) }.slice()
        val buffer = DocumentBuffer(slot, HostPrinter.MAX_DOCUMENT_BYTES)
        val pipe = FakePipe(pieces(pdf, 1000))
        while (buffer.fill(pipe::read) == DocumentBuffer.Step.MORE) Unit
        // Every read went into the slot itself: no buffer of the agent's own held the document.
        assertTrue(pipe.targets.all { it === slot })
        assertTrue(buffer.inSlot)
        val result = buffer.result()
        assertTrue(result is Pdf.InSlot)
        assertEquals(pdf.size.toLong(), (result as Pdf.InSlot).size)
        // The host reads the PDF at the slot's place in the region.
        val seen = ByteArray(pdf.size)
        region.duplicate().apply { position(4096) }.get(seen)
        assertArrayEquals(pdf, seen)
    }

    @Test
    fun fr26_a_document_larger_than_its_slot_is_copied_out_once_and_goes_in_pieces() {
        val slot = ByteBuffer.allocate(2048)
        val buffer = DocumentBuffer(slot, HostPrinter.MAX_DOCUMENT_BYTES)
        val pipe = FakePipe(pieces(pdf, 1000))
        while (buffer.fill(pipe::read) == DocumentBuffer.Step.MORE) Unit
        assertFalse(buffer.inSlot)
        val result = buffer.result()
        assertTrue(result is Pdf.Bytes)
        assertArrayEquals(pdf, (result as Pdf.Bytes).bytes)
    }

    @Test
    fun fr26_a_document_that_fills_its_slot_exactly_stays_in_it() {
        val slot = ByteBuffer.allocate(pdf.size)
        val buffer = DocumentBuffer(slot, HostPrinter.MAX_DOCUMENT_BYTES)
        val pipe = FakePipe(pieces(pdf, 1000))
        while (buffer.fill(pipe::read) == DocumentBuffer.Step.MORE) Unit
        assertTrue(buffer.result() is Pdf.InSlot)
    }

    @Test
    fun fr26_nothing_is_written_to_the_slot_once_it_is_revoked() {
        val slot = ByteBuffer.allocate(16 * 1024)
        val buffer = DocumentBuffer(slot, HostPrinter.MAX_DOCUMENT_BYTES)
        val pipe = FakePipe(pieces(pdf, 1000))
        assertEquals(DocumentBuffer.Step.MORE, buffer.fill(pipe::read))
        buffer.revoke()
        val before = slot.position()
        assertEquals(DocumentBuffer.Step.REVOKED, buffer.fill(pipe::read))
        assertEquals(before, slot.position())
        assertEquals(1, pipe.targets.size)
    }

    @Test
    fun fr26_without_a_slot_the_document_is_gathered_in_memory() {
        val buffer = DocumentBuffer(null, HostPrinter.MAX_DOCUMENT_BYTES)
        val pipe = FakePipe(pieces(pdf, 1000))
        while (buffer.fill(pipe::read) == DocumentBuffer.Step.MORE) Unit
        assertArrayEquals(pdf, (buffer.result() as Pdf.Bytes).bytes)
    }

    @Test
    fun fr26_a_document_past_the_limit_is_refused() {
        val buffer = DocumentBuffer(ByteBuffer.allocate(16 * 1024), max = 1500)
        val pipe = FakePipe(pieces(pdf, 1000))
        assertEquals(DocumentBuffer.Step.MORE, buffer.fill(pipe::read))
        assertEquals(DocumentBuffer.Step.TOO_LARGE, buffer.fill(pipe::read))
    }
}
