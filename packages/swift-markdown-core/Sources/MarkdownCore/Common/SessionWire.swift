/// MCB4 encoder for incoming ``Edit`` batches and decoder for status `2`
/// (``EditDiff``) and status `3` (session text) messages.
struct SessionWire {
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
            throw WireDecoder.failure(data)
        }
        let baseRevision = u64()
        let newRevision = u64()
        let editCount = Int(u32())
        var textEdits: [CommittedEdit] = []
        textEdits.reserveCapacity(editCount)
        for _ in 0..<editCount {
            textEdits.append(CommittedEdit(oldRange: bounds(), newRange: bounds()))
        }
        let tileCount = Int(u32())
        var tiles: [TileDelta] = []
        tiles.reserveCapacity(tileCount)
        for _ in 0..<tileCount {
            tiles.append(readTileDelta())
        }
        let containerCount = Int(u32())
        var containers: [ContainerDelta] = []
        containers.reserveCapacity(containerCount)
        for _ in 0..<containerCount {
            containers.append(readContainerDelta())
        }
        return EditDiff(
            baseRevision: baseRevision,
            newRevision: newRevision,
            textEdits: textEdits,
            tiles: tiles,
            containers: containers
        )
    }

    private mutating func readTileDelta() -> TileDelta {
        let owner = u64()
        let before = flag() ? bounds() : nil
        let here = flag()
        let after = here ? bounds() : nil
        var touchedParts: [Bounds] = []
        if here {
            let partCount = Int(u32())
            touchedParts.reserveCapacity(partCount)
            for _ in 0..<partCount {
                touchedParts.append(bounds())
            }
        }
        let causes = Causes(rawValue: byte())
        return TileDelta(
            owner: owner,
            before: before,
            after: after,
            touchedParts: touchedParts,
            causes: causes
        )
    }

    private mutating func readContainerDelta() -> ContainerDelta {
        let openerOwner = u64()
        let whole = bounds()
        let depth = u16()
        let alteredFields = ShellFields(rawValue: byte())
        return ContainerDelta(
            openerOwner: openerOwner,
            bounds: whole,
            depth: depth,
            alteredFields: alteredFields
        )
    }

    private mutating func readText() throws -> String {
        if data[8] == 1 {
            throw WireDecoder.failure(data)
        }
        let count = Int(u32())
        let first = offset
        offset += count
        // swiftlint:disable:next optional_data_string_conversion
        return String(decoding: data[first..<offset], as: UTF8.self)
    }

    private mutating func byte() -> UInt8 {
        let value = data[offset]
        offset += 1
        return value
    }

    private mutating func flag() -> Bool {
        byte() != 0
    }

    private mutating func bounds() -> Bounds {
        Bounds(start: u32(), end: u32())
    }

    private mutating func u16() -> UInt16 {
        let low = UInt16(data[offset])
        let high = UInt16(data[offset + 1]) << 8
        offset += 2
        return low | high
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
