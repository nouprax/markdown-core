//! Three-way equality on every shared fixture example
//! (`specs/fixtures/*.txt`):
//!
//! 1. the oracle (the continuous parse of `120ddeb`), the one-shot parse and
//!    a session's open dump alike;
//! 2. a session that receives the example line by line, and then loses and
//!    gets back each of its first lines, equals a fresh open of its text
//!    after every edit (pieces, events, nodes, index, dump).

use markdown_core::dump::dump;
use markdown_core::session::{Edit, Profile, Session, Snapshot};
use std::{fs, path::Path};

const FENCE: &str = "````````````````````````````````";

/// The examples of a fixture file, as the fixture suite reads them.
fn load(text: &str) -> Vec<String> {
    let mut out = vec![];
    let mut state = 0;
    let mut disabled = false;
    let mut markdown = String::new();
    for raw in text.split('\n') {
        let line = raw.trim_end_matches(['\r', ' ', '\t']);
        if line.len() >= 40 && line.starts_with(FENCE) && line[32..].starts_with(" example") {
            state = 1;
            disabled = line[40..].split(' ').any(|word| word == "disabled");
            markdown.clear();
        } else if line == FENCE && state != 0 {
            if !disabled {
                let ended = markdown.strip_suffix("\u{2403}\n").unwrap_or(&markdown);
                out.push(
                    ended
                        .replace('\u{2192}', "\t")
                        .replace('\u{2400}', "\0")
                        .replace('\u{240D}', "\r"),
                );
            }
            state = 0;
        } else if state != 0 && line == "." {
            state = 2;
        } else if state == 1 {
            markdown.push_str(raw);
            markdown.push('\n');
        }
    }
    out
}

fn check(snapshot: &Snapshot, profile: &Profile, context: &str) {
    let text = snapshot.text();
    let fresh = Session::open(&text, profile).snapshot();
    if let Err(difference) = snapshot.same_structure(&fresh) {
        panic!("{context}: {difference}\ntext {text:?}");
    }
    assert_eq!(
        dump(&snapshot.document(), &text),
        dump(&fresh.document(), &text),
        "{context}: dump\ntext {text:?}"
    );
}

/// The byte offsets where the lines of `text` start.
fn line_starts(text: &str) -> Vec<usize> {
    let bytes = text.as_bytes();
    let mut starts = vec![0];
    for (index, byte) in bytes.iter().enumerate() {
        let ends = *byte == b'\n' || (*byte == b'\r' && bytes.get(index + 1) != Some(&b'\n'));
        if ends && index + 1 < bytes.len() {
            starts.push(index + 1);
        }
    }
    starts
}

#[test]
fn equivalence() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../specs/fixtures");
    let mut names: Vec<_> = fs::read_dir(&directory)
        .expect("the fixtures")
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            name.ends_with(".txt").then_some(name)
        })
        .collect();
    names.sort();
    let profile = Profile::dialect();
    let mut total = 0;
    let mut edits = 0;
    for name in &names {
        let file = fs::read_to_string(directory.join(name)).expect("a fixture");
        for (number, source) in load(&file).into_iter().enumerate() {
            let context = format!("{name} example {}", number + 1);
            total += 1;
            // 1. Oracle, one-shot, open.
            let oracle = dump(&markdown_core::oracle::parse(&source), &source);
            assert_eq!(
                dump(&markdown_core::parse(&source), &source),
                oracle,
                "{context}: parse"
            );
            let opened = Session::open(&source, &profile).snapshot();
            assert_eq!(dump(&opened.document(), &source), oracle, "{context}: open");
            // 2. Line by line.
            let starts = line_starts(&source);
            let mut session = Session::open("", &profile);
            for (at, &start) in starts.iter().enumerate() {
                let end = starts.get(at + 1).copied().unwrap_or(source.len());
                let base = session.snapshot();
                let applied = session
                    .edit(
                        base.revision(),
                        &[Edit::new(start..start, &source[start..end])],
                    )
                    .unwrap_or_else(|error| panic!("{context}: {error:?}"));
                edits += 1;
                check(
                    &applied.snapshot,
                    &profile,
                    &format!("{context}, line {at} added"),
                );
            }
            assert_eq!(session.snapshot().text(), source, "{context}");
            for (at, &start) in starts.iter().enumerate().take(6) {
                let end = starts.get(at + 1).copied().unwrap_or(source.len());
                let base = session.snapshot();
                let line = source[start..end].to_string();
                let applied = session
                    .edit(base.revision(), &[Edit::new(start..end, "")])
                    .unwrap();
                check(
                    &applied.snapshot,
                    &profile,
                    &format!("{context}, line {at} taken"),
                );
                let base = applied.snapshot;
                let applied = session
                    .edit(base.revision(), &[Edit::new(start..start, line)])
                    .unwrap();
                check(
                    &applied.snapshot,
                    &profile,
                    &format!("{context}, line {at} back"),
                );
                assert_eq!(
                    dump(&applied.snapshot.document(), &source),
                    oracle,
                    "{context}"
                );
                edits += 2;
            }
        }
    }
    println!("{total} examples, {edits} edits checked");
    assert!(total > 4000, "{total} examples");
}
