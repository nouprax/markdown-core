import Foundation
import Testing

@testable import MarkdownCore

@Suite("profiles") struct ProfileSuite {
    @Test("a profile chooses the features a session reads")
    func profilesChooseFeatures() throws {
        #expect(try first("==m==\n", .core) is Mark)
        #expect(try first("==m==\n", .commonMark) is Text)
        #expect(try first("==m==\n", Profile.commonMark.enabling(.marks)) is Mark)
        #expect(try first("==m==\n", Profile.core.disabling(.marks)) is Text)
        #expect(try first("~~s~~\n", Profile.core.disabling(.marks)) is Strikethrough)
        // A run beside punctuation opens and closes in the core profile alone.
        #expect(try first("**猫。**猫\n", .core) is Strong)
        #expect(try first("**猫。**猫\n", .commonMark) is Text)
        #expect(try first("**猫。**猫\n", Profile.commonMark.enabling(.looseFlanks)) is Strong)

        // A profile is a value.
        #expect(Profile.commonMark.base == .commonMark)
        #expect(Profile.core.enable.isEmpty)
        #expect(Profile.core.disabling(.marks, .marks).disable == [.marks])
        #expect(Profile.core.disabling(.marks) == Profile.core.disabling(.marks))
        #expect(Profile.core != Profile.commonMark)
    }

    @Test("each refused profile names its refusal and its features")
    func refusedProfilesNameTheirRefusal() throws {
        let features = Feature.allCases
        #expect(features.count == 23)
        var refused = 0
        for start in [Profile.core, Profile.commonMark] {
            var choices: [(enable: [Feature], disable: [Feature])] = []
            for feature in features {
                choices.append(([feature], []))
                choices.append(([], [feature]))
                choices.append(([feature], [feature]))
                for required in feature.requires {
                    choices.append(([feature], [required]))
                    choices.append(([feature, required], []))
                    choices.append(([], [feature, required]))
                    choices.append(([required], [feature]))
                }
            }
            for choice in choices {
                var profile = start
                for feature in choice.enable { profile = profile.enabling(feature) }
                for feature in choice.disable { profile = profile.disabling(feature) }
                let found = refusal(of: profile)
                #expect(found == expected(start.base, choice.enable, choice.disable), "\(profile)")
                refused += found == nil ? 0 : 1
            }
        }
        #expect(refused > 2 * features.count)
        #expect(
            refusal(of: Profile.commonMark.enabling(.spans))
                == .absentFeature(feature: .spans, absent: .attributes)
        )
    }

    @Test("a switch to a refused profile fails as an open does and leaves the session as it was")
    func refusedSwitchesLeaveTheSession() throws {
        let session = try Session("==m==\n")
        defer { session.close() }
        do {
            try session.setProfile(Profile.core.disabling(.attributes))
            Issue.record("the profile was taken")
        } catch let error as MarkdownCoreError {
            #expect(error.code == .invalidProfile)
            #expect(error.refusal == .absentFeature(feature: .spans, absent: .attributes))
        }
        #expect(session.revision == 1)

        let diff = try session.setProfile(.commonMark)
        #expect(diff.newRevision == 2)
        #expect(!diff.tiles.isEmpty)
        let paragraph = try #require(try session.document().content.first as? Paragraph)
        #expect(paragraph.content.first is Text)
        #expect(try session.setProfile(.commonMark).tiles.isEmpty)
        do {
            try session.setProfile(.core, baseRevision: 1)
            Issue.record("the stale revision was taken")
        } catch let error as MarkdownCoreError {
            #expect(error.code == .staleRevision)
            #expect(error.refusal == nil)
        }
    }

    /// The first inline node of the first paragraph `profile` reads `source` as.
    private func first(_ source: String, _ profile: Profile) throws -> any Markup {
        let session = try Session(source, profile: profile)
        defer { session.close() }
        let paragraph = try #require(try session.document().content.first as? Paragraph)
        return try #require(paragraph.content.first)
    }

    /// Why a session refuses `profile`, or `nil` when it takes it.
    private func refusal(of profile: Profile) -> ProfileRefusal? {
        do {
            try Session("text\n", profile: profile).close()
            return nil
        } catch {
            let failure = error as? MarkdownCoreError
            #expect(failure?.code == .invalidProfile)
            #expect(failure?.refusal != nil)
            return failure?.refusal
        }
    }

    /// The outcome the rule gives: a feature on both lists is contradicted,
    /// and a feature left on without one it requires is refused.
    private func expected(_ base: Profile.Base, _ enable: [Feature], _ disable: [Feature]) -> ProfileRefusal? {
        if let both = Feature.allCases.first(where: { enable.contains($0) && disable.contains($0) }) {
            return .contradictedFeature(feature: both)
        }
        let left = Feature.allCases.filter { (base == .core || enable.contains($0)) && !disable.contains($0) }
        for feature in left {
            if let absent = feature.requires.first(where: { !left.contains($0) }) {
                return .absentFeature(feature: feature, absent: absent)
            }
        }
        return nil
    }
}

