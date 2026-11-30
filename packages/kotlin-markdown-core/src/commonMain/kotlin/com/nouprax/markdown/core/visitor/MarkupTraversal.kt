package com.nouprax.markdown.core

/**
 * One owned node-valued field of a node: its nodes in stored order, and the
 * name of the group line the dump draws for it, or null when its nodes nest
 * directly under the owner.
 */
internal class Relation(
    val group: String?,
    val nodes: kotlin.collections.List<Markup>,
)

/**
 * THE CANONICAL WALK: depth first, each node's relations in canonical field
 * order. Each [next] moves to one item: a node's entry, a group line, or a
 * node's exit. The walk's stack is a list of frames, never the call stack,
 * so its depth is the tree's.
 */
internal class MarkupTraversal(
    root: Markup,
) {
    enum class Step { ENTER, GROUP, EXIT }

    private class Frame(
        val node: Markup,
        val level: Int,
    ) {
        val relations = node.relations()

        /** The last relation that draws a line at the owner's level: a group, or nodes. */
        val lastDrawn = relations.indexOfLast { it.group != null || it.nodes.isNotEmpty() }
        var relation: Relation? = null
        var next = 0
        var index = 0
    }

    private val frames = ArrayList<Frame>()
    private var first: Markup? = root

    lateinit var step: Step
        private set

    /** The node entered or exited, or null for a group line. */
    var node: Markup? = null
        private set

    /** A group line's name. */
    var group: String? = null
        private set

    /** A group line's node count. */
    var count: Int = 0
        private set

    /** The item's nesting level: 0 for the root, and one more under a group line. */
    var level: Int = 0
        private set

    /** Whether another line follows this one at its own level. */
    var more: Boolean = false
        private set

    fun next(): Boolean {
        first?.let {
            first = null
            enter(it, 0, false)
            return true
        }
        while (frames.isNotEmpty()) {
            val frame = frames[frames.lastIndex]
            val relation = frame.relation
            if (relation == null) {
                if (frame.next == frame.relations.size) {
                    frames.removeAt(frames.lastIndex)
                    item(Step.EXIT, frame.node, frame.level, false)
                    return true
                }
                val opened = frame.relations[frame.next++]
                frame.relation = opened
                frame.index = 0
                // The group's own nodes follow it one level down, so what
                // follows it at its own level is the owner's next relation.
                if (opened.group != null) {
                    item(Step.GROUP, null, frame.level + 1, frame.next <= frame.lastDrawn)
                    group = opened.group
                    count = opened.nodes.size
                    return true
                }
                continue
            }
            if (frame.index < relation.nodes.size) {
                val child = relation.nodes[frame.index++]
                val direct = relation.group == null
                val more = frame.index < relation.nodes.size || (direct && frame.next <= frame.lastDrawn)
                enter(child, frame.level + if (direct) 1 else 2, more)
                return true
            }
            frame.relation = null
        }
        return false
    }

    private fun enter(
        child: Markup,
        level: Int,
        more: Boolean,
    ) {
        item(Step.ENTER, child, level, more)
        frames += Frame(child, level)
    }

    private fun item(
        step: Step,
        node: Markup?,
        level: Int,
        more: Boolean,
    ) {
        this.step = step
        this.node = node
        this.group = null
        this.count = 0
        this.level = level
        this.more = more
    }
}
