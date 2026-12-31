package com.nouprax.markdown.core

/** What the source of a [Token] is. */
public enum class TokenClass {
    /** Text the node presents. */
    CONTENT,

    /** Syntax the node hides or styles. */
    DELIMITER,

    /** What continues a container on a line: `>`, a list marker, container indentation. */
    PREFIX,

    /** Whitespace that means nothing, line endings, blank lines. */
    SPACE,

    /** Marker bytes that were refused. */
    LITERAL,
}

/** The side of a delimiter in its construct. */
public enum class MarkRole {
    OPEN,
    CLOSE,

    /** Between the two, as `](` of a link. */
    INNER,
}

/** Whether a delimiter formed its construct. */
public enum class MarkState {
    /** It formed its construct. */
    PAIRED,

    /** It could open, and its host (for a block: the document) ended before a byte refused it. */
    UNCLOSED,

    /** It could close or open, and nothing was left for it to pair with. */
    UNMATCHED,

    /** Its brackets are balanced, and no resource or definition is there. */
    UNRESOLVED,
}

/** The delimiter on the other side of a construct. */
public sealed interface Partner {
    /** The token at [token] among the tokens that were read. */
    public data class Local(
        public val token: Int,
    ) : Partner

    /**
     * A delimiter of this tile, outside the part of it that was read:
     * [Snapshot.partnerOf] finds it.
     */
    public data object Apart : Partner

    /**
     * The other fence of the container at [depth] of the tile's path, in
     * another tile: [Snapshot.partnerOf] finds it.
     */
    public data class Container(
        public val depth: Int,
    ) : Partner
}

/** A delimiter: its side, whether it formed its construct, and its partner. */
public data class DelimiterMark(
    public val role: MarkRole,
    public val state: MarkState,
    public val partner: Partner?,
)

/** What a [Token] is part of. */
public sealed interface TokenOwner {
    /** The node at pre-order [ordinal] of the tile's nodes. */
    public data class Node(
        public val ordinal: Int,
    ) : TokenOwner

    /** The container at [depth] of the tile's path: its prefixes, its fences. */
    public data class Container(
        public val depth: Int,
    ) : TokenOwner

    /** Outside each node and container: blank lines between blocks. */
    public data object Tile : TokenOwner
}

/**
 * One run of source of a tile and what it is to its node. The tokens of a
 * tile are in source order and partition it. [bounds] is in the session's
 * [TextUnit]; [mark] is present for a [TokenClass.DELIMITER] alone.
 */
public data class Token(
    public val bounds: Bounds,
    public val tokenClass: TokenClass,
    public val mark: DelimiterMark?,
    public val owner: TokenOwner,
)

/**
 * The start of a container, in the tile that holds it: [bounds] runs from the
 * start of the container to its first content in the tile, and [headNodes] of
 * its first nodes in the tile are its title, label, term or head, not its
 * content.
 */
public data class ContainerOpener(
    public val bounds: Bounds,
    public val headNodes: Int,
)

/**
 * A node that reaches past what was read of a tile, as that read sees it: a
 * container that holds nodes of the read, or a node of the tile that the read
 * is a part of.
 *
 * [shell] is the node, with its fields and none of the nodes it holds (a
 * [Table] shell also leaves `columns` empty, queried on demand via
 * [Snapshot.tableColumns] and [Snapshot.partTableColumns]); its span is empty,
 * at zero, so no head changes when its node moves or is more,
 * and the whole of it is asked for ([Snapshot.containerBounds]). [slot] tells which of the lists of nodes that
 * [shell] holds takes what the read has of it after the nodes of its head
 * ([ContainerOpener.headNodes]): the title of a callout, the head of a table,
 * the label of a directive and the term of a definition are `0` and the
 * content after them `1`, each `: ` of a definition is one more, and a node
 * that holds one list has `0`. [closed] tells whether the fence that closes
 * the node is there, where a fence does: a fenced code block, a formula block,
 * a directive; a node that no fence closes is closed. [opener] is present in
 * the read that the node starts in.
 */
public data class NodeHead(
    public val shell: Markup,
    public val slot: Int,
    public val closed: Boolean,
    public val opener: ContainerOpener?,
)

/**
 * The lines one tile holds of a fenced code or formula block, without
 * container prefixes and fence indentation.
 */
public data class LeafPiece(
    public val bounds: Bounds,
    public val literal: String,
)

/**
 * What one tile, or a part of one, adds to the document: the nodes that reach
 * past what was read ([path], outermost first, each one in the one before it:
 * the containers of the tile, and after them each node of the tile that a
 * part of it is inside), its complete
 * [nodes] in source order, and the share the tile holds of a fenced block
 * ([piece]). The nodes are, for each container of the path that starts here,
 * the nodes of its head ([ContainerOpener.headNodes]), and then the nodes in
 * the last container of the path, or in the document when the path is empty.
 * The span of a node is a range of the UTF-8 source, as it is in a document,
 * which [Snapshot.unitAt] gives in the session's [TextUnit]; every other
 * offset is in that unit.
 */
public data class TileNodes(
    public val bounds: Bounds,
    public val path: kotlin.collections.List<NodeHead>,
    public val nodes: kotlin.collections.List<Markup>,
    public val piece: LeafPiece?,
)

/** A token of a revision: the index of its tile, and its index among that tile's tokens. */
public data class TokenPlace(
    public val tile: Int,
    public val token: Int,
)

/**
 * Zero-based starting column index and column slice for a part of a table row
 * read via [Snapshot.partTableColumns].
 */
public data class PartTableColumns(
    public val startColumn: Int,
    public val columns: kotlin.collections.List<TableColumn>,
)