@Suite("snapshot") struct SnapshotSuite {
    @Test("a snapshot counts its tiles, tokens and nodes in the session's unit")
    func snapshotsCountInTheSessionsUnit() throws {
        let units = Units(
            "# 🦀 猫 *Head* 𝒳\n\n> [!note] 🦀 Title\n> See 𝒳 [ref] é and **猫**.\n>\n"
                + "> ```rs\n> let 🦀 = 1;\n>\n> more 𝒳\n> ```\n\n- 🦀 one\n  - 猫 `two` 𝒳\n- [x] three\n\n"
                + "| 🦀 | b |\n| - | - |\n| 猫 | 𝒳 |\n\n[ref]: /𝒳\n"
        )
        let size = units.source.utf16.count
        let session = try Session(units.source)
        let narrow = try Session(units.source, unit: .utf8)
        defer {
            session.close()
            narrow.close()
        }
        let held = try session.snapshot()
        let exact = try narrow.snapshot()
        #expect(held.unit == .utf16)
        #expect(held.revision == 1)
        #expect(try held.text() == units.source)
        #expect(try held.document() == session.document())
        #expect(held.tileCount == exact.tileCount)
        #expect(held.tileCount > 6)

        let document = try held.document()
        var offset: UInt32 = 0
        var marks = 0
        var heads = 0
        var pieces = 0
        for tile in 0..<held.tileCount {
            marks += try units.tokensAgree(held, exact, tile: tile, offset: &offset)
            let nodes = try units.nodesAgree(held, exact, tile: tile)
            // A node of a tile is one that the document tells the scope of.
            for node in nodes.nodes {
                let scope = try document.scope(of: node, in: units.source)
                #expect(scope.start.line == units.line(at: node.span.start))
            }
            #expect(nodes.bounds.end == offset)
            heads += nodes.path.count
            pieces += nodes.piece == nil ? 0 : 1
        }
        #expect(Int(offset) == size)
        #expect(marks > 0 && heads > 0 && pieces > 0)
        #expect(held.tile(at: size) == held.tileCount - 1)
        #expect(held.tile(at: size + 1) == nil)
        #expect(held.tile(at: -1) == nil)
        #expect(exact.tile(at: units.bytes.count) == held.tileCount - 1)
        // Inside a surrogate pair is at no character.
        #expect(held.tile(at: 3) == nil)
        #expect(held.unit(at: units.bytes.count) == size)
        #expect(held.unit(at: units.bytes.count + 1) == nil)
        #expect(held.unit(at: -1) == nil)
        #expect(exact.unit(at: units.bytes.count) == units.bytes.count)
        // Inside the bytes of a character is at none.
        #expect(held.unit(at: 3) == nil)
        #expect(throwsCode(.outOfBounds) { try held.tokens(inTile: held.tileCount) })
        #expect(throwsCode(.outOfBounds) { try held.nodes(inTile: -1) })
    }

    @Test("a held snapshot stays as it was while its session is edited and after it is closed")
    func heldSnapshotsStay() throws {
        let session = try Session("# one\n\n- a\n- b\n")
        let held = try session.snapshot()
        let was = try read(held)
        let diff = try session.applyEdits([.insert(at: 0, text: "new\n\n")])
        #expect(try read(held) == was)
        let next = try session.snapshot()
        #expect(next.revision == 2)
        #expect(try read(next) != was)
        // A diff's owner names a tile of the new revision, and of the old one
        // where the tile was there.
        for tile in diff.tiles {
            #expect((next.tile(of: tile.owner) != nil) == (tile.after != nil))
            #expect((held.tile(of: tile.owner) != nil) == (tile.before != nil))
            if let after = tile.after { #expect(next.tile(at: Int(after.start)) == next.tile(of: tile.owner)) }
        }
        session.close()
        #expect(try read(held) == was)
        #expect(throwsCode(.sessionClosed) { try session.snapshot() })
        #expect(try next.text() == "new\n\n# one\n\n- a\n- b\n")
    }

    @Test("readers of held snapshots agree with fresh parses while the session is edited")
    func readersAgreeWhileTheSessionIsEdited() throws {
        let writer = Writer(try Session(Writer.start))
        defer { writer.session.close() }
        let failures = Failures()
        var reading: [Snapshot] = []
        while writer.commits < 10_000 || !reading.isEmpty {
            let batch = reading
            // One thread edits while eight read the snapshots held before.
            DispatchQueue.concurrentPerform(iterations: 9) { worker in
                if worker == 8 {
                    writer.run(failures)
                } else {
                    for index in stride(from: worker, to: batch.count, by: 8) {
                        if let failure = disagreement(batch[index]) { failures.add(failure) }
                    }
                }
            }
            reading = writer.take()
        }
        #expect(failures.all.isEmpty, "\(failures.all.prefix(3))")
        #expect(try writer.session.text() == String(decoding: writer.text, as: UTF16.self))
    }
}

/// The one thread that edits a stress run's session. Unchecked: a run calls
/// it from one thread at a time.
private final class Writer: @unchecked Sendable {
    static let start = "# start\n\ntext\n"
    private static let pieces = [
        "# h\n", "- a\n", "> q\n", "*e* ", "`c` ", "\n", "[l](u) ", "| t |\n| - |\n", "```\n", "猫", "1. n\n",
    ]

