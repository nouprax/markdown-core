/// The MCB4 reader (docs/architecture/wire-format.md). Records arrive in
/// post-order, so each record is built bottom-up from the records already on
/// the stack, without recursion and without another call into native code.
/// The reader retains nothing of the message after ``decode(_:unit:)``
/// returns.
struct WireDecoder {
    /// Builds the document of the message at `wire`, whose scope queries
    /// count columns in `unit`.
    ///
    /// - Throws: ``MarkdownCoreError`` with the code a failure message carries.
    static func decode(_ wire: UnsafePointer<UInt8>, unit: TextUnit) throws -> DocumentRecord {
        var reader = WireDecoder(data: message(wire), unit: unit)
        return try reader.decode()
    }

    /// The whole message at `wire`, whose header gives its length.
    static func message(_ wire: UnsafePointer<UInt8>) -> UnsafeBufferPointer<UInt8> {
        let size = UInt32(littleEndian: UnsafeRawPointer(wire + 4).loadUnaligned(as: UInt32.self))
        return UnsafeBufferPointer(start: wire, count: Int(size))
    }

    /// Each failure's code by its `u32` status.
    static let codes: [UInt32: ErrorCode] = [
        1: .allocationFailed,
        2: .outOfBounds,
        3: .kindMismatch,
        4: .staleRevision,
        5: .invalidEdit,
        6: .sessionClosed,
        7: .invalidProfile,
    ]

    // The contract's enums, in the order of their wire indices.
    static let flavors: [ListFlavor] = [.bullet, .ordered]
    static let delimiters: [OrderedListDelimiter] = [.period, .parenthesis]
    static let statuses: [TaskStatus] = [.open, .done, .question, .cancelled]
    static let flows: [Flow] = [.none, .left, .center, .right]
    private static let placements: [Placement] = [.embedded, .standalone]
    private static let modes: [BibMode] = [.normal, .authorInText, .suppressAuthor]

    let data: UnsafeBufferPointer<UInt8>
    private let unit: TextUnit
    /// The header: the mark, the `u32` message length, the `u8` status.
    private(set) var offset = 9
    /// The records built and not yet taken by a parent.
    private var nodes: [MarkupRecord] = []
    /// Where the nodes of the record in hand start, and the next one its
    /// fields have not taken.
    private var start = 0
    private var next = 0
    /// Every footnote and reference built so far, by id, for the tables.
    private var footnotes: [UInt64: FootnoteRecord] = [:]
    private var references: [UInt64: ReferenceRecord] = [:]

    init(data: UnsafeBufferPointer<UInt8>, unit: TextUnit) {
        self.data = data
        self.unit = unit
    }

    private mutating func decode() throws -> DocumentRecord {
        if data[8] == 1 { throw Self.failure(data) }
        // The document's record is the last; its definition tables end the
        // message.
        while true {
            let built = record()
            if let document = built as? DocumentRecord { return document }
        }
    }

    // MARK: Records

    /// Reads one record and replaces the nodes it takes with the one it builds.
    mutating func record() -> MarkupRecord {
        // swift-format-ignore: NeverForceUnwrap
        let kind = NodeKind(rawValue: Int32(u8()))!
        let fields = InheritedFields(
            id: MarkupID(u64()),
            span: Bounds(start: u32(), end: u32()),
            anchor: optional { $0.text() },
            attributes: attributes()
        )
        start = nodes.count
        next = start
        let built = build(kind, fields)
        if let footnote = built as? FootnoteRecord { footnotes[fields.id.value] = footnote }
        if let reference = built as? ReferenceRecord { references[fields.id.value] = reference }
        nodes.removeSubrange(start...)
        nodes.append(built)
        return built
    }

