//! The target fixtures of the incremental contract
//! (`specs/incremental/targets.json`), one test per case: each step's
//! expectations, and after every step the equality of the session's
//! snapshot with a fresh open of the same text.

mod support;

use markdown_core::dump::dump;
use markdown_core::session::{Edit, Feature, Profile, Revision, Session, Snapshot};
use std::path::Path;
use support::notation::Value;

fn cases_file() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../specs/incremental/targets.json");
    Value::parse(&std::fs::read_to_string(path).expect("expected the targets"))
}

fn case(id: &str) -> Value {
    cases_file()
        .get("cases")
        .unwrap()
        .list()
        .iter()
        .find(|case| case.get("id").and_then(Value::str) == Some(id))
        .unwrap_or_else(|| panic!("no case {id}"))
        .clone()
}

fn range(value: &Value) -> core::ops::Range<usize> {
    let list = value.list();
    list[0].usize().unwrap()..list[1].usize().unwrap()
}

fn edits(value: &Value) -> Vec<Edit> {
    value
        .list()
        .iter()
        .map(|edit| {
            let list = edit.list();
            Edit::new(
                list[0].usize().unwrap()..list[1].usize().unwrap(),
                list[2].str().unwrap(),
            )
        })
        .collect()
}

fn blocks(snapshot: &Snapshot) -> Vec<(String, usize, usize)> {
    snapshot
        .blocks()
        .iter()
        .map(|block| {
            (
                block.kind().to_string(),
                block.span().start,
                block.span().end,
            )
        })
        .collect()
}

fn expected_blocks(value: &Value) -> Vec<(String, usize, usize)> {
    value
        .list()
        .iter()
        .map(|row| {
            let row = row.list();
            (
                row[0].str().unwrap().to_string(),
                row[1].usize().unwrap(),
                row[2].usize().unwrap(),
            )
        })
        .collect()
}

fn covers(spans: &[core::ops::Range<usize>], want: &core::ops::Range<usize>) -> bool {
    spans
        .iter()
        .any(|range| range.start <= want.start && want.end <= range.end)
}

/// The snapshot equals a fresh open of its text: structure and dump.
fn check_fresh(snapshot: &Snapshot, profile: &Profile, context: &str) {
    let text = snapshot.text();
    let fresh = Session::open(&text, profile).snapshot();
    if let Err(difference) = snapshot.same_structure(&fresh) {
        panic!("{context}: incremental differs from a fresh open: {difference}");
    }
    assert_eq!(
        dump(&snapshot.document(), &text),
        dump(&fresh.document(), &text),
        "{context}: dumps differ"
    );
}

fn check_resolve(snapshot: &Snapshot, rows: &Value, context: &str) {
    for row in rows.list() {
        let row = row.list();
        let label = row[0].str().unwrap();
        let have = snapshot.resolve(label);
        if row[1].is_null() {
            assert_eq!(have, None, "{context}: {label} resolves");
        } else {
            let have = have.unwrap_or_else(|| panic!("{context}: {label} does not resolve"));
            assert_eq!(have.dest, row[1].str().unwrap(), "{context}: destination");
            assert_eq!(
                have.span,
                row[2].usize().unwrap()..row[3].usize().unwrap(),
                "{context}: definition span"
            );
        }
    }
}

