package com.nouprax.markdown.core

import kotlin.jvm.JvmInline

/**
 * A node's identifier: unique within its document across every owned
 * relation, and below 2^53. Identifiers of different documents are not
 * comparable.
 */
@JvmInline
public value class MarkupID(
    public val value: Long,
)

/**
 * A node's range of the source, in bytes of the UTF-8 source from its start:
 * [start] is the node's first byte that is no prefix of a container around
 * it, [end] the byte after its last. Scopes are computed on request from it
 * and the source.
 */
public data class Bounds(
    public val start: Long,
    public val end: Long,
)

/** How a document counts the columns of its scope queries: UTF-8 bytes or UTF-16 code units. */
public enum class TextUnit { UTF8, UTF16 }

/** Editor coordinates: a line counted from 1, and a column counted from 1 in the document's [TextUnit]. */
public data class Position(
    public val line: Int,
    public val column: Int,
)

/**
 * The editor coordinates of a node's span, computed on request by
 * [Document.scope]: [start] is the position of the range's first
 * byte, and [end] the line holding the byte just past its last byte with the
 * column count from that line's start to it, so a range that ends right after
 * a line terminator ends at `L:0`, and a zero-byte document is `1:1..1:0`.
 */
public data class Scope(
    public val start: Position,
    public val end: Position,
)

public enum class ListFlavor { BULLET, ORDERED }

/** The status a list item's task check gives it: `[ ]`, `[x]` or `[X]`, `[?]` and `[-]`. */
public enum class TaskStatus { OPEN, DONE, QUESTION, CANCELLED }

/** The punctuation after an ordered-list number: `1.` or `1)`. */
public enum class OrderedListDelimiter { PERIOD, PARENTHESIS }

public enum class Placement { EMBEDDED, STANDALONE }

/** How a [CitationReferent.Bib] item is rendered. */
public enum class BibMode { NORMAL, AUTHOR_IN_TEXT, SUPPRESS_AUTHOR }