    // swiftlint:disable cyclomatic_complexity function_body_length
    /// A kind's fields in the contract's order; node-valued fields read
    /// their counts.
    private mutating func build(_ kind: NodeKind, _ fields: InheritedFields) -> MarkupRecord {
        switch kind {
        case .document:
            let content = count()
            let metadata = presence()
            claim(metadata, content)
            // The metadata walks first, so its record comes first.
            let meta = optional(metadata, as: MetadataRecord.self)
            let blocks = take(content)
            return DocumentRecord(
                fields,
                unit: unit,
                metadata: meta,
                content: blocks,
                footnotes: list { $0.footnote() },
                references: list { $0.reference() },
                referenceLabels: labels()
            )
        case .callout:
            let variant = optional { $0.text() }
            let collapsed = optional { $0.bool() }
            let title = optional { $0.count() } ?? 0
            let content = count()
            claim(title, content)
            return CalloutRecord(
                fields,
                variant: variant,
                collapsed: collapsed,
                title: take(title),
                content: take(content)
            )
        case .paragraph: return ParagraphRecord(fields, children: content())
        case .heading:
            let level = Int32(i64())
            return HeadingRecord(fields, level: level, content: content())
        case .thematicBreak: return ThematicBreakRecord(fields, children: [])
        case .list:
            let flavor = index(Self.flavors)
            let first = optional { $0.i64() }
            let delimiter = optional { $0.index(Self.delimiters) }
            let tight = bool()
            let items = count()
            claim(items)
            return ListRecord(
                fields,
                flavor: flavor,
                start: first,
                delimiter: delimiter,
                tight: tight,
                items: take(items)
            )
        case .listItem:
            let status = optional { $0.index(Self.statuses) }
            return ListItemRecord(fields, status: status, content: content())
        case .codeBlock:
            return CodeBlockRecord(
                fields,
                info: optional { $0.text() },
                language: optional { $0.text() },
                literal: text(),
                fenced: bool(),
                closed: bool()
            )
        case .htmlBlock: return HTMLBlockRecord(fields, literal: text())
        case .formulaBlock: return FormulaBlockRecord(fields, literal: text())
        case .table:
            let columns = list { TableColumn(flow: $0.index(Self.flows)) }
            let head = count()
            let content = count()
            claim(head, content)
            return TableRecord(fields, columns: columns, head: take(head), body: take(content))
        case .directiveBlock:
            let name = text()
            let label = presence()
            let content = count()
            claim(label, content)
            return DirectiveBlockRecord(
                fields,
                name: name,
                label: optional(label, as: DirectiveLabelRecord.self),
                content: take(content)
            )
        case .text: return TextRecord(fields, literal: text())
        case .softBreak: return SoftBreakRecord(fields, children: [])
        case .lineBreak: return LineBreakRecord(fields, children: [])
        case .code: return CodeRecord(fields, literal: text())
        case .html: return HTMLRecord(fields, literal: text())
        case .formula:
            let mode = index(Self.placements)
            return FormulaRecord(fields, mode: mode, literal: text())
        case .emphasis: return EmphasisRecord(fields, children: content())
        case .strong: return StrongRecord(fields, children: content())
        case .strikethrough: return StrikethroughRecord(fields, children: content())
        case .link:
            let dest = destination()
            let title = optional { $0.text() }
            return LinkRecord(fields, dest: dest, title: title, content: content())
        case .embed:
            let dest = destination()
            let title = optional { $0.text() }
            let dimensions = optional { $0.dimensions() }
            return EmbedRecord(fields, dest: dest, title: title, dimensions: dimensions, content: content())
        case .directive:
            let name = text()
            let label = presence()
            claim(label)
            return DirectiveRecord(fields, name: name, label: optional(label, as: DirectiveLabelRecord.self))
        case .topic: return TopicRecord(fields, name: text())
        case .cite:
            let citations = count()
            claim(citations)
            return CiteRecord(fields, children: take(citations))
        case .tableRow:
            let cells = count()
            claim(cells)
            return TableRowRecord(fields, children: take(cells))
        case .tableCell: return TableCellRecord(fields, children: content())
        case .directiveLabel: return DirectiveLabelRecord(fields, children: content())
        case .comment: return CommentRecord(fields, literal: text())
        case .crossLink:
            let dest = destination()
            return CrossLinkRecord(fields, dest: dest, label: optional { $0.text() })
        case .mark: return MarkRecord(fields, children: content())
        case .crossEmbed:
            let dest = destination()
            let label = optional { $0.text() }
            return CrossEmbedRecord(fields, dest: dest, label: label, dimensions: optional { $0.dimensions() })
        case .insertion: return InsertionRecord(fields, children: content())
        case .span: return SpanRecord(fields, children: content())
        case .superscript: return SuperscriptRecord(fields, children: content())
        case .subscript: return SubscriptRecord(fields, children: content())
        case .definitionList:
            let definitions = count()
            claim(definitions)
            return DefinitionListRecord(fields, children: take(definitions))
        case .definition:
            let term = count()
            let bodies = list { $0.count() }
            let compact = bool()
            claim([term] + bodies)
            let terms = take(term)
            var blocks: [[MarkupRecord]] = []
            for body in bodies { blocks.append(take(body)) }
            return DefinitionRecord(fields, compact: compact, term: terms, bodies: blocks)
        case .citation:
            // An inline note writes nothing for its footnote, which is the
            // first node the record takes, ahead of the affixes.
            let named = referent()
            let prefix = count()
            let suffix = count()
            let notes = named == .note ? 1 : 0
            claim(notes, prefix, suffix)
            return CitationRecord(
                fields,
                referent: named,
                note: optional(notes, as: FootnoteRecord.self),
                prefix: take(prefix),
                suffix: take(suffix)
            )
        case .footnote:
            let label = optional { $0.text() }
            return FootnoteRecord(fields, label: label, content: content())
        case .metadata:
            return MetadataRecord(
                fields,
                name: optional { $0.value() },
                title: optional { $0.value() },
                subtitle: optional { $0.value() },
                time: optional { $0.value() },
                date: optional { $0.value() },
                authors: optional { $0.value() },
                keywords: optional { $0.value() },
                abstract: optional { $0.value() },
                state: optional { $0.value() },
                comment: optional { $0.value() }
            )
        case .reference:
            let label = text()
            let dest = destination()
            return ReferenceRecord(fields, label: label, dest: dest, title: optional { $0.text() })
        }
    }