fn run(id: &str) {
    let case = case(id);
    let profile = Profile::dialect();
    let source = case.get("source").and_then(Value::str).unwrap();
    let mut session = Session::open(source, &profile);
    let mut previous = session.snapshot();
    if let Some(initial) = case.get("initial") {
        let text = previous.text();
        if let Some(want) = initial.get("dump") {
            assert_eq!(
                dump(&previous.document(), &text),
                want.str().unwrap(),
                "{id} initial dump"
            );
        }
        if let Some(want) = initial.get("blocks") {
            assert_eq!(
                blocks(&previous),
                expected_blocks(want),
                "{id} initial blocks"
            );
        }
        if let Some(rows) = initial.get("resolve") {
            check_resolve(&previous, rows, &format!("{id} initial"));
        }
        if let Some(labels) = initial.get("unresolved") {
            for label in labels.list() {
                assert_eq!(previous.resolve(label.str().unwrap()), None, "{id} initial");
            }
        }
    }
    for (number, step) in case.get("steps").unwrap().list().iter().enumerate() {
        let context = format!("{id} step {}", number + 1);
        let expect = step.get("expect").unwrap();
        let batch = edits(step.get("edits").unwrap());
        let base = if step.get("staleBase").and_then(Value::bool) == Some(true) {
            Revision(previous.revision().0 + 7)
        } else {
            previous.revision()
        };
        let before_text = previous.text();
        let result = session.edit(base, &batch);
        if let Some(code) = expect.get("error") {
            let error = result.expect_err(&context);
            assert_eq!(error.code(), code.str().unwrap(), "{context}");
            // Nothing changed: the session still answers with the same
            // revision and text.
            let now = session.snapshot();
            assert_eq!(
                now.revision(),
                previous.revision(),
                "{context}: revision moved"
            );
            assert_eq!(now.text(), before_text, "{context}: text moved");
            continue;
        }
        let applied = result.unwrap_or_else(|error| panic!("{context}: {error:?}"));
        let snapshot = applied.snapshot;
        let text = snapshot.text();
        if let Some(want) = expect.get("text") {
            assert_eq!(text, want.str().unwrap(), "{context}: text");
        }
        if let Some(want) = expect.get("blocks") {
            assert_eq!(
                blocks(&snapshot),
                expected_blocks(want),
                "{context}: blocks"
            );
        }
        if let Some(want) = expect.get("previousBlocks") {
            assert_eq!(
                blocks(&previous),
                expected_blocks(want),
                "{context}: old blocks"
            );
            assert_eq!(previous.text(), before_text, "{context}: old text moved");
        }
        if let Some(want) = expect.get("dump") {
            assert_eq!(
                dump(&snapshot.document(), &text),
                want.str().unwrap(),
                "{context}: dump"
            );
        }
        if let Some(pairs) = expect.get("shared") {
            let new_blocks = snapshot.blocks();
            let old_blocks = previous.blocks();
            for pair in pairs.list() {
                let pair = pair.list();
                let (new, old) = (pair[0].usize().unwrap(), pair[1].usize().unwrap());
                assert!(
                    new_blocks[new].shares(&old_blocks[old]),
                    "{context}: block {new} does not share old block {old}"
                );
            }
        }
        if let Some(work) = expect.get("work") {
            let have = &applied.work;
            if work.get("zero").and_then(Value::bool) == Some(true) {
                assert!(have.is_zero(), "{context}: work {have:?}");
            }
            if let Some(n) = work.get("fullParses").and_then(Value::usize) {
                assert_eq!(have.full_parses, n, "{context}: full parses {have:?}");
            }
            if let Some(n) = work.get("fullFallbacks").and_then(Value::usize) {
                assert_eq!(have.fallbacks.len(), n, "{context}: fallbacks {have:?}");
            }
            if let Some(n) = work.get("inlineRegionsMax").and_then(Value::usize) {
                assert!(have.inline_hosts <= n, "{context}: inline regions {have:?}");
            }
            if let Some(n) = work.get("blockLinesMax").and_then(Value::usize) {
                assert!(have.block_lines <= n, "{context}: block lines {have:?}");
            }
        }
        if let Some(within) = expect.get("syntaxChangeWithin") {
            let (old, new) = (
                range(within.get("old").unwrap()),
                range(within.get("new").unwrap()),
            );
            assert!(
                !applied.delta.blocks.is_empty(),
                "{context}: no syntax change"
            );
            for item in &applied.delta.blocks {
                assert!(
                    old.start <= item.old.start && item.old.end <= old.end,
                    "{context}: old change {item:?} outside {old:?}"
                );
                assert!(
                    new.start <= item.new.start && item.new.end <= new.end,
                    "{context}: new change {item:?} outside {new:?}"
                );
            }
        }
        if let Some(want) = expect.get("syntaxChangeCovers") {
            let olds: Vec<_> = applied.delta.blocks.iter().map(|c| c.old.clone()).collect();
            let news: Vec<_> = applied.delta.blocks.iter().map(|c| c.new.clone()).collect();
            assert!(
                covers(&olds, &range(want.get("old").unwrap())),
                "{context}: {:?}",
                applied.delta
            );
            assert!(
                covers(&news, &range(want.get("new").unwrap())),
                "{context}: {:?}",
                applied.delta
            );
        }
        if let Some(rows) = expect.get("resolve") {
            check_resolve(&snapshot, rows, &context);
        }
        if let Some(owners) = expect.get("remoteOwners") {
            let news: Vec<_> = applied
                .delta
                .semantic
                .iter()
                .map(|c| c.new.clone())
                .collect();
            for owner in owners.list() {
                assert!(
                    covers(&news, &range(owner)),
                    "{context}: {:?}",
                    applied.delta
                );
            }
        }
        if let Some(hosts) = expect.get("notReinlined") {
            for host in hosts.list() {
                let host = range(host);
                assert!(
                    applied
                        .work
                        .reinlined
                        .iter()
                        .all(|done| done.end <= host.start || host.end <= done.start),
                    "{context}: {host:?} was parsed again: {:?}",
                    applied.work.reinlined
                );
            }
        }
        if let Some(rows) = expect.get("nodeAt") {
            for row in rows.list() {
                let row = row.list();
                let (kind, span) = snapshot.node_at(row[0].usize().unwrap()).expect("a node");
                assert_eq!(kind, row[1].str().unwrap(), "{context}: node kind");
                assert_eq!(
                    span,
                    row[2].usize().unwrap()..row[3].usize().unwrap(),
                    "{context}"
                );
            }
        }
        if let Some(parts) = expect.get("hostFragments") {
            let want: Vec<_> = parts.list().iter().map(range).collect();
            let at = want.last().unwrap().start;
            assert_eq!(snapshot.host_parts(at), want, "{context}: host fragments");
        }
        if expect.get("sameRevision").and_then(Value::bool) == Some(true) {
            assert_eq!(snapshot.revision(), previous.revision(), "{context}");
        }
        if expect.get("emptyChanges").and_then(Value::bool) == Some(true) {
            assert!(applied.delta.is_empty(), "{context}: {:?}", applied.delta);
        }
        if let Some(n) = expect.get("revisionAdvancesBy").and_then(Value::usize) {
            assert_eq!(
                snapshot.revision().0,
                previous.revision().0 + n as u64,
                "{context}"
            );
        }
        check_fresh(&snapshot, &profile, &context);
        previous = snapshot;
    }
}

