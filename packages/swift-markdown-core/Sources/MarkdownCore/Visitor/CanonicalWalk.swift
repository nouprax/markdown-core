/// The canonical walk of a document's tree, in pre-order, with the dump's
/// line layout: a named relation yields a line of its own before its nodes.
/// The frames are the tree's depth; the call stack stays constant.
struct CanonicalWalk {
    /// One line of the walk: a node with its source, or a named relation.
    struct Item {
        /// The node, or `nil` for a named relation's line.
        let record: MarkupRecord?
        /// A named relation's name, or `nil` for a node.
        let name: String?
        /// The number of nodes a named relation holds.
        let count: Int
        /// The nesting level the line is drawn at, the root's being 0.
        let level: Int
        /// Whether another line follows at this level under the same owner.
        let hasNext: Bool
    }

    private struct Frame {
        let record: MarkupRecord
        let level: Int
        var step = 0
        var relation: Relation?
        var index = 0
        var named = false
    }

    private var root: MarkupRecord?
    private var frames: [Frame] = []

    /// Walks `root` and everything under it.
    init(root: MarkupRecord) {
        self.root = root
    }

    mutating func next() -> Item? {
        if let root {
            self.root = nil
            return enter(root, level: 0, hasNext: false)
        }
        while !frames.isEmpty {
            let top = frames.count - 1
            if frames[top].relation == nil && !open(top) {
                frames.removeLast()
                continue
            }
            let frame = frames[top]
            guard let relation = frame.relation else { continue }
            let named = relation.name != nil
            if frame.named {
                // The relation's own nodes follow its line one level down, so
                // what follows it at its own level is the owner's next relation.
                frames[top].named = false
                let more = Self.more(after: frame)
                return Item(
                    record: nil,
                    name: relation.name,
                    count: relation.indices.count,
                    level: frame.level + 1,
                    hasNext: more
                )
            }
            if frame.index < relation.indices.upperBound {
                let child = frame.record.children[frame.index]
                frames[top].index += 1
                let hasNext = frame.index + 1 < relation.indices.upperBound || (!named && Self.more(after: frame))
                return enter(child, level: frame.level + (named ? 2 : 1), hasNext: hasNext)
            }
            frames[top].relation = nil
        }
        return nil
    }

    /// Starts the next relation of the frame at `top`; false when it has none.
    private mutating func open(_ top: Int) -> Bool {
        guard let relation = frames[top].record.relation(at: frames[top].step) else { return false }
        frames[top].step += 1
        frames[top].relation = relation
        frames[top].index = relation.indices.lowerBound
        frames[top].named = relation.name != nil
        return true
    }

    /// Pushes the frame that walks `record`'s relations, and returns its line.
    private mutating func enter(_ record: MarkupRecord, level: Int, hasNext: Bool) -> Item {
        frames.append(Frame(record: record, level: level))
        return Item(record: record, name: nil, count: 0, level: level, hasNext: hasNext)
    }

    /// Whether the owner has another line at its own level after the current
    /// relation: a later named relation, or a later relation with nodes.
    private static func more(after frame: Frame) -> Bool {
        var step = frame.step
        while let relation = frame.record.relation(at: step) {
            if relation.name != nil || !relation.indices.isEmpty { return true }
            step += 1
        }
        return false
    }
}
