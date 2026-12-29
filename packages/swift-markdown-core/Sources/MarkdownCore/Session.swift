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

/// A committed edit: the range it replaced in the text before the batch and the
/// range it gave in the text after it, both in the session's ``TextUnit``.
public struct CommittedEdit: Sendable, Hashable {
    /// Replaced range in the base revision.
    public let oldRange: Bounds
    /// Inserted range in the new revision.
    public let newRange: Bounds

    /// Creates a committed edit record.
    public init(oldRange: Bounds, newRange: Bounds) {
        self.oldRange = oldRange
        self.newRange = newRange
    }
}

/// Why a tile is listed in an ``EditDiff``: a set of causes.
public struct Causes: OptionSet, Sendable, Hashable {
    /// The causes as bits, as the wire carries them.
    public let rawValue: UInt8

    /// Creates a set of causes from its bits.
    public init(rawValue: UInt8) {
        self.rawValue = rawValue
    }

    /// Source inside the tile changed.
    public static let text = Causes(rawValue: 1)
    /// What the tile contributes (its nodes, its share of a split leaf, its
    /// container openers or its tokens) changed.
    public static let structure = Causes(rawValue: 2)
    /// A definition one of the tile's hosts looks up appeared, went or
    /// resolves to another target.
    public static let reference = Causes(rawValue: 4)
}

/// Which shell fields of an enclosing container changed in a ``ContainerDelta``.
public struct ShellFields: OptionSet, Sendable, Hashable {
    /// The altered fields as bits, as the wire carries them.
    public let rawValue: UInt8

    /// Creates a set of shell fields from its bits.
    public init(rawValue: UInt8) {
        self.rawValue = rawValue
    }

    /// The container's anchor changed.
    public static let anchor = ShellFields(rawValue: 1)
    /// The container's attributes changed.
    public static let attributes = ShellFields(rawValue: 2)
    /// A callout's variant or fold state changed.
    public static let callout = ShellFields(rawValue: 4)
    /// A fenced code block's info or language changed.
    public static let codeInfo = ShellFields(rawValue: 8)
    /// Whether a fenced container is closed by a closing fence changed.
    public static let closed = ShellFields(rawValue: 16)
    /// Whether a list is tight or loose changed.
    public static let tight = ShellFields(rawValue: 32)
    /// A table's column count or alignments changed.
    public static let columns = ShellFields(rawValue: 64)
    /// A heading's level changed.
    public static let level = ShellFields(rawValue: 128)
}

/// One enclosing container shell whose properties changed in an ``EditDiff``.
public struct ContainerDelta: Sendable, Hashable {
    /// The owner identity of the container's opening piece.
    public let openerOwner: UInt64
    /// The container's full span in the new revision, in the session's ``TextUnit``.
    public let bounds: Bounds
    /// The container's nesting depth in its tiles' paths.
    public let depth: UInt16
    /// Every shell field that changed on the container.
    public let alteredFields: ShellFields

    /// Creates a container delta value.
    public init(openerOwner: UInt64, bounds: Bounds, depth: UInt16, alteredFields: ShellFields) {
        self.openerOwner = openerOwner
        self.bounds = bounds
        self.depth = depth
        self.alteredFields = alteredFields
    }
}

/// One changed tile of an ``EditDiff``.
public struct TileDelta: Sendable, Hashable {
    /// The tile's identity, the same before and after the batch.
    public let owner: UInt64
    /// Where the tile was in the base revision; `nil` for an inserted tile.
    public let before: Bounds?
    /// Where the tile is in the new revision; `nil` for a removed tile.
    public let after: Bounds?
    /// Disjoint parts of `after` that do not read as they did, which
    /// ``Snapshot/nodes(inTile:around:)`` and
    /// ``Snapshot/tokens(inTile:around:)`` read alone: what the tile holds
    /// outside them reads as it did, but for where it is. Empty for a removed
    /// tile.
    public let touchedParts: [Bounds]
    /// Every cause that holds for the tile.
    public let causes: Causes

