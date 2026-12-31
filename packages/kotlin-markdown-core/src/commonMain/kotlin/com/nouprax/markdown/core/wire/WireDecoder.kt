package com.nouprax.markdown.core

/**
 * The MCB4 reader (docs/architecture/wire-format.md), shared by every Kotlin
 * target. Records arrive in post-order, so each node is built bottom-up from
 * the nodes already on the stack, without recursion and without another call
 * into native code. The reader retains nothing of the message after [decode]
 * returns.
 */
internal object WireDecoder {
    /** Builds the document of [message], whose scope queries count columns in [unit]. */
    fun decode(
        message: ByteArray,
        unit: TextUnit,
    ): Document = Reader(message, unit).decode()

    /** Decodes a committed [EditDiff] message (`status = 2`) or throws on failure (`status = 1`). */
    fun decodeDiff(message: ByteArray): EditDiff = Reader(message, TextUnit.UTF8).decodeDiff()

    /** Decodes a source text message (`status = 3`) or throws on failure (`status = 1`). */
    fun decodeText(message: ByteArray): String = Reader(message, TextUnit.UTF8).decodeText()

    /** Decodes a tile token message (`status = 4`) or throws on failure (`status = 1`). */
    fun decodeTokens(message: ByteArray): kotlin.collections.List<Token> = Reader(message, TextUnit.UTF8).decodeTokens()

    /** Decodes a tile node message (`status = 5`) or throws on failure (`status = 1`). */
    fun decodeTile(
        message: ByteArray,
        unit: TextUnit,
    ): TileNodes = Reader(message, unit).decodeTile()

    /** Decodes a table column message (`status = 6`) or throws on failure (`status = 1`). */
    fun decodeTableColumns(message: ByteArray): PartTableColumns? = Reader(message, TextUnit.UTF8).decodeTableColumns()

    /** Encodes [edits] into the binary request buffer read by `markdown_core_session_edit`. */
    fun encodeEdits(edits: kotlin.collections.List<Edit>): ByteArray {
        val textArrays =
            Array(edits.size) { index ->
                val edit = edits[index]
                if (edit.start < 0L || edit.end < 0L) throw MarkdownCoreException(ErrorCode.OUT_OF_BOUNDS)
                edit.text.encodeToByteArray()
            }
        var total = 4L
        for (bytes in textArrays) total += 20L + bytes.size
        if (total > Int.MAX_VALUE) throw MarkdownCoreException(ErrorCode.ALLOCATION_FAILED)
        val out = ByteArray(total.toInt())
        var cursor = putU32(out, 0, edits.size)
        for (index in edits.indices) {
            val edit = edits[index]
            val bytes = textArrays[index]
            cursor = putU64(out, cursor, edit.start)
            cursor = putU64(out, cursor, edit.end)
            cursor = putU32(out, cursor, bytes.size)
            bytes.copyInto(out, destinationOffset = cursor)
            cursor += bytes.size
        }
        return out
    }

    private fun putU32(
        out: ByteArray,
        offset: Int,
        value: Int,
    ): Int {
        for (index in 0 until Int.SIZE_BYTES) {
            out[offset + index] = ((value ushr (index * 8)) and 0xff).toByte()
        }
        return offset + Int.SIZE_BYTES
    }

    private fun putU64(
        out: ByteArray,
        offset: Int,
        value: Long,
    ): Int {
        for (index in 0 until Long.SIZE_BYTES) {
            out[offset + index] = ((value ushr (index * 8)) and 0xffL).toByte()
        }
        return offset + Long.SIZE_BYTES
    }

    /** Where the u8 status follows the magic and the u32 message length. */
    const val STATUS_OFFSET = 8

    /** The status of a parse failure; the other status is a document. */
    const val FAILURE = 1

    /** Each failure's code by the value of the facade's `markdown_core_status`. */
    private val errorCodes =
        mapOf(
            1 to ErrorCode.ALLOCATION_FAILED,
            2 to ErrorCode.OUT_OF_BOUNDS,
            3 to ErrorCode.KIND_MISMATCH,
            4 to ErrorCode.STALE_REVISION,
            5 to ErrorCode.INVALID_EDIT,
            6 to ErrorCode.SESSION_CLOSED,
            7 to ErrorCode.INVALID_PROFILE,
        )

