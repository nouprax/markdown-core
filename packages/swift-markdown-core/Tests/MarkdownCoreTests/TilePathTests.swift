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

    @Test("a row of a table in more than one tile names its part of the columns")
    func wideRowNamesItsColumns() throws {
        let row = { (cell: String) in String(repeating: cell, count: 70) + "|\n" }
        let session = try Session(row("|h") + row("|-") + row("|c"))
        defer { session.close() }
        let held = try session.snapshot()
        var widths: [Int] = []
        var parts: [ContainerProps?] = []
        var counts: [Int] = []
        for tile in 0..<held.tileCount {
            let read = try held.nodes(inTile: tile)
            guard case .table(let columns) = try #require(read.path.first).props else {
                Issue.record("expected a table")
                return
            }
            widths.append(columns.count)
            parts.append(read.path.count > 1 ? read.path[1].props : nil)
            counts.append(read.nodes.count)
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
