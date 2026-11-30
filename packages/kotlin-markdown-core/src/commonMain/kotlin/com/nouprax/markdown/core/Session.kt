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

/** A committed edit mapped into UTF-8 byte [Bounds] before and after the batch. */
public data class CommittedEdit(
    public val oldRange: Bounds,
    public val newRange: Bounds,
)

/** Old and new UTF-8 byte spans of a top-level block modified in place. */
public data class ReplacedBounds(
    public val oldSpan: Bounds,
    public val newSpan: Bounds,
)

/** Summary of text and top-level block changes committed by [Session.applyEdits]. */
public data class EditDiff(
    public val baseRevision: Long,
    public val newRevision: Long,
    public val textEdits: kotlin.collections.List<CommittedEdit>,
    public val removed: kotlin.collections.List<Bounds>,
    public val inserted: kotlin.collections.List<Bounds>,
    public val replaced: kotlin.collections.List<ReplacedBounds>,
    public val semantic: kotlin.collections.List<Bounds>,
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
    ) : AutoCloseable {
        @Volatile
        private var handle: Long =
            openPlatformSession(
                source = source.encodeToByteArray(),
                unit = if (unit == TextUnit.UTF8) 0 else 1,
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
            ): Session = Session(source = source, unit = unit)
        }
    }
