package com.nouprax.markdown.core

import kotlin.jvm.JvmOverloads
import kotlin.jvm.JvmStatic

/** One text replacement over `[start, end)` counted in a [Session]'s [TextUnit]. */
public data class Edit(
    public val start: Long,
    public val end: Long,
    public val text: String,
) {
    public companion object {
        /** Creates a replacement over `[start, end)`. */
        @JvmStatic
        public fun replace(
            start: Long,
            end: Long,
            text: String,
        ): Edit = Edit(start = start, end = end, text = text)

        /** Creates a point insertion at [offset]. */
        @JvmStatic
        public fun insert(
            offset: Long,
            text: String,
        ): Edit = Edit(start = offset, end = offset, text = text)

        /** Creates a deletion over `[start, end)`. */
        @JvmStatic
        public fun delete(
            start: Long,
            end: Long,
        ): Edit = Edit(start = start, end = end, text = "")
    }
}

/**
 * A committed edit: the range it replaced in the text before the batch and
 * the range it gave in the text after it, both in the session's [TextUnit].
 */
public data class CommittedEdit(
    public val oldRange: Bounds,
    public val newRange: Bounds,
)

/** Why a tile is listed in an [EditDiff]. */
public enum class Cause {
    /** Source inside the tile changed. */
    TEXT,

    /**
     * What the tile contributes (its nodes, its share of a split leaf, its
     * container openers or its tokens) changed.
     */
    STRUCTURE,

    /**
     * A definition one of the tile's hosts looks up appeared, went or
     * resolves to another target.
     */
    REFERENCE,
}

/** Which shell field of an enclosing container changed in a [ContainerDelta]. */
public enum class ShellField {
    /** The container's anchor changed. */
    ANCHOR,

    /** The container's attributes changed. */
    ATTRIBUTES,

    /** A callout's variant or fold state changed. */
    CALLOUT,

    /** A fenced code block's info or language changed. */
    CODE_INFO,

    /** Whether a fenced container is closed by a closing fence changed. */
    CLOSED,

    /** Whether a list is tight or loose changed. */
    TIGHT,

    /** A table's column count or alignments changed. */
    COLUMNS,

    /** A heading's level changed. */
    LEVEL,
}

/** One enclosing container shell whose properties changed in an [EditDiff]. */
public data class ContainerDelta(
    public val openerOwner: Long,
    public val bounds: Bounds,
    public val depth: Int,
    public val alteredFields: Set<ShellField>,
)

/**
 * One changed tile. [before] is `null` for an inserted tile and [after] is
 * `null` for a removed one. [touchedParts] lists the disjoint parts of [after]
 * that do not read as they did: [Snapshot.tileNodesIn] and
 * [Snapshot.tileTokensIn] read them alone, and what the tile holds outside them
 * reads as it did, but for where it is. All are in the session's [TextUnit].
 */
public data class TileDelta(
    public val owner: Long,
    public val before: Bounds?,
    public val after: Bounds?,
    public val touchedParts: kotlin.collections.List<Bounds>,
    public val causes: Set<Cause>,
)

/**
 * What [Session.applyEdits] committed: the text edits, every tile that is
 * not what it was (ordered by new position, then old), and every enclosing
 * container whose shell fields changed. A tile that is not listed is unchanged
 * except for the shift [textEdits] gives.
 */
public data class EditDiff(
    public val baseRevision: Long,
    public val newRevision: Long,
    public val textEdits: kotlin.collections.List<CommittedEdit>,
    public val tiles: kotlin.collections.List<TileDelta>,
    public val containers: kotlin.collections.List<ContainerDelta>,
)

/**
 * Versioned incremental Markdown editing session.
 *
 * [applyEdits] updates affected syntax regions incrementally without decoding a
 * full [Document] on every edit; [document] materializes an immutable [Document]
 * on demand, and [text] exports the current source string on demand.
 */
