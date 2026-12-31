@file:OptIn(kotlinx.cinterop.ExperimentalForeignApi::class)

package com.nouprax.markdown.core

import com.nouprax.markdown.core.internal.capi.markdown_core_session_close
import com.nouprax.markdown.core.internal.capi.markdown_core_session_document
import com.nouprax.markdown.core.internal.capi.markdown_core_session_edit
import com.nouprax.markdown.core.internal.capi.markdown_core_session_open
import com.nouprax.markdown.core.internal.capi.markdown_core_session_open_with_profile
import com.nouprax.markdown.core.internal.capi.markdown_core_session_revision
import com.nouprax.markdown.core.internal.capi.markdown_core_session_set_profile
import com.nouprax.markdown.core.internal.capi.markdown_core_session_snapshot
import com.nouprax.markdown.core.internal.capi.markdown_core_session_text
import com.nouprax.markdown.core.internal.capi.markdown_core_snapshot_cell_column_at
import com.nouprax.markdown.core.internal.capi.markdown_core_snapshot_close
import com.nouprax.markdown.core.internal.capi.markdown_core_snapshot_container_bounds
import com.nouprax.markdown.core.internal.capi.markdown_core_snapshot_document
import com.nouprax.markdown.core.internal.capi.markdown_core_snapshot_part_table_columns
import com.nouprax.markdown.core.internal.capi.markdown_core_snapshot_partner_of
import com.nouprax.markdown.core.internal.capi.markdown_core_snapshot_revision
import com.nouprax.markdown.core.internal.capi.markdown_core_snapshot_table_columns
import com.nouprax.markdown.core.internal.capi.markdown_core_snapshot_text
import com.nouprax.markdown.core.internal.capi.markdown_core_snapshot_tile_at
import com.nouprax.markdown.core.internal.capi.markdown_core_snapshot_tile_count
import com.nouprax.markdown.core.internal.capi.markdown_core_snapshot_tile_nodes
import com.nouprax.markdown.core.internal.capi.markdown_core_snapshot_tile_nodes_in
import com.nouprax.markdown.core.internal.capi.markdown_core_snapshot_tile_of
import com.nouprax.markdown.core.internal.capi.markdown_core_snapshot_tile_tokens
import com.nouprax.markdown.core.internal.capi.markdown_core_snapshot_tile_tokens_in
import com.nouprax.markdown.core.internal.capi.markdown_core_snapshot_unit_at
import com.nouprax.markdown.core.internal.capi.markdown_core_wire_free
import com.nouprax.markdown.core.internal.capi.markdown_core_wire_parse
import kotlinx.cinterop.COpaquePointerVar
import kotlinx.cinterop.CPointer
import kotlinx.cinterop.UByteVar
import kotlinx.cinterop.UShortVar
import kotlinx.cinterop.addressOf
import kotlinx.cinterop.alloc
import kotlinx.cinterop.convert
import kotlinx.cinterop.get
import kotlinx.cinterop.memScoped
import kotlinx.cinterop.ptr
import kotlinx.cinterop.readBytes
import kotlinx.cinterop.reinterpret
import kotlinx.cinterop.toCPointer
import kotlinx.cinterop.toLong
import kotlinx.cinterop.usePinned
import kotlinx.cinterop.value

/** The byte offset of the MCB4 message length (docs/architecture/wire-format.md). */
private const val LENGTH_OFFSET = 4

/**
 * Parses through the core's MCB4 encoder and copies its one message into the
 * Kotlin heap; the shared [WireDecoder] builds the tree, as on the JVM. A
 * message the engine could not allocate, or one longer than a byte array can
 * hold, is [ErrorCode.ALLOCATION_FAILED].
 */
internal actual fun parsePlatformDocument(
    source: ByteArray,
    unit: TextUnit,
): Document = WireDecoder.decode(copy(source.withAddress { markdown_core_wire_parse(it, source.size.convert()) }), unit)

internal actual fun openPlatformSession(
    source: ByteArray,
    unit: Int,
): Long {
    val ptr =
        source.withAddress {
            markdown_core_session_open(it, source.size.convert(), unit.toUByte())
        } ?: throw MarkdownCoreException(ErrorCode.ALLOCATION_FAILED)
    return ptr.toLong()
}

