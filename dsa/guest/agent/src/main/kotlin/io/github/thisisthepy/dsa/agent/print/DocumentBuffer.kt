package io.github.thisisthepy.dsa.agent.print

import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer

/**
 * Where the host said to write a layout's document: [length] bytes from [offset] of the memory
 * the host shares for print documents, whose header carries [regionId].
 */
data class DocumentSlot(val regionId: Long, val offset: Long, val length: Long)

/** A document the app wrote, as it goes to the host. */
sealed interface Pdf {
    /** Its bytes, which go to the host in pieces on the control channel. */
    class Bytes(val bytes: ByteArray) : Pdf

    /** It lies at the start of the layout's slot, [size] bytes; the host reads it there. */
    class InSlot(val size: Long) : Pdf
}

/**
 * The bytes of one layout's document as the app writes them into its pipe.
 *
 * With a [slot] (the agent's mapping of the slot the host named), each read from the pipe lands
 * in the slot itself: the kernel copies the app's bytes out of the pipe straight into the memory
 * the host reads, so the document is written once and no copy of it is kept or sent. Only a
 * document larger than its slot is copied out of it, once, to go to the host in pieces instead.
 * Without a slot (an image without the driver, a host that shares no memory for print
 * documents) the document is gathered in memory, as before.
 *
 * Reads and [revoke] take turns: once [revoke] returns, nothing more is written to the slot,
 * so the agent may give the slot back to the host.
 */
class DocumentBuffer(private val slot: ByteBuffer?, private val max: Long) {
    /** What one read came to. */
    enum class Step { MORE, END, TOO_LARGE, REVOKED }

    private val lock = Any()
    private var revoked = false
    private var spilled: ByteArrayOutputStream? = if (slot == null) ByteArrayOutputStream() else null
    private var scratch: ByteArray? = null

    /** The bytes read so far. */
    var size = 0L
        private set

    /** Whether the bytes so far are all in the slot. */
    val inSlot: Boolean
        get() = synchronized(lock) { spilled == null }

    /**
     * Reads once with [read], which puts what the pipe holds into the buffer it is given and
     * returns how many bytes that was, or 0 or less once the app closed the pipe.
     */
    fun fill(read: (ByteBuffer) -> Int): Step = synchronized(lock) {
        if (revoked) return Step.REVOKED
        val slot = slot
        if (slot != null && spilled == null && slot.hasRemaining()) {
            val got = read(slot)
            if (got <= 0) return Step.END
            size += got
            return if (size > max) Step.TOO_LARGE else Step.MORE
        }
        val bytes = scratch ?: ByteArray(READ_BYTES).also { scratch = it }
        val got = read(ByteBuffer.wrap(bytes))
        if (got <= 0) return Step.END
        val out = spilled ?: spill(slot)
        out.write(bytes, 0, got)
        size += got
        return if (size > max) Step.TOO_LARGE else Step.MORE
    }

    /** The slot is full and the app writes on: what it holds is copied out, once. */
    private fun spill(slot: ByteBuffer?): ByteArrayOutputStream {
        val out = ByteArrayOutputStream()
        if (slot != null) {
            val written = slot.duplicate()
            written.flip()
            val copy = ByteArray(written.remaining())
            written.get(copy)
            out.write(copy)
        }
        spilled = out
        return out
    }

    /** Nothing more is written to the slot after this returns. */
    fun revoke() {
        synchronized(lock) { revoked = true }
    }

    /** The document as it goes to the host. */
    fun result(): Pdf = synchronized(lock) {
        val out = spilled
        if (out == null) Pdf.InSlot(size) else Pdf.Bytes(out.toByteArray())
    }

    companion object {
        /** How much one read takes when the document is gathered in memory. */
        const val READ_BYTES = 64 * 1024
    }
}
