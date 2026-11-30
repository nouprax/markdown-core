package com.nouprax.markdown.core

/** Why a call of the library failed. */
public enum class ErrorCode {
    /** The engine could not allocate, or the input exceeds a capacity: the 1 GiB source limit or an array's. */
    ALLOCATION_FAILED,

    /** The source is too short for the node, an edit offset is outside the document or splits a scalar, or a position's line or column is below 1. */
    OUT_OF_BOUNDS,

    /** A value was read as another kind: the engine's code, shared by every binding; typed nodes never reach it. */
    KIND_MISMATCH,

    /** `baseRevision` passed to [Session.applyEdits] does not match the session's current committed revision. */
    STALE_REVISION,

    /** Edits in a single [Session.applyEdits] batch overlap or violate boundary ordering. */
    INVALID_EDIT,

    /** An operation was called on a [Session] after [Session.close]. */
    SESSION_CLOSED,
}

/**
 * The library's one error: a call that cannot answer without crashing or
 * reading memory it does not own fails with this and its [code], and nothing
 * else.
 */
public class MarkdownCoreException(
    public val code: ErrorCode,
) : RuntimeException(code.name)
