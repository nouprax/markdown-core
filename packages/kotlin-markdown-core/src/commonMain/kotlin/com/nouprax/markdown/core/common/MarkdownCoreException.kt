package com.nouprax.markdown.core

import kotlin.jvm.JvmOverloads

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

    /** An operation was called on a [Session] after [Session.close], or on a [Snapshot] after [Snapshot.close]. */
    SESSION_CLOSED,

    /** A [Profile] was refused; the exception's [MarkdownCoreException.refusal] says why. */
    INVALID_PROFILE,
}

/** Why a [Profile] was refused. */
public sealed interface ProfileRefusal {
    /** [feature] is enabled and [absent], which it requires, is not. */
    public data class AbsentFeature(
        public val feature: Feature,
        public val absent: Feature,
    ) : ProfileRefusal

    /** [feature] is both enabled and disabled. */
    public data class ContradictedFeature(
        public val feature: Feature,
    ) : ProfileRefusal

    /** No feature has [code]. */
    public data class UnknownFeature(
        public val code: Int,
    ) : ProfileRefusal

    /** No base has [code]. */
    public data class UnknownBase(
        public val code: Int,
    ) : ProfileRefusal
}

/**
 * The library's one error: a call that cannot answer without crashing or
 * reading memory it does not own fails with this and its [code], and nothing
 * else.
 */
public class MarkdownCoreException
    @JvmOverloads
    public constructor(
        public val code: ErrorCode,
        /** Why the profile was refused, for [ErrorCode.INVALID_PROFILE]; otherwise `null`. */
        public val refusal: ProfileRefusal? = null,
    ) : RuntimeException(code.name)