#[test]
fn e01() {
    run("E01");
}

#[test]
fn e02() {
    run("E02");
}

#[test]
fn e02b() {
    run("E02b");
}

#[test]
fn e03() {
    run("E03");
}

#[test]
fn e04() {
    run("E04");
}

#[test]
fn e05() {
    run("E05");
}

#[test]
fn e06() {
    run("E06");
}

#[test]
fn e08() {
    run("E08");
}

#[test]
fn e09() {
    run("E09");
}

/// E07: 100k independent short paragraphs, one batch edits the third and
/// the third from last.
#[test]
fn e07() {
    let count = 100_000;
    let mut text = String::new();
    let mut starts = Vec::with_capacity(count);
    for index in 0..count {
        starts.push(text.len());
        text.push_str(&format!("p{index:06} words words words\n\n"));
    }
    let profile = Profile::dialect();
    let mut session = Session::open(&text, &profile);
    let before = session.snapshot();
    let edits = vec![
        Edit::new(starts[2] + 7..starts[2] + 8, "X"),
        Edit::new(starts[count - 3] + 7..starts[count - 3] + 8, "X"),
    ];
    let applied = session.edit(before.revision(), &edits).unwrap();
    let work = &applied.work;
    assert_eq!(work.full_parses, 0, "{work:?}");
    assert!(work.fallbacks.is_empty(), "{work:?}");
    assert!(work.inline_hosts <= 2, "{work:?}");
    assert!(work.block_lines <= 32, "{work:?}");
    let after = applied.snapshot;
    assert_eq!(before.text(), text, "the old snapshot keeps its text");
    let new_text = after.text();
    assert_eq!(&new_text[starts[2]..starts[2] + 9], "p000002Xw");
    assert_eq!(
        &new_text[starts[count - 3]..starts[count - 3] + 9],
        "p099997Xw"
    );
    let (old_blocks, new_blocks) = (before.blocks(), after.blocks());
    assert_eq!(old_blocks.len(), new_blocks.len());
    for index in [0, 1, 3, 50_000, count - 4, count - 1] {
        assert!(
            new_blocks[index].shares(&old_blocks[index]),
            "block {index} is not shared"
        );
    }
    for index in [2, count - 3] {
        assert!(
            !new_blocks[index].shares(&old_blocks[index]),
            "block {index} kept stale"
        );
    }
}

/// P01: a profile with cross links off parses by the base bracket grammar;
/// a session switches between profiles and each result equals a fresh
/// open with that profile.
#[test]
fn p01() {
    let case = case("P01");
    let source = case.get("source").and_then(Value::str).unwrap();
    let profiles = case.get("profiles").unwrap();
    let on = Profile::dialect();
    let off = Profile::dialect().without(Feature::CrossLinks);
    let want_on = profiles.get("default").and_then(Value::str).unwrap();
    let want_off = profiles
        .get("without:cross-links")
        .and_then(Value::str)
        .unwrap();
    assert_eq!(
        dump(&Session::open(source, &on).snapshot().document(), source),
        want_on
    );
    assert_eq!(
        dump(&Session::open(source, &off).snapshot().document(), source),
        want_off
    );
    let mut session = Session::open(source, &on);
    let applied = session.reprofile(&off);
    assert_eq!(dump(&applied.snapshot.document(), source), want_off);
    assert_eq!(applied.work.full_parses, 1);
    check_fresh(&applied.snapshot, &off, "P01 off");
    let applied = session.reprofile(&on);
    assert_eq!(dump(&applied.snapshot.document(), source), want_on);
    check_fresh(&applied.snapshot, &on, "P01 on");
}