internal actual fun closePlatformSession(handle: Long) {
    markdown_core_session_close(handle.toCPointer<UByteVar>()?.reinterpret())
}

internal actual fun platformSessionRevision(handle: Long): Long =
    markdown_core_session_revision(handle.toCPointer<UByteVar>()?.reinterpret()).toLong()

internal actual fun editPlatformSession(
    handle: Long,
    baseRevision: Long,
    edits: ByteArray,
): EditDiff {
    val raw =
        edits.withAddress {
            markdown_core_session_edit(
                handle.toCPointer<UByteVar>()?.reinterpret(),
                baseRevision.toULong(),
                it,
                edits.size.convert(),
            )
        }
    return WireDecoder.decodeDiff(copy(raw))
}

internal actual fun platformSessionDocument(
    handle: Long,
    unit: TextUnit,
): Document =
    WireDecoder.decode(copy(markdown_core_session_document(handle.toCPointer<UByteVar>()?.reinterpret())), unit)

internal actual fun platformSessionText(handle: Long): String =
    WireDecoder.decodeText(copy(markdown_core_session_text(handle.toCPointer<UByteVar>()?.reinterpret())))

internal actual fun openPlatformSessionWithProfile(
    source: ByteArray,
    unit: Int,
    base: Int,
    enable: ShortArray,
    disable: ShortArray,
): Long =
    memScoped {
        val out = alloc<COpaquePointerVar>()
        val refusal =
            source.withAddress { bytes ->
                enable.withAddress { added ->
                    disable.withAddress { removed ->
                        markdown_core_session_open_with_profile(
                            bytes,
                            source.size.convert(),
                            unit.toUByte(),
                            base.toUByte(),
                            added,
                            enable.size.convert(),
                            removed,
                            disable.size.convert(),
                            out.ptr.reinterpret(),
                        )
                    }
                }
            }
        // A refused profile is a failure message, whose decoding throws.
        if (refusal != null) WireDecoder.decodeText(copy(refusal))
        out.value?.toLong() ?: throw MarkdownCoreException(ErrorCode.ALLOCATION_FAILED)
    }

internal actual fun switchPlatformSessionProfile(
    handle: Long,
    baseRevision: Long,
    base: Int,
    enable: ShortArray,
    disable: ShortArray,
): EditDiff {
    val raw =
        enable.withAddress { added ->
            disable.withAddress { removed ->
                markdown_core_session_set_profile(
                    handle.toCPointer<UByteVar>()?.reinterpret(),
                    baseRevision.toULong(),
                    base.toUByte(),
                    added,
                    enable.size.convert(),
                    removed,
                    disable.size.convert(),
                )
            }
        }
    return WireDecoder.decodeDiff(copy(raw))
}

internal actual fun holdPlatformSession(handle: Long): Long =
    markdown_core_session_snapshot(handle.toCPointer<UByteVar>()?.reinterpret())?.toLong()
        ?: throw MarkdownCoreException(ErrorCode.ALLOCATION_FAILED)

internal actual fun releasePlatformHeld(held: Long) {
    markdown_core_snapshot_close(held.toCPointer<UByteVar>()?.reinterpret())
}

internal actual fun platformHeldNumber(
    held: Long,
    what: Int,
    first: Long,
    second: Long,
): Long =
    when (what) {
        HELD_REVISION -> {
            markdown_core_snapshot_revision(held.toCPointer<UByteVar>()?.reinterpret()).toLong()
        }

        HELD_TILE_COUNT -> {
            markdown_core_snapshot_tile_count(held.toCPointer<UByteVar>()?.reinterpret()).toLong()
        }

        HELD_TILE_AT -> {
            markdown_core_snapshot_tile_at(held.toCPointer<UByteVar>()?.reinterpret(), first.toUInt()).toLong()
        }

        HELD_TILE_OF -> {
            markdown_core_snapshot_tile_of(held.toCPointer<UByteVar>()?.reinterpret(), first.toULong()).toLong()
        }

        HELD_PARTNER_OF -> {
            markdown_core_snapshot_partner_of(
                held.toCPointer<UByteVar>()?.reinterpret(),
                first.toUInt(),
                second.toUInt(),
            ).toLong()
        }

        HELD_CONTAINER_BOUNDS -> {
            markdown_core_snapshot_container_bounds(
                held.toCPointer<UByteVar>()?.reinterpret(),
                first.toUInt(),
                second.toUShort(),
            ).toLong()
        }

        HELD_UNIT_AT -> {
            markdown_core_snapshot_unit_at(held.toCPointer<UByteVar>()?.reinterpret(), first.toUInt()).toLong()
        }

        else -> {
            markdown_core_snapshot_cell_column_at(
                held.toCPointer<UByteVar>()?.reinterpret(),
                first.toUInt(),
                second.toUInt(),
            ).toLong()
        }
    }

