import Foundation
import Testing

@testable import MarkdownCore

@Suite("tile paths") struct TilePathSuite {
    @Test("the lines of a paragraph and of a setext heading name the block they are lines of")
    func linesNameTheirBlock() throws {
        let session = try Session("one\ntwo\n\nhead\nmore\n===\n")
        defer { session.close() }
        let held = try session.snapshot()
        var props: [[ContainerProps]] = []
        var opens: [[Bool]] = []
        for tile in 0..<held.tileCount {
            let path = try held.nodes(inTile: tile).path
            props.append(path.map(\.props))
            opens.append(path.map { $0.opener != nil })
        }
        #expect(props == [[.paragraph], [.paragraph], [.heading(level: 1)], [.heading(level: 1)]])
        #expect(opens == [[true], [false], [true], [false]])
    }

    @Test("a part of a wide row of a table is read alone and names its part of the columns")
    func wideRowNamesItsColumns() throws {
        let row = { (cell: String) in String(repeating: cell, count: 70) + "|\n" }
        let session = try Session(row("|h") + row("|-") + row("|c"))
        defer { session.close() }
        let held = try session.snapshot()
        #expect(held.tileCount == 3)
        var widths: [Int] = []
        var parts: [ContainerProps?] = []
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
                guard case .table(let columns) = try #require(part.path.first).props else {
                    Issue.record("expected a table")
                    return
                }
                widths.append(columns.count)
                parts.append(part.path.count > 1 ? part.path[1].props : nil)
                counts.append(part.nodes.count)
                read += try held.tokens(inTile: tile, around: part.bounds).map(\.bounds)
                place = part.bounds.end
            }
            // The tokens of the parts are those of the tile.
            #expect(read == tokens.map(\.bounds))
        }
        #expect(widths == [64, 6, 0, 0, 64, 6])
        #expect(
            parts == [
                .tableRow(head: true, column: 0), .tableRow(head: true, column: 64), nil, nil,
                .tableRow(head: false, column: 0), .tableRow(head: false, column: 64),
            ])
        #expect(counts == [64, 6, 0, 0, 64, 6])
    }
}
