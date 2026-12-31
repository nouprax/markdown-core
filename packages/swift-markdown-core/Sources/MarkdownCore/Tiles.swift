/// What the source of a ``Token`` is.
public enum TokenClass: String, Sendable {
    /// Text the node presents.
    case content
    /// Syntax the node hides or styles.
    case delimiter
    /// What continues a container on a line: `>`, a list marker, container
    /// indentation.
    case prefix
    /// Whitespace that means nothing, line endings, blank lines.
    case space
    /// Marker bytes that were refused.
    case literal
}

/// The side of a delimiter in its construct.
public enum MarkRole: String, Sendable {
    /// The opening side.
    case open
    /// The closing side.
    case close
    /// Between the two, as `](` of a link.
    case inner
}

/// Whether a delimiter formed its construct.
public enum MarkState: String, Sendable {
    /// It formed its construct.
    case paired
    /// It could open, and its host (for a block: the document) ended before
    /// a byte refused it.
    case unclosed
    /// It could close or open, and nothing was left for it to pair with.
    case unmatched
    /// Its brackets are balanced, and no resource or definition is there.
    case unresolved
}

/// The delimiter on the other side of a construct.
public enum Partner: Sendable, Hashable {
    /// The token at `token` among the tokens that were read.
    case local(token: Int)
    /// A delimiter of this tile, outside the part of it that was read:
    /// ``Snapshot/partner(ofToken:inTile:)`` finds it.
    case apart
    /// The other fence of the container at `depth` of the tile's path, in
    /// another tile: ``Snapshot/partner(ofToken:inTile:)`` finds it.
    case container(depth: Int)
}

/// A delimiter: its side, whether it formed its construct, and its partner.
public struct DelimiterMark: Sendable, Hashable {
    /// The side of the delimiter in its construct.
    public let role: MarkRole
    /// Whether the delimiter formed its construct.
    public let state: MarkState
    /// The delimiter on the other side, when there is one.
    public let partner: Partner?
}

/// What a ``Token`` is part of.
public enum TokenOwner: Sendable, Hashable {
    /// The node at pre-order `ordinal` of the tile's nodes.
    case node(ordinal: Int)
    /// The container at `depth` of the tile's path: its prefixes, its fences.
    case container(depth: Int)
    /// Outside each node and container: blank lines between blocks.
    case tile
}

/// One run of source of a tile and what it is to its node. The tokens of a
/// tile are in source order and partition it.
public struct Token: Sendable, Hashable {
    /// The run, in the session's ``TextUnit``.
    public let bounds: Bounds
    /// What the run is.
    public let tokenClass: TokenClass
    /// The delimiter the run is; present for ``TokenClass/delimiter`` alone.
    public let mark: DelimiterMark?
    /// What the run is part of.
    public let owner: TokenOwner
}

/// The start of a container, in the tile that holds it.
public struct ContainerOpener: Sendable, Hashable {
    /// From the start of the container to its first content in the tile.
    public let bounds: Bounds
    /// How many of the container's first nodes in the tile are its title,
    /// label, term or head, not its content.
    public let headNodes: Int
}

/// A node that reaches past what was read of a tile, as that read sees it:
/// a container that holds nodes of the read, or a node of the tile that the
/// read is a part of.
public struct NodeHead: Sendable, Hashable {
    /// The node, with its fields and none of the nodes it holds (a ``Table``
    /// shell also leaves ``Table/columns`` empty, queried on demand via
    /// ``Snapshot/tableColumns(inTile:)`` and
    /// ``Snapshot/tableColumns(inTile:around:)``). Its span is empty, at zero,
    /// so no head changes when its node moves or is more: the whole of it is
    /// asked for (``Snapshot/containerBounds(inTile:depth:)``).
    public let shell: any Markup
    /// Which of the lists of nodes that ``shell`` holds takes what the read
    /// has of it after the nodes of its head
    /// (``ContainerOpener/headNodes``): the title of a callout, the head of
    /// a table, the label of a directive and the term of a definition are
    /// `0` and the content after them `1`, each `: ` of a definition is one
    /// more, and a node that holds one list has `0`.
    public let slot: Int
    /// Whether the fence that closes the node is there, where a fence
    /// does: a fenced code block, a formula block, a directive. A node
    /// that no fence closes is closed.
    public let closed: Bool
    /// The node's start; present in the read that the node starts in.
    public let opener: ContainerOpener?

    /// Whether two heads tell the same of nodes that are the same.
    public static func == (one: NodeHead, other: NodeHead) -> Bool {
        AnyHashable(one.shell) == AnyHashable(other.shell) && one.slot == other.slot
            && one.closed == other.closed && one.opener == other.opener
    }

    /// Hashes what ``==`` tells apart.
    public func hash(into hasher: inout Hasher) {
        hasher.combine(AnyHashable(shell))
        hasher.combine(slot)
        hasher.combine(closed)
        hasher.combine(opener)
    }
}

/// The lines one tile holds of a fenced code or formula block, without
/// container prefixes and fence indentation.
public struct LeafPiece: Sendable, Hashable {
    /// The lines, in the session's ``TextUnit``.
    public let bounds: Bounds
    /// The text of the lines.
    public let literal: String
}

/// What one tile, or a part of one, adds to the document. Each `bounds` is
/// in the session's ``TextUnit``. The span of a node is a range of the UTF-8
/// source, as it is in a ``Document``, so a node of a tile is the node that
/// the document has there, and the document tells its scope
/// (``Snapshot/unit(at:)`` gives a span in the unit).
public struct TileNodes: Sendable, Hashable {
    /// What was read: the tile, or the part of it.
    public let bounds: Bounds
    /// The nodes that reach past what was read, outermost first, each one
    /// in the one before it: the containers of the tile, and after them
    /// each node of the tile that a part of it is inside.
    public let path: [NodeHead]
    /// The share the tile holds of a fenced block.
    public let piece: LeafPiece?
    /// The document the message wrote around the tile's nodes and the
    /// nodes of the heads.
    let document: Document

    /// The tile's complete nodes in source order: for each container of
    /// ``path`` that starts here, the nodes of its head
    /// (``ContainerOpener/headNodes``), and then the nodes in the last
    /// container of ``path``, or in the document when ``path`` is empty.
    public var nodes: MarkupCollection<any Markup> {
        document.record.collection(0..<document.record.children.count - path.count)
    }
}

/// A token of a revision: the index of its tile, and its index among that
/// tile's tokens.
public struct TokenPlace: Sendable, Hashable {
    /// The index of the tile.
    public let tile: Int
    /// The index of the token among the tile's tokens.
    public let token: Int

    /// Creates a place from a tile and a token of it.
    public init(tile: Int, token: Int) {
        self.tile = tile
        self.token = token
    }
}

/// Zero-based starting column index and column slice for a part of a table row
/// read via ``Snapshot/tableColumns(inTile:around:)``.
public struct PartTableColumns: Sendable, Hashable {
    /// Zero-based column index of the first column in ``columns``.
    public let startColumn: Int
    /// Logical columns intersecting the read part, in column order.
    public let columns: [TableColumn]
}
