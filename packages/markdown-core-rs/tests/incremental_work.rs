//! Gate D: a local edit in a document of 1k, 10k and 100k short paragraphs
//! does no full parse and no fallback, parses at most one inline region and
//! 16 block lines, and copies O(bits n) nodes of the segment tree and the
//! text rope (the rest is shared with the revision before).

use markdown_core::session::{Edit, Profile, Session};

fn paragraphs(count: usize) -> (String, Vec<usize>) {
    let mut text = String::new();
    let mut starts = Vec::with_capacity(count);
    for index in 0..count {
        starts.push(text.len());
        text.push_str(&format!("p{index:06} words words words\n\n"));
    }
    (text, starts)
}

fn limits(count: usize) {
    let (text, starts) = paragraphs(count);
    let profile = Profile::dialect();
    let mut session = Session::open(&text, &profile);
    // The bits of `count`: the depth of a balanced tree of it.
    let mut bits = 0;
    while count >> bits > 0 {
        bits += 1;
    }
    for (number, at) in [count / 2, 0, count - 1, count / 3].into_iter().enumerate() {
        let before = session.snapshot();
        // Replace one byte, insert a word, delete a byte: one each.
        let edit = match number % 3 {
            0 => Edit::new(starts[at] + 7..starts[at] + 8, "X"),
            1 => Edit::new(starts[at] + 8..starts[at] + 8, "more "),
            _ => Edit::new(starts[at] + 9..starts[at] + 10, ""),
        };
        let applied = session.edit(before.revision(), &[edit]).unwrap();
        let work = &applied.work;
        let context = format!("{count} paragraphs, edit {number} at {at}: {work:?}");
        assert_eq!(work.full_parses, 0, "{context}");
        assert!(work.fallbacks.is_empty(), "{context}");
        assert!(work.inline_hosts <= 1, "{context}");
        assert!(work.block_lines <= 16, "{context}");
        let (pieces, chunks) = applied.snapshot.unshared_nodes(&before);
        // A path from the root and its rebalancing: a few nodes per level.
        assert!(
            pieces <= 4 * bits + 8,
            "{context}: {pieces} segment tree nodes copied (bits {bits})"
        );
        assert!(
            chunks <= 4 * bits + 8,
            "{context}: {chunks} text nodes copied (bits {bits})"
        );
        assert_eq!(applied.snapshot.piece_count(), count, "{context}");
    }
}

#[test]
fn thousand() {
    limits(1_000);
}

#[test]
fn ten_thousand() {
    limits(10_000);
}

#[test]
fn hundred_thousand() {
    limits(100_000);
}

/// Headings on consecutive lines, no blank line between them: each one's
/// inline memo key holds its own line, so all keys together hold about the
/// text, not its square, and an edit parses one heading.
#[test]
fn close_headings() {
    let count = 4_000;
    let text = "# a [b]\n".repeat(count);
    let profile = Profile::dialect();
    let mut session = Session::open(&text, &profile);
    let held = session.snapshot().host_key_bytes();
    assert!(
        held <= 2 * text.len(),
        "{held} key bytes for {} bytes",
        text.len()
    );
    let before = session.snapshot();
    let at = text.len() / 2;
    let applied = session
        .edit(before.revision(), &[Edit::new(at..at, "# c\n")])
        .unwrap();
    assert!(applied.work.inline_hosts <= 2, "{:?}", applied.work);
    assert!(applied.snapshot.host_key_bytes() <= 2 * (text.len() + 4));
}

/// A batch that moves a reference owner and changes its definition reports
/// the owner at its old place and its new one, whatever key the reused
/// segment now has.
#[test]
fn moved_owner() {
    let source = "intro\n\n[x]\n\n[x]: /a\n\nend\n";
    let profile = Profile::dialect();
    let mut session = Session::open(source, &profile);
    let before = session.snapshot();
    let applied = session
        .edit(
            before.revision(),
            &[Edit::new(0..1, "INTRO"), Edit::new(12..19, "[x]: /b")],
        )
        .unwrap();
    let semantic = &applied.delta.semantic;
    assert_eq!(semantic.len(), 1, "{semantic:?}");
    assert_eq!(semantic[0].old, 7..12, "{semantic:?}");
    assert_eq!(semantic[0].new, 11..16, "{semantic:?}");
}

/// Frontmatter is a node at its offsets, like the others.
#[test]
fn frontmatter_at() {
    let source = "---\ntitle: hi\n---\n\ntext\n";
    let session = Session::open(source, &Profile::dialect());
    let snapshot = session.snapshot();
    let (name, span) = snapshot.node_at(5).expect("a node at 5");
    assert_eq!(span.start, 0, "{name} {span:?}");
    assert!(span.end >= 17, "{name} {span:?}");
    assert!(snapshot.node_at(source.len() - 2).is_some());
}

/// A wide table: every cell is a host on the row's line, and the cells of a
/// row share one copy of it, so the keys hold about the text however many
/// columns there are; an edit in one cell parses that row's cells alone.
#[test]
fn wide_table() {
    let columns = 800;
    let row = |cell: &str| format!("|{}\n", format!(" {cell} |").repeat(columns));
    let rule = format!("|{}\n", " - |".repeat(columns));
    let text = format!("{}{rule}{}{}", row("a"), row("b"), row("c"));
    let profile = Profile::dialect();
    let mut session = Session::open(&text, &profile);
    let held = session.snapshot().host_key_bytes();
    assert!(
        held <= 2 * text.len(),
        "{held} key bytes for {} bytes",
        text.len()
    );
    let before = session.snapshot();
    let at = text.len() - 3;
    let applied = session
        .edit(before.revision(), &[Edit::new(at..at + 1, "d")])
        .unwrap();
    assert!(applied.snapshot.host_key_bytes() <= 2 * text.len());
}
