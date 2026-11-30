import MarkdownCoreWire

/// One text replacement over `[start, end)` counted in a ``Session``'s ``TextUnit``.
public struct Edit: Sendable, Hashable {
    /// Start offset in the session's ``TextUnit``, inclusive.
    public let start: Int
    /// End offset in the session's ``TextUnit``, exclusive.
    public let end: Int
    /// Replacement UTF-8 text.
    public let text: String

    /// Creates an edit over `[start, end)`.
    public init(start: Int, end: Int, text: String) {
        self.start = start
        self.end = end
        self.text = text
    }

    /// Creates a replacement over `[start, end)`.
    public static func replace(start: Int, end: Int, with text: String) -> Edit {
        Edit(start: start, end: end, text: text)
    }

    /// Creates a point insertion at `offset`.
    public static func insert(at offset: Int, text: String) -> Edit {
        Edit(start: offset, end: offset, text: text)
    }

    /// Creates a deletion over `[start, end)`.
    public static func delete(start: Int, end: Int) -> Edit {
        Edit(start: start, end: end, text: "")
    }
}

/// A committed edit mapped into UTF-8 byte ``Bounds`` before and after the batch.
public struct CommittedEdit: Sendable, Hashable {
    /// Replaced UTF-8 byte range in the base revision.
    public let oldRange: Bounds
    /// Inserted UTF-8 byte range in the new revision.
    public let newRange: Bounds

    /// Creates a committed edit record.
    public init(oldRange: Bounds, newRange: Bounds) {
        self.oldRange = oldRange
        self.newRange = newRange
    }
}

/// Old and new UTF-8 byte spans of a top-level block modified in place.
public struct ReplacedBounds: Sendable, Hashable {
    /// Span of the block in the base revision.
    public let oldSpan: Bounds
    /// Span of the block in the new revision.
    public let newSpan: Bounds

    /// Creates a replaced block span pair.
    public init(oldSpan: Bounds, newSpan: Bounds) {
        self.oldSpan = oldSpan
        self.newSpan = newSpan
    }
}

/// Summary of text and top-level block changes committed by ``Session/applyEdits(_:baseRevision:)``.
public struct EditDiff: Sendable, Hashable {
    /// Revision before the edit batch.
    public let baseRevision: UInt64
    /// Revision after the edit batch.
    public let newRevision: UInt64
    /// Effective text edits mapped into UTF-8 byte ``Bounds``.
    public let textEdits: [CommittedEdit]
    /// UTF-8 byte spans of removed top-level blocks in `baseRevision`.
    public let removed: [Bounds]
    /// UTF-8 byte spans of inserted top-level blocks in `newRevision`.
    public let inserted: [Bounds]
    /// UTF-8 byte spans of top-level blocks modified in place.
    public let replaced: [ReplacedBounds]
    /// UTF-8 byte spans in `newRevision` of untouched blocks whose reference or footnote resolution changed.
    public let semantic: [Bounds]

    /// Creates an edit diff value.
    public init(
        baseRevision: UInt64,
        newRevision: UInt64,
        textEdits: [CommittedEdit],
        removed: [Bounds],
        inserted: [Bounds],
        replaced: [ReplacedBounds],
        semantic: [Bounds]
    ) {
        self.baseRevision = baseRevision
        self.newRevision = newRevision
        self.textEdits = textEdits
        self.removed = removed
        self.inserted = inserted
        self.replaced = replaced
        self.semantic = semantic
    }
}

/// Versioned incremental Markdown editing session.
///
/// ``applyEdits(_:baseRevision:)`` updates affected syntax regions incrementally
/// without decoding a full ``Document`` on every edit; ``document()`` materializes
/// an immutable ``Document`` on demand, and ``text()`` exports the current source
/// string on demand.
public final class Session {
    /// Coordinate unit used by ``applyEdits(_:baseRevision:)`` and materialized ``Document`` scopes.
    public let unit: TextUnit
    private var handle: OpaquePointer?

