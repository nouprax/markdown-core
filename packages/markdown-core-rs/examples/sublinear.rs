//! Incremental single-edit workloads across top-level, nested-container,
//! table, fenced-code, and remote-reference document shapes, for
//! `scripts/correctness/check-rust-sublinear.mjs`, which counts the
//! instructions of [`run`][] at `N` and `4 * N` under callgrind: single-edit
//! incremental cost is sublinear (`O(log B)`) in document size.
//!
//! `sublinear` lists the shapes, one per line, with base size `N`;
//! `sublinear <shape> <size>` opens a session on `<size>` and runs one edit.
//!
//! The `text-*` shapes run the text layer alone (`TextStore`): one commit,
//! and every unit conversion and line lookup, on `<size>` bytes. Their base
//! sizes step from 64 KiB to 16 MiB, so the gate covers 64 KiB up to 64 MiB.

use markdown_core::session::text::TextStore;
use markdown_core::session::{DialectProfile, Edit, EditDiff, Revision, Session, Snapshot, Unit};
use std::env;
use std::hint::black_box;

type Case = (&'static str, usize, fn(usize) -> (String, Edit));

const CASES: &[Case] = &[
    ("paragraphs", 1_000, |n| {
        let mut doc = String::with_capacity(n * 48);
        for idx in 0..n {
            if idx > 0 {
                doc.push_str("\n\n");
            }
            doc.push_str(&format!(
                "Paragraph {idx:05} holds plain deterministic text."
            ));
        }
        let needle = format!("Paragraph {:05}", n / 2);
        let pos = doc.find(&needle).expect("expected middle paragraph");
        (doc, Edit::replace(pos, pos + 15, "Paragraph XXXXX"))
    }),
    ("tight-list", 1_000, |n| {
        let mut doc = String::with_capacity(n * 36);
        for idx in 0..n {
            doc.push_str(&format!("- Tight list item {idx:05} text.\n"));
        }
        let needle = format!("item {:05}", n / 2);
        let pos = doc.find(&needle).expect("expected middle item");
        (doc, Edit::replace(pos, pos + 10, "item XXXXX"))
    }),
    ("nested-list", 1_000, |n| {
        let mut doc = String::with_capacity(n * 72);
        for idx in 0..n {
            doc.push_str(&format!(
                "- Outer item {idx:05}\n  - Nested sub a {idx:05}\n  - Nested sub b {idx:05}\n"
            ));
        }
        let needle = format!("Outer item {:05}", n / 2);
        let pos = doc.find(&needle).expect("expected middle outer item");
        (doc, Edit::replace(pos, pos + 16, "Outer item XXXXX"))
    }),
    ("nested-list-tight-flip", 1_000, |n| {
        let mut doc = String::with_capacity(n * 72);
        for idx in 0..n {
            doc.push_str(&format!(
                "- Outer item {idx:05}\n  - Nested sub a {idx:05}\n  - Nested sub b {idx:05}\n"
            ));
        }
        let needle = format!("  - Nested sub b {:05}\n", n / 2);
        let pos = doc.find(&needle).expect("expected middle nested sub item");
        let end = pos + needle.len();
        (
            doc,
            Edit::insert(end, "\n  extra block inside outer item\n"),
        )
    }),
    ("deep-nested-list", 800, |n| {
        let mut doc = String::with_capacity(n * 96);
        for idx in 0..n {
            doc.push_str(&format!(
                "- L0 {idx:05}\n  - L1 {idx:05}\n    - L2 {idx:05}\n      - L3 {idx:05}\n"
            ));
        }
        let needle = format!("L3 {:05}", n / 2);
        let pos = doc.find(&needle).expect("expected deep item");
        (doc, Edit::replace(pos, pos + 8, "L3 XXXXX"))
    }),
    ("table-rows", 1_000, |n| {
        let mut doc = String::with_capacity(n * 32 + 32);
        doc.push_str("| Key | Value | Note |\n| :- | -: | :-: |\n");
        for idx in 0..n {
            doc.push_str(&format!("| k{idx:05} | {idx:05} | row |\n"));
        }
        let needle = format!("| k{:05} |", n / 2);
        let pos = doc.find(&needle).expect("expected middle row");
        (doc, Edit::replace(pos, pos + 10, "| kXXXXX |"))
    }),
    ("table-align-flip", 1_000, |n| {
        let mut doc = String::with_capacity(n * 28 + 32);
        let head = "| Key | Value |\n| :- | -: |\n";
        doc.push_str(head);
        for idx in 0..n {
            doc.push_str(&format!("| k{idx:05} | v{idx:05} |\n"));
        }
        let pos = doc.find("| :- | -: |").expect("expected delimiter row");
        (doc, Edit::replace(pos, pos + 11, "| -: | :- |"))
    }),
    ("callout-table", 1_000, |n| {
        let mut doc = String::with_capacity(n * 32 + 64);
        doc.push_str("> [!NOTE] Table Callout\n> | Col A | Col B |\n> | - | - |\n");
        for idx in 0..n {
            doc.push_str(&format!("> | a{idx:05} | b{idx:05} |\n"));
        }
        let needle = format!("a{:05}", n / 2);
        let pos = doc.find(&needle).expect("expected callout table cell");
        (doc, Edit::replace(pos, pos + 6, "aXXXXX"))
    }),
    ("fenced-code", 1_000, |n| {
        let mut doc = String::with_capacity(n * 28 + 32);
        doc.push_str("```rust\n");
        for idx in 0..n {
            doc.push_str(&format!("let item_{idx:05} = {idx};\n"));
        }
        doc.push_str("```\n");
        let needle = format!("item_{:05}", n / 2);
        let pos = doc.find(&needle).expect("expected middle code line");
        (doc, Edit::replace(pos, pos + 10, "item_XXXXX"))
    }),
    ("list-fenced-code", 1_000, |n| {
        let mut doc = String::with_capacity(n * 32 + 64);
        doc.push_str("- ```rust\n");
        for idx in 0..n {
            doc.push_str(&format!("  let slot_{idx:05} = {idx};\n"));
        }
        doc.push_str("  ```\n- Tail sibling item\n");
        let needle = format!("slot_{:05}", n / 2);
        let pos = doc.find(&needle).expect("expected list code line");
        (doc, Edit::replace(pos, pos + 10, "slot_XXXXX"))
    }),
    ("callout-blocks", 1_000, |n| {
        let mut doc = String::with_capacity(n * 44 + 32);
        doc.push_str("> [!NOTE] Callout\n");
        for idx in 0..n {
            doc.push_str(&format!(">\n> Callout block {idx:05} text.\n"));
        }
        let needle = format!("block {:05}", n / 2);
        let pos = doc.find(&needle).expect("expected middle callout block");
        (doc, Edit::replace(pos, pos + 11, "block XXXXX"))
    }),
    ("directive-blocks", 1_000, |n| {
        let mut doc = String::with_capacity(n * 42 + 24);
        doc.push_str(":::note\n");
        for idx in 0..n {
            if idx > 0 {
                doc.push('\n');
            }
            doc.push_str(&format!("Directive block {idx:05} text.\n"));
        }
        doc.push_str(":::\n");
        let needle = format!("block {:05}", n / 2);
        let pos = doc.find(&needle).expect("expected middle directive block");
        (doc, Edit::replace(pos, pos + 11, "block XXXXX"))
    }),
    ("footnote-blocks", 1_000, |n| {
        let mut doc = String::with_capacity(n * 44 + 32);
        doc.push_str("Lead [^fn].\n\n[^fn]: Footnote block 00000\n");
        for idx in 1..n {
            doc.push_str(&format!("\n    Footnote block {idx:05}\n"));
        }
        let needle = format!("block {:05}", n / 2);
        let pos = doc.find(&needle).expect("expected middle footnote block");
        (doc, Edit::replace(pos, pos + 11, "block XXXXX"))
    }),
    ("definition-blocks", 1_000, |n| {
        let mut doc = String::with_capacity(n * 44 + 32);
        doc.push_str("Term\n:   Definition block 00000\n");
        for idx in 1..n {
            doc.push_str(&format!("\n    Definition block {idx:05}\n"));
        }
        let needle = format!("block {:05}", n / 2);
        let pos = doc.find(&needle).expect("expected middle definition block");
        (doc, Edit::replace(pos, pos + 11, "block XXXXX"))
    }),
    ("remote-reference", 1_000, |n| {
        let mut doc = String::with_capacity(n * 42 + 64);
        doc.push_str("Consumer [shared-id] at top.\n\n");
        for idx in 0..n {
            doc.push_str(&format!("Filler block {idx:05} without links.\n\n"));
        }
        let tail = "[shared-id]: /url-one\n";
        let pos = doc.len() + 13;
        doc.push_str(tail);
        (doc, Edit::replace(pos, pos + 8, "/url-two"))
    }),
    ("cjk-paragraphs", 1_000, |n| {
        let mut doc = String::with_capacity(n * 64);
        for idx in 0..n {
            if idx > 0 {
                doc.push_str("\n\n");
            }
            doc.push_str(&format!("段落 {idx:05} 包含**确定**的中文文本。"));
        }
        let needle = format!("段落 {:05}", n / 2);
        let pos = doc.find(&needle).expect("expected middle paragraph");
        (doc, Edit::replace(pos + 7, pos + 12, "XXXXX"))
    }),
    ("formula-block", 1_000, |n| {
        let mut doc = String::with_capacity(n * 28 + 32);
        doc.push_str("$$\n");
        for idx in 0..n {
            doc.push_str(&format!("x_{{{idx:05}}} + {idx} \\\\\n"));
        }
        doc.push_str("$$\n");
        let needle = format!("x_{{{:05}}}", n / 2);
        let pos = doc.find(&needle).expect("expected middle formula line");
        (doc, Edit::replace(pos + 3, pos + 8, "XXXXX"))
    }),
    ("long-paragraph", 1_000, |n| {
        let mut doc = String::with_capacity(n * 40);
        for idx in 0..n {
            doc.push_str(&format!("line {idx:05} of one *long* paragraph\n"));
        }
        let needle = format!("line {:05}", n / 2);
        let pos = doc.find(&needle).expect("expected middle line");
        (doc, Edit::replace(pos, pos + 10, "line XXXXX"))
    }),
    ("wide-table", 1_000, |n| {
        let mut doc = String::with_capacity(n * 24);
        for row in ["h", "-", "c"] {
            for idx in 0..n {
                doc.push_str(&if row == "-" {
                    "| - ".to_string()
                } else {
                    format!("| {row}{idx:05} ")
                });
            }
            doc.push_str("|\n");
        }
        let needle = format!("c{:05}", n / 2);
        let pos = doc.find(&needle).expect("expected middle cell");
        (doc, Edit::replace(pos, pos + 6, "cXXXXX"))
    }),
];

/// Shapes whose one tile grows with the size: an inline host is read again
/// in full, so these cost its size until hosts have checkpoints of their
/// own (`docs/architecture/editor-integration.md` §9, risk 1). The gate
/// reports them and does not fail on them.
const OPEN: &[&str] = &["long-paragraph", "wide-table"];

/// Shapes whose one edit is not in the text of a block: they are edited
/// where they say alone, not at the start and the end too.
const FIXED: &[&str] = &[
    "nested-list-tight-flip",
    "table-align-flip",
    "remote-reference",
];

/// The shape of 16 edits spread over a document in one transaction.
const BATCH: (&str, usize) = ("batch", 1_000);

/// The edit of `source` at `place`: `middle` is `edit`, and `start` and
/// `end` replace a digit of the first and the last number of the document.
fn edit_at(source: &str, edit: Edit, place: &str) -> Edit {
    let bytes = source.as_bytes();
    let number = |at: usize| bytes[at..].iter().take(5).all(u8::is_ascii_digit);
    let at = match place {
        "start" => (0..bytes.len() - 5).find(|at| number(*at)),
        "end" => (0..bytes.len() - 5).rev().find(|at| number(*at)),
        _ => return edit,
    };
    let at = at.expect("expected a number");
    Edit::replace(at, at + 1, "X")
}

/// Every reader of the tile at byte `at`: what is counted.
#[inline(never)]
fn run_read(snapshot: &Snapshot, at: usize) -> usize {
    let tile = snapshot
        .tile_at_byte(black_box(at))
        .expect("expected a tile");
    let nodes = snapshot.tile_nodes(tile).expect("expected a tile");
    let tokens = snapshot.tile_tokens(tile).expect("expected a tile");
    let mut sum = nodes.nodes.len() + tokens.len();
    for depth in 0..nodes.path.len() {
        let bounds = snapshot
            .container_bounds(tile, u16::try_from(depth).expect("expected a depth"))
            .expect("expected a container");
        sum += bounds.end - bounds.start;
    }
    for index in 0..tokens.len() {
        if let Some((far, _)) =
            snapshot.partner_of(tile, u32::try_from(index).expect("expected a token"))
        {
            sum += far;
        }
    }
    let owner = snapshot.tile_owner_at(tile).expect("expected a tile");
    sum += snapshot.tile_index_of(owner).expect("expected a tile");
    black_box(sum)
}

/// Text-layer shapes: base sizes in bytes.
const TEXT_CASES: &[(&str, usize)] = &[
    ("text-64k", 64 << 10),
    ("text-256k", 256 << 10),
    ("text-1m", 1 << 20),
    ("text-4m", 4 << 20),
    ("text-16m", 16 << 20),
];

/// Text of about `size` bytes with every scalar width and line ending.
fn text_of(size: usize) -> String {
    let line = "plain words, é, 中文 and 😀 on one line\r\nnext line\nlast\r";
    line.repeat(size / line.len() + 1)
}

/// One commit in the middle and each conversion at spread offsets: what is counted.
#[inline(never)]
fn run_text(store: &TextStore, edit: &Edit) -> (TextStore, usize) {
    let (next, _) = store
        .commit_batch(Revision(1), black_box(std::slice::from_ref(edit)))
        .expect("expected valid edit")
        .expect("expected a change");
    let mut sum = 0usize;
    let len = next.len_bytes();
    let lines = next.line_count();
    let units = next.len(Unit::Utf16);
    // Enough spread offsets that where each lands inside its leaf averages out.
    const STEPS: usize = 61;
    for step in 1..STEPS {
        let line = lines / STEPS * step;
        let start = next.line_start(black_box(line)).expect("expected a line");
        sum += next.line_at(black_box(start)).expect("expected a border");
        sum += next
            .to_unit(black_box(start), Unit::Utf16)
            .expect("expected a border");
        // A unit offset inside a surrogate pair is an error, which costs the same walk.
        sum += next
            .to_byte(black_box(units / STEPS * step), Unit::Utf16)
            .unwrap_or(0);
    }
    black_box(len);
    (next, sum)
}

/// Submit one localized edit and probe top-level block metadata: what is counted.
#[inline(never)]
fn run(session: &mut Session, edits: &[Edit]) -> (Snapshot, EditDiff) {
    let rev = session.snapshot().revision();
    let (snap, diff) = session
        .submit_edits(rev, black_box(edits))
        .expect("expected valid edit");
    black_box(snap.block_count());
    black_box(snap.block_bounds_at(0));
    (snap, diff)
}

fn main() {
    let arguments: Vec<String> = env::args().skip(1).collect();
    match arguments.as_slice() {
        [] => {
            for (name, size, _) in CASES {
                let open = if OPEN.contains(name) { " open" } else { "" };
                println!("{name} {size}{open}");
                if !FIXED.contains(name) {
                    println!("{name}@start {size}{open}");
                    println!("{name}@end {size}{open}");
                    // The readers cost the tile, which in an open shape is
                    // the document: `examples/linear.rs` holds those.
                    if open.is_empty() {
                        println!("read:{name} {size}");
                    }
                }
            }
            println!("{} {}", BATCH.0, BATCH.1);
            for (name, size) in TEXT_CASES {
                println!("{name} {size}");
            }
        }
        [name, size] if name.starts_with("text-") => {
            let source = text_of(size.parse().expect("expected a size"));
            let store = TextStore::from_text(&source);
            let at = source.as_bytes()[..source.len() / 2]
                .windows(5)
                .rposition(|part| part == b"plain")
                .expect("expected a line");
            let edit = Edit::replace(at, at + 5, "edited words");
            let out = run_text(black_box(&store), black_box(&edit));
            drop(black_box(out));
        }
        [name, size] if name == BATCH.0 => {
            let size: usize = size.parse().expect("expected a size");
            let (source, _) = (CASES[0].2)(size);
            let edits: Vec<Edit> = (0..16)
                .map(|step| {
                    let needle = format!("Paragraph {:05}", size / 16 * step);
                    let at = source.find(&needle).expect("expected a paragraph");
                    Edit::replace(at, at + 15, "Paragraph XXXXX")
                })
                .collect();
            let mut session =
                Session::open(&source, DialectProfile::core()).expect("expected open session");
            let out = run(black_box(&mut session), black_box(&edits));
            drop(black_box(out));
        }
        [name, size] => {
            let (read, name) = match name.strip_prefix("read:") {
                Some(name) => (true, name),
                None => (false, name.as_str()),
            };
            let (name, place) = name.split_once('@').unwrap_or((name, "middle"));
            let (_, _, builder) = CASES
                .iter()
                .find(|(each, _, _)| *each == name)
                .expect("expected a shape");
            let (source, edit) = builder(size.parse().expect("expected a size"));
            let mut session =
                Session::open(&source, DialectProfile::core()).expect("expected open session");
            if read {
                let snapshot = session.snapshot();
                let mut sum = 0;
                for place in ["start", "middle", "end"] {
                    let at = edit_at(&source, edit.clone(), place).range.start;
                    sum += run_read(black_box(&snapshot), at);
                }
                black_box(sum);
            } else {
                let edit = edit_at(&source, edit, place);
                let out = run(
                    black_box(&mut session),
                    black_box(std::slice::from_ref(&edit)),
                );
                drop(black_box(out));
            }
        }
        _ => panic!("expected no arguments, or a shape and a size"),
    }
}
