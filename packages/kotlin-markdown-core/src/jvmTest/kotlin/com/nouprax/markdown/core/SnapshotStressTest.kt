package com.nouprax.markdown.core

import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import kotlin.concurrent.thread
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

/**
 * One thread edits a session while eight others read the snapshots it holds:
 * each snapshot answers as a parse of its own text does, whatever the session
 * has become since.
 */
class SnapshotStressTest {
    @Test
    fun readersOfHeldSnapshotsAgreeWithFreshParsesWhileTheSessionIsEdited() {
        val pieces =
            listOf(
                "# h\n",
                "- a\n",
                "> q\n",
                "*e* ",
                "`c` ",
                "\n",
                "[l](u) ",
                "| t |\n| - |\n",
                "```\n",
                "猫",
                "1. n\n",
            )
        var state = 7

        fun random(limit: Int): Int {
            state = state * 1103515245 + 12345
            return ((state ushr 8) and 0xffffff) % limit
        }

        val queue = ArrayBlockingQueue<Snapshot>(64)
        val last = Session.open("").use { it.snapshot() }
        val failure = AtomicReference<Throwable?>(null)
        val read = AtomicInteger(0)
        val readers =
            (0 until 8).map {
                thread {
                    try {
                        while (true) {
                            val snapshot = queue.take()
                            if (snapshot === last) break
                            snapshot.use { check(it) }
                            read.incrementAndGet()
                        }
                    } catch (error: Throwable) {
                        failure.compareAndSet(null, error)
                        // Keep taking, so the writer is never left with a full queue.
                        while (queue.take() !== last) continue
                    }
                }
            }

        var text = "# start\n\ntext\n"
        Session.open(text).use { session ->
            for (step in 0 until 10_000) {
                val start = random(text.length + 1)
                val end = if (text.length > 400 || random(3) == 0) minOf(text.length, start + random(12)) else start
                val insert = if (random(4) == 0) "" else pieces[random(pieces.size)]
                session.applyEdits(listOf(Edit.replace(start.toLong(), end.toLong(), insert)))
                text = text.substring(0, start) + insert + text.substring(end)
                queue.put(session.snapshot())
            }
            assertEquals(text, session.text())
        }
        repeat(readers.size) { queue.put(last) }
        readers.forEach { it.join() }
        last.close()
        assertNull(failure.get(), failure.get()?.stackTraceToString())
        assertEquals(10_000, read.get())
    }

    /**
     * A snapshot that one thread closes while others read it answers each
     * read or refuses it as closed, and is released once.
     */
    @Test
    fun aSnapshotClosedUnderItsReadersAnswersOrRefuses() {
        val failure = AtomicReference<Throwable?>(null)
        Session.open("# h\n\n- a\n- b\n\ntext *e* `c`\n").use { session ->
            repeat(2_000) {
                val snapshot = session.snapshot()
                val readers =
                    (0 until 4).map {
                        thread {
                            try {
                                while (true) {
                                    snapshot.tileTokens(0)
                                    snapshot.tileNodes(snapshot.tileCount - 1)
                                }
                            } catch (closed: MarkdownCoreException) {
                                if (closed.code != ErrorCode.SESSION_CLOSED) failure.compareAndSet(null, closed)
                            } catch (error: Throwable) {
                                failure.compareAndSet(null, error)
                            }
                        }
                    }
                val closers = (0 until 2).map { thread { snapshot.close() } }
                (readers + closers).forEach { it.join() }
            }
        }
        assertNull(failure.get(), failure.get()?.stackTraceToString())
    }

    private fun check(snapshot: Snapshot) {
        val source = snapshot.text()
        assertEquals(Document.parse(source), snapshot.document())
        // The tokens and nodes of each tile are those of a session opened on the text.
        Session.open(source).use { session ->
            session.snapshot().use { fresh ->
                assertEquals(fresh.tileCount, snapshot.tileCount)
                var at = 0L
                for (tile in 0 until snapshot.tileCount) {
                    val tokens = snapshot.tileTokens(tile)
                    assertEquals(fresh.tileTokens(tile), tokens)
                    for (token in tokens) {
                        assertEquals(at, token.bounds.start)
                        at = token.bounds.end
                    }
                    val nodes = snapshot.tileNodes(tile)
                    assertEquals(fresh.tileNodes(tile), nodes)
                    assertEquals(at, nodes.bounds.end)
                }
                assertEquals(source.length.toLong(), at)
            }
        }
    }
}
