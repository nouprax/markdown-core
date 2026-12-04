// The MCB4 messages beside a document's (docs/architecture/wire-format.md):
// a failure, a tile's tokens and a tile's nodes.

// MARK: Failures

extension WireDecoder {
    /// The error of the failure message at `wire`.
    static func failure(_ wire: UnsafePointer<UInt8>) -> MarkdownCoreError {
        failure(message(wire))
    }

    /// The error of the failure message `data`: its `u32` status code, and
    /// for a refused profile which refusal it is and the two codes it names.
    static func failure(_ data: UnsafeBufferPointer<UInt8>) -> MarkdownCoreError {
        var reader = WireDecoder(data: data, unit: .utf8)
        let code = codes[reader.u32()] ?? .kindMismatch
        guard code == .invalidProfile, data.count >= reader.offset + 5 else {
            return MarkdownCoreError(code: code)
        }
        let which = reader.u8()
        let first = reader.u16()
        let second = reader.u16()
        var refusal: ProfileRefusal?
        switch which {
        case 1:
            if let feature = Feature(rawValue: first), let absent = Feature(rawValue: second) {
                refusal = .absentFeature(feature: feature, absent: absent)
            }
        case 2:
            if let feature = Feature(rawValue: first) { refusal = .contradictedFeature(feature: feature) }
        case 3: refusal = .unknownFeature(code: first)
        case 4: refusal = .unknownBase(code: first)
        default: break
        }
        return MarkdownCoreError(code: code, refusal: refusal)
    }
}

// MARK: Tiles

// A tile's tokens (status 4) and nodes (status 5).
extension WireDecoder {
    private static let tokenClasses: [TokenClass] = [.content, .delimiter, .prefix, .space, .literal]
    private static let markRoles: [MarkRole] = [.open, .close, .inner]
    private static let markStates: [MarkState] = [.paired, .unclosed, .unmatched, .unresolved]

    /// The tokens of the tile token message at `wire`.
    ///
    /// - Throws: ``MarkdownCoreError`` with the code a failure message carries.
    static func decodeTokens(_ wire: UnsafePointer<UInt8>) throws -> [Token] {
        var reader = WireDecoder(data: message(wire), unit: .utf8)
        if reader.data[8] == 1 { throw failure(reader.data) }
        _ = reader.bounds()
        return reader.list { $0.token() }
    }

    /// What the tile node message at `wire` holds, with each node's span in
    /// `unit`.
    ///
    /// - Throws: ``MarkdownCoreError`` with the code a failure message carries.
    static func decodeTile(_ wire: UnsafePointer<UInt8>, unit: TextUnit) throws -> TileNodes {
        var reader = WireDecoder(data: message(wire), unit: unit)
        if reader.data[8] == 1 { throw failure(reader.data) }
        let bounds = reader.bounds()
        let path = reader.list { $0.head() }
        let piece = reader.optional { LeafPiece(bounds: $0.bounds(), literal: $0.text()) }
        // The nodes are the content of the message's document, whose record
        // is the last.
        while true {
            if let document = reader.record() as? DocumentRecord {
                return TileNodes(
                    bounds: bounds,
                    path: path,
                    piece: piece,
                    document: Document(record: document)
                )
            }
        }
    }

    private mutating func bounds() -> Bounds {
        let first = u32()
        return Bounds(start: first, end: u32())
    }

    private mutating func token() -> Token {
        let bounds = bounds()
        let tokenClass = index(Self.tokenClasses)
        var mark: DelimiterMark?
        if tokenClass == .delimiter {
            let role = index(Self.markRoles)
            let state = index(Self.markStates)
            var partner: Partner?
            switch u8() {
            case 1: partner = .local(token: count())
            case 2: partner = .container(depth: count())
            default: break
            }
            mark = DelimiterMark(role: role, state: state, partner: partner)
        }
        let owner: TokenOwner
        switch u8() {
        case 0: owner = .node(ordinal: count())
        case 1: owner = .container(depth: count())
        default: owner = .tile
        }
        return Token(bounds: bounds, tokenClass: tokenClass, mark: mark, owner: owner)
    }

    private mutating func head() -> ContainerHead {
        let props = props()
        let anchor = optional { $0.text() }
        let attributes = attributes()
        let opener = optional { ContainerOpener(bounds: $0.bounds(), headNodes: $0.count()) }
        return ContainerHead(
            props: props,
            anchor: anchor,
            attributes: attributes,
            opener: opener
        )
    }

    /// The fields of a container that are not nodes, as its node's record
    /// writes them.
    private mutating func props() -> ContainerProps {
        let tag = u8()
        switch tag {
        case 0:
            let variant = optional { $0.text() }
            return .callout(variant: variant, collapsed: optional { $0.bool() })
        case 1:
            let flavor = index(Self.flavors)
            let first = optional { $0.i64() }
            let delimiter = optional { $0.index(Self.delimiters) }
            return .list(flavor: flavor, start: first, delimiter: delimiter, tight: bool())
        case 2: return .listItem(status: optional { $0.index(Self.statuses) })
        case 3: return .table(columns: list { TableColumn(flow: $0.index(Self.flows)) })
        case 4:
            let info = optional { $0.text() }
            let language = optional { $0.text() }
            let fenced = bool()
            return .codeBlock(info: info, language: language, fenced: fenced, closed: bool())
        default: return plainProps(tag)
        }
    }

    /// The fields of a container whose tag is after that of a code block.
    private mutating func plainProps(_ tag: UInt8) -> ContainerProps {
        switch tag {
        case 5: return .formulaBlock
        case 6: return .footnote(label: optional { $0.text() })
        case 7: return .directiveBlock(name: text())
        case 8: return .definitionList
        case 9:
            let compact = bool()
            return .definition(compact: compact, bodyIndex: count())
        case 10: return .paragraph
        case 11: return .heading(level: Int(u8()))
        default:
            let head = bool()
            return .tableRow(head: head, column: count())
        }
    }
}
