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
                #expect(head.slot == 0 && head.closed)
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

    @Test("a part of a wide row of a table is read alone")
    func wideRowPartsReadAlone() throws {
        let row = { (cell: String) in String(repeating: cell, count: 700) + "|\n" }
        let session = try Session(row("|h") + row("|-") + row("|c"))
        defer { session.close() }
        let held = try session.snapshot()
        #expect(held.tileCount == 3)
        var slots: [Int?] = []
        var counts: [Int] = []
        for tile in 0..<held.tileCount {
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
                #expect(table.columns.isEmpty)
                let row = part.path.count > 1 ? part.path[1] : nil
                #expect(row == nil || row?.shell is TableRow)
                slots.append(row.map { _ in head.slot })
                counts.append(part.nodes.count)
                read += try held.tokens(inTile: tile, around: part.bounds).map(\.bounds)
                place = part.bounds.end
            }
            // The tokens of the parts are those of the tile.
            #expect(read == tokens.map(\.bounds))
        }
        #expect(zip(slots, counts).contains { $0 == 0 && $1 > 0 && $1 < 700 })
        #expect(zip(slots, counts).contains { $0 == 1 && $1 > 0 && $1 < 700 })
    }

    @Test("table columns and cell indices are queried on demand per tile and per part")
    func tableColumnsAndCellIndicesReadOnDemand() throws {
        let flows: [Flow] = [.none, .left, .center, .right]
        let cells = [" --- |", " :--- |", " :---: |", " ---: |"]
        let header = "|" + (0..<160).map { " 🦀\($0) |" }.joined()
        let delim = "|" + (0..<160).map { cells[$0 % 4] }.joined()
        let body = "|" + (0..<160).map { " c\($0) |" }.joined()
        let source = "# Intro\n\n\(header)\n\(delim)\n\(body)\n"
        let expected = (0..<160).map { TableColumn(flow: flows[$0 % 4]) }

        let session = try Session(source)
        defer { session.close() }
        let held = try session.snapshot()
        #expect(try held.tableColumns(inTile: 0) == nil)
        #expect(try held.tableColumns(inTile: 0, around: Bounds(start: 0, end: 1)) == nil)
        #expect(held.cellColumn(inTile: 0, at: 0) == nil)

        var sawSubPart = false
        var sawColumn = false
        for tile in 1..<held.tileCount {
            guard let cols = try held.tableColumns(inTile: tile) else { continue }
            #expect(cols == expected)
            let whole = try held.nodes(inTile: tile)
            var place = whole.bounds.start
            while place < whole.bounds.end {
                let part = try held.nodes(inTile: tile, around: Bounds(start: place, end: place))
                let partCols = try #require(try held.tableColumns(inTile: tile, around: part.bounds))
                if partCols.columns.count < expected.count { sawSubPart = true }
                let endCol = partCols.startColumn + partCols.columns.count
                #expect(partCols.columns == Array(expected[partCols.startColumn..<endCol]))
                if let colAt = held.cellColumn(inTile: tile, at: Int(place + 2)) {
                    sawColumn = true
                    #expect(colAt >= partCols.startColumn && colAt < endCol)
                }
                place = part.bounds.end
            }
        }
        #expect(sawSubPart)
        #expect(sawColumn)
        #expect((try? held.tableColumns(inTile: held.tileCount)) == nil)
        #expect((try? held.tableColumns(inTile: 0, around: Bounds(start: 5, end: 2))) == nil)
    }

    @Test("a table cell split across pieces resolves its column at every interior offset")
    func splitWideCellResolvesColumnAcrossPieces() throws {
        let wide = String(repeating: "a", count: 1100)
        let session = try Session("| \(wide) | x |\n|:---|---:|\n")
        defer { session.close() }
        let held = try session.snapshot()
        #expect(held.cellColumn(inTile: 0, at: 0) == nil)
        #expect(held.cellColumn(inTile: 0, at: 2) == 0)
        #expect(held.cellColumn(inTile: 0, at: 600) == 0)
        #expect(held.cellColumn(inTile: 0, at: 1102) == 0)
        #expect(held.cellColumn(inTile: 0, at: 1103) == nil)
        #expect(held.cellColumn(inTile: 0, at: 1105) == 1)
    }
}
