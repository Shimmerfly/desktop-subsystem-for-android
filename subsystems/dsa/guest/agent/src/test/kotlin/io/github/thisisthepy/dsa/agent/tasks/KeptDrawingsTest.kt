package io.github.thisisthepy.dsa.agent.tasks

import io.github.thisisthepy.dsa.agent.RecordingLog
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File

class KeptDrawingsTest {
    @get:Rule
    val temporary = TemporaryFolder()

    private val log = RecordingLog()
    private val folder by lazy { File(temporary.root, "drawings/windows") }
    private val kept by lazy { KeptDrawings(folder, log) }

    @Test
    fun nfr4_what_was_drawn_of_an_app_is_there_for_its_next_window() {
        assertNull(kept.read(MAIL, "one"))
        kept.keep(MAIL, "one", byteArrayOf(1, 2, 3))

        // Another start of the agent has it too.
        assertArrayEquals(byteArrayOf(1, 2, 3), KeptDrawings(folder, log).read(MAIL, "one"))
        assertNull(kept.read("org.example.clock", "one"))
    }

    @Test
    fun nfr4_an_app_that_changed_is_drawn_again() {
        kept.keep(MAIL, "one", byteArrayOf(1))
        assertNull(kept.read(MAIL, "two"))

        kept.keep(MAIL, "two", byteArrayOf(2))
        assertArrayEquals(byteArrayOf(2), kept.read(MAIL, "two"))
        assertNull(kept.read(MAIL, "one"))
        assertEquals(listOf(MAIL), folder.list()!!.toList())
    }

    @Test
    fun nfr4_a_damaged_file_is_as_good_as_none() {
        kept.keep(MAIL, "one", ByteArray(5000) { it.toByte() })
        val file = File(folder, MAIL)
        val whole = file.readBytes()

        // Cut anywhere, or with its end lost to zeros, as after the computer lost power.
        for (length in listOf(0, 3, 4, 8, 12, whole.size - 1)) {
            file.writeBytes(whole.copyOf(length))
            assertNull("$length bytes", kept.read(MAIL, "one"))
        }
        file.writeBytes(whole.copyOf(whole.size / 2).copyOf(whole.size))
        assertNull(kept.read(MAIL, "one"))
        file.writeBytes(whole)
        assertNotNull(kept.read(MAIL, "one"))
    }

    @Test
    fun nfr4_the_drawings_of_apps_that_are_gone_go_too() {
        kept.keep(MAIL, "one", byteArrayOf(1))
        kept.keep("org.example.clock", "one", byteArrayOf(2))
        File(folder, "org.example.mail~").writeBytes(byteArrayOf(9))

        kept.only(setOf(MAIL, "org.example.never.drawn"))

        assertEquals(listOf(MAIL), folder.list()!!.toList())
    }

    @Test
    fun nfr5_a_drawing_that_cannot_be_kept_is_said_and_drawn_again() {
        folder.parentFile!!.mkdirs()
        folder.writeBytes(byteArrayOf())

        kept.keep(MAIL, "one", byteArrayOf(1))

        assertNull(kept.read(MAIL, "one"))
        assertTrue(log.lines.single().startsWith("warn: could not keep what was drawn of $MAIL"))
    }

    @Test
    fun nfr5_no_name_leads_out_of_the_folder() {
        for (name in listOf("", ".", "..", "../other", "a/b", "org.example.mail~")) {
            kept.keep(name, "one", byteArrayOf(1))
            assertNull(kept.read(name, "one"))
        }
        assertTrue(folder.list().isNullOrEmpty())
        assertTrue(File(temporary.root, "drawings").list().isNullOrEmpty())
    }

    @Test
    fun nfr4_an_apps_details_are_kept_whole() {
        val details = AppDetails("메일 ✉", byteArrayOf(1, 2, 3), byteArrayOf(4, 5), multipleWindows = true)
        val back = appDetailsOf(details.toKept())!!
        assertEquals(details.label, back.label)
        assertArrayEquals(details.iconPng, back.iconPng)
        assertArrayEquals(details.captionIconPng, back.captionIconPng)
        assertTrue(back.multipleWindows)

        val plain = appDetailsOf(AppDetails("Mail", byteArrayOf(7)).toKept())!!
        assertArrayEquals(byteArrayOf(7), plain.iconPng)
        assertEquals(0, plain.captionIconPng.size)
        assertNull(appDetailsOf(byteArrayOf(0, 1)))
        assertNull(appDetailsOf(details.toKept().copyOf(14)))
    }

    private companion object {
        const val MAIL = "org.example.mail"
    }
}
