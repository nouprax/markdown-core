import MarkdownCore
import Testing

@Suite("session") struct SessionSuite {
    @Test("incremental UTF-16 and UTF-8 edits match Document.parse and report diffs and error codes")
    func incrementalSessionFlow() throws {
        let initial = "# 🦀 Head\n\nSee [ref].\n\n[ref]: /v1\n"
        let session = try Session(initial)
        #expect(session.unit == .utf16)
        #expect(session.revision == 1)
        #expect(try session.text() == initial)
        #expect(try session.document() == Document.parse(initial))

        // Mid-surrogate offset (offset 3 splits `🦀` at UTF-16 2..4) fails without mutating revision.
        #expect(throwsCode(.outOfBounds) { try session.applyEdits([.insert(at: 3, text: "!")]) })
        #expect(
            throwsCode(.staleRevision) {
                try session.applyEdits([.insert(at: 0, text: "x")], baseRevision: 99)
            }
        )
        #expect(
            throwsCode(.invalidEdit) {
                try session.applyEdits([
                    .replace(start: 0, end: 2, with: "a"),
                    .replace(start: 1, end: 2, with: "b"),
                ])
            }
        )
        #expect(session.revision == 1)

        // Replace `🦀` (UTF-16 2..4) with `Rocket`.
        let diff1 = try session.applyEdits([.replace(start: 2, end: 4, with: "Rocket")])
        #expect(diff1.baseRevision == 1)
        #expect(diff1.newRevision == 2)
        let expectedEdit = CommittedEdit(
            oldRange: Bounds(start: 2, end: 6),
            newRange: Bounds(start: 2, end: 8)
        )
        #expect(diff1.textEdits == [expectedEdit])
        #expect(diff1.replaced.count == 1)

        // Update `[ref]` URL ("# Rocket Head\n\nSee [ref].\n\n[ref]: " = 34 UTF-16 units).
        let diff2 = try session.applyEdits(
            [.replace(start: 34, end: 37, with: "/v2")],
            baseRevision: 2
        )
        #expect(diff2.newRevision == 3)
        #expect(diff2.semantic.count == 1)

        let doc = try session.document()
        #expect(try doc == Document.parse(session.text()))
        #expect(doc.reference(for: "ref")?.dest == .url("/v2"))

        session.close()
        session.close()
        #expect(throwsCode(.sessionClosed) { try session.document() })

        // Explicit UTF-8 unit session.
        let utf8Session = try Session("猫\n\ntail", unit: .utf8)
        #expect(utf8Session.unit == .utf8)
        let utf8Diff = try utf8Session.applyEdits([.replace(start: 0, end: 3, with: "dog")])
        #expect(utf8Diff.newRevision == 2)
        #expect(try utf8Session.text() == "dog\n\ntail")
        #expect(try utf8Session.document() == Document.parse("dog\n\ntail", unit: .utf8))
        utf8Session.close()
    }

    @Test("container-interior edits emit fine-grained diffs and List.tight semantic spans")
    func containerInteriorSessionFlow() throws {
        var lines = ["> [!NOTE] Container"]
        for idx in 0..<200 {
            let num = String(idx)
            let padded = String(repeating: "0", count: max(0, 3 - num.count)) + num
            lines.append("> - item \(padded)")
        }
        let initial = lines.joined(separator: "\n") + "\n"
        let session = try Session(initial, unit: .utf8)
        defer { session.close() }

        let target = "> - item 100"
        let utf8Bytes = Array(initial.utf8)
        let targetBytes = Array(target.utf8)
        let maxStart = utf8Bytes.count - targetBytes.count
        var itemStart = 0
        for pos in 0...maxStart {
            let sliceEnd = pos + targetBytes.count
            if Array(utf8Bytes[pos..<sliceEnd]) == targetBytes {
                itemStart = pos
                break
            }
        }

        let diff1 = try session.applyEdits([
            .replace(
                start: itemStart,
                end: itemStart + targetBytes.count,
                with: "> - item 100 updated"
            )
        ])
        #expect(diff1.replaced.count == 1)
        #expect(diff1.replaced[0].newSpan.end - diff1.replaced[0].newSpan.start < 40)
        #expect(diff1.semantic.isEmpty)
        #expect(try session.document() == Document.parse(session.text(), unit: .utf8))

        let updatedText = try session.text()
        let updatedBytes = Array(updatedText.utf8)
        var afterLine = itemStart
        while afterLine < updatedBytes.count && updatedBytes[afterLine] != UInt8(ascii: "\n") {
            afterLine += 1
        }
        afterLine += 1

        let diff2 = try session.applyEdits([.insert(at: afterLine, text: ">\n")])
        #expect(diff2.semantic.count == 1)
        #expect(diff2.semantic[0].end - diff2.semantic[0].start > 2000)
        #expect(try session.document() == Document.parse(session.text(), unit: .utf8))
    }

    @Test("table row edits emit single-row diffs and alignment edits emit Table semantic spans")
    func tableRowSessionFlow() throws {
        var tblLines = ["| Key | Value |", "| :- | -: |"]
        for idx in 0..<200 {
            let num = String(idx)
            let padded = String(repeating: "0", count: max(0, 3 - num.count)) + num
            tblLines.append("| k\(padded) | \(idx) |")
        }
        let tblDoc = tblLines.joined(separator: "\n") + "\n"
        let tblSession = try Session(tblDoc, unit: .utf8)
        defer { tblSession.close() }

        let rowTarget = "| k100 | 100 |"
        let rowStart = utf8IndexOf(haystack: tblDoc, needle: rowTarget)
        let tblDiff1 = try tblSession.applyEdits([
            .replace(
                start: rowStart,
                end: rowStart + rowTarget.utf8.count,
                with: "| k100 | 999 |"
            )
        ])
        #expect(tblDiff1.replaced.count == 1)
        #expect(tblDiff1.replaced[0].newSpan.end - tblDiff1.replaced[0].newSpan.start < 32)
        #expect(tblDiff1.semantic.isEmpty)
        #expect(try tblSession.document() == Document.parse(tblSession.text(), unit: .utf8))

        let alignTarget = "| :- | -: |"
        let alignStart = try utf8IndexOf(haystack: tblSession.text(), needle: alignTarget)
        let tblDiff2 = try tblSession.applyEdits([
            .replace(
                start: alignStart,
                end: alignStart + alignTarget.utf8.count,
                with: "| -: | :- |"
            )
        ])
        #expect(tblDiff2.semantic.count == 1)
        #expect(tblDiff2.semantic[0].end - tblDiff2.semantic[0].start > 2000)
        #expect(try tblSession.document() == Document.parse(tblSession.text(), unit: .utf8))
    }

    @Test("fenced code line edits emit single-line diffs and CodeBlock semantic spans")
    func fencedCodeSessionFlow() throws {
        var codeLines = ["```rust"]
        for idx in 0..<200 {
            let num = String(idx)
            let padded = String(repeating: "0", count: max(0, 3 - num.count)) + num
            codeLines.append("let v_\(padded) = \(idx);")
        }
        codeLines.append("```")
        let codeDoc = codeLines.joined(separator: "\n") + "\n"
        let codeSession = try Session(codeDoc, unit: .utf8)
        defer { codeSession.close() }

        let codeTarget = "let v_100 = 100;"
        let codeStart = utf8IndexOf(haystack: codeDoc, needle: codeTarget)
        let codeDiff = try codeSession.applyEdits([
            .replace(
                start: codeStart,
                end: codeStart + codeTarget.utf8.count,
                with: "let v_100 = 777;"
            )
        ])
        #expect(codeDiff.replaced.count == 1)
        #expect(codeDiff.replaced[0].newSpan.end - codeDiff.replaced[0].newSpan.start < 32)
        #expect(codeDiff.semantic.count == 1)
        #expect(codeDiff.semantic[0].end - codeDiff.semantic[0].start > 2000)
        #expect(try codeSession.document() == Document.parse(codeSession.text(), unit: .utf8))
    }
}

private func utf8IndexOf(haystack: String, needle: String) -> Int {
    let hay = Array(haystack.utf8)
    let sub = Array(needle.utf8)
    let limit = hay.count - sub.count
    for pos in 0...limit where Array(hay[pos..<(pos + sub.count)]) == sub {
        return pos
    }
    return 0
}

/// Whether `call` throws ``MarkdownCoreError`` with `code`.
private func throwsCode(_ code: ErrorCode, _ call: () throws -> Any?) -> Bool {
    do {
        _ = try call()
        return false
    } catch {
        return (error as? MarkdownCoreError)?.code == code
    }
}
