import MarkdownCore
import Testing

@Suite("scope") struct ScopeSuite {
    @Test("scopes count columns in the document's unit, across CRLF")
    func units() throws {
        let source = "é🚀\r\nx"
        let wide = try Document.parse(source, unit: .utf8)
        let narrow = try Document.parse(source)
        #expect(wide.unit == .utf8 && narrow.unit == .utf16)
        // The unit is how positions are counted, not what was parsed.
        #expect(wide == narrow)
        // The first text's start and end columns, then the soft break's
        // start; the soft break, the whole CRLF, ends at column 0 of line 2.
        let cases: [(Document, [Int32])] = [(wide, [1, 6, 7]), (narrow, [1, 3, 4])]
        for (document, columns) in cases {
            let paragraph = try #require(document.content.first as? Paragraph)
            #expect(
                try scope(of: paragraph.content[0], in: document, source: source)
                    == Scope(start: Position(line: 1, column: columns[0]), end: Position(line: 1, column: columns[1]))
            )
            #expect(
                try scope(of: paragraph.content[1], in: document, source: source)
                    == Scope(start: Position(line: 1, column: columns[2]), end: Position(line: 2, column: 0))
            )
            #expect(
                try scope(of: paragraph.content[2], in: document, source: source)
                    == Scope(start: Position(line: 2, column: 1), end: Position(line: 2, column: 1))
            )
            #expect(
                try scope(of: document, in: document, source: source)
                    == Scope(start: Position(line: 1, column: 1), end: Position(line: 2, column: 1))
            )
        }
    }

    @Test("a position names a byte of its line at a scalar boundary, and finds the last node holding it")
    func hitTesting() throws {
        let source = "é🚀\r\nx"
        // Ids: 1 document, 2 paragraph, 3 "é🚀", 4 the soft break (the
        // CRLF), 5 "x". Zero is no node.
        let expected: [(TextUnit, [UInt64])] = [
            (.utf8, [3, 0, 3, 0, 0, 0, 4, 4, 0]),
            (.utf16, [3, 3, 0, 4, 4, 0, 0, 0, 0]),
        ]
        for (unit, ids) in expected {
            let document = try Document.parse(source, unit: unit)
            let found = try (1...Int32(ids.count)).map { column in
                try document.node(at: Position(line: 1, column: column), in: source)?.id.value ?? 0
            }
            #expect(found == ids, "\(unit)")
            #expect(try document.node(at: Position(line: 2, column: 1), in: source)?.id.value == 5)
            #expect(try document.node(at: Position(line: 2, column: 2), in: source) == nil)
            #expect(try document.node(at: Position(line: 3, column: 1), in: source) == nil)
        }
    }

    @Test(
        "a line or column below 1 is out of bounds",
        arguments: [(0, 1), (1, 0), (-1, 1), (1, -1), (Int32.min, Int32.min)] as [(Int32, Int32)]
    )
    func positionBelowOne(line: Int32, column: Int32) throws {
        let source = "a\n"
        let document = try Document.parse(source)
        #expect(outOfBounds { try document.node(at: Position(line: line, column: column), in: source) })
    }

    @Test("a source that ends before the node does is out of bounds for its scope and dump")
    func shortSource() throws {
        let source = "a\n\nb\u{E9}\n"
        let document = try Document.parse(source)
        let last = try #require(document.content.last as? Paragraph)
        // The last paragraph ends after "é", byte 6; the document does too,
        // since its range ends at its last content.
        for short in ["a\n\nb", "a\n\n", ""] {
            #expect(outOfBounds { try document.scope(of: last, in: short) })
            #expect(outOfBounds { try document.dump(last, in: short) })
            #expect(outOfBounds { try document.dump(in: short) })
        }
        // A source that covers the node answers, whatever follows it.
        let covering = "a\n\nb\u{E9}"
        #expect(
            try document.scope(of: last, in: covering)
                == Scope(start: Position(line: 3, column: 1), end: Position(line: 3, column: 2))
        )
        #expect(try document.dump(in: covering) == document.dump(in: source))
    }

    @Test("a node's span is one range of the source, from its first byte to past its last")
    func spans() throws {
        let source = "> a *b\n> c* d\n"
        let document = try Document.parse(source)
        let callout = try #require(document.content.first as? Callout)
        let block = try #require(callout.content.first as? Paragraph)
        let emphasis = try #require(block.content[1] as? Emphasis)
        func place(_ start: (Int32, Int32), _ end: (Int32, Int32)) -> Scope {
            Scope(start: Position(line: start.0, column: start.1), end: Position(line: end.0, column: end.1))
        }
        // The paragraph's span starts after the first quote marker and holds
        // the second, which falls between its first and last bytes.
        #expect(block.span == Bounds(start: 2, end: 13))
        #expect(try document.scope(of: block, in: source) == place((1, 3), (2, 6)))
        #expect(emphasis.span == Bounds(start: 4, end: 11))
        #expect(try document.scope(of: emphasis, in: source) == place((1, 5), (2, 4)))
        // A byte inside a span is held by the node, the marker too.
        #expect(try document.node(at: Position(line: 2, column: 1), in: source)?.isEqual(emphasis) == true)
        #expect(try document.node(at: Position(line: 2, column: 4), in: source)?.isEqual(emphasis) == true)
        // A subtree's dump draws it from its own level.
        #expect(
            try document.dump(emphasis, in: source)
                == "Emphasis scope=1:5..2:4 anchor=null attributes={} children=3\n"
                + "├── Text scope=1:6..1:6 anchor=null attributes={} literal=\"b\" children=0\n"
                + "├── SoftBreak scope=1:7..2:0 anchor=null attributes={} children=0\n"
                + "└── Text scope=2:3..2:3 anchor=null attributes={} literal=\"c\" children=0\n"
        )
        // A continuation indent moves the spans after it.
        let wider = try Document.parse("> a *b\n>  c* d\n")
        let moved = try #require((wider.content.first as? Callout)?.content.first as? Paragraph)
        #expect(moved.span == Bounds(start: 2, end: 14))
        #expect(moved != block)
        #expect(moved.content[1].span == Bounds(start: 4, end: 12))
        #expect(!moved.content[1].isEqual(emphasis))
    }

    @Test("a block in a container spans its lines and the markers between them")
    func containedLines() throws {
        let source = "> ```\n> x\n> ```\n"
        let document = try Document.parse(source)
        let callout = try #require(document.content.first as? Callout)
        let code = try #require(callout.content.first as? CodeBlock)
        #expect(code.literal == "x\n")
        #expect(code.span == Bounds(start: 2, end: 15))
        #expect(
            try document.scope(of: code, in: source)
                == Scope(start: Position(line: 1, column: 3), end: Position(line: 3, column: 5))
        )
        #expect(try document.node(at: Position(line: 2, column: 1), in: source)?.isEqual(code) == true)
        #expect(try document.node(at: Position(line: 2, column: 3), in: source)?.isEqual(code) == true)
    }

    @Test("each node has its span, a callout's title nodes included")
    func eachNodeHasASpan() throws {
        let source = "> [!NOTE] Ti*t*le\n> x\n"
        let document = try Document.parse(source)
        let callout = try #require(document.content.first as? Callout)
        #expect(document.span == Bounds(start: 0, end: 21))
        #expect(callout.span == Bounds(start: 0, end: 21))
        let title = try #require(callout.title)
        let emphasis = try #require(title[1] as? Emphasis)
        #expect(title[0].span == Bounds(start: 10, end: 12))
        #expect(emphasis.span == Bounds(start: 12, end: 15))
        #expect(emphasis.content[0].span == Bounds(start: 13, end: 14))
        #expect(title[2].span == Bounds(start: 15, end: 17))
        let block = try #require(callout.content.first as? Paragraph)
        #expect(block.span == Bounds(start: 20, end: 21))
        #expect(block.content[0].span == Bounds(start: 20, end: 21))
        #expect(
            try document.scope(of: emphasis, in: source)
                == Scope(start: Position(line: 1, column: 13), end: Position(line: 1, column: 15))
        )

        // The fence's span ends before its line terminator.
        let fenced = "```\nx\n```\n---\n"
        let blocks = try Document.parse(fenced)
        let code = try #require(blocks.content[0] as? CodeBlock)
        let rule = try #require(blocks.content[1] as? ThematicBreak)
        #expect(code.span == Bounds(start: 0, end: 9))
        #expect(rule.span == Bounds(start: 10, end: 13))
        #expect(
            try blocks.scope(of: rule, in: fenced)
                == Scope(start: Position(line: 4, column: 1), end: Position(line: 4, column: 3))
        )
    }

    @Test("a table's rows span their own lines, the delimiter row no row's")
    func tableRows() throws {
        let source = "| h |\n| - |\n| a |\n| b |\n"
        let document = try Document.parse(source)
        let table = try #require(document.content.first as? Table)
        func place(_ start: (Int32, Int32), _ end: (Int32, Int32)) -> Scope {
            Scope(start: Position(line: start.0, column: start.1), end: Position(line: end.0, column: end.1))
        }
        #expect(table.head[0].span == Bounds(start: 0, end: 5))
        #expect(table.content[0].span == Bounds(start: 12, end: 17))
        #expect(table.content[1].span == Bounds(start: 18, end: 23))
        #expect(try document.scope(of: table.head[0], in: source) == place((1, 1), (1, 5)))
        #expect(try document.scope(of: table.content[0], in: source) == place((3, 1), (3, 5)))
        #expect(try document.scope(of: table.content[1], in: source) == place((4, 1), (4, 5)))
        #expect(try document.node(at: Position(line: 4, column: 1), in: source)?.isEqual(table.content[1]) == true)
        // The dump still draws each group's line.
        #expect(
            try document.dump(table, in: source).contains(
                "└── TableBody children=2\n"
                    + "    ├── TableRow scope=3:1..3:5 anchor=null attributes={} children=1\n"
            )
        )
    }

    @Test("an empty document and a lone line terminator are 1:1..1:0 and hold no byte", arguments: ["", "\n"])
    func empty(source: String) throws {
        for unit in [TextUnit.utf8, .utf16] {
            let document = try Document.parse(source, unit: unit)
            #expect(
                try scope(of: document, in: document, source: source)
                    == Scope(start: Position(line: 1, column: 1), end: Position(line: 1, column: 0))
            )
            #expect(try document.node(at: Position(line: 1, column: 1), in: source) == nil)
        }
    }
}

/// Whether `call` throws the library's error with ``ErrorCode/outOfBounds``.
private func outOfBounds(_ call: () throws -> Any?) -> Bool {
    do {
        _ = try call()
        return false
    } catch {
        return (error as? MarkdownCoreError)?.code == .outOfBounds
    }
}