    // swiftlint:enable cyclomatic_complexity function_body_length
}

// MARK: Nodes

// The node-valued fields of the record in hand.
extension WireDecoder {
    /// Claims the nodes of every node-valued field of the record in hand,
    /// whose counts sum to the nodes it takes off the top of the stack.
    private mutating func claim(_ counts: Int...) {
        claim(counts)
    }

    private mutating func claim(_ counts: [Int]) {
        start = nodes.count - counts.reduce(0, +)
        next = start
    }

    /// The next `count` nodes the record's fields have not taken.
    private mutating func take(_ count: Int) -> [MarkupRecord] {
        let first = next
        next += count
        return Array(nodes[first..<next])
    }

    private mutating func optional<Node: MarkupRecord>(_ count: Int, as _: Node.Type) -> Node? {
        count == 0 ? nil : unsafeDowncast(take(1)[0], to: Node.self)
    }

    /// The nodes of a record whose one node-valued field is `[Markup]`.
    private mutating func content() -> [MarkupRecord] {
        let size = count()
        claim(size)
        return take(size)
    }
}

// MARK: Values

// The message's compound values: attributes, destinations and metadata.
extension WireDecoder {
    mutating func attributes() -> Attributes {
        let classes = list { $0.text() }
        let records = list { Record(name: $0.text(), value: $0.text()) }
        return Attributes(classes: classes, records: records)
    }

    private mutating func destination() -> Destination {
        switch u8() {
        case 0: return .url(text())
        case 1:
            let path = text()
            return .cross(path: path, anchor: optional { $0.text() })
        default: return .reference(label: text())
        }
    }

