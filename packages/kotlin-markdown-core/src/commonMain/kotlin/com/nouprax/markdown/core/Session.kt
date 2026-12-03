package com.nouprax.markdown.core

import kotlin.concurrent.Volatile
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

    /**
     * A field of a container around the tile changed (a list's `tight`, a
     * table's columns, a fence's `closed`, opener attributes or a block
     * identifier), with the tile's own source unchanged.
     */
    CONTAINER,
}

/**
 * One changed tile. [old] is `null` for an inserted tile and [new] is `null`
 * for a removed one; both are in the session's [TextUnit].
 */
public data class TileDelta(
    public val owner: Long,
    public val old: Bounds?,
    public val new: Bounds?,
    public val causes: Set<Cause>,
)

/**
 * What [Session.applyEdits] committed: the text edits and every tile that is
 * not what it was, ordered by new position, then old. A tile that is not
 * listed is unchanged except for the shift [textEdits] gives.
 */
public data class EditDiff(
    public val baseRevision: Long,
    public val newRevision: Long,
    public val textEdits: kotlin.collections.List<CommittedEdit>,
    public val tiles: kotlin.collections.List<TileDelta>,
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
        @Volatile
        private var handle: Long =
            openPlatformSessionWithProfile(
                source = source.encodeToByteArray(),
                unit = if (unit == TextUnit.UTF8) 0 else 1,
                base = profile.base.ordinal,
                enable = profile.codes(profile.enable),
                disable = profile.codes(profile.disable),
            )

        /** Current committed revision number, starting at `1`. */
        public val revision: Long
            get() = platformSessionRevision(requireOpen())

        /**
         * Atomically validates and commits [edits] (counted in [unit]) against [baseRevision],
         * returning the committed [EditDiff].
         */
        @JvmOverloads
        public fun applyEdits(
            edits: kotlin.collections.List<Edit>,
            baseRevision: Long = revision,
        ): EditDiff {
            val active = requireOpen()
            if (baseRevision < 0L) throw MarkdownCoreException(ErrorCode.STALE_REVISION)
            val encoded = WireDecoder.encodeEdits(edits)
            return editPlatformSession(active, baseRevision, encoded)
        }

        /**
         * Reads the whole document again under [profile] against [baseRevision], and
         * returns the committed [EditDiff], in which every tile goes and comes. A
         * profile that reads as the current one commits nothing.
         */
        @JvmOverloads
        public fun switchProfile(
            profile: Profile,
            baseRevision: Long = revision,
        ): EditDiff {
            val active = requireOpen()
            if (baseRevision < 0L) throw MarkdownCoreException(ErrorCode.STALE_REVISION)
            return switchPlatformSessionProfile(
                handle = active,
                baseRevision = baseRevision,
                base = profile.base.ordinal,
                enable = profile.codes(profile.enable),
                disable = profile.codes(profile.disable),
            )
        }

        /** Holds the current revision, in constant time. */
        public fun snapshot(): Snapshot = Snapshot(holdPlatformSession(requireOpen()), unit)

        /** Materializes the current revision's canonical [Document] on demand. */
        public fun document(): Document = platformSessionDocument(requireOpen(), unit)

        /** Exports the current revision's full source string on demand. */
        public fun text(): String = platformSessionText(requireOpen())

        /** Releases the underlying native session handle. Idempotent. */
        override fun close() {
            val active = handle
            if (active != 0L) {
                handle = 0L
                closePlatformSession(active)
            }
        }

        private fun requireOpen(): Long {
            val active = handle
            if (active == 0L) throw MarkdownCoreException(ErrorCode.SESSION_CLOSED)
            return active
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
 * session's [TextUnit]. A tile is a run of whole lines that the session reads
 * as one: the tiles of a revision partition its text.
 */
public class Snapshot internal constructor(
    held: Long,
    public val unit: TextUnit,
) : AutoCloseable {
    @Volatile
    private var held: Long = held

    /** The revision this snapshot is of. */
    public val revision: Long
        get() = platformHeldNumber(requireOpen(), HELD_REVISION, 0L, 0L)

    /** How many tiles the revision has. */
    public val tileCount: Int
        get() = platformHeldNumber(requireOpen(), HELD_TILE_COUNT, 0L, 0L).toInt()

    /** Materializes the revision's canonical [Document]. */
    public fun document(): Document = WireDecoder.decode(platformHeldMessage(requireOpen(), HELD_DOCUMENT, 0), unit)

    /** The revision's full source string. */
    public fun text(): String = WireDecoder.decodeText(platformHeldMessage(requireOpen(), HELD_TEXT, 0))

    /**
     * The index of the tile that holds [offset]: the last tile for the end of
     * the text, and `null` past it, inside a character, or in an empty text.
     */
    public fun tileAt(offset: Long): Int? {
        val active = requireOpen()
        if (offset < 0L || offset >= NO_INDEX) return null
        return index(platformHeldNumber(active, HELD_TILE_AT, offset, 0L))
    }

    /** The index of the tile of [owner], as a [TileDelta] names it, or `null` when the revision has none. */
    public fun tileOf(owner: Long): Int? = index(platformHeldNumber(requireOpen(), HELD_TILE_OF, owner, 0L))

    /** The tokens of tile [tile], which partition it, in source order. */
    public fun tileTokens(tile: Int): kotlin.collections.List<Token> =
        WireDecoder.decodeTokens(platformHeldMessage(requireOpen(), HELD_TILE_TOKENS, checked(tile)))

    /** What tile [tile] adds to the document. */
    public fun tileNodes(tile: Int): TileNodes =
        WireDecoder.decodeTile(platformHeldMessage(requireOpen(), HELD_TILE_NODES, checked(tile)), unit)

    /**
     * The delimiter that token [token] of tile [tile] pairs with, or `null`
     * when it pairs with none.
     */
    public fun partnerOf(
        tile: Int,
        token: Int,
    ): TokenPlace? {
        val active = requireOpen()
        val found = platformHeldNumber(active, HELD_PARTNER_OF, checked(tile).toLong(), checked(token).toLong())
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
        val active = requireOpen()
        if (depth < 0 || depth > 0xffff) return null
        val found = platformHeldNumber(active, HELD_CONTAINER_BOUNDS, checked(tile).toLong(), depth.toLong())
        return if (found == NO_PAIR) null else Bounds(found ushr 32, found and NO_INDEX)
    }

    /** Releases the held revision. Idempotent. */
    override fun close() {
        val active = held
        if (active != 0L) {
            held = 0L
            releasePlatformHeld(active)
        }
    }

    /** [index] when it can be one; a negative number is out of bounds. */
    private fun checked(index: Int): Int {
        if (index < 0) throw MarkdownCoreException(ErrorCode.OUT_OF_BOUNDS)
        return index
    }

    /** An index the C ABI returned, or `null` for its `UINT32_MAX`. */
    private fun index(found: Long): Int? = if (found == NO_INDEX || found > Int.MAX_VALUE) null else found.toInt()

    private fun requireOpen(): Long {
        val active = held
        if (active == 0L) throw MarkdownCoreException(ErrorCode.SESSION_CLOSED)
        return active
    }

    private companion object {
        /** `UINT32_MAX`: no tile. */
        const val NO_INDEX = 0xffff_ffffL

        /** `UINT64_MAX`: no partner, no container. */
        const val NO_PAIR = -1L
    }
}
