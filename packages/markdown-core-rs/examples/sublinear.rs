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
                if OPEN.contains(name) {
                    println!("{name} {size} open");
                } else {
                    println!("{name} {size}");
                }
            }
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
        [name, size] => {
            let (_, _, builder) = CASES
                .iter()
                .find(|(each, _, _)| each == name)
                .expect("expected a shape");
            let (source, edit) = builder(size.parse().expect("expected a size"));
            let mut session =
                Session::open(&source, DialectProfile::core()).expect("expected open session");
            let out = run(
                black_box(&mut session),
                black_box(std::slice::from_ref(&edit)),
            );
            drop(black_box(out));
        }
        _ => panic!("expected no arguments, or a shape and a size"),
    }
}
