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
    /** The token at [token] among the tokens of this tile. */
    public data class Local(
        public val token: Int,
    ) : Partner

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

/** The fields of a container's node that are not nodes. */
public sealed interface ContainerProps {
    public data class Callout(
        public val variant: String?,
        public val collapsed: Boolean?,
    ) : ContainerProps

    public data class List(
        public val flavor: ListFlavor,
        public val start: Long?,
        public val delimiter: OrderedListDelimiter?,
        public val tight: Boolean,
    ) : ContainerProps

    public data class ListItem(
        public val status: TaskStatus?,
    ) : ContainerProps

    /**
     * [columns] are the alignments of the columns that the tile has cells
     * in: each column of the table, but in a tile that holds no whole row of
     * it. A part of one row is in the columns from [TableRow.column] on.
     */
    public data class Table(
        public val columns: kotlin.collections.List<Flow>,
    ) : ContainerProps

    /**
     * A row of a table that is in more than one tile: [head] tells the head
     * row, and [column] the column of its first cell in the tile.
     */
    public data class TableRow(
        public val head: Boolean,
        public val column: Int,
    ) : ContainerProps

    public data class CodeBlock(
        public val info: String?,
        public val language: String?,
        public val fenced: Boolean,
        public val closed: Boolean,
    ) : ContainerProps

    public data object FormulaBlock : ContainerProps

    public data class Footnote(
        public val label: String?,
    ) : ContainerProps

    public data class DirectiveBlock(
        public val name: String,
    ) : ContainerProps

    public data object DefinitionList : ContainerProps

    /** One `: ` of a definition: [bodyIndex] is its place among them. */
    public data class Definition(
        public val compact: Boolean,
        public val bodyIndex: Int,
    ) : ContainerProps

    /** A paragraph of more than one tile: the tile holds lines of it. */
    public data object Paragraph : ContainerProps

    /** A setext heading of more than one tile: the tile holds lines of it. */
    public data class Heading(
        public val level: Int,
    ) : ContainerProps
}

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
 * A container that reaches past one tile, as that tile sees it. [opener] is
 * present in the tile the container starts in.
 */
public data class ContainerHead(
    public val props: ContainerProps,
    public val anchor: String?,
    public val attributes: Attributes,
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
 * What one tile adds to the document: the containers that reach past the tile
 * ([path], outermost first, each one in the one before it), its complete
 * [nodes] in source order, and the share the tile holds of a fenced block
 * ([piece]). The nodes are, for each container of the path that starts here,
 * the nodes of its head ([ContainerOpener.headNodes]), and then the nodes in
 * the last container of the path, or in the document when the path is empty.
 * Every offset, each node's span included, is in the session's [TextUnit].
 */
public data class TileNodes(
    public val bounds: Bounds,
    public val path: kotlin.collections.List<ContainerHead>,
    public val nodes: kotlin.collections.List<Markup>,
    public val piece: LeafPiece?,
)

/** A token of a revision: the index of its tile, and its index among that tile's tokens. */
public data class TokenPlace(
    public val tile: Int,
    public val token: Int,
)