    let session: Session
    private(set) var text = Array(Writer.start.utf16)
    private(set) var commits = 0
    private var held: [Snapshot] = []
    private var state: UInt32 = 7

    init(_ session: Session) {
        self.session = session
    }

    /// Commits edits until fifty more snapshots are held or the run is over.
    func run(_ failures: Failures) {
        while commits < 10_000 && held.count < 50 {
            let start = random(text.count + 1)
            var end = start
            if text.count > 400 || random(3) == 0 { end = min(text.count, start + random(12)) }
            let insert = random(4) == 0 ? "" : Self.pieces[random(Self.pieces.count)]
            do {
                try session.applyEdits([.replace(start: start, end: end, with: insert)])
                text.replaceSubrange(start..<end, with: Array(insert.utf16))
                if commits % 4 == 0 { held.append(try session.snapshot()) }
            } catch {
                failures.add("edit \(commits): \(error)")
            }
            commits += 1
        }
    }

    /// The snapshots held since the last call.
    func take() -> [Snapshot] {
        defer { held = [] }
        return held
    }

    private func random(_ limit: Int) -> Int {
        state = state &* 1_103_515_245 &+ 12345
        return Int(state >> 8) % limit
    }
}

/// One text, read by a UTF-16 session and by a UTF-8 one.
private struct Units {
    let source: String
    let bytes: [UInt8]

    init(_ source: String) {
        self.source = source
        bytes = Array(source.utf8)
    }

    /// The range in UTF-16 code units of a range in UTF-8 bytes.
    func convert(_ bounds: Bounds) -> Bounds {
        Bounds(start: wide(bounds.start), end: wide(bounds.end))
    }

    private func wide(_ offset: UInt32) -> UInt32 {
        // swiftlint:disable:next optional_data_string_conversion
        UInt32(String(decoding: bytes[..<Int(offset)], as: UTF8.self).utf16.count)
    }

    /// The tokens of `tile` partition it from `offset`, and each is the
    /// UTF-16 count of the token the UTF-8 session gives. Returns how many
    /// paired delimiters name their partner.
    func tokensAgree(_ held: Snapshot, _ exact: Snapshot, tile: Int, offset: inout UInt32) throws -> Int {
        let tokens = try held.tokens(inTile: tile)
        let byteTokens = try exact.tokens(inTile: tile)
        #expect(tokens.count == byteTokens.count)
        var marks = 0
        for (index, token) in tokens.enumerated() {
            #expect(token.bounds.start == offset)
            #expect(token.bounds.end > offset)
            offset = token.bounds.end
            let other = byteTokens[index]
            #expect(token.bounds == convert(other.bounds))
            #expect(token.tokenClass == other.tokenClass)
            #expect(token.mark == other.mark)
            #expect(token.owner == other.owner)
            #expect((token.tokenClass == .delimiter) == (token.mark != nil))
            if let mark = token.mark, mark.state == .paired, mark.partner != nil {
                marks += 1
                let partner = try #require(held.partner(ofToken: index, inTile: tile))
                let back = held.partner(ofToken: partner.token, inTile: partner.tile)
                #expect(back == TokenPlace(tile: tile, token: index))
            }
        }
        return marks
    }

    /// The line of the byte at `offset`, counted from 1.
    func line(at offset: UInt32) -> Int32 {
        bytes.prefix(Int(offset)).reduce(1) { $0 + ($1 == 0x0A ? 1 : 0) }
    }

