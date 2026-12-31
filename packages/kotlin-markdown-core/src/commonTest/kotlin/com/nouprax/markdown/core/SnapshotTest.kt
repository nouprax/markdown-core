package com.nouprax.markdown.core

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertIs
import kotlin.test.assertNotEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class SnapshotTest {
    /** The first inline node of the first paragraph [profile] reads `source` as. */
    private fun first(
        source: String,
        profile: Profile,
    ): Markup =
        Session.open(source, profile = profile).use { session ->
            assertIs<Paragraph>(session.document().content[0]).content[0]
        }

    /** Why a session refuses [profile], or `null` when it takes it. */
    private fun refusalOf(profile: Profile): ProfileRefusal? =
        try {
            Session.open("text\n", profile = profile).close()
            null
        } catch (error: MarkdownCoreException) {
            assertEquals(ErrorCode.INVALID_PROFILE, error.code)
            assertNotNull(error.refusal)
        }

    @Test
    fun aProfileChoosesTheFeaturesASessionReads() {
        assertIs<Mark>(first("==m==\n", Profile.core))
        assertIs<Text>(first("==m==\n", Profile.commonMark))
        assertIs<Mark>(first("==m==\n", Profile.commonMark.enabling(Feature.MARKS)))
        assertIs<Text>(first("==m==\n", Profile.core.disabling(Feature.MARKS)))
        assertIs<Strikethrough>(first("~~s~~\n", Profile.core.disabling(Feature.MARKS)))
        // A run beside punctuation opens and closes in the core profile alone.
        assertIs<Strong>(first("**猫。**猫\n", Profile.core))
        assertIs<Text>(first("**猫。**猫\n", Profile.commonMark))
        assertIs<Strong>(first("**猫。**猫\n", Profile.commonMark.enabling(Feature.LOOSE_FLANKS)))

        // A profile is a value.
        assertEquals(ProfileBase.COMMON_MARK, Profile.commonMark.base)
        assertEquals(emptySet(), Profile.core.enable)
        assertEquals(setOf(Feature.MARKS), Profile.core.disabling(Feature.MARKS, Feature.MARKS).disable)
        assertEquals(Profile.core.disabling(Feature.MARKS), Profile.core.disabling(Feature.MARKS))
        assertNotEquals(Profile.core, Profile.commonMark)
    }

    @Test
    fun eachRefusedProfileNamesItsRefusalAndItsFeatures() {
        val features = Feature.entries
        assertEquals(23, features.size)

        // The outcome the rule gives: a feature on both lists is contradicted,
        // and a feature left on without one it requires is refused.
        fun expected(
            base: ProfileBase,
            enable: kotlin.collections.List<Feature>,
            disable: kotlin.collections.List<Feature>,
        ): ProfileRefusal? {
            val both = features.firstOrNull { it in enable && it in disable }
            if (both != null) return ProfileRefusal.ContradictedFeature(both)
            val left = features.filter { (base == ProfileBase.CORE || it in enable) && it !in disable }
            for (feature in left) {
                val absent = feature.requires.firstOrNull { it !in left }
                if (absent != null) return ProfileRefusal.AbsentFeature(feature, absent)
            }
            return null
        }

        var refused = 0
        for (start in listOf(Profile.core, Profile.commonMark)) {
            fun check(
                enable: kotlin.collections.List<Feature>,
                disable: kotlin.collections.List<Feature>,
            ) {
                val profile = start.enabling(*enable.toTypedArray()).disabling(*disable.toTypedArray())
                val found = refusalOf(profile)
                assertEquals(expected(start.base, enable, disable), found, profile.toString())
                if (found != null) refused += 1
            }
            for (feature in features) {
                check(listOf(feature), emptyList())
                check(emptyList(), listOf(feature))
                check(listOf(feature), listOf(feature))
                for (required in feature.requires) {
                    check(listOf(feature), listOf(required))
                    check(listOf(feature, required), emptyList())
                    check(emptyList(), listOf(feature, required))
                    check(listOf(required), listOf(feature))
                }
            }
        }
        assertTrue(refused > 2 * features.size)
        assertEquals(
            ProfileRefusal.AbsentFeature(Feature.SPANS, Feature.ATTRIBUTES),
            refusalOf(Profile.commonMark.enabling(Feature.SPANS)),
        )

        // A switch to a refused profile fails the same way and leaves the session as it was.
        Session.open("==m==\n").use { session ->
            val failure =
                assertFailsWith<MarkdownCoreException> {
                    session.setProfile(Profile.core.disabling(Feature.ATTRIBUTES))
                }
            assertEquals(ErrorCode.INVALID_PROFILE, failure.code)
            assertEquals(ProfileRefusal.AbsentFeature(Feature.SPANS, Feature.ATTRIBUTES), failure.refusal)
            assertEquals(1L, session.revision)

            val diff = session.setProfile(Profile.commonMark)
            assertEquals(2L, diff.newRevision)
            assertTrue(diff.tiles.isNotEmpty())
            assertIs<Text>(assertIs<Paragraph>(session.document().content[0]).content[0])
            assertEquals(emptyList(), session.setProfile(Profile.commonMark).tiles)
            assertEquals(
                ErrorCode.STALE_REVISION,
                assertFailsWith<MarkdownCoreException> {
                    session.setProfile(Profile.core, baseRevision = 1L)
                }.code,
            )
        }
    }

    /** UTF-16 code units of [source] before UTF-8 byte [at]. */
    private fun wide(
        source: String,
        at: Long,
    ): Long =
        source
            .encodeToByteArray()
            .decodeToString(0, at.toInt())
            .length
            .toLong()

    @Test
    fun aSnapshotCountsItsTilesTokensAndNodesInTheSessionsUnit() {
        val source =
            "# 🦀 猫 *Head* 𝒳\n\n> [!note] 🦀 Title\n> See 𝒳 [ref] é and **猫**.\n>\n" +
                "> ```rs\n> let 🦀 = 1;\n>\n" +
                "> more 𝒳\n> ```\n\n- 🦀 one\n  - 猫 `two` 𝒳\n- [x] three\n\n" +
                "| 🦀 | b |\n| - | - |\n| 猫 | 𝒳 |\n\n[ref]: /𝒳\n"
        val size = source.encodeToByteArray().size.toLong()

        fun convert(bounds: Bounds): Bounds = Bounds(wide(source, bounds.start), wide(source, bounds.end))

        fun spans(nodes: kotlin.collections.List<Markup>): kotlin.collections.List<Bounds> =
            nodes.flatMap { node ->
                val visitor = NodeVisitor()
                node.walk(visitor)
                visitor.nodes.map { it.span }
            }

        val session = Session.open(source)
        val narrow = Session(source, TextUnit.UTF8)
        val held = session.snapshot()
        val exact = narrow.snapshot()
        try {
            assertEquals(TextUnit.UTF16, held.unit)
            assertEquals(1L, held.revision)
            assertEquals(source, held.text())
            val document = held.document()
            assertEquals(session.document(), document)
            assertEquals(exact.tileCount, held.tileCount)
            assertTrue(held.tileCount > 6)

            var at = 0L
            var marks = 0
            var heads = 0
            var pieces = 0
            for (tile in 0 until held.tileCount) {
                val tokens = held.tileTokens(tile)
                val byteTokens = exact.tileTokens(tile)
                assertEquals(byteTokens.size, tokens.size)
                tokens.forEachIndexed { index, token ->
                    // The tokens partition the text, and each offset is the UTF-16
                    // count of the byte offset the UTF-8 session gives.
                    assertEquals(at, token.bounds.start)
                    assertTrue(token.bounds.end > at)
                    at = token.bounds.end
                    assertEquals(byteTokens[index].copy(bounds = convert(byteTokens[index].bounds)), token)
                    assertEquals(token.tokenClass == TokenClass.DELIMITER, token.mark != null)
                    val mark = token.mark
                    if (mark != null && mark.state == MarkState.PAIRED && mark.partner != null) {
                        marks += 1
                        val partner = assertNotNull(held.partnerOf(tile, index))
                        assertEquals(TokenPlace(tile, index), held.partnerOf(partner.tile, partner.token))
                    }
                }

                val nodes = held.tileNodes(tile)
                val byteNodes = exact.tileNodes(tile)
                assertEquals(convert(byteNodes.bounds), nodes.bounds)
                assertEquals(at, nodes.bounds.end)
                assertEquals(tile, held.tileAt(nodes.bounds.start))
                assertTrue(nodes.path.sumOf { it.opener?.headNodes ?: 0 } <= nodes.nodes.size)
                assertEquals(byteNodes.path.size, nodes.path.size)
                nodes.path.forEachIndexed { depth, head ->
                    heads += 1
                    val other = byteNodes.path[depth]
                    assertEquals(other.shell::class, head.shell::class)
                    assertEquals(other.shell.span, head.shell.span)
                    assertEquals(other.slot to other.closed, head.slot to head.closed)
                    assertEquals(other.opener?.let { it.copy(bounds = convert(it.bounds)) }, head.opener)
                    val whole = assertNotNull(held.containerBounds(tile, depth))
                    assertEquals(convert(assertNotNull(exact.containerBounds(tile, depth))), whole)
                    assertTrue(whole.start <= nodes.bounds.start || head.opener != null)
                }
                assertNull(held.containerBounds(tile, nodes.path.size))
                assertEquals(byteNodes.piece?.let { it.copy(bounds = convert(it.bounds)) }, nodes.piece)
                if (nodes.piece != null) pieces += 1
                // The span of a node is a range of the UTF-8 source in each
                // unit, as it is in a document: the nodes are the same, the
                // document tells the scope of each, and `unitAt` gives a
                // span in the unit.
                assertEquals(byteNodes.nodes, nodes.nodes)
                spans(nodes.nodes).forEach { span ->
                    assertEquals(
                        convert(span),
                        Bounds(assertNotNull(held.unitAt(span.start)), assertNotNull(held.unitAt(span.end))),
                    )
                }
                nodes.nodes.forEach { node ->
                    val line =
                        source.encodeToByteArray().take(node.span.start.toInt()).count { it == '\n'.code.toByte() } + 1
                    assertEquals(line, document.scope(node, source).start.line)
                }
            }
            assertEquals(source.length.toLong(), at)
            assertTrue(marks > 0 && heads > 0 && pieces > 0)
            assertEquals(held.tileCount - 1, held.tileAt(source.length.toLong()))
            assertNull(held.tileAt(source.length + 1L))
            assertNull(held.tileAt(-1L))
            assertEquals(held.tileCount - 1, exact.tileAt(size))
            // Inside a surrogate pair is at no character.
            assertNull(held.tileAt(source.indexOf("🦀") + 1L))
            assertEquals(source.length.toLong(), held.unitAt(size))
            assertNull(held.unitAt(size + 1L))
            assertNull(held.unitAt(-1L))
            assertEquals(size, exact.unitAt(size))
            // Inside the bytes of a character is at none.
            assertNull(held.unitAt(3L))
            assertEquals(
                ErrorCode.OUT_OF_BOUNDS,
                assertFailsWith<MarkdownCoreException> { held.tileTokens(held.tileCount) }.code,
            )
            assertEquals(
                ErrorCode.OUT_OF_BOUNDS,
                assertFailsWith<MarkdownCoreException> { held.tileNodes(-1) }.code,
            )
        } finally {
            session.close()
            narrow.close()
            held.close()
            exact.close()
        }
    }

    /** Everything [snapshot] answers, as one value. */
    private fun read(snapshot: Snapshot): kotlin.collections.List<Any?> =
        listOf(snapshot.revision, snapshot.text(), snapshot.document()) +
            (0 until snapshot.tileCount).map { tile ->
                val nodes = snapshot.tileNodes(tile)
                listOf(snapshot.tileTokens(tile), nodes.bounds, nodes.path, nodes.nodes, nodes.piece)
            }

    @Test
    fun aPartOfAWideRowOfATableIsReadAlone() {
        val row = { cell: String -> cell.repeat(700) + "|\n" }
        val session = Session.open(row("|h") + row("|-") + row("|c"))
        val held = session.snapshot()
        try {
            assertEquals(3, held.tileCount)
            val parts =
                (0 until held.tileCount).flatMap { tile ->
                    val whole = held.tileNodes(tile)
                    assertEquals(1, whole.path.size)
                    assertEquals(whole, held.tileNodesIn(tile, whole.bounds))
                    assertEquals(held.tileTokens(tile), held.tileTokensIn(tile, whole.bounds))
                    val past = Bounds(whole.bounds.start, whole.bounds.end + 1)
                    assertFailsWith<MarkdownCoreException> { held.tileNodesIn(tile, past) }
                    assertFailsWith<MarkdownCoreException> { held.tileTokensIn(tile, Bounds(-1L, 0L)) }
                    val read = partsOf(held, tile, whole.bounds)
                    // The tokens of the parts are those of the tile.
                    assertEquals(
                        held.tileTokens(tile).map { it.bounds },
                        read.flatMap { part -> held.tileTokensIn(tile, part.bounds).map { it.bounds } },
                    )
                    read.map { part ->
                        val table = part.path[0]
                        assertEquals(0, (table.shell as Table).columns.size)
                        val rowPart = part.path.getOrNull(1)?.also { assertIs<TableRow>(it.shell) }
                        rowPart?.let { table.slot } to part.nodes.size
                    }
                }
            assertTrue(parts.any { (slot, count) -> slot == 0 && count in 1..699 })
            assertTrue(parts.any { (slot, count) -> slot == 1 && count in 1..699 })
        } finally {
            session.close()
            held.close()
        }
    }

    /** The parts of tile [tile] that are read alone, from its start to its end. */
    private fun partsOf(
        held: Snapshot,
        tile: Int,
        all: Bounds,
    ): kotlin.collections.List<TileNodes> =
        buildList {
            var at = all.start
            while (at < all.end) {
                val part = held.tileNodesIn(tile, Bounds(at, at))
                assertEquals(at, part.bounds.start)
                add(part)
                at = part.bounds.end
            }
        }

    @Test
    fun theLinesOfAParagraphAndOfASetextHeadingNameTheBlockTheyAreLinesOf() {
        val session = Session.open("one\ntwo\n\nhead\nmore\n===\n")
        val held = session.snapshot()
        try {
            val paths =
                (0 until held.tileCount).map { tile ->
                    val nodes = held.tileNodes(tile)
                    nodes.path.map { head ->
                        // The node of a head tells no place, and no more than its fields.
                        assertEquals(Bounds(0, 0), head.shell.span)
                        assertEquals(0 to true, head.slot to head.closed)
                        val level =
                            when (val shell = head.shell) {
                                is Paragraph -> 0.also { assertTrue(shell.content.isEmpty()) }
                                is Heading -> shell.level.also { assertTrue(shell.content.isEmpty()) }
                                else -> -1
                            }
                        level to (head.opener != null)
                    }
                }
            assertEquals(
                listOf(
                    listOf(0 to true),
                    listOf(0 to false),
                    listOf(1 to true),
                    listOf(1 to false),
                ),
                paths,
            )
        } finally {
            session.close()
            held.close()
        }
    }

    @Test
    fun aHeldSnapshotStaysAsItWasWhileItsSessionIsEditedAndAfterItIsClosed() {
        val session = Session.open("# one\n\n- a\n- b\n")
        val held = session.snapshot()
        val was = read(held)
        val diff = session.applyEdits(listOf(Edit.insert(0L, "new\n\n")))
        assertEquals(was, read(held))
        val next = session.snapshot()
        assertEquals(2L, next.revision)
        assertNotEquals(was, read(next))
        // A diff's owner names a tile of the new revision, and of the old one
        // where the tile was there.
        for (tile in diff.tiles) {
            assertEquals(tile.after != null, next.tileOf(tile.owner) != null)
            assertEquals(tile.before != null, held.tileOf(tile.owner) != null)
            tile.after?.let { assertEquals(next.tileOf(tile.owner), next.tileAt(it.start)) }
        }
        session.close()
        assertEquals(was, read(held))
        held.close()
        held.close()
        assertEquals(
            ErrorCode.SESSION_CLOSED,
            assertFailsWith<MarkdownCoreException> { held.text() }.code,
        )
        assertEquals(
            ErrorCode.SESSION_CLOSED,
            assertFailsWith<MarkdownCoreException> { session.snapshot() }.code,
        )
        assertEquals("new\n\n# one\n\n- a\n- b\n", next.text())
        next.close()
    }

    @Test
    fun tableColumnReadersAnswerFullTileSubPartAndCellColumnsOnDemand() {
        val flows = listOf(Flow.NONE, Flow.LEFT, Flow.CENTER, Flow.RIGHT)
        val header = "|" + (0 until 160).joinToString("") { " 🦀$it |" }
        val delim =
            "|" +
                (0 until 160).joinToString("") {
                    when (it % 4) {
                        0 -> " --- |"
                        1 -> " :--- |"
                        2 -> " :---: |"
                        else -> " ---: |"
                    }
                }
        val body = "|" + (0 until 160).joinToString("") { " c$it |" }
        val source = "# Intro\n\n$header\n$delim\n$body\n"
        val expected = (0 until 160).map { flows[it % 4] }

        val session = Session.open(source)
        val held = session.snapshot()
        try {
            assertNull(held.tableColumns(0))
            assertNull(held.partTableColumns(0, Bounds(0, 1)))
            assertNull(held.cellColumnAt(0, 0L))

            var sawSubPart = false
            var sawColumn = false
            for (tile in 1 until held.tileCount) {
                val cols = held.tableColumns(tile) ?: continue
                assertEquals(expected, cols.map { it.flow })
                val whole = held.tileNodes(tile)
                var at = whole.bounds.start
                while (at < whole.bounds.end) {
                    val part = held.tileNodesIn(tile, Bounds(at, at))
                    val partCols = assertNotNull(held.partTableColumns(tile, part.bounds))
                    if (partCols.columns.size < expected.size) sawSubPart = true
                    assertEquals(
                        expected.subList(partCols.startColumn, partCols.startColumn + partCols.columns.size),
                        partCols.columns.map { it.flow },
                    )
                    val colAt = held.cellColumnAt(tile, at + 2)
                    if (colAt != null) {
                        sawColumn = true
                        assertTrue(colAt in partCols.startColumn..<(partCols.startColumn + partCols.columns.size))
                    }
                    at = part.bounds.end
                }
            }
            assertTrue(sawSubPart)
            assertTrue(sawColumn)
            assertEquals(
                ErrorCode.OUT_OF_BOUNDS,
                assertFailsWith<MarkdownCoreException> { held.tableColumns(held.tileCount) }.code,
            )
            assertEquals(
                ErrorCode.OUT_OF_BOUNDS,
                assertFailsWith<MarkdownCoreException> { held.partTableColumns(0, Bounds(5, 2)) }.code,
            )
        } finally {
            held.close()
            session.close()
        }
        assertEquals(
            ErrorCode.SESSION_CLOSED,
            assertFailsWith<MarkdownCoreException> { held.tableColumns(0) }.code,
        )

        val splitSession = Session.open("| ${"a".repeat(1100)} | x |\n|:---|---:|\n")
        val splitSnap = splitSession.snapshot()
        try {
            assertNull(splitSnap.cellColumnAt(0, 0L))
            assertEquals(0, splitSnap.cellColumnAt(0, 2L))
            assertEquals(0, splitSnap.cellColumnAt(0, 600L))
            assertEquals(0, splitSnap.cellColumnAt(0, 1102L))
            assertNull(splitSnap.cellColumnAt(0, 1103L))
            assertEquals(1, splitSnap.cellColumnAt(0, 1105L))
        } finally {
            splitSnap.close()
            splitSession.close()
        }
    }
}
