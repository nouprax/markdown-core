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
