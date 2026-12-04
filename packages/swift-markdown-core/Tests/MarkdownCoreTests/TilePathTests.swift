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
}
