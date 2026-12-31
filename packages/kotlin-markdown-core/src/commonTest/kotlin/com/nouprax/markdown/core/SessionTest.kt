package com.nouprax.markdown.core

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNotNull
import kotlin.test.assertTrue

class SessionTest {
    @Test
    fun incrementalUtf16AndUtf8EditsMatchDocumentParseAndReportDiffs() {
        val initial = "# 🦀 Head\n\nSee [ref].\n\n[ref]: /v1\n"
        val session = Session.open(initial)
        try {
            assertEquals(TextUnit.UTF16, session.unit)
            assertEquals(1L, session.revision)
            assertEquals(initial, session.text())
            assertEquals(Document.parse(initial), session.document())

            // Mid-surrogate offset (3 splits `🦀` at UTF-16 2..4) fails without mutating revision.
            assertEquals(
                ErrorCode.OUT_OF_BOUNDS,
                assertFailsWith<MarkdownCoreException> {
                    session.applyEdits(listOf(Edit.insert(3L, "!")))
                }.code,
            )
            assertEquals(
                ErrorCode.STALE_REVISION,
                assertFailsWith<MarkdownCoreException> {
                    session.applyEdits(listOf(Edit.insert(0L, "x")), baseRevision = 99L)
                }.code,
            )
            assertEquals(
                ErrorCode.INVALID_EDIT,
                assertFailsWith<MarkdownCoreException> {
                    session.applyEdits(
                        listOf(
                            Edit.replace(0L, 2L, "a"),
                            Edit.replace(1L, 2L, "b"),
                        ),
                    )
                }.code,
            )
            assertEquals(1L, session.revision)

            // Replace `🦀` (UTF-16 2..4) with `Rocket` -> revision 2.
            val diff1 = session.applyEdits(listOf(Edit.replace(2L, 4L, "Rocket")))
            assertEquals(1L, diff1.baseRevision)
            assertEquals(2L, diff1.newRevision)
            // Offsets are in the session's unit: UTF-16 here, before and after.
            assertEquals(listOf(CommittedEdit(Bounds(2L, 4L), Bounds(2L, 8L))), diff1.textEdits)
            assertEquals(1, diff1.tiles.size)
            assertEquals(Bounds(0L, 11L), diff1.tiles[0].before)
            assertEquals(Bounds(0L, 15L), diff1.tiles[0].after)
            assertEquals(listOf(Bounds(0L, 15L)), diff1.tiles[0].touchedParts)
            assertEquals(setOf(Cause.TEXT, Cause.STRUCTURE), diff1.tiles[0].causes)
            assertEquals(emptyList(), diff1.containers)

            // Update the target of `[ref]`: the definition's tile changed, and the tile
            // of the link that names it is listed for the reference alone.
            val text2 = session.text()
            val v1Offset = text2.indexOf("/v1").toLong()
            val diff2 = session.applyEdits(listOf(Edit.replace(v1Offset, v1Offset + 3L, "/v2")), baseRevision = 2L)
            assertEquals(3L, diff2.newRevision)
            assertEquals(
                listOf(setOf(Cause.REFERENCE), setOf(Cause.TEXT, Cause.STRUCTURE)),
                diff2.tiles.map { it.causes },
            )
            assertEquals(diff2.tiles[0].before, diff2.tiles[0].after)

            val doc = session.document()
            assertEquals(Document.parse(session.text()), doc)
            val ref = assertNotNull(doc.reference("ref"))
            assertEquals(Destination.Url("/v2"), ref.dest)
        } finally {
            session.close()
        }

        // Idempotent close & post-close failure code.
        session.close()
        assertEquals(
            ErrorCode.SESSION_CLOSED,
            assertFailsWith<MarkdownCoreException> { session.document() }.code,
        )

        // Explicit UTF-8 unit session.
        Session("猫\n\ntail", TextUnit.UTF8).use { utf8Session ->
            assertEquals(TextUnit.UTF8, utf8Session.unit)
            val diff = utf8Session.applyEdits(listOf(Edit.replace(0L, 3L, "dog")))
            assertEquals(2L, diff.newRevision)
            assertEquals("dog\n\ntail", utf8Session.text())
            assertEquals(Document.parse("dog\n\ntail", TextUnit.UTF8), utf8Session.document())
        }
    }

