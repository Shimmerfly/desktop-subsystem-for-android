package io.github.thisisthepy.dsa.agent.splash

import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

/**
 * The color of a splash screen is a layer with no picture, in the task's surface. The window manager
 * asks for a starting window before it hands over a new task's surface, and takes the surface of a
 * task away when the task ends.
 */
class TaskColorsTest {
    private val calls = mutableListOf<String>()
    private var made = 0
    private var fails = false
    private val colors = TaskColors(object : ColorSurfaces<String, String> {
        override fun fill(leash: String, argb: Int): String {
            if (fails) throw IllegalStateException("no surface")
            return "layer${++made}".also { calls += "$it fills $leash with ${"%08x".format(argb)}" }
        }

        override fun remove(layer: String) {
            calls += "$layer is removed"
        }
    })

    private val white = 0xFFFFFFFF.toInt()
    private val black = 0xFF000000.toInt()

    @Test
    fun nfr4_a_color_asked_for_before_the_tasks_surface_shows_once_the_surface_is_there() {
        colors.show(5, white)
        assertEquals(emptyList<String>(), calls)
        colors.appeared(5, "five")
        assertEquals(listOf("layer1 fills five with ffffffff"), calls)
    }

    @Test
    fun nfr4_the_color_goes_with_the_starting_window_and_comes_with_the_next() {
        colors.appeared(5, "five")
        colors.show(5, white)
        colors.hide(5)
        colors.hide(5)
        colors.show(5, black)
        assertEquals(
            listOf("layer1 fills five with ffffffff", "layer1 is removed", "layer2 fills five with ff000000"),
            calls,
        )
    }

    @Test
    fun nfr4_a_color_hidden_before_the_surface_came_never_shows() {
        colors.show(5, white)
        colors.hide(5)
        colors.appeared(5, "five")
        assertEquals(emptyList<String>(), calls)
    }

    @Test
    fun nfr4_a_new_color_is_there_before_the_old_one_goes_and_the_same_one_stays() {
        colors.appeared(5, "five")
        colors.show(5, white)
        colors.show(5, white)
        colors.show(5, black)
        assertEquals(
            listOf("layer1 fills five with ffffffff", "layer2 fills five with ff000000", "layer1 is removed"),
            calls,
        )
    }

    @Test
    fun nfr4_a_task_that_ends_takes_its_color_with_it_and_leaves_the_others() {
        colors.appeared(5, "five")
        colors.appeared(6, "six")
        colors.show(5, white)
        colors.show(6, black)
        calls.clear()
        colors.vanished(5)
        colors.appeared(5, "five again")
        assertEquals(listOf("layer1 is removed"), calls)
    }

    @Test
    fun nfr4_a_color_that_could_not_be_shown_is_not_tried_again_with_the_next_surface() {
        colors.appeared(5, "five")
        fails = true
        assertThrows(IllegalStateException::class.java) { colors.show(5, white) }
        fails = false
        // The starting window draws the color itself then.
        colors.appeared(5, "five again")
        assertEquals(emptyList<String>(), calls)
    }
}
