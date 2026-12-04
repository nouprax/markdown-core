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
    /// The token at `token` among the tokens of this tile.
    case local(token: Int)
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

/// The fields of a container's node that are not nodes.
public enum ContainerProps: Sendable, Hashable {
    /// A block quote or callout.
    case callout(variant: String?, collapsed: Bool?)
    /// A list.
    case list(flavor: ListFlavor, start: Int64?, delimiter: OrderedListDelimiter?, tight: Bool)
    /// A list item.
    case listItem(status: TaskStatus?)
    /// A table: `columns` are the columns that the tile has cells in, which
    /// are each column of the table, but in a tile that holds no whole row
    /// of it. A part of one row is in the columns from `tableRow.column` on.
    case table(columns: [TableColumn])
    /// A row of a table that is in more than one tile: `head` tells the head
    /// row, and `column` the column of its first cell in the tile.
    case tableRow(head: Bool, column: Int)
    /// A fenced code block.
    case codeBlock(info: String?, language: String?, fenced: Bool, closed: Bool)
    /// A formula block.
    case formulaBlock
    /// A footnote definition.
    case footnote(label: String?)
    /// A container directive.
    case directiveBlock(name: String)
    /// A definition list.
    case definitionList
    /// One `: ` of a definition: `bodyIndex` is its place among them.
    case definition(compact: Bool, bodyIndex: Int)
    /// A paragraph that has lines in more than one tile.
    case paragraph
    /// A setext heading that has lines in more than one tile.
    case heading(level: Int)
}

/// The start of a container, in the tile that holds it.
public struct ContainerOpener: Sendable, Hashable {
    /// From the start of the container to its first content in the tile.
    public let bounds: Bounds
    /// How many of the container's first nodes in the tile are its title,
    /// label, term or head, not its content.
    public let headNodes: Int
}

/// A container that reaches past one tile, as that tile sees it.
public struct ContainerHead: Sendable, Hashable {
    /// The fields of the container's node that are not nodes.
    public let props: ContainerProps
    /// The explicit anchor, absent when none was attached.
    public let anchor: String?
    /// Ordered classes and records, including duplicates.
    public let attributes: Attributes
    /// The container's start; present in the tile the container starts in.
    public let opener: ContainerOpener?
}

/// The lines one tile holds of a fenced code or formula block, without
/// container prefixes and fence indentation.
public struct LeafPiece: Sendable, Hashable {
    /// The lines, in the session's ``TextUnit``.
    public let bounds: Bounds
    /// The text of the lines.
    public let literal: String
}

/// What one tile adds to the document. Every offset, each node's span
/// included, is in the session's ``TextUnit``.
public struct TileNodes: Sendable, Hashable {
    /// The tile.
    public let bounds: Bounds
    /// The containers around the tile's nodes that reach past the tile,
    /// outermost first: each one is in the one before it.
    public let path: [ContainerHead]
    /// The share the tile holds of a fenced block.
    public let piece: LeafPiece?
    /// The document the message wrote around the tile's nodes.
    let document: Document

    /// The tile's complete nodes in source order: for each container of
    /// ``path`` that starts here, the nodes of its head
    /// (``ContainerOpener/headNodes``), and then the nodes in the last
    /// container of ``path``, or in the document when ``path`` is empty.
    public var nodes: MarkupCollection<any Markup> { document.content }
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