    @Test
    fun containerInteriorEditsListOneTileAndContainerDeltaWhenListTurnsLoose() {
        val initial =
            buildString {
                append("> [!NOTE] Container\n")
                for (i in 0 until 200) {
                    append("> - item ")
                    append(i.toString().padStart(3, '0'))
                    append('\n')
                }
            }
        Session.open(initial).use { session ->
            val target = "> - item 100"
            val itemStart = initial.indexOf(target).toLong()
            val diff1 =
                session.applyEdits(
                    listOf(Edit.replace(itemStart, itemStart + target.length, "> - item 100 updated")),
                )
            assertEquals(1, diff1.tiles.size)
            val narrowSpan = assertNotNull(diff1.tiles[0].after)
            assertTrue(narrowSpan.end - narrowSpan.start < 40L)
            assertEquals(setOf(Cause.TEXT, Cause.STRUCTURE), diff1.tiles[0].causes)
            assertEquals(emptyList(), diff1.containers)
            assertEquals(Document.parse(session.text()), session.document())

            val afterLine = (session.text().indexOf('\n', itemStart.toInt()) + 1).toLong()
            val diff2 = session.applyEdits(listOf(Edit.insert(afterLine, ">\n")))
            assertTrue(diff2.tiles.size <= 2)
            assertEquals(1, diff2.containers.size)
            assertEquals(1, diff2.containers[0].depth)
            assertEquals(setOf(ShellField.TIGHT), diff2.containers[0].alteredFields)
            assertEquals(Document.parse(session.text()), session.document())
        }
    }

    @Test
    fun tableRowAndFencedCodeEditsListOneTileAndContainerDeltaWhenTableColumnsChange() {
        val tblDoc =
            buildString {
                append("| Key | Value |\n| :- | -: |\n")
                for (i in 0 until 200) {
                    append("| k")
                    append(i.toString().padStart(3, '0'))
                    append(" | ")
                    append(i)
                    append(" |\n")
                }
            }
        Session.open(tblDoc).use { session ->
            val rowTarget = "| k100 | 100 |"
            val rowStart = tblDoc.indexOf(rowTarget).toLong()
            val diff1 =
                session.applyEdits(
                    listOf(Edit.replace(rowStart, rowStart + rowTarget.length, "| k100 | 999 |")),
                )
            assertEquals(1, diff1.tiles.size)
            val rowSpan = assertNotNull(diff1.tiles[0].after)
            assertTrue(rowSpan.end - rowSpan.start < 32L)
            assertEquals(setOf(Cause.TEXT, Cause.STRUCTURE), diff1.tiles[0].causes)
            assertEquals(emptyList(), diff1.containers)
            assertEquals(Document.parse(session.text()), session.document())

            val alignTarget = "| :- | -: |"
            val alignStart = session.text().indexOf(alignTarget).toLong()
            val diff2 =
                session.applyEdits(
                    listOf(Edit.replace(alignStart, alignStart + alignTarget.length, "| -: | :- |")),
                )
            assertEquals(1, diff2.tiles.size)
            assertEquals(1, diff2.containers.size)
            assertEquals(0, diff2.containers[0].depth)
            assertEquals(setOf(ShellField.COLUMNS), diff2.containers[0].alteredFields)
            assertEquals(Document.parse(session.text()), session.document())
        }

        val codeDoc =
            buildString {
                append("```rust\n")
                for (i in 0 until 200) {
                    append("let v_")
                    append(i.toString().padStart(3, '0'))
                    append(" = ")
                    append(i)
                    append(";\n")
                }
                append("```\n")
            }
        Session.open(codeDoc).use { session ->
            val codeTarget = "let v_100 = 100;"
            val codeStart = codeDoc.indexOf(codeTarget).toLong()
            val diff =
                session.applyEdits(
                    listOf(Edit.replace(codeStart, codeStart + codeTarget.length, "let v_100 = 777;")),
                )
            // A line of a fenced block is a tile, and it alone is listed.
            assertEquals(1, diff.tiles.size)
            val lineSpan = assertNotNull(diff.tiles[0].after)
            assertTrue(lineSpan.end - lineSpan.start < 32L)
            assertEquals(setOf(Cause.TEXT, Cause.STRUCTURE), diff.tiles[0].causes)
            assertEquals(Document.parse(session.text()), session.document())
        }
    }
}
