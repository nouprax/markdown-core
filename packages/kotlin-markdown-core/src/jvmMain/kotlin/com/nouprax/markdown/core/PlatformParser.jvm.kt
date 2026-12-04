package com.nouprax.markdown.core

import java.nio.file.Files
import java.nio.file.Path

internal actual fun parsePlatformDocument(
    source: ByteArray,
    unit: TextUnit,
): Document {
    DesktopNativeLoader.ensureLoaded()
    return decode(JniParser.parsePayload(source), unit)
}

internal actual fun openPlatformSession(
    source: ByteArray,
    unit: Int,
): Long {
    DesktopNativeLoader.ensureLoaded()
    val handle = JniParser.openSession(source, unit)
    if (handle == 0L) throw MarkdownCoreException(ErrorCode.ALLOCATION_FAILED)
    return handle
}

internal actual fun closePlatformSession(handle: Long) {
    DesktopNativeLoader.ensureLoaded()
    JniParser.closeSession(handle)
}

internal actual fun platformSessionRevision(handle: Long): Long {
    DesktopNativeLoader.ensureLoaded()
    return JniParser.sessionRevision(handle)
}

internal actual fun editPlatformSession(
    handle: Long,
    baseRevision: Long,
    edits: ByteArray,
): EditDiff {
    DesktopNativeLoader.ensureLoaded()
    val message =
        JniParser.editSessionPayload(handle, baseRevision, edits)
            ?: throw MarkdownCoreException(ErrorCode.ALLOCATION_FAILED)
    return WireDecoder.decodeDiff(message)
}

internal actual fun platformSessionDocument(
    handle: Long,
    unit: TextUnit,
): Document {
    DesktopNativeLoader.ensureLoaded()
    return decode(JniParser.sessionDocumentPayload(handle), unit)
}

internal actual fun platformSessionText(handle: Long): String {
    DesktopNativeLoader.ensureLoaded()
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
    DesktopNativeLoader.ensureLoaded()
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
    DesktopNativeLoader.ensureLoaded()
    val message =
        JniParser.switchProfilePayload(handle, baseRevision, base, enable, disable)
            ?: throw MarkdownCoreException(ErrorCode.ALLOCATION_FAILED)
    return WireDecoder.decodeDiff(message)
}

internal actual fun holdPlatformSession(handle: Long): Long {
    DesktopNativeLoader.ensureLoaded()
    val held = JniParser.holdSession(handle)
    if (held == 0L) throw MarkdownCoreException(ErrorCode.ALLOCATION_FAILED)
    return held
}

internal actual fun releasePlatformHeld(held: Long) {
    DesktopNativeLoader.ensureLoaded()
    JniParser.releaseHeld(held)
}

internal actual fun platformHeldNumber(
    held: Long,
    what: Int,
    first: Long,
    second: Long,
): Long {
    DesktopNativeLoader.ensureLoaded()
    return JniParser.heldNumber(held, what, first, second)
}

internal actual fun platformHeldMessage(
    held: Long,
    what: Int,
    tile: Int,
    start: Long,
    end: Long,
): ByteArray {
    DesktopNativeLoader.ensureLoaded()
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
     *
     * Kotlin `internal` is public bytecode on the JVM, so @JvmSynthetic hides
     * this raw method from Java source while JNI registration still finds it.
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

private object DesktopNativeLoader {
    private val loaded: Unit = load()

    fun ensureLoaded() = loaded

    private fun load() {
        // The package bundles one library per operating system it supports.
        val platform = if (System.getProperty("os.name").lowercase().contains("mac")) "macos-arm64" else "linux-x64"
        val filename = System.mapLibraryName("markdown_core_kotlin")
        val resource = "/com/nouprax/markdown/core/native/$platform/$filename"
        val directory = Files.createTempDirectory("markdown-core-")
        val library = directory.resolve(filename)

        // deleteOnExit removes entries in reverse registration order, so the
        // directory must be registered before its child.
        directory.toFile().deleteOnExit()
        DesktopNativeLoader::class.java.getResourceAsStream(resource).use { Files.copy(it, library) }
        library.toFile().deleteOnExit()
        loadBundledLibrary(library)
    }

    @Suppress("UnsafeDynamicallyLoadedCode")
    private fun loadBundledLibrary(library: Path) {
        // loadLibrary cannot address a native library extracted from this JAR.
        System.load(library.toAbsolutePath().toString())
    }
}
