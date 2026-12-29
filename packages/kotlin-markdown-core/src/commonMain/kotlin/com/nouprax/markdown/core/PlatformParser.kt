package com.nouprax.markdown.core

internal expect fun parsePlatformDocument(
    source: ByteArray,
    unit: TextUnit,
): Document

internal expect fun openPlatformSession(
    source: ByteArray,
    unit: Int,
): Long

internal expect fun closePlatformSession(handle: Long)

internal expect fun platformSessionRevision(handle: Long): Long

internal expect fun editPlatformSession(
    handle: Long,
    baseRevision: Long,
    edits: ByteArray,
): EditDiff

internal expect fun platformSessionDocument(
    handle: Long,
    unit: TextUnit,
): Document

internal expect fun platformSessionText(handle: Long): String

/**
 * Opens a session that reads the profile of [base] (`0` Markdown Core, `1`
 * CommonMark) with the feature codes of [enable] added and those of [disable]
 * removed. A refused profile throws [ErrorCode.INVALID_PROFILE].
 */
internal expect fun openPlatformSessionWithProfile(
    source: ByteArray,
    unit: Int,
    base: Int,
    enable: ShortArray,
    disable: ShortArray,
): Long

internal expect fun switchPlatformSessionProfile(
    handle: Long,
    baseRevision: Long,
    base: Int,
    enable: ShortArray,
    disable: ShortArray,
): EditDiff

/** Holds the current revision of the session at [handle]; released with [releasePlatformHeld]. */
internal expect fun holdPlatformSession(handle: Long): Long

internal expect fun releasePlatformHeld(held: Long)

/**
 * One number of the revision at [held]. [what] is one of the `HELD_*`
 * numbers: the revision, the tile count, the tile at offset [first], the tile
 * of owner [first], the partner of token [second] of tile [first], the
 * bounds of the container at depth [second] of tile [first], or the offset
 * in the unit of byte [first]. An index and an offset are a `u32` and a pair
 * a `u64`, each as the C ABI returns it.
 */
internal expect fun platformHeldNumber(
    held: Long,
    what: Int,
    first: Long,
    second: Long,
): Long

/**
 * One MCB4 message of the revision at [held]. [what] is one of the
 * `HELD_*` messages: the document, the text, the tokens of tile [tile] or the
 * nodes of tile [tile], or those of the part of it that is read for the
 * offsets [start] to [end].
 */
internal expect fun platformHeldMessage(
    held: Long,
    what: Int,
    tile: Int,
    start: Long,
    end: Long,
): ByteArray

internal const val HELD_REVISION: Int = 0
internal const val HELD_TILE_COUNT: Int = 1
internal const val HELD_TILE_AT: Int = 2
internal const val HELD_TILE_OF: Int = 3
internal const val HELD_PARTNER_OF: Int = 4
internal const val HELD_CONTAINER_BOUNDS: Int = 5
internal const val HELD_UNIT_AT: Int = 6
internal const val HELD_CELL_COLUMN_AT: Int = 7

internal const val HELD_DOCUMENT: Int = 0
internal const val HELD_TEXT: Int = 1
internal const val HELD_TILE_TOKENS: Int = 2
internal const val HELD_TILE_NODES: Int = 3
internal const val HELD_TILE_TOKENS_IN: Int = 4
internal const val HELD_TILE_NODES_IN: Int = 5
internal const val HELD_TABLE_COLUMNS: Int = 6
internal const val HELD_PART_TABLE_COLUMNS: Int = 7