    /// Opens an incremental editing session over `source`.
    ///
    /// - Parameters:
    ///   - source: initial Markdown text.
    ///   - unit: coordinate unit for ``Edit`` offsets and ``Document`` scope queries.
    /// - Throws: ``MarkdownCoreError`` with ``ErrorCode/allocationFailed`` if `source` exceeds wire capacity.
    public init(_ source: String = "", unit: TextUnit = .utf16) throws {
        self.unit = unit
        var copy = source
        let unitCode: UInt8 = unit == .utf8 ? 0 : 1
        let opened = copy.withUTF8 { bytes in
            markdown_core_session_open(bytes.baseAddress, bytes.count, unitCode)
        }
        guard let opened else { throw MarkdownCoreError(code: .allocationFailed) }
        handle = opened
    }

    deinit {
        if let active = handle {
            markdown_core_session_close(active)
        }
    }

    /// Current committed revision number, starting at `1`.
    public var revision: UInt64 {
        guard let active = handle else { return 0 }
        return markdown_core_session_revision(active)
    }

    /// Atomically validates and commits `edits` (counted in ``unit``), returning the committed ``EditDiff``.
    ///
    /// - Parameters:
    ///   - edits: edits to apply against `baseRevision`.
    ///   - baseRevision: expected revision, or `nil` to apply against the current ``revision``.
    /// - Returns: committed text and block change ranges.
    /// - Throws: ``MarkdownCoreError`` when an edit is out of bounds, splits a scalar, overlaps,
    ///   or uses a stale revision.
    @discardableResult
    public func applyEdits(_ edits: [Edit], baseRevision: UInt64? = nil) throws -> EditDiff {
        let active = try requireOpen()
        let base = baseRevision ?? markdown_core_session_revision(active)
        let encoded = try SessionWire.encodeEdits(edits)
        let raw = encoded.withUnsafeBufferPointer { bytes in
            markdown_core_session_edit(active, base, bytes.baseAddress, bytes.count)
        }
        guard let wire = raw else { throw MarkdownCoreError(code: .allocationFailed) }
        defer { markdown_core_wire_free(wire) }
        return try SessionWire.decodeDiff(UnsafePointer(wire))
    }

    /// Materializes the current revision's immutable ``Document`` on demand.
    ///
    /// - Returns: the parsed ``Document`` for the current revision.
    /// - Throws: ``MarkdownCoreError`` if the session is closed or exceeds wire capacity.
    public func document() throws -> Document {
        let active = try requireOpen()
        guard let wire = markdown_core_session_document(active) else {
            throw MarkdownCoreError(code: .allocationFailed)
        }
        defer { markdown_core_wire_free(wire) }
        return Document(record: try WireDecoder.decode(UnsafePointer(wire), unit: unit))
    }

    /// Exports the current revision's full UTF-8 source string on demand.
    ///
    /// - Returns: current Markdown text.
    /// - Throws: ``MarkdownCoreError`` if the session is closed.
    public func text() throws -> String {
        let active = try requireOpen()
        guard let wire = markdown_core_session_text(active) else {
            throw MarkdownCoreError(code: .allocationFailed)
        }
        defer { markdown_core_wire_free(wire) }
        return try SessionWire.decodeText(UnsafePointer(wire))
    }

    /// Releases the underlying native session handle. Idempotent.
    public func close() {
        if let active = handle {
            handle = nil
            markdown_core_session_close(active)
        }
    }

    private func requireOpen() throws -> OpaquePointer {
        guard let active = handle else { throw MarkdownCoreError(code: .sessionClosed) }
        return active
    }
}

private struct SessionWire {
    private let data: UnsafeBufferPointer<UInt8>
    private var offset = 9