    /** The byte size of what follows the status of a refused profile: which refusal, and two codes. */
    private const val REFUSAL_SIZE = 5

    /** The failure a message's `u32` [status] code carries. */
    fun failure(status: Int): MarkdownCoreException =
        MarkdownCoreException(errorCodes[status] ?: ErrorCode.KIND_MISMATCH)

    // The contract's enums, in the order of their wire indices.
    private val flavors = listOf(ListFlavor.BULLET, ListFlavor.ORDERED)
    private val delimiters = listOf(OrderedListDelimiter.PERIOD, OrderedListDelimiter.PARENTHESIS)
    private val statuses = listOf(TaskStatus.OPEN, TaskStatus.DONE, TaskStatus.QUESTION, TaskStatus.CANCELLED)
    private val flows = listOf(Flow.NONE, Flow.LEFT, Flow.CENTER, Flow.RIGHT)
    private val placements = listOf(Placement.EMBEDDED, Placement.STANDALONE)
    private val bibModes = listOf(BibMode.NORMAL, BibMode.AUTHOR_IN_TEXT, BibMode.SUPPRESS_AUTHOR)
    private val tokenClasses =
        listOf(TokenClass.CONTENT, TokenClass.DELIMITER, TokenClass.PREFIX, TokenClass.SPACE, TokenClass.LITERAL)
    private val markRoles = listOf(MarkRole.OPEN, MarkRole.CLOSE, MarkRole.INNER)
    private val markStates = listOf(MarkState.PAIRED, MarkState.UNCLOSED, MarkState.UNMATCHED, MarkState.UNRESOLVED)

