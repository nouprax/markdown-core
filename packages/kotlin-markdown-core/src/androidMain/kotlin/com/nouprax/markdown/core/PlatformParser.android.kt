package com.nouprax.markdown.core

internal actual fun parsePlatformDocument(
    source: ByteArray,
    unit: TextUnit,
): Document {
    AndroidNativeLoader.ensureLoaded()
    return decode(JniParser.parsePayload(source), unit)
}

internal actual fun openPlatformSession(
    source: ByteArray,
    unit: Int,
): Long {
    AndroidNativeLoader.ensureLoaded()
    val handle = JniParser.openSession(source, unit)
    if (handle == 0L) throw MarkdownCoreException(ErrorCode.ALLOCATION_FAILED)
    return handle
}

internal actual fun closePlatformSession(handle: Long) {
    AndroidNativeLoader.ensureLoaded()
    JniParser.closeSession(handle)
}

internal actual fun platformSessionRevision(handle: Long): Long {
    AndroidNativeLoader.ensureLoaded()
    return JniParser.sessionRevision(handle)
}

internal actual fun editPlatformSession(
    handle: Long,
    baseRevision: Long,
    edits: ByteArray,
): EditDiff {
    AndroidNativeLoader.ensureLoaded()
    val message =
        JniParser.editSessionPayload(handle, baseRevision, edits)
            ?: throw MarkdownCoreException(ErrorCode.ALLOCATION_FAILED)
    return WireDecoder.decodeDiff(message)
}

internal actual fun platformSessionDocument(
    handle: Long,
    unit: TextUnit,
): Document {
    AndroidNativeLoader.ensureLoaded()
    return decode(JniParser.sessionDocumentPayload(handle), unit)
}

internal actual fun platformSessionText(handle: Long): String {
    AndroidNativeLoader.ensureLoaded()
    val message = JniParser.sessionTextPayload(handle) ?: throw MarkdownCoreException(ErrorCode.ALLOCATION_FAILED)
    return WireDecoder.decodeText(message)
}

internal actual fun openPlatformSessionWithProfile(
    source: ByteArray,
    unit: Int,
    base: Int,
    enable: ShortArray,
    disable: ShortArray,
): Long {
    AndroidNativeLoader.ensureLoaded()
    val handle = LongArray(1)
    val refusal = JniParser.openSessionWithProfile(source, unit, base, enable, disable, handle)
    // A refused profile is a failure message, whose decoding throws.
    if (refusal != null) WireDecoder.decodeText(refusal)
    if (handle[0] == 0L) throw MarkdownCoreException(ErrorCode.ALLOCATION_FAILED)
    return handle[0]
}

internal actual fun switchPlatformSessionProfile(
    handle: Long,
    baseRevision: Long,
    base: Int,
    enable: ShortArray,
    disable: ShortArray,
): EditDiff {
    AndroidNativeLoader.ensureLoaded()
    val message =
        JniParser.switchProfilePayload(handle, baseRevision, base, enable, disable)
            ?: throw MarkdownCoreException(ErrorCode.ALLOCATION_FAILED)
    return WireDecoder.decodeDiff(message)
}

internal actual fun holdPlatformSession(handle: Long): Long {
    AndroidNativeLoader.ensureLoaded()
    val held = JniParser.holdSession(handle)
    if (held == 0L) throw MarkdownCoreException(ErrorCode.ALLOCATION_FAILED)
    return held
}

internal actual fun releasePlatformHeld(held: Long) {
    AndroidNativeLoader.ensureLoaded()
    JniParser.releaseHeld(held)
}

internal actual fun platformHeldNumber(
    held: Long,
    what: Int,
    first: Long,
    second: Long,
): Long {
    AndroidNativeLoader.ensureLoaded()
    return JniParser.heldNumber(held, what, first, second)
}

internal actual fun platformHeldMessage(
    held: Long,
    what: Int,
    tile: Int,
    start: Long,
    end: Long,
): ByteArray {
    AndroidNativeLoader.ensureLoaded()
    return JniParser.heldPayload(held, what, tile, start, end)
        ?: throw MarkdownCoreException(ErrorCode.ALLOCATION_FAILED)
}

/** The document of [message], whose absence is [ErrorCode.ALLOCATION_FAILED]. */
private fun decode(
    message: ByteArray?,
    unit: TextUnit,
): Document = WireDecoder.decode(message ?: throw MarkdownCoreException(ErrorCode.ALLOCATION_FAILED), unit)

private object JniParser {
    /**
     * The MCB4 message for [source], or null when the engine could not
     * allocate it or it exceeds a byte array's capacity.
     */
    @JvmSynthetic
    external fun parsePayload(source: ByteArray): ByteArray?

    @JvmSynthetic
    external fun openSession(
        source: ByteArray,
        unit: Int,
    ): Long

    @JvmSynthetic
    external fun closeSession(handle: Long)

    @JvmSynthetic
    external fun sessionRevision(handle: Long): Long

    @JvmSynthetic
    external fun editSessionPayload(
        handle: Long,
        baseRevision: Long,
        edits: ByteArray,
    ): ByteArray?

    @JvmSynthetic
    external fun sessionDocumentPayload(handle: Long): ByteArray?

    @JvmSynthetic
    external fun sessionTextPayload(handle: Long): ByteArray?

    /**
     * Writes the session to [outHandle] and returns null, or returns the
     * failure message of a refused profile.
     */
    @JvmSynthetic
    external fun openSessionWithProfile(
        source: ByteArray,
        unit: Int,
        base: Int,
        enable: ShortArray,
        disable: ShortArray,
        outHandle: LongArray,
    ): ByteArray?

    @JvmSynthetic
    external fun switchProfilePayload(
        handle: Long,
        baseRevision: Long,
        base: Int,
        enable: ShortArray,
        disable: ShortArray,
    ): ByteArray?

    @JvmSynthetic
    external fun holdSession(handle: Long): Long

    @JvmSynthetic
    external fun releaseHeld(held: Long)

    @JvmSynthetic
    external fun heldNumber(
        held: Long,
        what: Int,
        first: Long,
        second: Long,
    ): Long

    @JvmSynthetic
    external fun heldPayload(
        held: Long,
        what: Int,
        tile: Int,
        start: Long,
        end: Long,
    ): ByteArray?
}

private object AndroidNativeLoader {
    private val loaded: Unit =
        if (System.getProperty("java.vm.name").contains("Dalvik", ignoreCase = true)) {
            System.loadLibrary("markdown_core_kotlin")
        } else {
            System.load(System.getProperty("markdown.core.hostNativeLibrary"))
        }

    fun ensureLoaded() = loaded
}