    /// Creates a tile delta value.
    public init(
        owner: UInt64,
        before: Bounds?,
        after: Bounds?,
        touchedParts: [Bounds],
        causes: Causes
    ) {
        self.owner = owner
        self.before = before
        self.after = after
        self.touchedParts = touchedParts
        self.causes = causes
    }
}

/// What ``Session/applyEdits(_:baseRevision:)`` committed: the text edits,
/// every tile that is not what it was, and every enclosing container whose
/// shell fields changed. A tile that is not listed is unchanged except for the
/// shift ``textEdits`` gives.
public struct EditDiff: Sendable, Hashable {
    /// Revision before the edit batch.
    public let baseRevision: UInt64
    /// Revision after the edit batch.
    public let newRevision: UInt64
    /// Effective text edits, in the session's ``TextUnit``.
    public let textEdits: [CommittedEdit]
    /// The changed tiles, ordered by new position, then old.
    public let tiles: [TileDelta]
    /// Enclosing container shells whose properties changed.
    public let containers: [ContainerDelta]

    /// Creates an edit diff value.
    public init(
        baseRevision: UInt64,
        newRevision: UInt64,
        textEdits: [CommittedEdit],
        tiles: [TileDelta],
        containers: [ContainerDelta]
    ) {
        self.baseRevision = baseRevision
        self.newRevision = newRevision
        self.textEdits = textEdits
        self.tiles = tiles
        self.containers = containers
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
    ///   - profile: the dialect the session reads.
    /// - Throws: ``MarkdownCoreError`` with ``ErrorCode/allocationFailed`` if `source` exceeds wire
    ///   capacity, or with ``ErrorCode/invalidProfile`` if `profile` is refused.
    public init(_ source: String = "", unit: TextUnit = .utf16, profile: Profile = .core) throws {
        self.unit = unit
        var copy = source
        let unitCode: UInt8 = unit == .utf8 ? 0 : 1
        var opened: OpaquePointer?
        let refused = profile.withCodes { enable, disable in
            copy.withUTF8 { bytes in
                markdown_core_session_open_with_profile(
                    bytes.baseAddress,
                    bytes.count,
                    unitCode,
                    profile.base.rawValue,
                    enable.baseAddress,
                    enable.count,
                    disable.baseAddress,
                    disable.count,
                    &opened
                )
            }
        }
        if let refused {
            defer { markdown_core_wire_free(refused) }
            throw WireDecoder.failure(UnsafePointer(refused))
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

    /// Reads the whole document under `profile`, returning the committed ``EditDiff``: the tiles
    /// that are not what they were, and none when `profile` is the session's own.
    ///
    /// - Parameters:
    ///   - profile: the dialect the session reads from now on.
    ///   - baseRevision: expected revision, or `nil` to switch at the current ``revision``.
    /// - Throws: ``MarkdownCoreError`` with ``ErrorCode/invalidProfile`` if `profile` is refused,
    ///   which leaves the session as it was, or when the revision is stale.
    @discardableResult
    public func setProfile(_ profile: Profile, baseRevision: UInt64? = nil) throws -> EditDiff {
        let active = try requireOpen()
        let base = baseRevision ?? markdown_core_session_revision(active)
        let raw = profile.withCodes { enable, disable in
            markdown_core_session_set_profile(
                active,
                base,
                profile.base.rawValue,
                enable.baseAddress,
                enable.count,
                disable.baseAddress,
                disable.count
            )
        }
        guard let wire = raw else { throw MarkdownCoreError(code: .allocationFailed) }
        defer { markdown_core_wire_free(wire) }
        return try SessionWire.decodeDiff(UnsafePointer(wire))
    }

    /// Holds the current revision, in O(1). The ``Snapshot`` stays as it is while the session is
    /// edited and after it is closed.
    ///
    /// - Throws: ``MarkdownCoreError`` if the session is closed.
    public func snapshot() throws -> Snapshot {
        let active = try requireOpen()
        guard let held = markdown_core_session_snapshot(active) else {
            throw MarkdownCoreError(code: .allocationFailed)
        }
        return Snapshot(held: held, unit: unit)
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
