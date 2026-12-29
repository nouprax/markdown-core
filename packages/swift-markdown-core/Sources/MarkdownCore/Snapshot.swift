import MarkdownCoreWire

/// One revision of a ``Session``, held.
///
/// It stays as it is while the session is edited and after the session is
/// closed, and is read from any thread without a lock on the session. Every
/// offset it takes and returns is in the session's ``TextUnit``, but for the
/// span of a node, which is a range of the UTF-8 source wherever the node is
/// from (``unit(at:)`` gives it in the unit). A tile is a run of whole lines
/// that the session reads as one: the tiles of a revision partition its
/// text. The revision is released with the last reference.
public final class Snapshot: @unchecked Sendable {
    /// Coordinate unit of every offset the snapshot takes and returns.
    public let unit: TextUnit
    private let held: OpaquePointer

    init(held: OpaquePointer, unit: TextUnit) {
        self.held = held
        self.unit = unit
    }

    deinit {
        markdown_core_snapshot_close(held)
    }

    /// The revision this snapshot is of.
    public var revision: UInt64 { markdown_core_snapshot_revision(held) }

    /// How many tiles the revision has.
    public var tileCount: Int { Int(markdown_core_snapshot_tile_count(held)) }

    /// Materializes the revision's immutable ``Document``.
    ///
    /// - Throws: ``MarkdownCoreError`` if the document exceeds wire capacity.
    public func document() throws -> Document {
        try message(markdown_core_snapshot_document(held)) {
            Document(record: try WireDecoder.decode($0, unit: unit))
        }
    }

    /// The revision's full source string.
    ///
    /// - Throws: ``MarkdownCoreError`` if the text exceeds wire capacity.
    public func text() throws -> String {
        try message(markdown_core_snapshot_text(held)) { try SessionWire.decodeText($0) }
    }

    /// The index of the tile that holds `offset`: the last tile for the end
    /// of the text, and `nil` past it, inside a character, or in an empty
    /// text.
    public func tile(at offset: Int) -> Int? {
        guard let offset = UInt32(exactly: offset) else { return nil }
        return index(markdown_core_snapshot_tile_at(held, offset))
    }

    /// The offset in the session's ``TextUnit`` of the byte at `offset` of
    /// the UTF-8 source, which is what the span of a node counts: the end of
    /// the text for its length in bytes, and `nil` past it or inside a
    /// character. The span of a node of ``document()`` or of
    /// ``nodes(inTile:)`` is where the node is in the unit from
    /// `unit(at: span.start)` to `unit(at: span.end)`.
    public func unit(at offset: Int) -> Int? {
        guard let offset = UInt32(exactly: offset) else { return nil }
        return index(markdown_core_snapshot_unit_at(held, offset))
    }

    /// The index of the tile of `owner`, as a ``TileDelta`` names it, or
    /// `nil` when the revision has none.
    public func tile(of owner: UInt64) -> Int? {
        index(markdown_core_snapshot_tile_of(held, owner))
    }

    /// The tokens of tile `tile`, which partition it, in source order.
    ///
    /// - Throws: ``MarkdownCoreError`` with ``ErrorCode/outOfBounds`` when
    ///   the revision has no such tile.
    public func tokens(inTile tile: Int) throws -> [Token] {
        let tile = try checked(tile)
        return try message(markdown_core_snapshot_tile_tokens(held, tile)) { try WireDecoder.decodeTokens($0) }
    }

    /// What tile `tile` adds to the document.
    ///
    /// - Throws: ``MarkdownCoreError`` with ``ErrorCode/outOfBounds`` when
    ///   the revision has no such tile.
    public func nodes(inTile tile: Int) throws -> TileNodes {
        let tile = try checked(tile)
        return try message(markdown_core_snapshot_tile_nodes(held, tile)) {
            try WireDecoder.decodeTile($0, unit: unit)
        }
    }

    /// The tokens of the part of tile `tile` that
    /// ``nodes(inTile:around:)`` reads for `bounds`, which partition that
    /// part, in source order. A partner that is a token is an index among
    /// these.
    ///
    /// - Throws: ``MarkdownCoreError`` with ``ErrorCode/outOfBounds`` when
    ///   the revision has no such tile or `bounds` are not in it.
    public func tokens(inTile tile: Int, around bounds: Bounds) throws -> [Token] {
        let tile = try checked(tile)
        return try message(markdown_core_snapshot_tile_tokens_in(held, tile, bounds.start, bounds.end)) {
            try WireDecoder.decodeTokens($0)
        }
    }

