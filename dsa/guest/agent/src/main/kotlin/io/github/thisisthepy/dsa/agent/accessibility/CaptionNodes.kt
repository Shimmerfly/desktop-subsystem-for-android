package io.github.thisisthepy.dsa.agent.accessibility

import io.github.thisisthepy.dsa.agent.tasks.TaskBounds
import io.github.thisisthepy.dsa.control.v1.NodeAction

/**
 * Where an app that has the title bar contract forced on it has controls in the title bar band,
 * read from its accessibility nodes.
 *
 * An app that asks for a transparent caption itself marks its controls in the band as the parts
 * it keeps clear of system gestures, and the rest of the band drags the window. An app that never
 * asked marks nothing there, or marks its whole bar: Firefox keeps system gestures out of its
 * whole tab strip, the empty part after its tabs included. What the user can press is what its
 * accessibility nodes say: a tab, the new tab button and the tab counter are nodes that can be
 * clicked, and the space between them is no node's. So a node that can be pressed (clicked, long
 * clicked, checked, or typed in) is a control where it overlaps the band, and the rest of the band
 * drags the window.
 *
 * The read is bounded by the band itself, and needs no cap on the nodes it asks about: a node
 * that does not overlap the band, or that is not visible, is not read further down, and a
 * control's children are not read at all, since they lie inside it. So a read asks about the
 * windows' roots, the nodes that overlap the band and their direct children, which an app has
 * only as many of as its band shows. A cap would drop the controls past it, the last tabs of a
 * strip with many tabs first. The one input that could make the walk endless is a node that
 * names one of its own ancestors (or itself) as a child, which a broken virtual view hierarchy
 * (an AccessibilityNodeProvider) can do; each node is therefore read once, by its key.
 */
object CaptionNodes {
    /**
     * The controls in [band] (display pixels) among the windows [roots] of one task, each the
     * part of a pressable node inside the band, in display pixels, in the order the tree gives
     * them, each once.
     */
    fun controls(roots: List<NodeHandle>, band: TaskBounds): List<TaskBounds> {
        if (band.isEmpty()) return emptyList()
        val found = LinkedHashSet<TaskBounds>()
        val pending = ArrayDeque<NodeHandle>()
        val seen = HashSet<Any>()
        for (root in roots.asReversed()) pending.addLast(root)
        while (pending.isNotEmpty()) {
            val node = pending.removeLast()
            // A node met again (a cycle in a broken hierarchy) is not read twice.
            if (!seen.add(node.key)) continue
            val info = node.info()
            if (!info.visible) continue
            val inside = clip(info.bounds, band) ?: continue
            if (pressable(info)) {
                found += inside
                continue
            }
            for (child in node.children().asReversed()) pending.addLast(child)
        }
        return found.toList()
    }

    /** Whether a click, a long click, a check or typing on the node does something. */
    fun pressable(info: NodeInfo): Boolean =
        info.clickable || info.longClickable || info.checkable || info.editable ||
            NodeAction.NODE_ACTION_CLICK in info.actions || NodeAction.NODE_ACTION_LONG_CLICK in info.actions

    private fun clip(bounds: TaskBounds, band: TaskBounds): TaskBounds? {
        val clipped = TaskBounds(
            maxOf(bounds.left, band.left),
            maxOf(bounds.top, band.top),
            minOf(bounds.right, band.right),
            minOf(bounds.bottom, band.bottom),
        )
        return if (clipped.isEmpty()) null else clipped
    }
}