    private class Reader(
        private val bytes: ByteArray,
        private val unit: TextUnit,
    ) {
        private var offset = 0
        private val nodes = ArrayList<Markup>()

        /** Every footnote and reference built so far, by id, for the definition tables. */
        private val footnotes = HashMap<Long, Footnote>()
        private val references = HashMap<Long, Reference>()

        fun decode(): Document {
            offset = STATUS_OFFSET
            if (u8() == FAILURE) throw failure()
            while (offset < bytes.size) record()
            // The document's record is the last, and it takes every node before it.
            return nodes[0] as Document
        }

        fun decodeDiff(): EditDiff {
            offset = STATUS_OFFSET
            if (u8() == FAILURE) throw failure()
            val baseRevision = int()
            val newRevision = int()
            val textEdits = list { CommittedEdit(Bounds(u32(), u32()), Bounds(u32(), u32())) }
            val tiles =
                list {
                    val owner = int()
                    val before = if (u8() != 0) Bounds(u32(), u32()) else null
                    val here = u8() != 0
                    val after = if (here) Bounds(u32(), u32()) else null
                    val touchedParts = if (here) list { Bounds(u32(), u32()) } else emptyList()
                    val bits = u8()
                    val causes = Cause.entries.filter { bits and (1 shl it.ordinal) != 0 }
                    TileDelta(owner, before, after, touchedParts, causes.toSet())
                }
            val containers =
                list {
                    val openerOwner = int()
                    val whole = Bounds(u32(), u32())
                    val depth = little(take(2), 2).toInt()
                    val bits = u8()
                    val alteredFields = ShellField.entries.filter { bits and (1 shl it.ordinal) != 0 }
                    ContainerDelta(openerOwner, whole, depth, alteredFields.toSet())
                }
            return EditDiff(
                baseRevision = baseRevision,
                newRevision = newRevision,
                textEdits = textEdits,
                tiles = tiles,
                containers = containers,
            )
        }

        fun decodeText(): String {
            offset = STATUS_OFFSET
            if (u8() == FAILURE) throw failure()
            return string()
        }

        fun decodeTableColumns(): PartTableColumns? {
            offset = STATUS_OFFSET
            if (u8() == FAILURE) throw failure()
            if (u8() == 0) return null
            val startColumn = count()
            val columns = list { TableColumn(index(flows)) }
            return PartTableColumns(startColumn, columns)
        }

        fun decodeTokens(): kotlin.collections.List<Token> {
            offset = STATUS_OFFSET
            if (u8() == FAILURE) throw failure()
            bounds()
            return list {
                val bounds = bounds()
                val tokenClass = index(tokenClasses)
                val mark =
                    if (tokenClass == TokenClass.DELIMITER) {
                        val role = index(markRoles)
                        val state = index(markStates)
                        val partner =
                            when (u8()) {
                                1 -> Partner.Local(count())
                                2 -> Partner.Container(count())
                                3 -> Partner.Apart
                                else -> null
                            }
                        DelimiterMark(role, state, partner)
                    } else {
                        null
                    }
                val owner =
                    when (u8()) {
                        0 -> TokenOwner.Node(count())
                        1 -> TokenOwner.Container(count())
                        else -> TokenOwner.Tile
                    }
                Token(bounds, tokenClass, mark, owner)
            }
        }

        fun decodeTile(): TileNodes {
            offset = STATUS_OFFSET
            if (u8() == FAILURE) throw failure()
            val bounds = bounds()
            val heads =
                list {
                    Head(
                        slot = count(),
                        closed = u8() != 0,
                        opener = optional { ContainerOpener(bounds(), count()) },
                    )
                }
            val piece = optional { LeafPiece(bounds(), string()) }
            // The content of the message's document, whose record is the last: the nodes, and then
            // the node of each head, in the order of the path.
            while (offset < bytes.size) record()
            val content = (nodes[0] as Document).content
            val count = content.size - heads.size
            val path =
                heads.mapIndexed { place, head ->
                    NodeHead(content[count + place], head.slot, head.closed, head.opener)
                }
            return TileNodes(bounds, path, content.take(count), piece)
        }

        private fun bounds(): Bounds = Bounds(u32(), u32())

        /** What a head of a path tells beside its node. */
        private class Head(
            val slot: Int,
            val closed: Boolean,
            val opener: ContainerOpener?,
        )

        /**
         * A failure's body is its `u32` status code, and for a refused profile
         * which refusal it is and the two codes it names.
         */
        private fun failure(): MarkdownCoreException {
            val status = count()
            if (errorCodes[status] != ErrorCode.INVALID_PROFILE || bytes.size < offset + REFUSAL_SIZE) {
                return failure(status)
            }
            val which = u8()
            val first = little(take(2), 2).toInt()
            val second = little(take(2), 2).toInt()
            val feature = Feature.from(first)
            val absent = Feature.from(second)
            val refusal: ProfileRefusal? =
                when {
                    which == 1 && feature != null && absent != null -> ProfileRefusal.AbsentFeature(feature, absent)
                    which == 2 && feature != null -> ProfileRefusal.ContradictedFeature(feature)
                    which == 3 -> ProfileRefusal.UnknownFeature(first)
                    which == 4 -> ProfileRefusal.UnknownBase(first)
                    else -> null
                }
            return MarkdownCoreException(ErrorCode.INVALID_PROFILE, refusal)
        }

        // ---- Records -----------------------------------------------------------

        /** Reads one record, replaces the nodes it names with the node it builds. */
        private fun record() {
            val kind = NodeKind.from(u8())
            val id = MarkupID(int())
            val span = Bounds(u32(), u32())
            val anchor = optional { string() }
            val attributes = attributes()
            val children = Children(nodes.size)
            val node = children.fields(kind, id, span, anchor, attributes)
            if (node is Footnote) footnotes[id.value] = node
            if (node is Reference) references[id.value] = node
            nodes.subList(children.start, nodes.size).clear()
            nodes += node
        }

        /** A kind's fields in the contract's order; node-valued fields read their counts. */
        private fun Children.fields(
            kind: NodeKind,
            id: MarkupID,
            span: Bounds,
            anchor: String?,
            attributes: Attributes,
        ): Markup =
            when (kind) {
                NodeKind.DOCUMENT -> {
                    val content = count()
                    val metadata = presence()
                    take(metadata, content)
                    // The metadata walks first, so its record comes first.
                    val meta = optional<Metadata>(metadata)
                    // The document's record is the last; its definition tables follow it.
                    Document(
                        content(content),
                        meta,
                        unit,
                        table(footnotes),
                        table(references),
                        labels(),
                        id,
                        span,
                        anchor,
                        attributes,
                    )
                }

                NodeKind.CALLOUT -> {
                    val variant = optional { string() }
                    val collapsed = optional { bool() }
                    val title = optional { count() }
                    val content = count()
                    take(title ?: 0, content)
                    Callout(
                        variant,
                        collapsed,
                        title?.let { content(it) },
                        content(content),
                        id,
                        span,
                        anchor,
                        attributes,
                    )
                }

                NodeKind.PARAGRAPH -> {
                    Paragraph(content(), id, span, anchor, attributes)
                }

                NodeKind.HEADING -> {
                    val level = int().toInt()
                    Heading(level, content(), id, span, anchor, attributes)
                }

                NodeKind.THEMATIC_BREAK -> {
                    ThematicBreak(id, span, anchor, attributes)
                }

                NodeKind.LIST -> {
                    val flavor = index(flavors)
                    val start = optional { int() }
                    val delimiter = optional { index(delimiters) }
                    val tight = bool()
                    val items = count()
                    take(items)
                    List(
                        flavor,
                        start,
                        delimiter,
                        tight,
                        typed(items),
                        id,
                        span,
                        anchor,
                        attributes,
                    )
                }

                NodeKind.LIST_ITEM -> {
                    val status = optional { index(statuses) }
                    ListItem(status, content(), id, span, anchor, attributes)
                }

                NodeKind.CODE_BLOCK -> {
                    CodeBlock(
                        optional { string() },
                        optional { string() },
                        string(),
                        bool(),
                        bool(),
                        id,
                        span,
                        anchor,
                        attributes,
                    )
                }

                NodeKind.HTML_BLOCK -> {
                    HTMLBlock(string(), id, span, anchor, attributes)
                }

                NodeKind.FORMULA_BLOCK -> {
                    FormulaBlock(string(), id, span, anchor, attributes)
                }

                NodeKind.TABLE -> {
                    val columns = list { TableColumn(index(flows)) }
                    val head = count()
                    val content = count()
                    take(head, content)
                    Table(
                        columns,
                        typed(head),
                        typed(content),
                        id,
                        span,
                        anchor,
                        attributes,
                    )
                }

                NodeKind.DIRECTIVE_BLOCK -> {
                    val name = string()
                    val label = presence()
                    val content = count()
                    take(label, content)
                    DirectiveBlock(
                        name,
                        optional(label),
                        content(content),
                        id,
                        span,
                        anchor,
                        attributes,
                    )
                }

                NodeKind.TEXT -> {
                    Text(string(), id, span, anchor, attributes)
                }

                NodeKind.SOFT_BREAK -> {
                    SoftBreak(id, span, anchor, attributes)
                }

                NodeKind.LINE_BREAK -> {
                    LineBreak(id, span, anchor, attributes)
                }

                NodeKind.CODE -> {
                    Code(string(), id, span, anchor, attributes)
                }

                NodeKind.HTML -> {
                    HTML(string(), id, span, anchor, attributes)
                }

                NodeKind.FORMULA -> {
                    Formula(index(placements), string(), id, span, anchor, attributes)
                }

                NodeKind.EMPHASIS -> {
                    Emphasis(content(), id, span, anchor, attributes)
                }

                NodeKind.STRONG -> {
                    Strong(content(), id, span, anchor, attributes)
                }

                NodeKind.STRIKETHROUGH -> {
                    Strikethrough(content(), id, span, anchor, attributes)
                }

                NodeKind.LINK -> {
                    Link(destination(), optional { string() }, content(), id, span, anchor, attributes)
                }

                NodeKind.EMBED -> {
                    Embed(
                        destination(),
                        optional { string() },
                        optional { dimensions() },
                        content(),
                        id,
                        span,
                        anchor,
                        attributes,
                    )
                }

                NodeKind.DIRECTIVE -> {
                    val name = string()
                    val label = presence()
                    take(label)
                    Directive(name, optional(label), id, span, anchor, attributes)
                }

                NodeKind.TOPIC -> {
                    Topic(string(), id, span, anchor, attributes)
                }

                NodeKind.CITE -> {
                    val citations = count()
                    take(citations)
                    Cite(typed(citations), id, span, anchor, attributes)
                }

                NodeKind.TABLE_ROW -> {
                    val cells = count()
                    take(cells)
                    TableRow(typed(cells), id, span, anchor, attributes)
                }

                NodeKind.TABLE_CELL -> {
                    TableCell(content(), id, span, anchor, attributes)
                }

                NodeKind.DIRECTIVE_LABEL -> {
                    DirectiveLabel(content(), id, span, anchor, attributes)
                }

                NodeKind.COMMENT -> {
                    Comment(string(), id, span, anchor, attributes)
                }

                NodeKind.CROSS_LINK -> {
                    CrossLink(cross(), optional { string() }, id, span, anchor, attributes)
                }

                NodeKind.MARK -> {
                    Mark(content(), id, span, anchor, attributes)
                }

                NodeKind.CROSS_EMBED -> {
                    CrossEmbed(
                        cross(),
                        optional { string() },
                        optional { dimensions() },
                        id,
                        span,
                        anchor,
                        attributes,
                    )
                }

                NodeKind.INSERTION -> {
                    Insertion(content(), id, span, anchor, attributes)
                }

                NodeKind.SPAN -> {
                    Span(content(), id, span, anchor, attributes)
                }

                NodeKind.SUPERSCRIPT -> {
                    Superscript(content(), id, span, anchor, attributes)
                }

                NodeKind.SUBSCRIPT -> {
                    Subscript(content(), id, span, anchor, attributes)
                }

                NodeKind.DEFINITION_LIST -> {
                    val definitions = count()
                    take(definitions)
                    DefinitionList(typed(definitions), id, span, anchor, attributes)
                }

                NodeKind.DEFINITION -> {
                    val term = count()
                    val bodies = list { count() }
                    val compact = bool()
                    take(term, *bodies.toIntArray())
                    Definition(
                        content(term),
                        bodies.map { content(it) },
                        compact,
                        id,
                        span,
                        anchor,
                        attributes,
                    )
                }

                NodeKind.CITATION -> {
                    // An inline note writes nothing for its footnote, which is
                    // the first node the record takes, ahead of the affixes.
                    val written = referent()
                    val prefix = count()
                    val suffix = count()
                    take(if (written == null) 1 else 0, prefix, suffix)
                    val referent = written ?: CitationReferent.Footnote(FootnoteTarget.Note(typed<Footnote>(1)[0]))
                    Citation(referent, content(prefix), content(suffix), id, span, anchor, attributes)
                }

                NodeKind.FOOTNOTE -> {
                    val label = optional { string() }
                    Footnote(label, content(), id, span, anchor, attributes)
                }

                NodeKind.METADATA -> {
                    Metadata(
                        name = optional { metadataValue() },
                        title = optional { metadataValue() },
                        subtitle = optional { metadataValue() },
                        time = optional { metadataValue() },
                        date = optional { metadataValue() },
                        authors = optional { metadataValue() },
                        keywords = optional { metadataValue() },
                        `abstract` = optional { metadataValue() },
                        state = optional { metadataValue() },
                        comment = optional { metadataValue() },
                        id = id,
                        span = span,
                        anchor = anchor,
                        attributes = attributes,
                    )
                }

                NodeKind.REFERENCE -> {
                    Reference(
                        string(),
                        destination(),
                        optional { string() },
                        id,
                        span,
                        anchor,
                        attributes,
                    )
                }
            }

        /** One record's nodes: the top of the stack, handed to its fields in order. */
        private inner class Children(
            var start: Int,
        ) {
            private var next = start

            /** Claims the nodes of every node-valued field, whose counts sum to [counts]. */
            fun take(vararg counts: Int) {
                start = nodes.size - counts.sum()
                next = start
            }

            /** A record whose only node-valued field is `content: [Markup]`. */
            fun content(): kotlin.collections.List<Markup> {
                val count = count()
                take(count)
                return content(count)
            }

            fun content(count: Int): kotlin.collections.List<Markup> = typed(count)

            /** The next [count] nodes, of the class the engine writes in a field of their type. */
            @Suppress("UNCHECKED_CAST")
            fun <T : Markup> typed(count: Int): kotlin.collections.List<T> {
                val first = next
                next += count
                return nodes.subList(first, next).toList() as kotlin.collections.List<T>
            }

            fun <T : Markup> optional(count: Int): T? = if (count == 0) null else typed<T>(1)[0]
        }

        // ---- Definition tables -------------------------------------------------

        /** A `u32` count and that many `u64` ids, each naming one of [definitions]. */
        private fun <T : Markup> table(definitions: Map<Long, T>): kotlin.collections.List<T> =
            list { definitions.getValue(int()) }

        /** A `u32` count and that many labels, each with the `u64` id of the reference it resolves to. */
        private fun labels(): Map<String, Reference> = list { string() to references.getValue(int()) }.toMap()

        // ---- Values ------------------------------------------------------------

        private fun attributes(): Attributes {
            val classes = list { string() }
            val records = list { Record(string(), string()) }
            return if (classes.isEmpty() && records.isEmpty()) Attributes.empty else Attributes(classes, records)
        }

        private fun destination(): Destination =
            when (u8()) {
                0 -> Destination.Url(string())
                1 -> Destination.Cross(string(), optional { string() })
                else -> Destination.Reference(string())
            }

        private fun cross(): Destination.Cross = destination() as Destination.Cross

        /** The referent, or null for an inline note, whose footnote is a node of the record. */
        private fun referent(): CitationReferent? =
            when (u8()) {
                0 -> CitationReferent.Bib(string(), index(bibModes))
                else -> if (u8() == 0) CitationReferent.Footnote(FootnoteTarget.Label(string())) else null
            }

        private fun dimensions(): Dimensions = Dimensions(int().toInt(), optional { int().toInt() })

        private fun metadataValue(): MetadataValue =
            when (u8()) {
                0 -> MetadataValue.Scalar(metadataScalar())
                else -> MetadataValue.List(list { metadataListItem() })
            }

        private fun metadataScalar(): MetadataScalar =
            when (u8()) {
                0 -> MetadataScalar.Null
                1 -> MetadataScalar.Bool(bool())
                2 -> MetadataScalar.Number(string())
                else -> MetadataScalar.Text(string())
            }

        private fun metadataListItem(): MetadataListItem =
            when (u8()) {
                0 -> MetadataListItem.Number(string())
                else -> MetadataListItem.Text(string())
            }

        // ---- Primitives --------------------------------------------------------

        private inline fun <T> optional(read: () -> T): T? = if (bool()) read() else null

        /** The node count of a `K?` field. */
        private fun presence(): Int = if (bool()) 1 else 0

        private inline fun <T> list(read: () -> T): kotlin.collections.List<T> =
            kotlin.collections.List(count()) { read() }

        /** A u32 count; no message holds more nodes or items than an Int counts. */
        private fun count(): Int = u32().toInt()

        private fun <T> index(values: kotlin.collections.List<T>): T = values[u8()]

        private fun bool(): Boolean = u8() == 1

        private fun string(): String {
            val length = count()
            val start = take(length)
            return bytes.decodeToString(start, start + length)
        }

        private fun int(): Long = little(take(Long.SIZE_BYTES), Long.SIZE_BYTES)

        private fun u8(): Int = bytes[take(1)].toInt() and 0xff

        private fun u32(): Long = little(take(Int.SIZE_BYTES), Int.SIZE_BYTES)

        private fun little(
            start: Int,
            size: Int,
        ): Long {
            var value = 0L
            for (index in 0 until size) value = value or ((bytes[start + index].toLong() and 0xff) shl (index * 8))
            return value
        }

        /** Advances past [length] bytes and returns where they start. */
        private fun take(length: Int): Int {
            val start = offset
            offset = start + length
            return start
        }
    }
}