    /// What a part of tile `tile` adds to the document: the least part that
    /// is read alone and holds `bounds`, which are in the tile. Its bounds
    /// tell which part that is, and its path what is around it: the
    /// containers of the tile, and each node of the tile that the part is
    /// inside. Cost follows the part, not the tile.
    ///
    /// - Throws: ``MarkdownCoreError`` with ``ErrorCode/outOfBounds`` when
    ///   the revision has no such tile or `bounds` are not in it.
    public func nodes(inTile tile: Int, around bounds: Bounds) throws -> TileNodes {
        let tile = try checked(tile)
        return try message(markdown_core_snapshot_tile_nodes_in(held, tile, bounds.start, bounds.end)) {
            try WireDecoder.decodeTile($0, unit: unit)
        }
    }

    /// The delimiter that token `token` of tile `tile` pairs with, or `nil`
    /// when it pairs with none.
    public func partner(ofToken token: Int, inTile tile: Int) -> TokenPlace? {
        guard let tile = UInt32(exactly: tile), let token = UInt32(exactly: token) else { return nil }
        let found = markdown_core_snapshot_partner_of(held, tile, token)
        return found == UInt64.max ? nil : TokenPlace(tile: Int(found >> 32), token: Int(found & 0xffff_ffff))
    }

    /// The whole of the container at index `depth` of the path of tile
    /// `tile`, or `nil` when there is none.
    public func containerBounds(inTile tile: Int, depth: Int) -> Bounds? {
        guard let tile = UInt32(exactly: tile), let depth = UInt16(exactly: depth) else { return nil }
        let found = markdown_core_snapshot_container_bounds(held, tile, depth)
        return found == UInt64.max ? nil : Bounds(start: UInt32(found >> 32), end: UInt32(found & 0xffff_ffff))
    }

    /// Zero-based table column index of the cell containing `offset` inside
    /// `tile`, or `nil` when `offset` is not inside a table cell of `tile`.
    public func cellColumn(inTile tile: Int, at offset: Int) -> Int? {
        guard let tile = UInt32(exactly: tile), let offset = UInt32(exactly: offset) else { return nil }
        return index(markdown_core_snapshot_cell_column_at(held, tile, offset))
    }

    /// Full logical column list of the enclosing table when `tile` belongs to a
    /// table, or `nil` when `tile` is outside any table.
    ///
    /// - Throws: ``MarkdownCoreError`` with ``ErrorCode/outOfBounds`` when
    ///   the revision has no such tile.
    public func tableColumns(inTile tile: Int) throws -> [TableColumn]? {
        let tile = try checked(tile)
        return try message(markdown_core_snapshot_table_columns(held, tile)) {
            try WireDecoder.decodeTableColumns($0)?.columns
        }
    }

    /// Zero-based starting column index and column slice for the part of `tile`
    /// read around `bounds`, or `nil` when that part is outside any table.
    ///
    /// - Throws: ``MarkdownCoreError`` with ``ErrorCode/outOfBounds`` when
    ///   the revision has no such tile or `bounds` are not in it.
    public func tableColumns(inTile tile: Int, around bounds: Bounds) throws -> PartTableColumns? {
        let tile = try checked(tile)
        return try message(markdown_core_snapshot_part_table_columns(held, tile, bounds.start, bounds.end)) {
            try WireDecoder.decodeTableColumns($0)
        }
    }

    /// `tile` as the C ABI counts tiles.
    private func checked(_ tile: Int) throws -> UInt32 {
        guard let tile = UInt32(exactly: tile) else { throw MarkdownCoreError(code: .outOfBounds) }
        return tile
    }

    /// An index the C ABI returned, or `nil` for its `UINT32_MAX`.
    private func index(_ found: UInt32) -> Int? {
        found == UInt32.max ? nil : Int(found)
    }

    /// Reads one message and releases it.
    private func message<Value>(
        _ wire: UnsafeMutablePointer<UInt8>?,
        _ read: (UnsafePointer<UInt8>) throws -> Value
    ) throws -> Value {
        guard let wire else { throw MarkdownCoreError(code: .allocationFailed) }
        defer { markdown_core_wire_free(wire) }
        return try read(UnsafePointer(wire))
    }
}