internal actual fun platformHeldMessage(
    held: Long,
    what: Int,
    tile: Int,
    start: Long,
    end: Long,
): ByteArray =
    copy(
        when (what) {
            HELD_DOCUMENT -> {
                markdown_core_snapshot_document(held.toCPointer<UByteVar>()?.reinterpret())
            }

            HELD_TEXT -> {
                markdown_core_snapshot_text(held.toCPointer<UByteVar>()?.reinterpret())
            }

            HELD_TILE_TOKENS -> {
                markdown_core_snapshot_tile_tokens(
                    held.toCPointer<UByteVar>()?.reinterpret(),
                    tile.toUInt(),
                )
            }

            HELD_TILE_NODES -> {
                markdown_core_snapshot_tile_nodes(held.toCPointer<UByteVar>()?.reinterpret(), tile.toUInt())
            }

            HELD_TILE_TOKENS_IN -> {
                markdown_core_snapshot_tile_tokens_in(
                    held.toCPointer<UByteVar>()?.reinterpret(),
                    tile.toUInt(),
                    start.toUInt(),
                    end.toUInt(),
                )
            }

            HELD_TILE_NODES_IN -> {
                markdown_core_snapshot_tile_nodes_in(
                    held.toCPointer<UByteVar>()?.reinterpret(),
                    tile.toUInt(),
                    start.toUInt(),
                    end.toUInt(),
                )
            }

            HELD_TABLE_COLUMNS -> {
                markdown_core_snapshot_table_columns(
                    held.toCPointer<UByteVar>()?.reinterpret(),
                    tile.toUInt(),
                )
            }

            else -> {
                markdown_core_snapshot_part_table_columns(
                    held.toCPointer<UByteVar>()?.reinterpret(),
                    tile.toUInt(),
                    start.toUInt(),
                    end.toUInt(),
                )
            }
        },
    )

/**
 * Runs [block] with the address of this array's codes, pinned for the call;
 * an empty array has none and passes null.
 */
private inline fun <R> ShortArray.withAddress(block: (CPointer<UShortVar>?) -> R): R =
    if (isEmpty()) block(null) else usePinned { block(it.addressOf(0).reinterpret()) }

/**
 * Runs [block] with the address of this array's bytes, pinned for the call;
 * an empty array has none and passes null.
 */
private inline fun <R> ByteArray.withAddress(block: (CPointer<UByteVar>?) -> R): R =
    if (isEmpty()) block(null) else usePinned { block(it.addressOf(0).reinterpret()) }

/**
 * Copies the engine's [message] into the Kotlin heap and releases it. A null
 * message, or one longer than a byte array can hold, is
 * [ErrorCode.ALLOCATION_FAILED].
 */
private fun copy(message: CPointer<UByteVar>?): ByteArray {
    if (message == null) throw MarkdownCoreException(ErrorCode.ALLOCATION_FAILED)
    try {
        var length = 0L
        for (index in 0 until Int.SIZE_BYTES) {
            length = length or (message[LENGTH_OFFSET + index].toLong() shl (index * 8))
        }
        if (length > Int.MAX_VALUE) throw MarkdownCoreException(ErrorCode.ALLOCATION_FAILED)
        return message.readBytes(length.toInt())
    } finally {
        markdown_core_wire_free(message)
    }
}