public class Session
    @JvmOverloads
    public constructor(
        source: String = "",
        public val unit: TextUnit = TextUnit.UTF16,
        profile: Profile = Profile.core,
    ) : AutoCloseable {
        private val handle =
            Handle(
                openPlatformSessionWithProfile(
                    source = source.encodeToByteArray(),
                    unit = if (unit == TextUnit.UTF8) 0 else 1,
                    base = profile.base.ordinal,
                    enable = profile.codes(profile.enable),
                    disable = profile.codes(profile.disable),
                ),
                ::closePlatformSession,
            )

        /** Current committed revision number, starting at `1`. */
        public val revision: Long
            get() = handle.use { platformSessionRevision(it) }

        /**
         * Atomically validates and commits [edits] (counted in [unit]) against [baseRevision],
         * returning the committed [EditDiff].
         */
        @JvmOverloads
        public fun applyEdits(
            edits: kotlin.collections.List<Edit>,
            baseRevision: Long = revision,
        ): EditDiff {
            if (baseRevision < 0L) throw MarkdownCoreException(ErrorCode.STALE_REVISION)
            val encoded = WireDecoder.encodeEdits(edits)
            return handle.use { editPlatformSession(it, baseRevision, encoded) }
        }

        /**
         * Reads the whole document again under [profile] against [baseRevision], and
         * returns the committed [EditDiff], in which every tile goes and comes. A
         * profile that reads as the current one commits nothing.
         */
        @JvmOverloads
        public fun setProfile(
            profile: Profile,
            baseRevision: Long = revision,
        ): EditDiff {
            if (baseRevision < 0L) throw MarkdownCoreException(ErrorCode.STALE_REVISION)
            return handle.use {
                switchPlatformSessionProfile(
                    handle = it,
                    baseRevision = baseRevision,
                    base = profile.base.ordinal,
                    enable = profile.codes(profile.enable),
                    disable = profile.codes(profile.disable),
                )
            }
        }

        /** Holds the current revision, in constant time. */
        public fun snapshot(): Snapshot = Snapshot(handle.use { holdPlatformSession(it) }, unit)

        /** Materializes the current revision's canonical [Document] on demand. */
        public fun document(): Document = handle.use { platformSessionDocument(it, unit) }

        /** Exports the current revision's full source string on demand. */
        public fun text(): String = handle.use { platformSessionText(it) }

        /**
         * Releases the underlying native session handle, once no call is in
         * it. Idempotent, and safe beside a call from another thread.
         */
        override fun close() {
            handle.close()
        }

        public companion object {
            /** Opens a new incremental editing session over [source]. */
            @JvmStatic
            @JvmOverloads
            public fun open(
                source: String = "",
                unit: TextUnit = TextUnit.UTF16,
                profile: Profile = Profile.core,
            ): Session = Session(source = source, unit = unit, profile = profile)
        }
    }

/**
 * One revision of a [Session], held. It stays as it is while the session is
 * edited and after the session is closed, and is read from any thread without
 * a lock on the session. Every offset it takes and returns is in the
 * session's [TextUnit], but for the span of a node, which is a range of the
 * UTF-8 source wherever the node is from ([unitAt] gives it in the unit). A
 * tile is a run of whole lines that the session reads as one: the tiles of a
 * revision partition its text.
 */
