package io.github.thisisthepy.dsa.agent.tasks

import io.github.thisisthepy.dsa.agent.Log
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.File
import java.io.IOException
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.util.zip.CRC32

/**
 * What was drawn of each app, kept in a file of its own in [folder], so an app's icon is drawn
 * once and not each time its window opens or the list of apps is read. Loading an app's
 * resources, drawing its icon and compressing it took up to 2.5 s.
 *
 * With each drawing goes a stamp of all it was made from: another stamp finds nothing, and the
 * next drawing takes the file's place. Nothing stays in memory. A file is as large as the images
 * in it, tens of KiB for most apps, and goes when its app does ([only]).
 *
 * A file that is damaged, as after the computer lost power, is as good as none. Any thread may
 * read; one thread at a time writes to a folder.
 */
class KeptDrawings(private val folder: File, private val log: Log) {
    /** What was kept for [packageName], when it was made from what [stamp] says. */
    fun read(packageName: String, stamp: String): ByteArray? {
        val file = file(packageName) ?: return null
        return try {
            if (!file.isFile) return null
            val input = DataInputStream(ByteArrayInputStream(file.readBytes()))
            if (input.readInt() != FORM || input.readUTF() != stamp) return null
            val sum = input.readLong()
            val drawing = input.readBytes()
            drawing.takeIf { sumOf(it) == sum }
        } catch (e: IOException) {
            null
        }
    }

    /** Keeps [drawing] for [packageName] in the place of what was kept before. */
    fun keep(packageName: String, stamp: String, drawing: ByteArray) {
        val file = file(packageName) ?: return
        val coming = File(folder, "$packageName$COMING")
        try {
            folder.mkdirs()
            DataOutputStream(coming.outputStream().buffered()).use {
                it.writeInt(FORM)
                it.writeUTF(stamp)
                it.writeLong(sumOf(drawing))
                it.write(drawing)
            }
            // Who reads meanwhile has the one before, whole.
            Files.move(coming.toPath(), file.toPath(), StandardCopyOption.REPLACE_EXISTING)
        } catch (e: IOException) {
            coming.delete()
            log.warn("could not keep what was drawn of $packageName; it is drawn again the next time", e)
        }
    }

    /** Removes what is kept of every app but [packages]. */
    fun only(packages: Set<String>) {
        for (name in folder.list().orEmpty()) if (name !in packages) File(folder, name).delete()
    }

    private fun file(packageName: String): File? =
        if (NAME.matches(packageName)) File(folder, packageName) else null

    private fun sumOf(bytes: ByteArray): Long = CRC32().apply { update(bytes) }.value

    private companion object {
        /** The first word of a file. Another form of what is in it needs another. */
        const val FORM = 0x44534101

        /** The end of a file's name while it is written. No package's name has it. */
        const val COMING = "~"

        /** A package's name, as Android has them: no path to anywhere else. */
        val NAME = Regex("[A-Za-z][A-Za-z0-9_]*(\\.[A-Za-z0-9_]+)*")
    }
}

/** The details as [KeptDrawings] keeps them. */
internal fun AppDetails.toKept(): ByteArray {
    val out = ByteArrayOutputStream()
    DataOutputStream(out).apply {
        writeUTF(label)
        writeBoolean(multipleWindows)
        writeInt(iconPng.size)
        write(iconPng)
        write(captionIconPng)
    }
    return out.toByteArray()
}

/** The details that [toKept] made [kept] of; null when it did not. */
internal fun appDetailsOf(kept: ByteArray): AppDetails? = try {
    val input = DataInputStream(ByteArrayInputStream(kept))
    val label = input.readUTF()
    val multipleWindows = input.readBoolean()
    val length = input.readInt()
    if (length !in 0..input.available()) {
        null
    } else {
        val icon = ByteArray(length).also(input::readFully)
        AppDetails(label, icon, input.readBytes(), multipleWindows)
    }
} catch (e: IOException) {
    null
}
