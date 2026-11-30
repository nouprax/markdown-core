@file:OptIn(kotlinx.cinterop.ExperimentalForeignApi::class)

package com.nouprax.markdown.core

import com.nouprax.markdown.core.internal.capi.markdown_core_session_close
import com.nouprax.markdown.core.internal.capi.markdown_core_session_document
import com.nouprax.markdown.core.internal.capi.markdown_core_session_edit
import com.nouprax.markdown.core.internal.capi.markdown_core_session_open
import com.nouprax.markdown.core.internal.capi.markdown_core_session_revision
import com.nouprax.markdown.core.internal.capi.markdown_core_session_text
import com.nouprax.markdown.core.internal.capi.markdown_core_wire_free
import com.nouprax.markdown.core.internal.capi.markdown_core_wire_parse
import kotlinx.cinterop.CPointer
import kotlinx.cinterop.UByteVar
import kotlinx.cinterop.addressOf
import kotlinx.cinterop.convert
import kotlinx.cinterop.get
import kotlinx.cinterop.readBytes
import kotlinx.cinterop.reinterpret
import kotlinx.cinterop.toCPointer
import kotlinx.cinterop.toLong
import kotlinx.cinterop.usePinned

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