public class Snapshot internal constructor(
    held: Long,
    public val unit: TextUnit,
) : AutoCloseable {
    private val held = Handle(held, ::releasePlatformHeld)

    /** The revision this snapshot is of. */
    public val revision: Long
        get() = number(HELD_REVISION, 0L, 0L)

    /** How many tiles the revision has. */
    public val tileCount: Int
        get() = number(HELD_TILE_COUNT, 0L, 0L).toInt()

    /** Materializes the revision's canonical [Document]. */
    public fun document(): Document = WireDecoder.decode(message(HELD_DOCUMENT, 0, null), unit)

    /** The revision's full source string. */
    public fun text(): String = WireDecoder.decodeText(message(HELD_TEXT, 0, null))

    /**
     * The index of the tile that holds [offset]: the last tile for the end of
     * the text, and `null` past it, inside a character, or in an empty text.
     */
    public fun tileAt(offset: Long): Int? {
        if (offset < 0L || offset >= NO_INDEX) return null.also { number(HELD_REVISION, 0L, 0L) }
        return index(number(HELD_TILE_AT, offset, 0L))
    }

    /**
     * The offset in the session's [TextUnit] of the byte at [offset] of the
     * UTF-8 source, which is what the span of a node counts: the end of the
     * text for its length in bytes, and `null` past it or inside a character.
     * The span of a node of [document] or of [tileNodes] is where the node is
     * in the unit from `unitAt(span.start)` to `unitAt(span.end)`.
     */
    public fun unitAt(offset: Long): Long? {
        if (offset < 0L || offset >= NO_INDEX) return null.also { number(HELD_REVISION, 0L, 0L) }
        return number(HELD_UNIT_AT, offset, 0L).takeIf { it != NO_INDEX }
    }

    /** The index of the tile of [owner], as a [TileDelta] names it, or `null` when the revision has none. */
    public fun tileOf(owner: Long): Int? = index(number(HELD_TILE_OF, owner, 0L))

    /** The tokens of tile [tile], which partition it, in source order. */
    public fun tileTokens(tile: Int): kotlin.collections.List<Token> =
        WireDecoder.decodeTokens(message(HELD_TILE_TOKENS, checked(tile), null))

    /** What tile [tile] adds to the document. */
    public fun tileNodes(tile: Int): TileNodes =
        WireDecoder.decodeTile(message(HELD_TILE_NODES, checked(tile), null), unit)

    /**
     * The tokens of the part of tile [tile] that [tileNodesIn] reads for
     * [bounds], which partition that part, in source order. A partner that
     * is a token is an index among these.
     */
    public fun tileTokensIn(
        tile: Int,
        bounds: Bounds,
    ): kotlin.collections.List<Token> = WireDecoder.decodeTokens(message(HELD_TILE_TOKENS_IN, checked(tile), bounds))

    /**
     * What a part of tile [tile] adds to the document: the least part that
     * is read alone and holds [bounds], which are in the tile. Its bounds
     * tell which part that is, and its path what is around it: the
     * containers of the tile, and each node of the tile that the part is
     * inside. Cost follows the part, not the tile.
     */
    public fun tileNodesIn(
        tile: Int,
        bounds: Bounds,
    ): TileNodes = WireDecoder.decodeTile(message(HELD_TILE_NODES_IN, checked(tile), bounds), unit)

    /**
     * The delimiter that token [token] of tile [tile] pairs with, or `null`
     * when it pairs with none.
     */
    public fun partnerOf(
        tile: Int,
        token: Int,
    ): TokenPlace? {
        val found = number(HELD_PARTNER_OF, checked(tile).toLong(), checked(token).toLong())
        return if (found == NO_PAIR) null else TokenPlace((found ushr 32).toInt(), (found and NO_INDEX).toInt())
    }

    /**
     * The whole of the container at index [depth] of the path of tile [tile],
     * or `null` when there is none.
     */
    public fun containerBounds(
        tile: Int,
        depth: Int,
    ): Bounds? {
        if (depth < 0 || depth > 0xffff) return null.also { number(HELD_REVISION, 0L, 0L) }
        val found = number(HELD_CONTAINER_BOUNDS, checked(tile).toLong(), depth.toLong())
        return if (found == NO_PAIR) null else Bounds(found ushr 32, found and NO_INDEX)
    }

    /**
     * Zero-based table column index of the cell containing [offset] inside
     * [tile], or `null` when [offset] is not inside a table cell of [tile].
     */
    public fun cellColumnAt(
        tile: Int,
        offset: Long,
    ): Int? {
        if (tile < 0 || offset < 0L || offset >= NO_INDEX) return null.also { number(HELD_REVISION, 0L, 0L) }
        return index(number(HELD_CELL_COLUMN_AT, tile.toLong(), offset))
    }

    /**
     * Full column alignment list of the enclosing table when [tile] belongs to
     * a table, or `null` when [tile] is not in a table.
     */
    public fun tableColumns(tile: Int): kotlin.collections.List<TableColumn>? =
        WireDecoder.decodeTableColumns(message(HELD_TABLE_COLUMNS, checked(tile), null))?.columns

    /**
     * Starting zero-based column index and column alignment slice for the part
     * of [tile] read around [bounds], or `null` when not in a table.
     */
    public fun partTableColumns(
        tile: Int,
        bounds: Bounds,
    ): PartTableColumns? = WireDecoder.decodeTableColumns(message(HELD_PART_TABLE_COLUMNS, checked(tile), bounds))

    /**
     * Releases the held revision, once no read is in it. Idempotent, and
     * safe beside a read from another thread, which is answered or refused.
     */
    override fun close() {
        held.close()
    }

    /** [index] when it can be one; a negative number is out of bounds. */
    private fun checked(index: Int): Int {
        if (index < 0) throw MarkdownCoreException(ErrorCode.OUT_OF_BOUNDS)
        return index
    }

    /** An index the C ABI returned, or `null` for its `UINT32_MAX`. */
    private fun index(found: Long): Int? = if (found == NO_INDEX || found > Int.MAX_VALUE) null else found.toInt()

    /** A number the held revision answers [what] with. */
    private fun number(
        what: Int,
        one: Long,
        other: Long,
    ): Long = held.use { platformHeldNumber(it, what, one, other) }

    /**
     * A message the held revision answers [what] with, of [part] where it
     * asks for one: offsets that are none are out of bounds.
     */
    private fun message(
        what: Int,
        one: Int,
        part: Bounds?,
    ): ByteArray {
        val (start, end) = part?.let { it.start to it.end } ?: (0L to 0L)
        if (start !in 0L..<NO_INDEX || end !in 0L..<NO_INDEX) {
            // A closed revision is told first.
            number(HELD_REVISION, 0L, 0L)
            throw MarkdownCoreException(ErrorCode.OUT_OF_BOUNDS)
        }
        return held.use { platformHeldMessage(it, what, one, start, end) }
    }

    private companion object {
        /** `UINT32_MAX`: no tile. */
        const val NO_INDEX = 0xffff_ffffL

        /** `UINT64_MAX`: no partner, no container. */
        const val NO_PAIR = -1L
    }
}
