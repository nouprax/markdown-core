import Foundation
import Testing

@testable import MarkdownCore

@Suite("tile paths") struct TilePathSuite {
    @Test("the lines of a paragraph and of a setext heading name the block they are lines of")
    func linesNameTheirBlock() throws {
        let session = try Session("one\ntwo\n\nhead\nmore\n===\n")
        defer { session.close() }
        let held = try session.snapshot()
        var levels: [[Int]] = []
        var opens: [[Bool]] = []
        for tile in 0..<held.tileCount {
            let read = try held.nodes(inTile: tile)
            // The node of a head holds no node, tells no place, and no more
            // than its fields.
            for head in read.path {
                let span = head.shell.span
                #expect(span.start == 0 && span.end == 0)
                #expect(head.slot == 0 && head.offset == nil && head.closed)
            }
            levels.append(
                read.path.map { head in
                    if let lines = head.shell as? Paragraph { return lines.content.isEmpty ? 0 : -1 }
                    if let lines = head.shell as? Heading { return lines.content.isEmpty ? Int(lines.level) : -1 }
                    return -1
                }
            )
            opens.append(read.path.map { $0.opener != nil })
        }
        #expect(levels == [[0], [0], [1], [1]])
        #expect(opens == [[true], [false], [true], [false]])
    }

    @Test("a part of a wide row of a table is read alone and names its part of the columns")
    func wideRowNamesItsColumns() throws {
        let row = { (cell: String) in String(repeating: cell, count: 700) + "|\n" }
        let session = try Session(row("|h") + row("|-") + row("|c"))
        defer { session.close() }
        let held = try session.snapshot()
        #expect(held.tileCount == 3)
        var widths: [Int] = []
        var parts: [[Int]?] = []
        var counts: [Int] = []
        for tile in 0..<held.tileCount {
            // A tile is a whole line: the row is one node of it.
            let whole = try held.nodes(inTile: tile)
            #expect(whole.path.count == 1)
            #expect(try held.nodes(inTile: tile, around: whole.bounds) == whole)
            let tokens = try held.tokens(inTile: tile)
            #expect(try held.tokens(inTile: tile, around: whole.bounds) == tokens)
            let past = Bounds(start: whole.bounds.start, end: whole.bounds.end + 1)
            #expect((try? held.nodes(inTile: tile, around: past)) == nil)
            var read: [Bounds] = []
            var place = whole.bounds.start
            while place < whole.bounds.end {
                let part = try held.nodes(inTile: tile, around: Bounds(start: place, end: place))
                #expect(part.bounds.start == place)
                let head = try #require(part.path.first)
                let table = try #require(head.shell as? Table)
                widths.append(table.columns.count)
                let row = part.path.count > 1 ? part.path[1] : nil
                #expect(row == nil || row?.shell is TableRow)
                parts.append(row.map { [head.slot, $0.offset ?? -1] })
                counts.append(part.nodes.count)
                read += try held.tokens(inTile: tile, around: part.bounds).map(\.bounds)
                place = part.bounds.end
            }
            // The tokens of the parts are those of the tile.
            #expect(read == tokens.map(\.bounds))
        }
        #expect(widths == [256, 256, 188, 0, 0, 0, 256, 256, 188])
        #expect(
            parts == [
                [0, 0], [0, 256], [0, 512], nil, nil, nil,
                [1, 0], [1, 256], [1, 512],
            ]
        )
        #expect(counts == [256, 256, 188, 0, 0, 0, 256, 256, 188])
    }
}
