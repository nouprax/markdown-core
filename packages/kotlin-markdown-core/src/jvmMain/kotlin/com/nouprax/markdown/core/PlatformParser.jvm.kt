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