    /// A citation's referent: a bib entry, or a footnote named by label or
    /// written inline.
    private mutating func referent() -> CitationRecord.Referent {
        if u8() == 0 {
            let key = text()
            return .bib(key: key, mode: index(Self.modes))
        }
        return u8() == 0 ? .label(text()) : .note
    }

    private mutating func dimensions() -> Dimensions {
        let width = Int(i64())
        return Dimensions(width: width, height: optional { Int($0.i64()) })
    }

    private mutating func value() -> MetadataValue {
        if u8() == 0 { return .scalar(scalar()) }
        return .list(list { $0.item() })
    }

    private mutating func item() -> MetadataListItem {
        u8() == 0 ? .number(text()) : .text(text())
    }

    private mutating func scalar() -> MetadataScalar {
        switch u8() {
        case 0: return .null
        case 1: return .bool(bool())
        case 2: return .number(text())
        default: return .text(text())
        }
    }

    /// A table entry: the `u64` id of a footnote of the tree.
    private mutating func footnote() -> FootnoteRecord {
        let id = u64()
        // swift-format-ignore: NeverForceUnwrap
        return footnotes[id]!
    }

    /// A table entry: the `u64` id of a reference of the tree.
    private mutating func reference() -> ReferenceRecord {
        let id = u64()
        // swift-format-ignore: NeverForceUnwrap
        return references[id]!
    }

    /// The label table: each label's bytes with the reference it resolves to.
    private mutating func labels() -> [[UInt8]: ReferenceRecord] {
        var labels: [[UInt8]: ReferenceRecord] = [:]
        for _ in 0..<count() {
            let label = Array(slice(count()))
            labels[label] = reference()
        }
        return labels
    }
}

// MARK: Primitives

// The message's values: counts, scalars and text.
extension WireDecoder {
    mutating func optional<Value>(_ read: (inout Self) -> Value) -> Value? {
        bool() ? read(&self) : nil
    }

    /// The node count of a `K?` field.
    private mutating func presence() -> Int {
        bool() ? 1 : 0
    }

    mutating func list<Value>(_ read: (inout Self) -> Value) -> [Value] {
        let size = count()
        var values: [Value] = []
        values.reserveCapacity(size)
        for _ in 0..<size { values.append(read(&self)) }
        return values
    }

    mutating func count() -> Int {
        Int(u32())
    }

    mutating func index<Value>(_ values: [Value]) -> Value {
        values[Int(u8())]
    }

    mutating func bool() -> Bool {
        u8() == 1
    }

    mutating func text() -> String {
        // The parser writes UTF-8 only.
        // swiftlint:disable:next optional_data_string_conversion
        String(decoding: slice(count()), as: UTF8.self)
    }

    mutating func u8() -> UInt8 {
        slice(1).first ?? 0
    }

    mutating func u16() -> UInt16 {
        little(slice(2), as: UInt16.self)
    }

    mutating func u32() -> UInt32 {
        little(slice(4), as: UInt32.self)
    }

    private mutating func u64() -> UInt64 {
        little(slice(8), as: UInt64.self)
    }

    mutating func i64() -> Int64 {
        Int64(bitPattern: u64())
    }

    private func little<Value: FixedWidthInteger>(
        _ octets: Slice<UnsafeBufferPointer<UInt8>>,
        as _: Value.Type
    ) -> Value {
        var value: Value = 0
        for (shift, octet) in octets.enumerated() { value |= Value(octet) << (shift * 8) }
        return value
    }

    /// The next `size` bytes, which the message holds.
    private mutating func slice(_ size: Int) -> Slice<UnsafeBufferPointer<UInt8>> {
        precondition(offset + size <= data.count, "an MCB4 message ends inside a value")
        let first = offset
        offset += size
        return data[first..<offset]
    }
}