    /// The nodes of `tile` are those the UTF-8 session gives, with each
    /// offset of the tile counted in UTF-16.
    func nodesAgree(_ held: Snapshot, _ exact: Snapshot, tile: Int) throws -> TileNodes {
        let nodes = try held.nodes(inTile: tile)
        let byteNodes = try exact.nodes(inTile: tile)
        #expect(nodes.bounds == convert(byteNodes.bounds))
        #expect(held.tile(at: Int(nodes.bounds.start)) == tile)
        #expect(nodes.path.reduce(0) { $0 + ($1.opener?.headNodes ?? 0) } <= nodes.nodes.count)
        #expect(nodes.path.count == byteNodes.path.count)
        for (depth, head) in nodes.path.enumerated() {
            let other = byteNodes.path[depth]
            #expect(type(of: head.shell) == type(of: other.shell))
            #expect(head.shell.span == other.shell.span)
            #expect(head.slot == other.slot && head.offset == other.offset && head.closed == other.closed)
            #expect(head.opener?.bounds == other.opener.map { convert($0.bounds) })
            #expect(head.opener?.headNodes == other.opener?.headNodes)
            let whole = try #require(held.containerBounds(inTile: tile, depth: depth))
            #expect(whole == convert(try #require(exact.containerBounds(inTile: tile, depth: depth))))
            #expect(whole.start <= nodes.bounds.start || head.opener != nil)
        }
        #expect(held.containerBounds(inTile: tile, depth: nodes.path.count) == nil)
        #expect(nodes.piece?.bounds == byteNodes.piece.map { convert($0.bounds) })
        #expect(nodes.piece?.literal == byteNodes.piece?.literal)
        // The span of a node is a range of the UTF-8 source in each unit, as
        // it is in a document, and `unit(at:)` gives it in the unit.
        #expect(spans(nodes) == spans(byteNodes))
        for span in spans(nodes) {
            let start = try #require(held.unit(at: Int(span.start)))
            let end = try #require(held.unit(at: Int(span.end)))
            #expect(Bounds(start: UInt32(start), end: UInt32(end)) == convert(span))
        }
        return nodes
    }
}

/// What the readers of a stress run found wrong.
private final class Failures: @unchecked Sendable {
    private let lock = NSLock()
    private var found: [String] = []

    var all: [String] {
        lock.lock()
        defer { lock.unlock() }
        return found
    }

    func add(_ failure: String) {
        lock.lock()
        defer { lock.unlock() }
        found.append(failure)
    }
}

/// How `snapshot` differs from a parse of its own text, or `nil`.
private func disagreement(_ snapshot: Snapshot) -> String? {
    do {
        let source = try snapshot.text()
        if try snapshot.document() != Document.parse(source) { return "revision \(snapshot.revision): document" }
        // The tokens and nodes of each tile are those of a session opened on the text.
        let session = try Session(source)
        defer { session.close() }
        let fresh = try session.snapshot()
        if fresh.tileCount != snapshot.tileCount { return "revision \(snapshot.revision): tile count" }
        var offset: UInt32 = 0
        for tile in 0..<snapshot.tileCount {
            let tokens = try snapshot.tokens(inTile: tile)
            let nodes = try snapshot.nodes(inTile: tile)
            if try tokens != fresh.tokens(inTile: tile) || nodes != fresh.nodes(inTile: tile) {
                return "revision \(snapshot.revision): tile \(tile)"
            }
            if tokens.first?.bounds.start != offset { return "revision \(snapshot.revision): token at \(offset)" }
            offset = nodes.bounds.end
        }
        return Int(offset) == source.utf16.count ? nil : "revision \(snapshot.revision): length"
    } catch {
        return "revision \(snapshot.revision): \(error)"
    }
}

/// Everything `snapshot` answers, as one value.
private func read(_ snapshot: Snapshot) throws -> [String] {
    var all = ["\(snapshot.revision)", try snapshot.text(), try snapshot.document().dump(in: try snapshot.text())]
    for tile in 0..<snapshot.tileCount {
        let nodes = try snapshot.nodes(inTile: tile)
        all.append("\(try snapshot.tokens(inTile: tile))")
        all.append("\(nodes.bounds) \(nodes.path) \(String(describing: nodes.piece)) \(spans(nodes))")
    }
    return all
}

/// The span of each node of `tile`, in walk order.
private func spans(_ tile: TileNodes) -> [Bounds] {
    var found: [Bounds] = []
    var work: [MarkupRecord] = tile.nodes.reversed().map { MarkupRecord.of($0) }
    while let record = work.popLast() {
        found.append(record.span)
        work.append(contentsOf: record.children.reversed())
    }
    return found
}

private func throwsCode(_ code: ErrorCode, _ call: () throws -> Any?) -> Bool {
    do {
        _ = try call()
        return false
    } catch {
        return (error as? MarkdownCoreError)?.code == code
    }
}
