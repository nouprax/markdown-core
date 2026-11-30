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