    static func encodeEdits(_ edits: [Edit]) throws -> [UInt8] {
        var total = 4
        var utf8Chunks: [[UInt8]] = []
        utf8Chunks.reserveCapacity(edits.count)
        for edit in edits {
            guard edit.start >= 0, edit.end >= 0 else { throw MarkdownCoreError(code: .outOfBounds) }
            let bytes = Array(edit.text.utf8)
            utf8Chunks.append(bytes)
            total += 20 + bytes.count
        }
        var out: [UInt8] = []
        out.reserveCapacity(total)
        appendU32(&out, UInt32(edits.count))
        for (index, edit) in edits.enumerated() {
            let bytes = utf8Chunks[index]
            appendU64(&out, UInt64(edit.start))
            appendU64(&out, UInt64(edit.end))
            appendU32(&out, UInt32(bytes.count))
            out.append(contentsOf: bytes)
        }
        return out
    }

    static func decodeDiff(_ wire: UnsafePointer<UInt8>) throws -> EditDiff {
        let size = UInt32(littleEndian: UnsafeRawPointer(wire + 4).loadUnaligned(as: UInt32.self))
        var reader = SessionWire(data: UnsafeBufferPointer(start: wire, count: Int(size)))
        return try reader.readDiff()
    }

    static func decodeText(_ wire: UnsafePointer<UInt8>) throws -> String {
        let size = UInt32(littleEndian: UnsafeRawPointer(wire + 4).loadUnaligned(as: UInt32.self))
        var reader = SessionWire(data: UnsafeBufferPointer(start: wire, count: Int(size)))
        return try reader.readText()
    }

    private static func appendU32(_ out: inout [UInt8], _ value: UInt32) {
        withUnsafeBytes(of: value.littleEndian) { out.append(contentsOf: $0) }
    }

    private static func appendU64(_ out: inout [UInt8], _ value: UInt64) {
        withUnsafeBytes(of: value.littleEndian) { out.append(contentsOf: $0) }
    }

    private mutating func readDiff() throws -> EditDiff {
        if data[8] == 1 {
            throw MarkdownCoreError(code: WireDecoder.codes[u32()] ?? .kindMismatch)
        }
        let baseRevision = u64()
        let newRevision = u64()
        let editCount = Int(u32())
        var textEdits: [CommittedEdit] = []
        textEdits.reserveCapacity(editCount)
        for _ in 0..<editCount {
            textEdits.append(CommittedEdit(oldRange: bounds(), newRange: bounds()))
        }
        let removed = boundsList()
        let inserted = boundsList()
        let replacedCount = Int(u32())
        var replaced: [ReplacedBounds] = []
        replaced.reserveCapacity(replacedCount)
        for _ in 0..<replacedCount {
            replaced.append(ReplacedBounds(oldSpan: bounds(), newSpan: bounds()))
        }
        let semantic = boundsList()
        return EditDiff(
            baseRevision: baseRevision,
            newRevision: newRevision,
            textEdits: textEdits,
            removed: removed,
            inserted: inserted,
            replaced: replaced,
            semantic: semantic
        )
    }

    private mutating func readText() throws -> String {
        if data[8] == 1 {
            throw MarkdownCoreError(code: WireDecoder.codes[u32()] ?? .kindMismatch)
        }
        let count = Int(u32())
        let first = offset
        offset += count
        // swiftlint:disable:next optional_data_string_conversion
        return String(decoding: data[first..<offset], as: UTF8.self)
    }

    private mutating func boundsList() -> [Bounds] {
        let count = Int(u32())
        var list: [Bounds] = []
        list.reserveCapacity(count)
        for _ in 0..<count { list.append(bounds()) }
        return list
    }

    private mutating func bounds() -> Bounds {
        Bounds(start: u32(), end: u32())
    }

    private mutating func u32() -> UInt32 {
        var value: UInt32 = 0
        for shift in 0..<4 {
            value |= UInt32(data[offset + shift]) << (shift * 8)
        }
        offset += 4
        return value
    }

    private mutating func u64() -> UInt64 {
        var value: UInt64 = 0
        for shift in 0..<8 {
            value |= UInt64(data[offset + shift]) << (shift * 8)
        }
        offset += 8
        return value
    }
}
