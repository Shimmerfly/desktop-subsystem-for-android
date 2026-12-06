package io.github.thisisthepy.dsa.agent.accessibility

import io.github.thisisthepy.dsa.agent.tasks.TaskBounds
import org.junit.Assert.assertEquals
import org.junit.Test

class CaptionNodesTest {
    private val band = TaskBounds(0, 0, 100_000, 31)

    private fun tab(index: Int) = FakeNode(
        "tab$index",
        NodeInfo(bounds = TaskBounds(index * 80, 0, index * 80 + 76, 31), clickable = true),
    )

    @Test
    fun fr22_every_tab_of_a_long_strip_is_a_control() {
        // A strip with more tabs than any fixed cap would let through: each one is a control,
        // the last ones included.
        val tabs = (0 until 1_000).map(::tab)
        val strip = FakeNode("strip", NodeInfo(bounds = band), tabs)
        val page = FakeNode("page", NodeInfo(bounds = TaskBounds(0, 31, 100_000, 900), clickable = true))
        val root = FakeNode("root", NodeInfo(bounds = TaskBounds(0, 0, 100_000, 900)), listOf(strip, page))

        val controls = CaptionNodes.controls(listOf(root), band)

        assertEquals(tabs.map { it.info.bounds }, controls)
    }

    @Test
    fun fr22_the_band_bounds_the_read_of_a_forced_tasks_nodes() {
        // The page's nodes below the band are never read further down, and a control's
        // children are not read at all.
        val deep = FakeNode("deep", NodeInfo(bounds = TaskBounds(0, 100, 50, 120)))
        val page = FakeNode("page", NodeInfo(bounds = TaskBounds(0, 31, 1000, 900)), listOf(deep))
        val label = FakeNode("label", NodeInfo(bounds = TaskBounds(10, 5, 60, 25)))
        val button = FakeNode("button", NodeInfo(bounds = TaskBounds(0, 0, 76, 31), clickable = true), listOf(label))
        val root = FakeNode("root", NodeInfo(bounds = TaskBounds(0, 0, 1000, 900)), listOf(button, page))

        CaptionNodes.controls(listOf(root), TaskBounds(0, 0, 1000, 31))

        assertEquals(0, deep.reads)
        assertEquals(0, label.reads)
        assertEquals(1, page.reads)
    }

    @Test
    fun fr22_a_hierarchy_that_names_its_own_ancestor_is_read_once() {
        // A broken virtual view hierarchy whose node names its parent as a child: the walk
        // ends, and each node is read once.
        val tabs = FakeNode("tabs", NodeInfo(bounds = band))
        val root = FakeNode("root", NodeInfo(bounds = band), listOf(tabs, tab(0)))
        tabs.children = listOf(root, tabs, tab(1))

        val controls = CaptionNodes.controls(listOf(root), band)

        assertEquals(listOf(tab(1).info.bounds, tab(0).info.bounds), controls)
        assertEquals(1, root.reads)
        assertEquals(1, tabs.reads)
    }
}
