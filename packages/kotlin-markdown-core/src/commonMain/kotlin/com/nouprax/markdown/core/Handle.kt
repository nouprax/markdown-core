package com.nouprax.markdown.core

import kotlin.concurrent.atomics.AtomicLong
import kotlin.concurrent.atomics.ExperimentalAtomicApi

/**
 * A native handle that any thread may use and any thread may close. The
 * handle is released once, and never under a call that uses it: by [close]
 * when no call is in it, and otherwise by the last call to leave after it.
 * A call that comes after [close] is refused.
 */
@OptIn(ExperimentalAtomicApi::class)
internal class Handle(
    private val address: Long,
    private val release: (Long) -> Unit,
) {
    /** The calls that are in the handle, and [CLOSED] once it is closed. */
    private val state = AtomicLong(0L)

    /** [block] of the handle, which stays live until [block] returns. */
    inline fun <T> use(block: (Long) -> T): T {
        enter()
        try {
            return block(address)
        } finally {
            leave()
        }
    }

    /** Refuses every later call, and releases the handle when the calls in it have left. Idempotent. */
    fun close() {
        while (true) {
            val seen = state.load()
            if (seen and CLOSED != 0L) return
            if (state.compareAndSet(seen, seen or CLOSED)) {
                if (seen == 0L) release(address)
                return
            }
        }
    }

    @PublishedApi
    internal fun enter() {
        while (true) {
            val seen = state.load()
            if (seen and CLOSED != 0L) throw MarkdownCoreException(ErrorCode.SESSION_CLOSED)
            if (state.compareAndSet(seen, seen + 1L)) return
        }
    }

    @PublishedApi
    internal fun leave() {
        while (true) {
            val seen = state.load()
            val left = seen - 1L
            if (state.compareAndSet(seen, left)) {
                if (left == CLOSED) release(address)
                return
            }
        }
    }

    private companion object {
        /** The bit of [state] that says the handle is closed. */
        const val CLOSED = 1L shl 62
    }
}
