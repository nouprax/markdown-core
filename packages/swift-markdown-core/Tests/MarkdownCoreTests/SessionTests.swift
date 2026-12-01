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
