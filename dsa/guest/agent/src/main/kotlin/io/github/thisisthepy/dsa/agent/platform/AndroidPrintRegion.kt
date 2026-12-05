package io.github.thisisthepy.dsa.agent.platform

import android.util.Log
import io.github.thisisthepy.dsa.agent.print.DocumentSlot
import java.io.RandomAccessFile
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.MappedByteBuffer
import java.nio.channels.FileChannel

/**
 * The agent's mapping of the memory the host shares for print documents
 * (`/dev/dsa_print_documents`, which DSA's kernel serves once init has said where the memory is).
 *
 * It is mapped once, the first time a layout names a slot, and kept: a mapping of it costs the
 * guest no memory of its own, and page tables only for the slots the agent has written. Its
 * header carries the region's id; a slot is used only when the layout names that id, so the host
 * and the agent are known to see the same memory. Until the region is there (the driver refuses to
 * open, or the image has no driver) every document goes to the host in pieces.
 */
object AndroidPrintRegion {
    private const val DEVICE = "/dev/dsa_print_documents"
    private const val TAG = "dsa-agent"

    /** The first eight bytes of the region: "DSAPDOC1". */
    private val MAGIC = "DSAPDOC1".toByteArray(Charsets.US_ASCII)

    /** Where slots start: the header has the first 64 KiB to itself. */
    private const val SLOTS_START = 64L * 1024

    private var mapped: MappedByteBuffer? = null
    private var id = 0L
    private var refusal: String? = null

    /**
     * The agent's view of [slot], positioned at its start and limited to its length, or `null`
     * when the slot cannot be used (no region, another region, a slot outside it): the document
     * then goes in pieces. The reason is logged once.
     */
    @Synchronized
    fun view(slot: DocumentSlot): ByteBuffer? {
        val region = mapped ?: open() ?: return null
        if (slot.regionId != id) {
            refuse("the host named region ${java.lang.Long.toHexString(slot.regionId)}, but this one is ${java.lang.Long.toHexString(id)}")
            return null
        }
        val end = slot.offset + slot.length
        if (slot.offset < SLOTS_START || slot.length <= 0 || end > region.capacity() || end < slot.offset) {
            refuse("the host named a slot of ${slot.length} bytes at ${slot.offset}, outside the region")
            return null
        }
        val view = region.duplicate()
        view.limit(end.toInt())
        view.position(slot.offset.toInt())
        return view.slice()
    }

    private fun open(): MappedByteBuffer? = try {
        RandomAccessFile(DEVICE, "rw").use { file ->
            val channel = file.channel
            val length = channel.size()
            // The mapping outlives the file: the agent keeps it for as long as it runs.
            val region = channel.map(FileChannel.MapMode.READ_WRITE, 0, length)
            region.order(ByteOrder.LITTLE_ENDIAN)
            val magic = ByteArray(MAGIC.size)
            region.duplicate().get(magic)
            if (!magic.contentEquals(MAGIC)) {
                refuse("$DEVICE holds no print document region")
                return null
            }
            id = region.getLong(8)
            mapped = region
            Log.i(TAG, "print documents go through ${length shr 20} MiB of memory the host shares")
            region
        }
    } catch (e: Exception) {
        // Asked again at the next layout: the host says where the region is after the agent starts.
        if (refusal == null) Log.i(TAG, "print documents go in pieces for now: $DEVICE: ${e.message}")
        refusal = refusal ?: e.message.orEmpty()
        null
    }

    private fun refuse(why: String) {
        if (refusal == why) return
        refusal = why
        Log.w(TAG, "a print document goes in pieces: $why")
    }
}
