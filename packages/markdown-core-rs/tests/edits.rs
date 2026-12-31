//! Stage 2, Stage 3, and Stage 4 comprehensive verification suite:
//! - Stage 2: `Send + Sync` snapshot concurrency, `UTF-8` & `UTF-16` `scope_of`,
//!   `PositionMap` `Side::Left` / `Side::Right` mapping, and `W01`/`W02` wire round-trips.
//! - Stage 3: Three-path equivalence (`oracle::baseline_parse` vs `session::parse_oneshot`
//!   vs multi-step `Session`) across all 4,199 shared fixtures, all 676 upstream
//!   CommonMark/GFM examples, and all 15 conflict pairs `C01`..`C15`.
//! - Stage 4: Deterministic local-edit bounds on `1k`/`10k`/`100k` short paragraphs,
//!   Spec §7.2.G fault-switch failure proofs, and seeded random edit traces with shrinker.

use markdown_core::ast::{Bounds, Kind, Node, Referent};
use markdown_core::dump::dump;
use markdown_core::session::driver::FaultSwitch;
use markdown_core::session::{
    normalize_label, parse_oneshot, Cause, Class, DialectProfile, Edit, EditDiff, Feature,
    MarkRole, MarkState, OwnerId, Position, ProfileBuilder, Revision, Scope, Session, SessionError,
    Side, Snapshot, Unit, UnresolvedReference,
};
use markdown_core::text::TextStore;
use markdown_core::wire;
use markdown_core_oracle::baseline_parse;
use std::{env, fs, path::Path, thread};

mod checks;
mod diffs;
#[allow(dead_code)]
mod shapes;

/// A session over `source`: one that cuts the rows of a table short when
/// `short`, so that the rows here do what wide ones do.
fn open(source: &str, profile: DialectProfile, short: bool) -> Session {
    let switches = FaultSwitch {
        row_tile: short.then_some((2, 16)),
        prose_span: short.then_some(4),
        window: short.then_some(24),
        ..FaultSwitch::default()
    };
    Session::open_with_switches(source, profile, Unit::Utf8, switches).expect("open")
}

const FENCE: &str = "````````````````````````````````";

struct CaseItem {
    file: String,
    number: usize,
    markdown: String,
    expected: Option<String>,
}

fn trim_end_marker(markdown: &str) -> &str {
    markdown.strip_suffix("\u{2403}\n").unwrap_or(markdown)
}

fn load_fixture_file(file: &str, text: &str) -> Vec<CaseItem> {
    let mut list = Vec::new();
    let mut state = 0usize;
    let mut disabled = false;
    let mut number = 0usize;
    let mut markdown = String::new();
    let mut expected = String::new();

    for raw in text.split('\n') {
        let line = raw.trim_end_matches(['\r', ' ', '\t']);
        if line.len() >= 40 && line.starts_with(FENCE) && line[32..].starts_with(" example") {
            state = 1;
            disabled = line[40..].split(' ').any(|w| w == "disabled");
        } else if line == FENCE && state != 0 {
            number += 1;
            if !disabled {
                list.push(CaseItem {
                    file: file.to_string(),
                    number,
                    markdown: trim_end_marker(&markdown)
                        .replace('\u{2192}', "\t")
                        .replace('\u{2400}', "\0")
                        .replace('\u{240D}', "\r"),
                    expected: Some(expected.replace('\u{2192}', "\t")),
                });
            }
            markdown.clear();
            expected.clear();
            state = 0;
        } else if state != 0 && line == "." {
            state = 2;
        } else if state == 1 {
            markdown.push_str(raw);
            markdown.push('\n');
        } else if state == 2 {
            expected.push_str(raw);
            expected.push('\n');
        }
    }
    list
}

fn load_upstream_file(file: &str, text: &str) -> Vec<CaseItem> {
    let mut list = Vec::new();
    let mut state = 0usize;
    let mut number = 0usize;
    let mut markdown = String::new();

    for line in text.split('\n') {
        if line
            .strip_prefix(FENCE)
            .and_then(|r| r.strip_prefix(" example"))
            .is_some()
        {
            state = 1;
        } else if line == FENCE && state != 0 {
            number += 1;
            list.push(CaseItem {
                file: file.to_string(),
                number,
                markdown: markdown.replace('\u{2192}', "\t"),
                expected: None,
            });
            markdown.clear();
            state = 0;
        } else if state != 0 && line == "." {
            state = 2;
        } else if state == 1 {
            markdown.push_str(line);
            markdown.push('\n');
        }
    }
    list
}

fn char_borders(text: &str) -> Vec<usize> {
    let raw = text.as_bytes();
    let mut out = Vec::with_capacity(raw.len() + 1);
    for (idx, &b) in raw.iter().enumerate() {
        if (b & 0b1100_0000) != 0b1000_0000 {
            out.push(idx);
        }
    }
    out.push(raw.len());
    out
}

fn mid_char_split(text: &str) -> usize {
    let borders = char_borders(text);
    borders[borders.len() / 2]
}

fn check_snap_block_bounds(snap: &Snapshot, ast: &Node) -> Result<(), String> {
    let Kind::Document { ref content, .. } = ast.kind else {
        return Err("expected Document root".to_string());
    };
    if snap.block_count() != content.len() {
        return Err(format!(
            "block_count={} != content.len()={} on {:?}",
            snap.block_count(),
            content.len(),
            snap.text()
        ));
    }
    for (idx, item) in content.iter().enumerate() {
        let actual = snap.block_bounds_at(idx);
        if actual != Some(item.span) {
            return Err(format!(
                "block_bounds_at({idx})={actual:?} != Some({:?}) on {:?}",
                item.span,
                snap.text()
            ));
        }
    }
    if let Some(oob) = snap.block_bounds_at(content.len()) {
        return Err(format!(
            "block_bounds_at({})={oob:?} != None on {:?}",
            content.len(),
            snap.text()
        ));
    }
    Ok(())
}

#[test]
fn snapshot_threads_and_utf16_scope_and_position_map() {
    // Cross-thread snapshot readers (borrowing `&snap1` proves `Sync`; moving `moved_snap` proves `Send`)
    // while writer continues mutating session.
    let mut session =
        Session::open("a\r\n猫🦀b\n\nlast", DialectProfile::core()).expect("open session");
    let snap1 = session.snapshot();
    let moved_snap = snap1.clone();

    let (snap2, _) = session
        .submit_edits(Revision(1), &[Edit::insert(0, "head\n\n")])
        .expect("insert head");

    thread::scope(|s| {
        let h1 = s.spawn(|| {
            // Line 2 is `猫🦀b`:
            // UTF-8: `a\r\n` = 3 bytes; `猫` = [3..6] (cols 1..3), `🦀` = [6..10] (cols 4..7), `b` = [10..11] (col 8).
            // UTF-16: `猫` = 1 unit (col 1..1), `🦀` = 2 units (cols 2..3), `b` = 1 unit (col 4..4).
            let u8_crab = snap1.scope_of(Bounds::new(6, 10), Unit::Utf8).expect("u8");
            assert_eq!(
                u8_crab,
                Scope {
                    start: Position { line: 2, column: 4 },
                    end: Position { line: 2, column: 7 },
                }
            );
            let u16_crab = snap1
                .scope_of(Bounds::new(6, 10), Unit::Utf16)
                .expect("u16");
            assert_eq!(
                u16_crab,
                Scope {
                    start: Position { line: 2, column: 2 },
                    end: Position { line: 2, column: 3 },
                }
            );
            let u16_b = snap1
                .scope_of(Bounds::new(10, 11), Unit::Utf16)
                .expect("u16 b");
            assert_eq!(
                u16_b,
                Scope {
                    start: Position { line: 2, column: 4 },
                    end: Position { line: 2, column: 4 },
                }
            );
            assert_eq!(snap1.text(), "a\r\n猫🦀b\n\nlast");
        });
        let snap2_ref = &snap2;
        let h2 = s.spawn(move || {
            let owned: Snapshot = moved_snap;
            assert_eq!(owned.revision(), Revision(1));
            // Shifted by `"head\n\n"` (6 bytes, 2 lines): `🦀` is now at [12..16] on line 4!
            let u16_crab = snap2_ref
                .scope_of(Bounds::new(12, 16), Unit::Utf16)
                .expect("u16 shifted");
            assert_eq!(
                u16_crab,
                Scope {
                    start: Position { line: 4, column: 2 },
                    end: Position { line: 4, column: 3 },
                }
            );
        });
        h1.join().expect("reader 1");
        h2.join().expect("reader 2");
    });

    // PositionMap Left/Right bias across disjoint insertion + replacement.
    let store = TextStore::from_text("0123456789");
    let (next_store, pos_map) = store
        .commit_batch(
            Revision(1),
            &[Edit::insert(2, "AB"), Edit::replace(5, 8, "WXYZ")],
        )
        .expect("valid batch")
        .expect("non-vacant");
    assert_eq!(next_store.full_text(), "01AB234WXYZ89");
    assert_eq!(pos_map.old_to_new(2, Side::Left), 2);
    assert_eq!(pos_map.old_to_new(2, Side::Right), 4);
    assert_eq!(pos_map.old_to_new(6, Side::Left), 7);
    assert_eq!(pos_map.old_to_new(6, Side::Right), 11);
    assert_eq!(pos_map.new_to_old(3, Side::Left), 2);
    assert_eq!(pos_map.new_to_old(3, Side::Right), 2);
    assert_eq!(pos_map.new_to_old(9, Side::Left), 5);
    assert_eq!(pos_map.new_to_old(9, Side::Right), 8);
}

#[test]
fn wire_equivalence_w01_and_w02() {
    let initial = "---\ntitle: Spec\n---\n\n# Head {#h1}\n\n> [!note] Info\n> Text with [[Page]] and [ref].\n\n[ref]: /a\n";
    let session = Session::open(initial, DialectProfile::core()).expect("open");
    let snap = session.snapshot();

    // W01: open snapshot AST, parse_oneshot AST, and wire decode round-trip match identically.
    let ast_open = snap.materialize_ast();
    let ast_oneshot = parse_oneshot(initial);
    let ast_oracle = baseline_parse(initial);
    assert_eq!(ast_open, ast_oneshot);
    assert_eq!(ast_open, ast_oracle);

    let encoded_open = wire::encode(&ast_open).expect("valid MCB4 wire");
    assert_eq!(&encoded_open[..4], wire::MARK);
    assert_eq!(encoded_open, wire::parse(initial));

    // W02: incremental edit session wire bytes match fresh wire::encode(&parse_oneshot(new_doc)) byte-for-byte.
    let mut ed_session = session;
    let pos = initial.find("/a").expect("find /a");
    let (snap2, diff2) = ed_session
        .submit_edits(
            Revision(1),
            &[
                Edit::insert(initial.find("Text").expect("Text"), "**bold** "),
                Edit::replace(pos, pos + 2, "/updated"),
            ],
        )
        .expect("submit W02 edits");
    assert!(!diff2.is_vacant());
    let final_src = snap2.text();
    let wire_inc = wire::encode(&snap2.materialize_ast()).expect("encode inc");
    let wire_fresh = wire::encode(&parse_oneshot(&final_src)).expect("encode fresh");
    let wire_oracle = wire::encode(&baseline_parse(&final_src)).expect("encode oracle");
    assert_eq!(
        wire_inc, wire_fresh,
        "W02 wire bytes must match fresh oneshot"
    );
    assert_eq!(
        wire_inc, wire_oracle,
        "W02 wire bytes must match baseline oracle"
    );
    assert_eq!(wire_inc, wire::parse(&final_src));
}

#[test]
fn three_path_equivalence_across_all_fixtures_and_upstream() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let fixture_dir = root.join("specs/fixtures");
    let mut fixture_files: Vec<String> = fs::read_dir(&fixture_dir)
        .expect("read specs/fixtures")
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            name.ends_with(".txt").then_some(name)
        })
        .collect();
    fixture_files.sort();

    let mut all_cases = Vec::new();
    for file in &fixture_files {
        let text = fs::read_to_string(fixture_dir.join(file)).expect("read fixture file");
        all_cases.extend(load_fixture_file(file, &text));
    }
    assert!(
        all_cases.len() >= 4_199,
        "expected >= 4199 shared fixtures, loaded {}",
        all_cases.len()
    );

    let upstream_commonmark = fs::read_to_string(root.join("specs/upstream/commonmark/spec.txt"))
        .expect("commonmark spec");
    let upstream_table_ext =
        fs::read_to_string(root.join("specs/upstream/gfm/spec.txt")).expect("cmark-gfm spec");
    let cm_cases = load_upstream_file("commonmark-0.31.2", &upstream_commonmark);
    let ext_cases: Vec<CaseItem> = load_upstream_file("cmark-gfm", &upstream_table_ext)
        .into_iter()
        .skip(cm_cases.len())
        .collect();
    assert!(cm_cases.len() >= 652);
    all_cases.extend(cm_cases);
    all_cases.extend(ext_cases);

    for case in &all_cases {
        let src = &case.markdown;
        let oracle_ast = baseline_parse(src);
        let full_ast = parse_oneshot(src);
        let full_dump = dump(&full_ast, src);

        if let Some(ref exp) = case.expected {
            assert_eq!(
                &full_dump, exp,
                "{} example {}: new_full dump differs from fixture expected",
                case.file, case.number
            );
        }
        assert_eq!(
            full_ast, oracle_ast,
            "{} example {}: new_full AST differs from baseline oracle\nsrc: {:?}",
            case.file, case.number, src
        );

        for short in [false, true] {
            let fresh_sess = open(src, DialectProfile::core(), short);
            let fresh_snap = fresh_sess.snapshot();
            if let Err(detail) = check_snap_block_bounds(&fresh_snap, &full_ast) {
                panic!(
                    "{} example {} fresh bounds: {detail}",
                    case.file, case.number
                );
            }
            checks::check_nodes(src, &fresh_snap);
            checks::check_tokens(src, &fresh_snap);

            // Incremental build & edit-restore check on the same fixture!
            let split = mid_char_split(src);
            let mut session = open(&src[..split], DialectProfile::core(), short);
            let mut rev = session.snapshot().revision();
            if split < src.len() {
                let (s1, _) = session
                    .submit_edits(rev, &[Edit::insert(split, &src[split..])])
                    .expect("append second half");
                rev = s1.revision();
            }
            let inc_snap = session.snapshot();
            let inc_ast = inc_snap.materialize_ast();
            assert_eq!(
                inc_ast, full_ast,
                "{} example {}: incremental two-step AST differs from new_full\nsrc: {:?}",
                case.file, case.number, src
            );
            if let Err(detail) = check_snap_block_bounds(&inc_snap, &inc_ast) {
                panic!(
                    "{} example {} two-step bounds: {detail}",
                    case.file, case.number
                );
            }
            checks::check_same(src, &inc_snap, &fresh_snap);

            // Perturb at `split` and undo back to `src`, verifying exact convergence!
            let (s_mut, _) = session
                .submit_edits(rev, &[Edit::insert(split, "\n\nprobe\n\n")])
                .expect("insert perturbation");
            let mut_text = s_mut.text();
            let mut_ast = s_mut.materialize_ast();
            assert_eq!(
                mut_ast,
                parse_oneshot(&mut_text),
                "{} example {}: perturbed incremental AST differs from oneshot",
                case.file,
                case.number
            );
            checks::check_nodes(&mut_text, &s_mut);
            checks::check_tokens(&mut_text, &s_mut);
            if let Err(detail) = check_snap_block_bounds(&s_mut, &mut_ast) {
                panic!(
                    "{} example {} perturbed bounds: {detail}",
                    case.file, case.number
                );
            }
            let (s_restored, _) = session
                .submit_edits(
                    s_mut.revision(),
                    &[Edit::delete(split, split + "\n\nprobe\n\n".len())],
                )
                .expect("undo perturbation");
            assert_eq!(
                s_restored.materialize_ast(),
                full_ast,
                "{} example {}: restored incremental AST differs from new_full\nsrc: {:?}",
                case.file,
                case.number,
                src
            );
            if let Err(detail) = check_snap_block_bounds(&s_restored, &full_ast) {
                panic!(
                    "{} example {} restored bounds: {detail}",
                    case.file, case.number
                );
            }
        }
    }
}

#[test]
fn conflict_pairs_incremental_forward_and_undo() {
    let pairs: &[(&str, &str, &str, usize, usize, &str)] = &[
        (
            "C01",
            "> line 1\n# lazy line 2",
            "> line 1\nlazy line 2",
            9,
            9,
            "# ",
        ),
        ("C02", "Heading\n---", "Heading\n\n---", 7, 8, ""),
        ("C03", "a | b\n--- | ---", "a | b\n---", 9, 9, " | ---"),
        (
            "C04",
            "| a | b |\n| - | - |",
            "| a | b |\n| - |",
            15,
            15,
            " - |",
        ),
        (
            "C05",
            "---\ntitle: A\n---\n\nbody",
            "---\ntitle: A\n\nbody",
            13,
            13,
            "---\n",
        ),
        (
            "C06",
            "`*em* [[Page]] [id]`\n\n[id]: /u",
            "`*em* [[Page]] [id]\n\n[id]: /u",
            19,
            19,
            "`",
        ),
        (
            "C07",
            "[[Page]]\n\n[Page]: /u",
            "[Page]\n\n[Page]: /u",
            0,
            6,
            "[[Page]]",
        ),
        (
            "C08",
            "[txt](/direct){.btn}",
            "[txt]{.btn}",
            5,
            5,
            "(/direct)",
        ),
        ("C09", "a^[sup]^", "a^[sup^", 6, 6, "]"),
        ("C10", "~~sub~~", "~sub~", 0, 5, "~~sub~~"),
        (
            "C11",
            "\\\\(x + 1\\\\)",
            "\\(x + 1\\)",
            0,
            9,
            "\\\\(x + 1\\\\)",
        ),
        ("C12", "%%\nvisible\n%%", "%%\nvisible", 10, 10, "\n%%"),
        ("C13", "Term\n:   Meaning", "Term\n:Meaning", 6, 6, "   "),
        ("C14", "> quote\n\n# qid#", "> quote\n\n#qid#", 10, 10, " "),
        ("C15", "#team@example.com", "team@example.com", 0, 0, "#"),
    ];

    for &(cid, first_in, second_in, start, end, ins) in pairs {
        let mut session = Session::open(second_in, DialectProfile::core()).expect("open second_in");
        assert_eq!(
            session.snapshot().materialize_ast(),
            baseline_parse(second_in),
            "{cid} init"
        );
        assert_eq!(
            session.snapshot().materialize_ast(),
            parse_oneshot(second_in),
            "{cid} oneshot"
        );

        let (s_fwd, _) = session
            .submit_edits(Revision(1), &[Edit::replace(start, end, ins)])
            .expect("forward edit");
        assert_eq!(s_fwd.text(), first_in, "{cid} forward text");
        assert_eq!(
            s_fwd.materialize_ast(),
            baseline_parse(first_in),
            "{cid} forward oracle"
        );
        assert_eq!(
            s_fwd.materialize_ast(),
            parse_oneshot(first_in),
            "{cid} forward oneshot"
        );

        let (s_undo, _) = session
            .submit_edits(
                Revision(2),
                &[Edit::replace(
                    start,
                    start + ins.len(),
                    &second_in[start..end],
                )],
            )
            .expect("undo edit");
        assert_eq!(s_undo.text(), second_in, "{cid} undo text");
        assert_eq!(
            s_undo.materialize_ast(),
            baseline_parse(second_in),
            "{cid} undo oracle"
        );
    }
}

#[test]
fn local_workloads_1k_10k_100k_short_paragraphs() {
    for &count in &[1_000usize, 10_000, 100_000] {
        let mut doc = String::with_capacity(count * 32);
        for i in 0..count {
            if i > 0 {
                doc.push_str("\n\n");
            }
            doc.push_str(&format!("Paragraph {i:06} holds words."));
        }

        let mut session = Session::open(&doc, DialectProfile::core()).expect("open short paras");
        let s1 = session.snapshot();

        // 1. Edit first paragraph
        let first_b = s1.block_bounds_at(0).expect("first bounds");
        let mid_keep_addr = s1.shared_block_addr(count / 2).expect("mid addr");
        let mid_keep_inl = s1.shared_inline_addr(count / 2).expect("mid inl");
        let (s2, _) = session
            .submit_edits(
                s1.revision(),
                &[Edit::replace(
                    first_b.start,
                    first_b.end,
                    "Paragraph 000000 edited.",
                )],
            )
            .expect("edit first");
        let c2 = s2.counters();
        assert_eq!(c2.full_fallbacks, 0);
        assert_eq!(c2.flattened_bytes, 0);
        assert!(
            c2.inline_hosts <= 1,
            "count={count} first inline_hosts={}",
            c2.inline_hosts
        );
        assert!(
            c2.block_lines <= 16,
            "count={count} first block_lines={}",
            c2.block_lines
        );
        assert!(c2.reused_blocks >= count - 2);
        assert_eq!(s2.shared_block_addr(count / 2), Some(mid_keep_addr));
        assert_eq!(s2.shared_inline_addr(count / 2), Some(mid_keep_inl));

        // 2. Edit middle paragraph
        let mid_idx = count / 2;
        let mid_b = s2.block_bounds_at(mid_idx).expect("mid bounds");
        let tail_addr = s2.shared_block_addr(count - 1).expect("tail addr");
        let (s3, _) = session
            .submit_edits(
                s2.revision(),
                &[Edit::replace(
                    mid_b.start,
                    mid_b.end,
                    "Middle paragraph edited.",
                )],
            )
            .expect("edit middle");
        let c3 = s3.counters();
        assert_eq!(c3.full_fallbacks, 0);
        assert_eq!(c3.flattened_bytes, 0);
        assert!(c3.inline_hosts <= 1);
        assert!(c3.block_lines <= 16);
        assert!(c3.reused_blocks >= count - 2);
        assert_eq!(s3.shared_block_addr(count - 1), Some(tail_addr));

        // 3. Edit last paragraph
        let last_b = s3.block_bounds_at(count - 1).expect("last bounds");
        let (s4, _) = session
            .submit_edits(
                s3.revision(),
                &[Edit::replace(
                    last_b.start,
                    last_b.end,
                    "Last paragraph edited.",
                )],
            )
            .expect("edit last");
        let c4 = s4.counters();
        assert_eq!(c4.full_fallbacks, 0);
        assert_eq!(c4.flattened_bytes, 0);
        assert!(c4.inline_hosts <= 1);
        assert!(c4.block_lines <= 16);
        assert!(c4.reused_blocks >= count - 2);

        // 4. Dual-end batch edit (`10%` and `90%`)
        let idx_lo = count / 10;
        let idx_hi = (count * 9) / 10;
        let b_lo = s4.block_bounds_at(idx_lo).expect("lo bounds");
        let b_hi = s4.block_bounds_at(idx_hi).expect("hi bounds");
        let (s5, _) = session
            .submit_edits(
                s4.revision(),
                &[
                    Edit::replace(b_lo.start, b_lo.end, "Ten percent edited."),
                    Edit::replace(b_hi.start, b_hi.end, "Ninety percent edited."),
                ],
            )
            .expect("dual edit");
        let c5 = s5.counters();
        assert_eq!(c5.full_fallbacks, 0);
        assert_eq!(c5.flattened_bytes, 0);
        assert!(c5.inline_hosts <= 2);
        assert!(c5.block_lines <= 32);
        assert!(c5.reused_blocks >= count - 4);

        if count <= 10_000 {
            let text5 = s5.text();
            assert_eq!(s5.materialize_ast(), parse_oneshot(&text5));
        }
    }
}

#[test]
fn fault_switches_break_invariants_when_active() {
    // Fault 1 (`no_reuse: true`): breaks suffix reuse so local edit blows past `block_lines <= 16`.
    let mut doc = String::new();
    for i in 0..200usize {
        if i > 0 {
            doc.push_str("\n\n");
        }
        doc.push_str(&format!("Para {i:03}"));
    }
    let mut s_broken_reuse = Session::open(&doc, DialectProfile::core()).expect("open");
    s_broken_reuse.set_fault_switches(FaultSwitch {
        no_reuse: true,
        drop_miss_deps: false,
        weak_fence_check: false,
        row_tile: None,
        prose_span: None,
        window: None,
    });
    let b10 = s_broken_reuse.snapshot().block_bounds_at(10).expect("b10");
    let (snap_no_reuse, _) = s_broken_reuse
        .submit_edits(
            Revision(1),
            &[Edit::replace(b10.start, b10.end, "Changed 10")],
        )
        .expect("edit");
    assert!(
        snap_no_reuse.counters().block_lines > 16
            && snap_no_reuse.counters().reused_blocks <= 10
            && snap_no_reuse.counters().ran_to_eof,
        "Fault 1 must cause suffix reuse gate to fail when enabled: {:?}",
        snap_no_reuse.counters()
    );

    // Fault 2 (`drop_miss_deps: true`): drops unresolved reverse edge so remote `[id]: /x` fails to update `[id]`.
    let mut s_broken_miss =
        Session::open("[id]\n\nmid\n\ntail", DialectProfile::core()).expect("open");
    s_broken_miss.set_fault_switches(FaultSwitch {
        no_reuse: false,
        drop_miss_deps: true,
        weak_fence_check: false,
        row_tile: None,
        prose_span: None,
        window: None,
    });
    // Replace `[id]` with `[id2]` while `drop_miss_deps` is active so its miss edge is dropped!
    let (s_re, _) = s_broken_miss
        .submit_edits(Revision(1), &[Edit::replace(0, 4, "[id2]")])
        .expect("record [id2] with drop_miss_deps");
    let end_off = s_re.len_bytes();
    let (s_def, _) = s_broken_miss
        .submit_edits(s_re.revision(), &[Edit::insert(end_off, "\n\n[id2]: /x")])
        .expect("append remote def");
    assert_ne!(
        s_def.materialize_ast(),
        parse_oneshot(&s_def.text()),
        "Fault 2 must cause remote unresolved reference activation to diverge when miss edges are dropped"
    );

    // Fault 3 (`weak_fence_check: true`): cuts unclosed `~~~` fence at blank line, breaking AST equivalence!
    let mut s_broken_fence =
        Session::open("~~~\ncode\n\nafter", DialectProfile::core()).expect("open");
    s_broken_fence.set_fault_switches(FaultSwitch {
        no_reuse: false,
        drop_miss_deps: false,
        weak_fence_check: true,
        row_tile: None,
        prose_span: None,
        window: None,
    });
    let (s_f, _) = s_broken_fence
        .submit_edits(Revision(1), &[Edit::replace(0, 3, "~~~~")])
        .expect("rescan with weak_fence_check");
    assert_ne!(
        s_f.materialize_ast(),
        parse_oneshot(&s_f.text()),
        "Fault 3 must cause unclosed fence across blank line to diverge when checkpoint ignores fence state"
    );
}

#[derive(Clone, Debug)]
enum FuzzStep {
    Lone(Edit),
    Dual(Edit, Edit),
    /// To the core profile (0), one with some features off (1), or
    /// CommonMark (2): the edit suites run under both bases (A8.5).
    SwitchProfile(u8),
}

struct XorState(u64);

impl XorState {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn pick(&mut self, upper: usize) -> usize {
        if upper == 0 {
            0
        } else {
            (self.next_u64() as usize) % upper
        }
    }
}

const PIECES: &[&str] = &[
    "a",
    " ",
    "\n",
    "\r",
    "\r\n",
    "\n\n",
    "# ",
    "## Head {#id}\n",
    "---\n",
    "===",
    "```rust\n",
    "```\n",
    "~~~\n",
    "> ",
    "> [!note] Callout\n",
    "- ",
    "1. ",
    "[x] ",
    "*",
    "**",
    "~~",
    "==",
    "++",
    "^",
    "~",
    "`",
    "[id]",
    "[",
    "]",
    "](u)",
    "][id]",
    "]{.c}",
    "^[",
    "![",
    " www.ex.am ",
    // Text with no word in it, which is cut in a word, after a comma or
    // between characters that are not ASCII, and what is told by the
    // text around such a place.
    "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcdefghijkl",
    "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef01234567",
    "1,2,3,\"k\":4,",
    "\u{1F600}\u{1F600}\u{1F600}",
    "@ex.am",
    "http://",
    "mailto:",
    "|20x30]",
    "[t](u \"",
    "\" ",
    "\")",
    "\\\"",
    "'",
    "(u 'a",
    "\n\n[id]: /url \"title\"\n\n",
    "[[Wiki|Alias]]",
    "![[embed.png]]",
    "[^fn]",
    "\n\n[^fn]: note text\n\n",
    "@k",
    ";",
    " @b; ",
    "[@a ",
    "@k [",
    "$x+1$",
    "$$\na=b\n$$\n",
    "%%comment%%",
    "%%",
    "$$",
    "\\\\(",
    "\\\\)",
    "\\\\[x\\\\]",
    "<!--",
    "-->",
    "<![CDATA[",
    "]]>",
    "<?x",
    "?>",
    "{.cls # anchor}",
    "Term\n:   Def\n",
    ":::box\ninner\n:::\n",
    "::: box\ninner\n:::\n",
    "| c1 | c2 |\n| - | - |\n| v1 | v2 |\n",
    "|",
    " | x",
    "| a | b || d \\| e | f |\n",
    "|:-|-:|:-:|-|-|\n",
    "#id#\n",
    "> ```\n",
    "- > ```\n",
    "```\n\n",
    "猫",
    "🦀",
    "e\u{0301}",
    "👨‍👩‍👧‍👦",
];

fn profile_for_mode(mode: u8) -> DialectProfile {
    use markdown_core::session::{Base, ProfileChoice};
    let mut choice = ProfileChoice::of(if mode == 2 {
        Base::CommonMark
    } else {
        Base::Core
    });
    if mode == 1 {
        for feature in [Feature::CrossLinks, Feature::Formulas, Feature::Marks] {
            choice.disable.insert(feature);
        }
    }
    DialectProfile::from_choice(&choice).expect("expected a profile")
}

fn check_trace(initial: &str, steps: &[FuzzStep], short: bool) -> Result<(), (usize, String)> {
    let mut session = open(initial, DialectProfile::core(), short);
    let mut mode_minimal = 0u8;
    for (idx, step) in steps.iter().enumerate() {
        let before = session.snapshot();
        let rev = before.revision();
        // A step that panics fails as one that reads wrong does: its trace
        // is shrunk too.
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match step {
            FuzzStep::Lone(ed) => session
                .submit_edits(rev, std::slice::from_ref(ed))
                .expect("valid lone fuzz edit"),
            FuzzStep::Dual(e1, e2) => session
                .submit_edits(rev, &[e1.clone(), e2.clone()])
                .expect("valid dual fuzz edit"),
            FuzzStep::SwitchProfile(min) => session
                .set_profile(rev, profile_for_mode(*min))
                .expect("valid profile switch"),
        }));
        let Ok((made, diff)) = done else {
            return Err((idx, format!("step {idx} panicked on {:?}", before.text())));
        };
        if let FuzzStep::SwitchProfile(min) = step {
            mode_minimal = *min;
        }

        let snap = session.snapshot();
        let cur_text = snap.text();
        let fresh_session = open(&cur_text, profile_for_mode(mode_minimal), short);
        let fresh_snap = fresh_session.snapshot();
        let inc_ast = snap.materialize_ast();
        let fresh_ast = fresh_snap.materialize_ast();
        if inc_ast != fresh_ast {
            return Err((
                idx,
                format!(
                    "step {idx} AST mismatch on {:?}\ninc:\n{}\nfresh:\n{}",
                    cur_text,
                    dump(&inc_ast, &cur_text),
                    dump(&fresh_ast, &cur_text)
                ),
            ));
        }
        if let Err(detail) = check_snap_block_bounds(&snap, &inc_ast) {
            return Err((idx, format!("step {idx} inc bounds: {detail}")));
        }
        if let Err(detail) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            checks::check_nodes(&cur_text, &snap);
            checks::check_tokens(&cur_text, &snap);
            checks::check_same(&cur_text, &snap, &fresh_snap);
            diffs::check_diff(&cur_text, &before, &snap, &diff);
            // A4.3: a whole pass is for a new profile alone. The counters
            // are those of this step: one that changes nothing makes no
            // snapshot, and the session's is still what the step before
            // left.
            assert!(
                matches!(step, FuzzStep::SwitchProfile(_))
                    || made.counters().fallback_reasons.is_empty(),
                "a fallback with no new profile"
            );
        })) {
            let text = detail
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| {
                    detail
                        .downcast_ref::<&str>()
                        .map(|text| (*text).to_string())
                })
                .unwrap_or_default();
            return Err((idx, format!("step {idx} tiles: {text}")));
        }
        if let Err(detail) = check_snap_block_bounds(&fresh_snap, &fresh_ast) {
            return Err((idx, format!("step {idx} fresh bounds: {detail}")));
        }
        if mode_minimal == 0 {
            let oracle_ast = baseline_parse(&cur_text);
            if inc_ast != oracle_ast {
                return Err((
                    idx,
                    format!(
                        "step {idx} oracle mismatch on {:?}\ninc:\n{}\noracle:\n{}",
                        cur_text,
                        dump(&inc_ast, &cur_text),
                        dump(&oracle_ast, &cur_text)
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// The tiles of `diff` whose bytes changed and that are on both sides, as
/// owner, old bounds and new bounds.
fn replaced(diff: &EditDiff) -> Vec<(OwnerId, Bounds, Bounds)> {
    diff.tiles
        .iter()
        .filter(|tile| tile.causes.has(Cause::Text))
        .filter_map(|tile| Some((tile.owner, tile.before?, tile.after?)))
        .collect()
}

/// The new tiles of `diff`.
fn inserted(diff: &EditDiff) -> Vec<(OwnerId, Bounds)> {
    diff.tiles
        .iter()
        .filter(|tile| tile.before.is_none())
        .filter_map(|tile| Some((tile.owner, tile.after?)))
        .collect()
}

/// The tiles of `diff` that are no more.
fn removed(diff: &EditDiff) -> Vec<(OwnerId, Bounds)> {
    diff.tiles
        .iter()
        .filter(|tile| tile.after.is_none())
        .filter_map(|tile| Some((tile.owner, tile.before?)))
        .collect()
}

/// The tiles of `diff` whose bytes are as they were, with where each is.
fn remote(diff: &EditDiff) -> Vec<(OwnerId, Bounds)> {
    diff.tiles
        .iter()
        .filter(|tile| !tile.causes.has(Cause::Text) && tile.before.is_some())
        .filter_map(|tile| Some((tile.owner, tile.after?)))
        .collect()
}

/// The surviving enclosing containers reported in `diff.containers`, as
/// `(opener_owner, bounds)`.
fn held(diff: &EditDiff) -> Vec<(OwnerId, Bounds)> {
    diff.containers
        .iter()
        .map(|item| (item.opener_owner, item.bounds))
        .collect()
}

/// The convex hull covering non-empty `touched_parts` on a `TileDelta`.
fn touched_hull(parts: &[Bounds]) -> Option<Bounds> {
    Some(Bounds::new(parts.first()?.start, parts.last()?.end))
}

/// The bounds that the tiles of `list` cover, from the first to the last.
fn hull(list: &[(OwnerId, Bounds)]) -> Option<Bounds> {
    Some(Bounds::new(list.first()?.1.start, list.last()?.1.end))
}

fn shrink_steps(initial: &str, bad_trace: &[FuzzStep], short: bool) -> Vec<FuzzStep> {
    let mut cur = bad_trace.to_vec();
    // Truncate suffix past first broken step.
    if let Err((fail_at, _)) = check_trace(initial, &cur, short) {
        cur.truncate(fail_at + 1);
    }
    // Delta-remove unneeded intermediate steps whenever remaining trace remains valid and still fails!
    let mut idx = 0usize;
    while idx + 1 < cur.len() {
        let mut candidate = cur.clone();
        candidate.remove(idx);
        if valid_step_sequence(initial, &candidate)
            && check_trace(initial, &candidate, short).is_err()
        {
            cur = candidate;
        } else {
            idx += 1;
        }
    }
    cur
}

fn valid_step_sequence(initial: &str, steps: &[FuzzStep]) -> bool {
    let mut store = TextStore::from_text(initial);
    for step in steps {
        match step {
            FuzzStep::Lone(ed) => match store.commit_batch(Revision(1), std::slice::from_ref(ed)) {
                Ok(Some((next, _))) => store = next,
                Ok(None) => {}
                Err(_) => return false,
            },
            FuzzStep::Dual(e1, e2) => {
                match store.commit_batch(Revision(1), &[e1.clone(), e2.clone()]) {
                    Ok(Some((next, _))) => store = next,
                    Ok(None) => {}
                    Err(_) => return false,
                }
            }
            FuzzStep::SwitchProfile(_) => {}
        }
    }
    true
}

#[test]
fn seeded_random_edit_sessions_with_shrinker() {
    let seed_count: u64 = env::var("FUZZ_SEEDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20);
    let step_count: usize = env::var("FUZZ_STEPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100);
    // The first seed: a stretch of seeds is run again from there.
    let first_seed: u64 = env::var("FUZZ_FROM")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);

    // Lines that hold more than a label does, with brackets around it.
    let far = words(900);
    let link = format!("[a {far}b](u) c\n");
    let note = format!("*x ^[n {far}www.ex.am d] e* [f\n");
    let starters = [
        "",
        "---\ntitle: Seed\n---\n\n# Intro\n\nParagraph [id].\n\n[id]: /home\n",
        "> - > 1. Deep container\n\n```ts\nconst x = 1;\n```\n",
        "Line 1\r\nLine 2\r\n\r\n猫🦀 text",
        &"word ".repeat(300),
        &link,
        &note,
        "| a | b | c | d | e | f | g |\n|-|-|-|-|-|-|-|\n| 1 | 2 | 3 | 4 | 5 | 6 | 7 |\n> | h | i | j |\n> |:-|-|-:|\n> | 8 | 9 | 0 |\n",
    ];

    for seed in first_seed..first_seed + seed_count {
        let mut rand_state = XorState::new((seed << 17) ^ 0x517C_C1B7_2722_0A95);
        let init = starters[(seed as usize) % starters.len()];
        let mut shadow = String::from(init);
        let mut undo_stack: Vec<String> = Vec::new();
        let mut steps: Vec<FuzzStep> = Vec::with_capacity(step_count);

        for step_idx in 0..step_count {
            let roll = rand_state.pick(20);
            if roll == 0 && !shadow.is_empty() {
                // Clear whole document to vacant
                undo_stack.push(shadow.clone());
                let ed = Edit::delete(0, shadow.len());
                shadow.clear();
                steps.push(FuzzStep::Lone(ed));
            } else if roll == 1 && !undo_stack.is_empty() {
                // Undo to prior state via exact replacement
                let prev = undo_stack.pop().expect("undo state");
                let ed = Edit::replace(0, shadow.len(), prev.clone());
                shadow = prev;
                steps.push(FuzzStep::Lone(ed));
            } else if roll == 2 && step_idx % 7 == 0 {
                let min_flag = u8::try_from(rand_state.pick(3)).expect("a mode");
                steps.push(FuzzStep::SwitchProfile(min_flag));
            } else if roll <= 5 && shadow.len() >= 8 {
                // Disjoint dual edit
                let borders = char_borders(&shadow);
                if borders.len() >= 5 {
                    let i1 = rand_state.pick(borders.len() / 2);
                    let i2 = i1 + rand_state.pick((borders.len() / 2) - i1).min(3);
                    let rest_start = (borders.len() / 2) + 1;
                    let i3 = rest_start + rand_state.pick(borders.len() - rest_start);
                    let i4 = i3 + rand_state.pick(borders.len() - i3).min(3);
                    let b1 = Bounds::new(borders[i1], borders[i2]);
                    let b2 = Bounds::new(borders[i3], borders[i4]);
                    if b1.end < b2.start {
                        let t1 = PIECES[rand_state.pick(PIECES.len())];
                        let t2 = PIECES[rand_state.pick(PIECES.len())];
                        undo_stack.push(shadow.clone());
                        let mut next_s = String::from(&shadow[..b1.start]);
                        next_s.push_str(t1);
                        next_s.push_str(&shadow[b1.end..b2.start]);
                        next_s.push_str(t2);
                        next_s.push_str(&shadow[b2.end..]);
                        shadow = next_s;
                        steps.push(FuzzStep::Dual(
                            Edit::replace(b1.start, b1.end, t1),
                            Edit::replace(b2.start, b2.end, t2),
                        ));
                        continue;
                    }
                }
                let ed = Edit::insert(shadow.len(), "\n");
                shadow.push('\n');
                steps.push(FuzzStep::Lone(ed));
            } else {
                let borders = char_borders(&shadow);
                let s_idx = rand_state.pick(borders.len());
                let max_span = (borders.len() - s_idx).min(6);
                let e_idx = s_idx + rand_state.pick(max_span.max(1));
                let start = borders[s_idx];
                let end = borders[e_idx];
                let ins = PIECES[rand_state.pick(PIECES.len())];
                undo_stack.push(shadow.clone());
                let mut next_s = String::from(&shadow[..start]);
                next_s.push_str(ins);
                next_s.push_str(&shadow[end..]);
                shadow = next_s;
                steps.push(FuzzStep::Lone(Edit::replace(start, end, ins)));
            }
        }

        // Each other seed cuts the rows of a table short.
        let short = seed % 2 == 0;
        if let Err((_, detail)) = check_trace(init, &steps, short) {
            let minimal_steps = shrink_steps(init, &steps, short);
            let (_, shrunk_detail) =
                check_trace(init, &minimal_steps, short).expect_err("shrunk trace must still fail");
            panic!(
                "Seed {seed} (short rows: {short}) failed!\nOriginal failure: {detail}\nShrunk ({} -> {} steps): {shrunk_detail}\nMinimal replay init={init:?}\nsteps={minimal_steps:#?}",
                steps.len(),
                minimal_steps.len()
            );
        }

        // Also inject invalid edits against a live session on every seed and verify zero state corruption!
        let mut err_session =
            Session::open("猫\n\nworld", DialectProfile::core()).expect("open err session");
        let before_snap = err_session.snapshot();
        assert!(matches!(
            err_session.submit_edits(Revision(99), &[Edit::insert(0, "x")]),
            Err(SessionError::StaleRevision { .. })
        ));
        assert!(matches!(
            err_session.submit_edits(Revision(1), &[Edit::insert(1, "x")]),
            Err(SessionError::NotCharBorder { offset: 1 })
        ));
        assert!(matches!(
            err_session.submit_edits(Revision(1), &[Edit::replace(0, 999, "x")]),
            Err(SessionError::OutOfBounds { .. })
        ));
        assert!(matches!(
            err_session.submit_edits(
                Revision(1),
                &[Edit::replace(0, 3, "a"), Edit::insert(3, "b")]
            ),
            Err(SessionError::BorderInsert { .. })
        ));
        assert_eq!(err_session.snapshot().revision(), before_snap.revision());
        assert_eq!(err_session.snapshot().text(), before_snap.text());
    }

    // Verify long delimiter run linear resilience in incremental session.
    let stars = "*".repeat(5_000) + " tail";
    let mut star_session = Session::open(&stars, DialectProfile::core()).expect("stars");
    let (s_star, _) = star_session
        .submit_edits(Revision(1), &[Edit::insert(stars.len(), "!")])
        .expect("append !");
    assert!(matches!(
        s_star.materialize_ast().kind,
        Kind::Document { .. }
    ));
}

#[test]
fn editor_consumer_contract_flow() {
    let doc = "# 🦀 Title\n\nParagraph with [ref].\n\n[ref]: /v1\n";
    let mut session = Session::open(doc, DialectProfile::core()).expect("open editor");
    let s1 = session.snapshot();
    assert_eq!(s1.revision(), Revision(1));
    assert_eq!(
        s1.resolve_reference("ref").expect("winner v1").destination,
        "/v1"
    );

    let v1_pos = doc.find("/v1").expect("find /v1");
    let (s2, diff) = session
        .submit_edits(s1.revision(), &[Edit::replace(v1_pos, v1_pos + 3, "/v2")])
        .expect("update ref url");
    assert_eq!(diff.base_revision, Revision(1));
    assert_eq!(diff.new_revision, Revision(2));
    assert_eq!(replaced(&diff).len(), 1);
    assert_eq!(remote(&diff).len(), 1);
    assert_eq!(
        s2.resolve_reference("ref").expect("winner v2").destination,
        "/v2"
    );

    // UTF-16 scope query on `# 🦀 Title` (`# ` = 2 UTF-16 units, `🦀` = 2 UTF-16 units, ` Title` = 6 UTF-16 units -> cols 1..10).
    let head_bounds = s2.block_bounds_at(0).expect("head bounds");
    let head_u16 = s2
        .scope_of(head_bounds, Unit::Utf16)
        .expect("head u16 scope");
    assert_eq!(
        head_u16,
        Scope {
            start: Position { line: 1, column: 1 },
            end: Position {
                line: 1,
                column: 10
            },
        }
    );

    let wire_bytes = wire::encode(&s2.materialize_ast()).expect("encode MCB4");
    assert_eq!(wire_bytes, wire::parse(&s2.text()));
}

fn scan_pair_token(
    buf: &[u8],
    pos: usize,
) -> Result<markdown_core::session::CustomInlineMatch, usize> {
    let Some(&first) = buf.get(pos) else {
        return Err(pos);
    };
    if buf.get(pos + 1) != Some(&first) {
        return Err(pos + 1);
    }
    let mut cur = pos + 2;
    while cur + 1 < buf.len() {
        if buf[cur] == b'\n' || buf[cur] == b'\r' {
            return Err(cur);
        }
        if buf[cur] == first && buf[cur + 1] == first && cur > pos + 2 {
            let text = String::from_utf8_lossy(&buf[pos + 2..cur]).into_owned();
            return Ok(markdown_core::session::CustomInlineMatch {
                consumed: (cur + 2) - pos,
                read_end: cur + 2,
                literal: text,
                as_code: true,
            });
        }
        cur += 1;
    }
    Err(buf.len())
}

#[test]
fn custom_rule_starter_switch_updates_profile() {
    use markdown_core::session::{Phase, RuleId, RuleSpec};

    let make_prof = |starter: &'static [u8]| {
        ProfileBuilder::core()
            .register_rule(RuleSpec {
                id: RuleId(900),
                name: "pair_code",
                phase: Phase::InlineLexical,
                feature: None,
                starters: starter,
                before: Vec::new(),
                after: Vec::new(),
                requires: Vec::new(),
                can_interrupt_paragraph: false,
                schema_version: 1,
                custom_inline: Some(scan_pair_token),
            })
            .build()
            .expect("valid custom profile")
    };

    let prof_q = make_prof(b"?");
    let prof_semi = make_prof(b";");
    assert_ne!(
        prof_q.id(),
        prof_semi.id(),
        "custom rules with distinct starters must produce distinct ProfileIds"
    );

    let src = "alpha ??one?? and ;;two;;";
    let mut session = Session::open(src, prof_q).expect("open prof_q");
    let s1 = session.snapshot();
    let d1 = dump(&s1.materialize_ast(), src);
    assert!(d1.contains("Code") && d1.contains("\"one\""));

    let (s2, diff) = session
        .set_profile(s1.revision(), prof_semi.clone())
        .expect("switch starter ? -> ;");
    assert_eq!(s2.revision(), Revision(2));
    assert!(!diff.is_vacant());
    let fresh_semi = Session::open(src, prof_semi).expect("fresh semi");
    assert_eq!(
        s2.materialize_ast(),
        fresh_semi.snapshot().materialize_ast()
    );
}

#[test]
fn tail_edit_reach_search_is_sublinear() {
    let mut doc_text = String::with_capacity(100_000 * 10);
    for idx in 0..100_000usize {
        if idx > 0 {
            doc_text.push_str("\n\n");
        }
        doc_text.push_str(&format!("P{idx:06}"));
    }
    let mut session = Session::open(&doc_text, DialectProfile::core()).expect("open 100k");
    let s1 = session.snapshot();
    let tail_pos = doc_text.len() - 3;
    let (s2, _) = session
        .submit_edits(
            s1.revision(),
            &[Edit::replace(tail_pos, tail_pos + 3, "XYZ")],
        )
        .expect("edit 100k tail");

    assert!(
        s2.counters().tree_steps <= 64,
        "100k tail edit must prune max_reach subtrees in O(log B), got {} steps",
        s2.counters().tree_steps
    );

    // Also verify a wide-lookahead unclosed `%%` block at tile 0 is discovered in O(log B)!
    let mut unclosed = String::from("%% open comment\n\n");
    for idx in 0..5_000usize {
        unclosed.push_str(&format!("Mid {idx:04}\n\n"));
    }
    unclosed.push_str("Tail line");
    let mut c_session = Session::open(&unclosed, DialectProfile::core()).expect("open unclosed");
    let cs1 = c_session.snapshot();
    let (cs2, _) = c_session
        .submit_edits(cs1.revision(), &[Edit::insert(unclosed.len(), " %%")])
        .expect("close comment at tail");
    assert!(
        cs2.counters().tree_steps <= 64,
        "wide-lookahead tile discovery must remain O(log B), got {} steps",
        cs2.counters().tree_steps
    );
    assert_eq!(cs2.materialize_ast(), parse_oneshot(&cs2.text()));
}

#[test]
fn persistent_index_shares_untouched_shards() {
    let mut doc_text = String::from("Lead paragraph.\n\n");
    for idx in 0..1_500usize {
        doc_text.push_str(&format!("Use [r{idx}].\n\n"));
    }
    for idx in 0..1_500usize {
        doc_text.push_str(&format!("[r{idx}]: /u{idx}\n\n"));
    }
    doc_text.push_str("Tail plain text.");

    let mut session = Session::open(&doc_text, DialectProfile::core()).expect("open high-ref");
    let s1 = session.snapshot();

    // Unrelated edit in lead paragraph touches 0 definitions and 0 probes -> O(1) root pointer sharing!
    let (s2, _) = session
        .submit_edits(s1.revision(), &[Edit::replace(0, 4, "Head")])
        .expect("edit plain lead");
    assert_eq!(
        s1.shared_index_addrs(),
        s2.shared_index_addrs(),
        "unrelated edit must share all 3 RelationIndex roots in O(1) with zero shard copies"
    );

    // Editing a single definition URL updates at most 1 of the 4,096 DefLeaf shards!
    let cur = s2.text();
    let url_pos = cur.find("/u750").expect("find /u750");
    let (s3, diff3) = session
        .submit_edits(
            s2.revision(),
            &[Edit::replace(url_pos, url_pos + 5, "/v750")],
        )
        .expect("update 1 of 1500 defs");
    assert_eq!(remote(&diff3).len(), 1);
    assert!(
        s2.shared_index_leaves(&s3) >= 4095,
        "updating 1 definition must share >= 4095 / 4096 DefLeaf shards, got {}",
        s2.shared_index_leaves(&s3)
    );
    assert_eq!(s3.materialize_ast(), parse_oneshot(&s3.text()));
}

#[test]
fn utf16_session_edits_and_astral_borders() {
    // "hi 😀 ok": "hi " = 3 u16 (3 u8), "😀" = 2 u16 (4 u8), " ok" = 3 u16 (3 u8). Total = 8 u16, 10 u8.
    let mut u16_session = Session::open_with_unit("hi 😀 ok", DialectProfile::core(), Unit::Utf16)
        .expect("open utf16");
    assert_eq!(u16_session.unit(), Unit::Utf16);
    assert_eq!(u16_session.snapshot().source_text().len(Unit::Utf16), 8);

    // Offset 4 lands between high and low UTF-16 code units of "😀" -> rejected without mutation!
    assert_eq!(
        u16_session
            .submit_edits(Revision(1), &[Edit::insert(4, "!")])
            .unwrap_err(),
        SessionError::NotCharBorder { offset: 4 }
    );
    assert_eq!(
        u16_session
            .submit_edits(Revision(1), &[Edit::replace(0, 9, "!")])
            .unwrap_err(),
        SessionError::OutOfBounds {
            range: Bounds::new(0, 9),
            len: 8
        }
    );
    assert_eq!(u16_session.revision(), Revision(1));

    // Replace "😀" (UTF-16 range 3..5) with "🦀!" (3 UTF-16 code units).
    let (s2, diff) = u16_session
        .submit_edits(Revision(1), &[Edit::replace(3, 5, "🦀!")])
        .expect("replace emoji in UTF-16");
    assert_eq!(s2.text(), "hi 🦀! ok");
    assert_eq!(diff.text_edits[0].old_range, Bounds::new(3, 7));
    assert_eq!(diff.text_edits[0].new_range, Bounds::new(3, 8));
    assert_eq!(s2.materialize_ast(), parse_oneshot("hi 🦀! ok"));
}

#[test]
fn c_abi_session_flow_and_wire_codes() {
    use markdown_core::ffi::{
        markdown_core_session_close, markdown_core_session_document, markdown_core_session_edit,
        markdown_core_session_open, markdown_core_session_revision, markdown_core_session_text,
        markdown_core_wire_free,
    };

    let push_edit_wire = |out: &mut Vec<u8>, edits: &[(u64, u64, &str)]| {
        out.clear();
        out.extend_from_slice(&u32::try_from(edits.len()).expect("len").to_le_bytes());
        for &(start, end, text) in edits {
            out.extend_from_slice(&start.to_le_bytes());
            out.extend_from_slice(&end.to_le_bytes());
            out.extend_from_slice(&u32::try_from(text.len()).expect("tlen").to_le_bytes());
            out.extend_from_slice(text.as_bytes());
        }
    };

    let read_wire = |ptr: *mut u8| -> Vec<u8> {
        let len_slice = unsafe { core::slice::from_raw_parts(ptr.add(4), 4) };
        let total =
            u32::from_le_bytes([len_slice[0], len_slice[1], len_slice[2], len_slice[3]]) as usize;
        let out = unsafe { core::slice::from_raw_parts(ptr, total) }.to_vec();
        unsafe { markdown_core_wire_free(ptr) };
        out
    };

    let u32_at = |buf: &[u8], off: usize| {
        u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
    };

    let raw_src = "# 🦀 Head\n\nBody";
    let handle = unsafe { markdown_core_session_open(raw_src.as_ptr(), raw_src.len(), 1) };
    assert!(!handle.is_null());
    assert_eq!(unsafe { markdown_core_session_revision(handle) }, 1);

    let mut edit_buf = Vec::new();
    // Stale revision -> status 1, code 4 (STALE)
    push_edit_wire(&mut edit_buf, &[(0, 0, "x")]);
    let stale_wire = read_wire(unsafe {
        markdown_core_session_edit(handle, 99, edit_buf.as_ptr(), edit_buf.len())
    });
    assert_eq!(stale_wire[8], 1);
    assert_eq!(u32_at(&stale_wire, 9), wire::STALE);

    // Mid-UTF-16 astral scalar (offset 3 splits `🦀` at UTF-16 2..4) -> status 1, code 2 (BOUNDS)
    push_edit_wire(&mut edit_buf, &[(3, 3, "x")]);
    let bounds_wire = read_wire(unsafe {
        markdown_core_session_edit(handle, 1, edit_buf.as_ptr(), edit_buf.len())
    });
    assert_eq!(bounds_wire[8], 1);
    assert_eq!(u32_at(&bounds_wire, 9), wire::BOUNDS);

    // Overlapping batch -> status 1, code 5 (BAD_EDIT)
    push_edit_wire(&mut edit_buf, &[(0, 2, "a"), (1, 2, "b")]);
    let bad_wire = read_wire(unsafe {
        markdown_core_session_edit(handle, 1, edit_buf.as_ptr(), edit_buf.len())
    });
    assert_eq!(bad_wire[8], 1);
    assert_eq!(u32_at(&bad_wire, 9), wire::BAD_EDIT);
    assert_eq!(unsafe { markdown_core_session_revision(handle) }, 1);

    // Valid UTF-16 edit: replace `🦀` (UTF-16 2..4) with `Star` -> status 2 (DIFF), revision 2
    push_edit_wire(&mut edit_buf, &[(2, 4, "Star")]);
    let diff_wire = read_wire(unsafe {
        markdown_core_session_edit(handle, 1, edit_buf.as_ptr(), edit_buf.len())
    });
    assert_eq!(&diff_wire[0..4], b"MCB4");
    assert_eq!(diff_wire[8], 2);
    assert_eq!(unsafe { markdown_core_session_revision(handle) }, 2);

    let text_wire = read_wire(unsafe { markdown_core_session_text(handle) });
    assert_eq!(text_wire[8], 3);
    let str_len = u32_at(&text_wire, 9) as usize;
    let exported = std::str::from_utf8(&text_wire[13..13 + str_len]).expect("utf8");
    assert_eq!(exported, "# Star Head\n\nBody");

    let doc_wire = read_wire(unsafe { markdown_core_session_document(handle) });
    assert_eq!(doc_wire, wire::parse("# Star Head\n\nBody"));

    unsafe { markdown_core_session_close(handle) };

    // Null/closed handle returns CLOSED (code 6)
    let closed_wire = read_wire(unsafe { markdown_core_session_document(core::ptr::null()) });
    assert_eq!(closed_wire[8], 1);
    assert_eq!(u32_at(&closed_wire, 9), wire::CLOSED);
}

#[test]
fn container_interior_localized_updates_across_five_kinds() {
    // 1. 10,000-item tight List
    let mut list_src = String::with_capacity(10_000 * 16);
    for idx in 0..10_000usize {
        list_src.push_str(&format!("- item {idx:05}\n"));
    }
    let mut session = Session::open(&list_src, DialectProfile::core()).expect("open 10k list");
    let snap0 = session.snapshot();
    assert_eq!(snap0.block_count(), 1);
    assert!(snap0.tile_count() >= 10_000);
    let addr_head = snap0.shared_tile_addr(0).expect("head tile");
    let addr_tail = snap0.shared_tile_addr(9_999).expect("tail tile");
    let inl_head = snap0.shared_tile_inline_addr(0).expect("head inline");
    let mid_bounds = snap0.tile_bounds_at(5_000).expect("mid tile bounds");

    let rev = snap0.revision();
    let (snap1, diff) = session
        .submit_edits(
            rev,
            &[Edit::replace(
                mid_bounds.start,
                mid_bounds.end,
                "- item 05000 updated\n",
            )],
        )
        .expect("edit mid list item");
    let cnt = snap1.counters();
    assert_eq!(cnt.full_fallbacks, 0);
    assert!(cnt.block_lines <= 8, "block_lines={}", cnt.block_lines);
    assert_eq!(cnt.inline_hosts, 1);
    assert!(cnt.scanned_bytes < 256);
    assert_eq!(replaced(&diff).len(), 1);
    assert!(inserted(&diff).is_empty());
    assert!(removed(&diff).is_empty());
    assert!(remote(&diff).is_empty());
    let rep_bounds = replaced(&diff)[0].1;
    assert!(rep_bounds.end - rep_bounds.start < 64);
    assert_eq!(snap1.shared_tile_addr(0), Some(addr_head));
    assert_eq!(snap1.shared_tile_addr(9_999), Some(addr_tail));
    assert_eq!(snap1.shared_tile_inline_addr(0), Some(inl_head));
    assert_eq!(snap1.materialize_ast(), baseline_parse(&snap1.text()));

    // 2. 5,000-paragraph Callout (BlockQuote)
    let mut callout_src = String::from("> [!NOTE] Callout Title\n>\n");
    for idx in 0..5_000usize {
        if idx > 0 {
            callout_src.push_str(">\n");
        }
        callout_src.push_str(&format!("> callout paragraph {idx:05}\n"));
    }
    let mut session = Session::open(&callout_src, DialectProfile::core()).expect("open callout");
    let snap0 = session.snapshot();
    assert_eq!(snap0.block_count(), 1);
    assert!(snap0.tile_count() >= 5_000);
    let addr_head = snap0.shared_tile_addr(1).expect("callout tile 1");
    let addr_tail = snap0.shared_tile_addr(4_999).expect("callout tail");
    let mid_bounds = snap0.tile_bounds_at(2_500).expect("callout mid");
    let rev = snap0.revision();
    let (snap1, diff) = session
        .submit_edits(
            rev,
            &[Edit::replace(
                mid_bounds.start,
                mid_bounds.end,
                "> callout paragraph 02500 edited\n>\n",
            )],
        )
        .expect("edit callout interior");
    let cnt = snap1.counters();
    assert_eq!(cnt.full_fallbacks, 0);
    assert!(cnt.block_lines <= 8, "block_lines={}", cnt.block_lines);
    assert_eq!(cnt.inline_hosts, 1);
    assert_eq!(replaced(&diff).len(), 1);
    assert!(replaced(&diff)[0].1.end - replaced(&diff)[0].1.start < 64);
    assert_eq!(snap1.shared_tile_addr(1), Some(addr_head));
    assert_eq!(snap1.shared_tile_addr(4_999), Some(addr_tail));
    assert_eq!(snap1.materialize_ast(), baseline_parse(&snap1.text()));

    // 3. 5,000-paragraph DirectiveContainer (`:::note`)
    let mut dir_src = String::from(":::note\n");
    for idx in 0..5_000usize {
        if idx > 0 {
            dir_src.push('\n');
        }
        dir_src.push_str(&format!("directive paragraph {idx:05}\n"));
    }
    dir_src.push_str(":::\n");
    let mut session = Session::open(&dir_src, DialectProfile::core()).expect("open directive");
    let snap0 = session.snapshot();
    assert_eq!(snap0.block_count(), 1);
    assert!(snap0.tile_count() >= 5_000);
    let addr_head = snap0.shared_tile_addr(1).expect("directive tile 1");
    let addr_tail = snap0.shared_tile_addr(4_990).expect("directive near tail");
    let mid_bounds = snap0.tile_bounds_at(2_500).expect("directive mid");
    let rev = snap0.revision();
    let (snap1, diff) = session
        .submit_edits(
            rev,
            &[Edit::replace(
                mid_bounds.start,
                mid_bounds.end,
                "directive paragraph 02500 edited\n\n",
            )],
        )
        .expect("edit directive interior");
    let cnt = snap1.counters();
    assert_eq!(cnt.full_fallbacks, 0);
    assert!(cnt.block_lines <= 8, "block_lines={}", cnt.block_lines);
    assert_eq!(cnt.inline_hosts, 1);
    assert_eq!(replaced(&diff).len(), 1);
    assert!(replaced(&diff)[0].1.end - replaced(&diff)[0].1.start < 64);
    assert_eq!(snap1.shared_tile_addr(1), Some(addr_head));
    assert_eq!(snap1.shared_tile_addr(4_990), Some(addr_tail));
    assert_eq!(snap1.materialize_ast(), baseline_parse(&snap1.text()));

    // 4. 5,000-paragraph FootnoteDefinition (`[^fn]:`)
    let mut note_src = String::from("Call [^fn].\n\n[^fn]: footnote paragraph 00000\n");
    for idx in 1..5_000usize {
        note_src.push_str(&format!("\n    footnote paragraph {idx:05}\n"));
    }
    let mut session = Session::open(&note_src, DialectProfile::core()).expect("open footnote");
    let snap0 = session.snapshot();
    assert_eq!(snap0.block_count(), 2);
    assert!(snap0.tile_count() >= 5_000);
    let mid_bounds = snap0.tile_bounds_at(2_500).expect("footnote mid");
    let rev = snap0.revision();
    let (snap1, diff) = session
        .submit_edits(
            rev,
            &[Edit::replace(
                mid_bounds.start,
                mid_bounds.end,
                "    footnote paragraph 02500 edited\n\n",
            )],
        )
        .expect("edit footnote interior");
    let cnt = snap1.counters();
    assert_eq!(cnt.full_fallbacks, 0);
    assert!(cnt.block_lines <= 8, "block_lines={}", cnt.block_lines);
    assert_eq!(cnt.inline_hosts, 1);
    assert_eq!(replaced(&diff).len(), 1);
    assert!(replaced(&diff)[0].1.end - replaced(&diff)[0].1.start < 64);
    assert_eq!(snap1.materialize_ast(), baseline_parse(&snap1.text()));

    // 5. 5,000-paragraph DefinitionList + peer DefinitionBody
    let mut def_src = String::from("Term\n:   def paragraph 00000\n");
    for idx in 1..5_000usize {
        def_src.push_str(&format!("\n    def paragraph {idx:05}\n"));
    }
    def_src.push_str("\n:   peer body paragraph\n");
    let mut session = Session::open(&def_src, DialectProfile::core()).expect("open def list");
    let snap0 = session.snapshot();
    assert_eq!(snap0.block_count(), 1);
    assert!(snap0.tile_count() >= 5_000);
    let mid_bounds = snap0.tile_bounds_at(2_500).expect("def mid");
    let rev = snap0.revision();
    let (snap1, diff) = session
        .submit_edits(
            rev,
            &[Edit::replace(
                mid_bounds.start,
                mid_bounds.end,
                "    def paragraph 02500 edited\n\n",
            )],
        )
        .expect("edit def interior");
    let cnt = snap1.counters();
    assert_eq!(cnt.full_fallbacks, 0);
    assert!(cnt.block_lines <= 8, "block_lines={}", cnt.block_lines);
    assert_eq!(cnt.inline_hosts, 1);
    assert_eq!(replaced(&diff).len(), 1);
    assert_eq!(snap1.materialize_ast(), baseline_parse(&snap1.text()));

    // Also edit the peer DefinitionBody at the end!
    let last_idx = snap1.tile_count() - 1;
    let peer_bounds = snap1.tile_bounds_at(last_idx).expect("peer bounds");
    let rev2 = snap1.revision();
    let (snap2, diff2) = session
        .submit_edits(
            rev2,
            &[Edit::replace(
                peer_bounds.start,
                peer_bounds.end,
                ":   peer body updated\n",
            )],
        )
        .expect("edit peer def body");
    assert!(snap2.counters().block_lines <= 8);
    assert_eq!(replaced(&diff2).len(), 1);
    assert_eq!(snap2.materialize_ast(), baseline_parse(&snap2.text()));

    // 6. Deeply nested multi-container (`> - :::box` over 2,000 blocks)
    let mut nested_src = String::from("> - :::box\n>   nested paragraph 0000\n");
    for idx in 1..2_000usize {
        nested_src.push_str(&format!(">\n>   nested paragraph {idx:04}\n"));
    }
    nested_src.push_str(">   :::\n");
    let mut session = Session::open(&nested_src, DialectProfile::core()).expect("open nested");
    let snap0 = session.snapshot();
    assert_eq!(snap0.block_count(), 1);
    assert!(snap0.tile_count() >= 2_000);
    let mid_bounds = snap0.tile_bounds_at(1_000).expect("nested mid");
    let rev = snap0.revision();
    let (snap1, diff) = session
        .submit_edits(
            rev,
            &[Edit::replace(
                mid_bounds.start,
                mid_bounds.end,
                ">   nested paragraph 1000 edited\n>\n",
            )],
        )
        .expect("edit nested interior");
    assert!(snap1.counters().block_lines <= 8);
    assert_eq!(snap1.counters().inline_hosts, 1);
    assert_eq!(replaced(&diff).len(), 1);
    assert_eq!(snap1.materialize_ast(), baseline_parse(&snap1.text()));
}

#[test]
fn container_list_tight_semantic_flip_and_splits() {
    // 1. 5,000-item tight List inside a Callout: insert blank line -> tight flips true -> false -> true!
    let mut list_src = String::from("> [!NOTE] Outer\n");
    for idx in 0..5_000usize {
        list_src.push_str(&format!("> - item {idx:05}\n"));
    }
    let mut session = Session::open(&list_src, DialectProfile::core()).expect("open nested list");
    let snap0 = session.snapshot();
    let mid_bounds = snap0.tile_bounds_at(2_500).expect("mid item");

    // Flip tight -> loose by inserting `>\n` after item 2500
    let rev1 = snap0.revision();
    let (snap1, diff1) = session
        .submit_edits(rev1, &[Edit::insert(mid_bounds.end, ">\n")])
        .expect("insert blank line in tight list");
    assert!(
        snap1.counters().block_lines <= 12,
        "block_lines={}",
        snap1.counters().block_lines
    );
    // The list is loose now: reported in `O(1)` via `diff.containers`.
    assert_eq!(held(&diff1).len(), 1, "{diff1:?}");
    let outer_list_bounds = hull(&held(&diff1)).expect("expected container");
    assert!(outer_list_bounds.end - outer_list_bounds.start > 50_000);
    diffs::check_diff("loose list", &snap0, &snap1, &diff1);
    assert_eq!(snap1.materialize_ast(), baseline_parse(&snap1.text()));

    // Flip loose -> tight by deleting `>\n`
    let rev2 = snap1.revision();
    let (snap2, diff2) = session
        .submit_edits(rev2, &[Edit::delete(mid_bounds.end, mid_bounds.end + 2)])
        .expect("delete blank line in loose list");
    assert!(snap2.counters().block_lines <= 12);
    assert_eq!(held(&diff2).len(), 1, "{diff2:?}");
    diffs::check_diff("tight list", &snap1, &snap2, &diff2);
    assert_eq!(snap2.materialize_ast(), baseline_parse(&snap2.text()));

    // 2. Container-splitting & re-joining edits (`BlockQuote` split & merge, `Directive` early close)
    let mut quote_src = String::new();
    for idx in 0..200usize {
        if idx > 0 {
            quote_src.push_str(">\n");
        }
        quote_src.push_str(&format!("> quote block {idx:03}\n"));
    }
    let mut q_sess = Session::open(&quote_src, DialectProfile::core()).expect("open quote");
    assert_eq!(q_sess.snapshot().block_count(), 1);

    let split_at = q_sess
        .snapshot()
        .text()
        .find("> quote block 100")
        .expect("find block 100");
    let q_rev1 = q_sess.snapshot().revision();
    // Delete `> ` on block 100 AND on surrounding `>\n` lines so quote splits into 3 top-level blocks!
    let prev_blank = split_at - 2;
    let (q_snap1, _) = q_sess
        .submit_edits(
            q_rev1,
            &[
                Edit::delete(prev_blank, prev_blank + 1),
                Edit::delete(split_at, split_at + 2),
            ],
        )
        .expect("split quote");
    let q_ast1 = q_snap1.materialize_ast();
    assert_eq!(q_ast1, baseline_parse(&q_snap1.text()));
    if let markdown_core::ast::Kind::Document { ref content, .. } = q_ast1.kind {
        assert_eq!(q_snap1.block_count(), content.len());
    } else {
        panic!("expected Document");
    }

    // Restore `>` and `> ` to merge back into 1 BlockQuote!
    let fuse_at = q_snap1
        .text()
        .find("quote block 100")
        .expect("find unquoted 100");
    let q_rev2 = q_snap1.revision();
    let (q_snap2, _) = q_sess
        .submit_edits(
            q_rev2,
            &[Edit::insert(prev_blank, ">"), Edit::insert(fuse_at, "> ")],
        )
        .expect("fuse quote");
    let q_ast2 = q_snap2.materialize_ast();
    assert_eq!(q_snap2.block_count(), 1);
    assert_eq!(q_ast2, baseline_parse(&q_snap2.text()));
}

#[test]
fn nested_list_outer_span_and_tight_flip_are_local() {
    let mut src = String::with_capacity(5_000 * 76);
    for idx in 0..5_000usize {
        src.push_str(&format!(
            "- Outer item {idx:05}\n  - Sub a {idx:05}\n  - Sub b {idx:05}\n"
        ));
    }
    let mut session = Session::open(&src, DialectProfile::core()).expect("open 5k nested list");
    let snap0 = session.snapshot();
    assert_eq!(snap0.block_count(), 1);
    assert_eq!(snap0.tile_count(), 15_000);
    assert_eq!(
        snap0.block_bounds_at(0),
        Some(Bounds::new(0, src.len() - 1))
    );

    let addr_head = snap0.shared_tile_addr(10).expect("head tile");
    let addr_tail = snap0.shared_tile_addr(14_990).expect("tail tile");
    let mid_bounds = snap0.tile_bounds_at(7_500).expect("middle outer item");

    // 1. Localized edit on an outer item in a 15,000-tile nested list
    let rev1 = snap0.revision();
    let (snap1, diff1) = session
        .submit_edits(
            rev1,
            &[Edit::replace(
                mid_bounds.start,
                mid_bounds.end,
                "- Outer item 02500 edited\n",
            )],
        )
        .expect("edit nested list outer item");
    let cnt = snap1.counters();
    assert_eq!(cnt.full_fallbacks, 0);
    assert!(cnt.block_lines <= 6, "block_lines={}", cnt.block_lines);
    assert_eq!(cnt.inline_hosts, 1);
    assert_eq!(replaced(&diff1).len(), 1);
    assert!(remote(&diff1).is_empty());
    assert_eq!(snap1.shared_tile_addr(10), Some(addr_head));
    assert_eq!(snap1.shared_tile_addr(14_990), Some(addr_tail));
    assert_eq!(snap1.materialize_ast(), baseline_parse(&snap1.text()));

    // 2. Insert a second block inside outer item 2500 -> flips OUTER List.tight true -> false (`min_d - 1`)!
    let sub_b = snap1.tile_bounds_at(7_502).expect("sub b tile");
    let rev2 = snap1.revision();
    let (snap2, diff2) = session
        .submit_edits(
            rev2,
            &[Edit::insert(sub_b.end, "\n  extra item paragraph\n")],
        )
        .expect("insert second block inside outer item");
    assert!(snap2.counters().block_lines <= 8);
    // The outer list is loose now: reported in `O(1)` via `diff.containers`.
    assert_eq!(held(&diff2).len(), 1, "{diff2:?}");
    let outer_bounds = hull(&held(&diff2)).expect("expected container");
    assert_eq!(outer_bounds, Bounds::new(0, snap2.len_bytes() - 1));
    diffs::check_diff("loose outer list", &snap1, &snap2, &diff2);
    assert_eq!(snap2.materialize_ast(), baseline_parse(&snap2.text()));

    // 3. Delete that extra block -> flips OUTER List.tight false -> true!
    let rev3 = snap2.revision();
    let (snap3, diff3) = session
        .submit_edits(rev3, &[Edit::delete(sub_b.end, sub_b.end + 24)])
        .expect("remove extra block inside outer item");
    assert!(snap3.counters().block_lines <= 8);
    assert_eq!(held(&diff3).len(), 1, "{diff3:?}");
    diffs::check_diff("tight outer list", &snap2, &snap3, &diff3);
    assert_eq!(snap3.materialize_ast(), baseline_parse(&snap3.text()));
}

#[test]
fn table_row_tiles_alignment_flip_and_anchor() {
    let mut src = String::with_capacity(5_000 * 32 + 64);
    src.push_str("| Col A | Col B | Col C |\n| :- | -: | :-: |\n");
    for idx in 0..5_000usize {
        src.push_str(&format!("| a{idx:05} | b{idx:05} | c{idx:05} |\n"));
    }
    src.push_str("\n#tbl-anchor#\n");

    let mut session = Session::open(&src, DialectProfile::core()).expect("open 5k table");
    let snap0 = session.snapshot();
    assert_eq!(snap0.block_count(), 1);
    assert_eq!(snap0.tile_count(), 5_002);
    assert_eq!(
        snap0.block_bounds_at(0),
        Some(Bounds::new(0, src.len() - 1))
    );

    let addr_head = snap0.shared_tile_addr(10).expect("row 10");
    let addr_tail = snap0.shared_tile_addr(4_990).expect("row 4990");
    let mid_bounds = snap0.tile_bounds_at(2_500).expect("row 2500");

    // 1. Single-row cell edit scans <= 6 lines and 1 row's 3 cells!
    let rev1 = snap0.revision();
    let (snap1, diff1) = session
        .submit_edits(
            rev1,
            &[Edit::replace(
                mid_bounds.start,
                mid_bounds.end,
                "| aXXXXX | b02499 | c02499 |\n",
            )],
        )
        .expect("edit single table row");
    let cnt = snap1.counters();
    assert_eq!(cnt.full_fallbacks, 0);
    assert!(cnt.block_lines <= 6, "block_lines={}", cnt.block_lines);
    assert_eq!(cnt.inline_hosts, 3);
    assert_eq!(replaced(&diff1).len(), 1);
    assert!(remote(&diff1).is_empty());
    assert_eq!(snap1.shared_tile_addr(10), Some(addr_head));
    assert_eq!(snap1.shared_tile_addr(4_990), Some(addr_tail));
    assert_eq!(snap1.materialize_ast(), baseline_parse(&snap1.text()));

    // 2. Delimiter alignment flip reuses all 4,999 body row tiles and reports outer table in semantic_owners!
    let cur1 = snap1.text();
    let pos = cur1.find("| :- | -: | :-: |").expect("delimiter row");
    let rev2 = snap1.revision();
    let (snap2, diff2) = session
        .submit_edits(rev2, &[Edit::replace(pos, pos + 17, "| -: | :- | :-: |")])
        .expect("flip table alignment");
    assert!(snap2.counters().block_lines <= 6);
    assert!(snap2.counters().reused_blocks >= 4_999);
    // Table columns changed: reported in `O(1)` via `diff.containers`.
    assert_eq!(held(&diff2).len(), 1, "{diff2:?}");
    diffs::check_diff("table columns", &snap1, &snap2, &diff2);
    assert_eq!(snap2.materialize_ast(), baseline_parse(&snap2.text()));

    // 3. `#row2#` without a preceding blank line is parsed as a TableRow, NOT a table anchor!
    let tight_tbl = "| a | b |\n| - | - |\n| 1 | 2 |\n#row2#\n";
    let mut t_sess = Session::open(tight_tbl, DialectProfile::core()).expect("open tight tbl");
    let ts0 = t_sess.snapshot();
    assert_eq!(ts0.materialize_ast(), baseline_parse(tight_tbl));
    let r_pos = tight_tbl.find("#row2#").expect("find #row2#");
    let (ts1, _) = t_sess
        .submit_edits(ts0.revision(), &[Edit::insert(r_pos, "\n")])
        .expect("insert blank line before #row2#");
    assert_eq!(ts1.materialize_ast(), baseline_parse(&ts1.text()));

    // 4. Preceding content + table header alignment edit reports outer table span in diff.containers!
    let lead_tbl = "a\n\n|h|\n|--|\n|x|\n|y|\n";
    let mut lt_sess = Session::open(lead_tbl, DialectProfile::core()).expect("open lead tbl");
    let lts0 = lt_sess.snapshot();
    let (lts1, lt_diff) = lt_sess
        .submit_edits(lts0.revision(), &[Edit::replace(0, 11, "b\n\n|h|\n|:-|")])
        .expect("replace lead block and header alignment");
    assert_eq!(lts1.materialize_ast(), baseline_parse(&lts1.text()));
    assert_eq!(held(&lt_diff).len(), 1, "{lt_diff:?}");
    assert_eq!(held(&lt_diff)[0].1, Bounds::new(3, 19));
    diffs::check_diff(lead_tbl, &lts0, &lts1, &lt_diff);

    // 5. Splitting a table mid-body with new alignments reports the re-anchored tail rows!
    let split_tbl = "|h|\n|:-|\n|r0|\n|r1|\n|r2|\n";
    let mut sp_sess = Session::open(split_tbl, DialectProfile::core()).expect("open split tbl");
    let sps0 = sp_sess.snapshot();
    let r0_pos = split_tbl.find("|r0|\n").expect("find r0");
    let (sps1, sp_diff) = sp_sess
        .submit_edits(
            sps0.revision(),
            &[Edit::replace(r0_pos, r0_pos + 5, "\n|h2|\n|-:|\n")],
        )
        .expect("split table mid-body");
    assert_eq!(sps1.materialize_ast(), baseline_parse(&sps1.text()));
    assert_eq!(held(&sp_diff).len(), 1, "{sp_diff:?}");
    diffs::check_diff(split_tbl, &sps0, &sps1, &sp_diff);

    // 6. Merging two tables by deleting the second header reports the outer Table container delta!
    let fuse_tbl = "|h1|\n|:-|\n|r0|\n\n|h2|\n|-:|\n|r1|\n|r2|\n";
    let mut fu_sess = Session::open(fuse_tbl, DialectProfile::core()).expect("open fuse tbl");
    let fus0 = fu_sess.snapshot();
    let del_pos = fuse_tbl.find("\n|h2|\n|-:|\n").expect("find second header");
    let (fus1, fu_diff) = fu_sess
        .submit_edits(fus0.revision(), &[Edit::delete(del_pos, del_pos + 11)])
        .expect("delete second header");
    assert_eq!(fus1.materialize_ast(), baseline_parse(&fus1.text()));
    assert_eq!(held(&fu_diff).len(), 1, "{fu_diff:?}");
    diffs::check_diff(fuse_tbl, &fus0, &fus1, &fu_diff);

    // 7. Preceding content + first list-item blank-line insertion reports outer List in diff.containers!
    let lead_list = "a\n\n- item 1\n- item 2\n- item 3\n";
    let mut ll_sess = Session::open(lead_list, DialectProfile::core()).expect("open lead list");
    let lls0 = ll_sess.snapshot();
    let (lls1, ll_diff) = ll_sess
        .submit_edits(
            lls0.revision(),
            &[Edit::replace(0, 12, "b\n\n- item 1\n\n")],
        )
        .expect("replace lead block and flip list tight");
    assert_eq!(lls1.materialize_ast(), baseline_parse(&lls1.text()));
    assert_eq!(held(&ll_diff).len(), 1, "{ll_diff:?}");
    diffs::check_diff(lead_list, &lls0, &lls1, &ll_diff);
}

/// A row of much cells is in more than one tile, each of a bound size, and
/// reads as the row of the whole document does; an edit in a cell of the
/// head row, of the delimiter row or of a body row reads again no more
/// than the tile it is in and the first tile of the head row, which told
/// that the two rows make a table.
#[test]
fn a_wide_row_is_cut_at_cells_and_edited_in_place() {
    const CELLS: usize = 1_000;
    let mut src = String::new();
    for cell in ["| h00000 ", "| ------ ", "| c00000 ", "| d00000 "] {
        src.push_str(&cell.repeat(CELLS));
        src.push_str("|\n");
    }
    let line = src.len() / 4;
    let mut session = Session::open(&src, DialectProfile::core()).expect("open");
    let first = session.snapshot();
    assert_eq!(first.block_count(), 1);
    // Each row is one tile, kept in pieces.
    assert_eq!(first.tile_count(), 4);
    assert!(first.piece_count() >= 4 * (CELLS / 64));
    for piece in 0..first.piece_count() {
        let bounds = first.piece_bounds_at(piece).expect("piece");
        assert!(bounds.end - bounds.start <= 1_024 + 16, "piece {piece}");
    }
    assert_eq!(first.materialize_ast(), baseline_parse(&src));
    checks::check_nodes(&src, &first);
    checks::check_tokens(&src, &first);

    // The middle cell of each row, and then the first cell of the head row.
    let places = [line / 2, line + line / 2, 2 * line + line / 2, 3];
    for (step, at) in places.into_iter().enumerate() {
        let before = session.snapshot();
        let at = at / 9 * 9 + 3;
        let text = if step == 1 { "-" } else { "x" };
        let (after, diff) = session
            .submit_edits(before.revision(), &[Edit::replace(at, at + 1, text)])
            .expect("edit a cell");
        let now = after.text();
        assert_eq!(after.materialize_ast(), baseline_parse(&now), "step {step}");
        let fresh = Session::open(&now, DialectProfile::core()).expect("open");
        checks::check_same(&now, &after, &fresh.snapshot());
        diffs::check_diff(&now, &before, &after, &diff);
        let counters = after.counters();
        assert_eq!(counters.full_fallbacks, 0);
        assert!(
            counters.scanned_bytes <= 3 * 1_024,
            "step {step} scanned {}",
            counters.scanned_bytes
        );
    }
}

/// Two bytes that change side by side, one at the end of a word of the
/// sum of a tile and one at the start of the next, do not cancel.
#[test]
fn a_line_of_code_that_reads_otherwise_is_told() {
    let source = "```\n$x+1$d.-`a[^fn]: no🦀e text\n```\n";
    let mut session = Session::open(source, DialectProfile::core()).expect("open");
    let before = session.snapshot();
    let (after, diff) = session
        .submit_edits(before.revision(), &[Edit::replace(19, 21, "**")])
        .expect("replace");
    assert_eq!(after.materialize_ast(), baseline_parse(&after.text()));
    diffs::check_diff(&after.text(), &before, &after, &diff);
}

/// The line end of a tile is of the innermost container that does not end
/// in the tile: a tile where one more container ends reads otherwise.
#[test]
fn a_tile_where_one_more_container_ends_is_told() {
    let source = ">- a\nb\n> ```\n\n";
    let mut session = Session::open(source, DialectProfile::core()).expect("open");
    let before = session.snapshot();
    let (after, diff) = session
        .submit_edits(before.revision(), &[Edit::replace(7, 12, "# `")])
        .expect("replace");
    assert_eq!(after.materialize_ast(), baseline_parse(&after.text()));
    diffs::check_diff(&after.text(), &before, &after, &diff);
}

/// The level of a setext heading is of the heading around its lines: the
/// line before another underline reads as it did.
#[test]
fn a_line_under_another_underline_reads_as_it_did() {
    let source = "a\nb\n---\n";
    let mut session = Session::open(source, DialectProfile::core()).expect("open");
    let before = session.snapshot();
    let (after, diff) = session
        .submit_edits(before.revision(), &[Edit::replace(4, 7, "===")])
        .expect("replace");
    assert_eq!(after.materialize_ast(), baseline_parse(&after.text()));
    diffs::check_diff(&after.text(), &before, &after, &diff);
}

/// A paragraph that a line after it makes a setext heading is another
/// block: each part of its tile reads otherwise, the parts before the edit
/// too.
#[test]
fn a_paragraph_that_becomes_a_heading_reads_otherwise_whole() {
    let source = "  -`id}\n      - item~~`- item 8\n  -  9\n";
    let mut session = Session::open(source, DialectProfile::core()).expect("open");
    let before = session.snapshot();
    let at = source.find(" 9").expect("the item");
    let (after, diff) = session
        .submit_edits(before.revision(), &[Edit::delete(at + 1, at + 2)])
        .expect("delete");
    assert_eq!(after.materialize_ast(), baseline_parse(&after.text()));
    diffs::check_diff(&after.text(), &before, &after, &diff);
}

/// The attributes that end the last line of a setext heading are read
/// from where they start: a line is cut in none that could end it, so the
/// underline that comes after finds them whole.
#[test]
fn a_line_is_cut_in_no_attributes_that_could_end_it() {
    for source in [
        "a {n] anc |}\n=",
        "word one two {.cls key=val more} \n=\n",
        "word one {a} two three {b=c four five}\n-\n",
        "word one \\{a two three four five six}\n=\n",
    ] {
        let session = open(source, DialectProfile::core(), true);
        assert_eq!(
            session.snapshot().materialize_ast(),
            baseline_parse(source),
            "{source:?}"
        );
    }
    let words = "word ".repeat(300);
    let source = format!("{words}{{.cls {words}key=val}}\n\nafter\n");
    let mut session = Session::open(&source, DialectProfile::core()).expect("open");
    let before = session.snapshot();
    let at = source.len() - "\nafter\n".len();
    let (after, diff) = session
        .submit_edits(before.revision(), &[Edit::replace(at, at, "===\n")])
        .expect("insert");
    assert_eq!(after.materialize_ast(), baseline_parse(&after.text()));
    diffs::check_diff(&after.text(), &before, &after, &diff);
}

/// What a line longer than the window of its first piece is, is asked
/// of the text: a head row of a table, a term of a definition, and a line
/// that is neither read as the whole text does, and an edit of the line
/// after turns the one into the other.
#[test]
fn a_line_wider_than_its_window_is_what_the_text_tells() {
    let cells = "cell | ".repeat(900);
    let words = "word ".repeat(1200);
    let rule = "- | ".repeat(900);
    for (line, next, other) in [
        (
            format!("| {cells}"),
            format!("| {rule}"),
            "| - |".to_string(),
        ),
        (
            format!("{cells}end"),
            format!("{rule}-"),
            "para".to_string(),
        ),
        (
            format!("> | {cells}"),
            format!("> | {rule}"),
            format!("| {rule}"),
        ),
        (
            format!("- {cells}end"),
            format!("  {rule}-"),
            format!(" {rule}-"),
        ),
        (words.clone(), ": body".to_string(), "body".to_string()),
        (words.clone(), "===".to_string(), "= =".to_string()),
        (
            format!("{words}| a"),
            "-|-".to_string(),
            "-|-|-".to_string(),
        ),
    ] {
        for (first, then) in [(&next, &other), (&other, &next)] {
            let source = format!("lead\n\n{line}\n{first}\n\nafter\n");
            let mut session = Session::open(&source, DialectProfile::core()).expect("open");
            let before = session.snapshot();
            assert_eq!(before.materialize_ast(), baseline_parse(&source));
            let at = "lead\n\n".len() + line.len() + 1;
            let (after, diff) = session
                .submit_edits(
                    before.revision(),
                    &[Edit::replace(at, at + first.len(), then.as_str())],
                )
                .expect("replace");
            assert_eq!(after.materialize_ast(), baseline_parse(&after.text()));
            diffs::check_diff(&after.text(), &before, &after, &diff);
        }
    }
}

/// A tile that is cut in other pieces and reads the same is as it was:
/// how its constructs are counted turns on its cuts, and is no part of
/// what it reads as.
#[test]
fn a_tile_cut_in_other_pieces_that_reads_the_same_is_not_told() {
    let source = "1.  b || d \\| e | f |\n:   Def\n";
    let mut session = open(source, DialectProfile::core(), true);
    let before = session.snapshot();
    let at = source.find(':').expect("a marker") + 1;
    let (after, diff) = session
        .submit_edits(before.revision(), &[Edit::replace(at, at, "*")])
        .expect("insert");
    assert_ne!(before.piece_count(), after.piece_count());
    assert_eq!(after.materialize_ast(), baseline_parse(&after.text()));
    diffs::check_diff(&after.text(), &before, &after, &diff);
}

/// Raw text that is cut in other pieces reads the same: its text goes on
/// from a piece to the next as one token, wherever the pieces are cut.
#[test]
fn raw_text_that_is_cut_in_other_pieces_reads_the_same() {
    let edits = [(5, 5, "`"), (41, 42, "|"), (15, 16, " "), (19, 19, " ")];
    for mark in ["%%", "`", "$"] {
        let source = format!("x {mark}{}{mark} z\n", words(8));
        let mut session = open(&source, DialectProfile::core(), true);
        for (start, end, text) in edits {
            let before = session.snapshot();
            let (after, _) = session
                .submit_edits(before.revision(), &[Edit::replace(start, end, text)])
                .expect("replace");
            let text = after.text();
            let fresh = open(&text, DialectProfile::core(), true).snapshot();
            checks::check_same(&text, &after, &fresh);
        }
    }
}

/// A line of a leaf that is kept as written is no lax line: one that is
/// cut after the header of a callout, which takes a lax line, is in no
/// container that its line does not go on with.
#[test]
fn a_line_kept_as_written_after_a_header_is_no_lax_line() {
    let cases: &[Trace] = &[
        (
            "> [!note] C\n<![CDATA[v a box of words that is wide\n\nafter\n",
            &[(14, 14, "x"), (2, 2, "x"), (2, 3, "")],
        ),
        (
            "> [!note] C\n```rust v a box of words that is wide\n\nafter\n",
            &[(12, 12, "> "), (12, 14, "")],
        ),
        (
            "> [!note] C\n$$ v a box of words that is wide\n\nafter\n",
            &[(20, 21, "")],
        ),
        (
            "> [!note] C\n    code v a box of words that is wide\n\nafter\n",
            &[(20, 21, "")],
        ),
    ];
    check_traces(cases);
}

/// A block that is whole in its tile is no other block where the lines
/// after the tile are other lines: the tile is listed where the block
/// itself is another.
#[test]
fn a_block_that_is_whole_in_its_tile_is_told_alone() {
    let cases: Vec<Marked<'_>> = [
        format!("T\n:   Def x\n\n[^fn]: n {}\n", words(60)),
        format!("T\n:   Def x\n\n[^fn]: n[@a text @b; {}\n", words(60)),
        format!(
            "r}}\\\"[@a erm\n:   Def![[embed.png]] xword\n\n[^fn]: n[@a  text @b;  {}\n",
            words(60)
        ),
    ]
    .into_iter()
    .map(|source| {
        let at = source.find("[^fn]").expect("a note");
        (source, vec![], vec![(at, at + 5, "> ")])
    })
    .collect();
    check_marks(&cases);
}

/// The call of a footnote whose label is in other lines than its `[^`
/// is its label and holds no nodes, and the label of the link that it
/// could be is its text from the `^` on.
#[test]
fn a_call_of_a_footnote_is_its_label_across_lines() {
    let cases: &[Trace] = &[
        (
            "[^fn]: n\n\nw[^\nfn] m\n",
            &[(13, 14, ""), (13, 13, "\n"), (16, 16, "\n"), (16, 17, " ")],
        ),
        ("[^fn]: n\n\nw[^\nfn\n] m\n", &[(14, 14, " "), (16, 17, "")]),
        ("[^fn]: n\n\nw[^fn\n] m\n", &[(15, 15, " "), (15, 17, "")]),
        ("[^fn]: n\n\nw[^fn \n ] m\n", &[(12, 13, ""), (12, 12, "^")]),
        (
            "[^fn]: n\n\n> w[^\n> fn]{.c} m\n",
            &[(18, 19, "x"), (18, 19, "n")],
        ),
        (
            "[^f n]: n\n\nw[^\nf\nn\n] m\n",
            &[(14, 15, ""), (14, 14, "\n"), (14, 14, "x")],
        ),
        ("[^f n]: n\n\nw[^\tf\n\n] m\n", &[(14, 15, " ")]),
        ("w[^\nf\nn\n] m\n", &[(0, 0, "[^f n]: n\n\n")]),
    ];
    check_traces(cases);
}

/// Raw text that waits for its closer at the end of a paragraph is not
/// formed, whatever around its opener goes on past the line of it: a link
/// around the opener holds it as text.
#[test]
fn a_scan_that_waits_in_a_link_is_not_formed() {
    let cases: &[Trace] = &[
        (
            "[[\\\\(a\n\\\\\\)]()\n",
            &[(12, 14, ""), (12, 12, "()"), (8, 9, ""), (0, 1, "")],
        ),
        ("[\\\\[a\n\\\\\\]]()\n", &[(7, 8, ""), (7, 7, "\\")]),
        ("[x `a\nb]()\n", &[(7, 7, "`"), (7, 8, "")]),
        ("w [$$a\n\\$ $](u) $\n", &[(9, 10, ""), (9, 9, " ")]),
    ];
    check_traces(cases);
}

/// An address in a link is text, in whichever piece of the label it is:
/// the link around a piece has no events in it, and the piece is told.
#[test]
fn an_address_in_a_link_across_pieces_is_text() {
    let cases: &[Trace] = &[
        (
            "k [d d d@x.d wo](u)\n",
            &[(16, 19, ""), (16, 16, "(u)"), (2, 3, ""), (2, 2, "[")],
        ),
        (
            "[k d d d d d [d d d d d@x.d wo d d] d d d d d d](u)\n",
            &[(48, 51, ""), (48, 48, "(u)"), (34, 35, ""), (34, 34, "]")],
        ),
        (
            "[k d d d d d ![d d d d d@x.d wo d d](v) d d d d d d](u)\n",
            &[(52, 55, ""), (52, 52, "(u)")],
        ),
    ];
    check_traces(cases);
}

/// A line with no space in it is cut in its text: in a word of letters
/// and digits, after a comma, between characters that are no letters,
/// and at each character where it is kept as written. A literal link or
/// an address that a cut is in reads as it does in the line whole, and
/// the line before a long one is read with no more of that than tells
/// what it starts with.
#[test]
fn a_line_with_no_space_is_cut_in_its_text() {
    let cases: &[Trace] = &[
        (
            "k a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5 w\n",
            &[(40, 40, "*"), (50, 50, "*"), (40, 41, ""), (49, 50, "")],
        ),
        (
            "k a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5\n",
            &[(42, 42, "@ex.am"), (2, 2, "http://"), (2, 9, ""), (42, 48, "")],
        ),
        (
            "1,2,3,\"k\":4,5,6,\"k\":7,8,9,10,11,12\n",
            &[(12, 12, "`"), (20, 20, "`"), (12, 13, ""), (19, 20, "")],
        ),
        (
            "😀😀😀😀😀😀😀😀😀😀😀😀\n",
            &[(16, 16, "*"), (33, 33, "*"), (16, 17, ""), (32, 33, "")],
        ),
        (
            "```\na1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5\n```\n",
            &[(40, 40, "`"), (40, 41, ""), (4, 4, "```\n"), (4, 8, "")],
        ),
        (
            "| h |\n| - |\n| a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5 |\n",
            &[(40, 40, "|"), (40, 41, ""), (50, 50, "*")],
        ),
        (
            "d d d dd@ex.am wo d d\n",
            &[(8, 9, ""), (8, 8, "@"), (0, 0, "["), (0, 1, "")],
        ),
        (
            "d d a.b-c_d+e1.f2@ex.am wo d d\n",
            &[(17, 18, ""), (17, 17, "@"), (5, 6, ""), (5, 5, "."), (4, 4, "*")],
        ),
        (
            "d d a1b2c3d4e5a1b2c3d4e5.a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5@ex.am\n",
            &[(75, 76, ""), (75, 75, "@"), (24, 25, " "), (24, 25, ".")],
        ),
        (
            "@#i0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef01234567#\nk\n",
            &[(75, 76, ""), (75, 75, "#"), (1, 2, ""), (1, 1, "#"), (40, 40, " ")],
        ),
        (
            "a ma0123456@ex.am9abcdef0123456789abcdef0123456789abcdef0123456789abcdef01234567o: b\n",
            &[(11, 12, ""), (11, 11, "@"), (50, 50, " "), (50, 51, "")],
        ),
        (
            "d d see www.ex.am/a,b,c,d,e,f wo\n",
            &[(8, 9, ""), (8, 8, "w"), (20, 20, " ")],
        ),
        (
            "l[\nn@.a\n[]@o]\n",
            &[(12, 13, ""), (12, 12, "]"), (1, 2, ""), (1, 1, "[")],
        ),
        (
            "abc x defghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcdefghijklJKLMNOPQRSTUVWXYZ0123456789abcdefghijklQRSTUVWXYZ012@ex.am w\n",
            &[(5, 6, ""), (5, 5, " "), (40, 40, " "), (40, 41, ""), (123, 124, ""), (123, 123, "@")],
        ),
        (
            "x|\\\";www.ex.am [W|A]] 1,www.ex.am 2=www.ex.am\n",
            &[(4, 5, ","), (4, 5, " "), (4, 5, "="), (4, 5, ";")],
        ),
        (
            "x\na1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5a1b2c3d4e5\n",
            &[(0, 1, "y"), (1, 1, "\n"), (1, 2, "")],
        ),
    ];
    check_traces(cases);
}

/// A lax line after the header of a callout is the first content of the
/// callout, whether the title of the header is cut in its text or not.
#[test]
fn a_lax_line_after_a_cut_title_is_in_its_callout() {
    let cases: &[Trace] = &[
        (
            "> [!note] a title of words\nlax\n",
            &[(26, 26, " x"), (29, 29, "> "), (29, 31, "")],
        ),
        (
            "> [!note] | a | b |\nlax\n\nafter\n",
            &[(2, 2, "x"), (2, 3, "")],
        ),
        (
            "> [!note] a title of words\n](u)",
            &[(0, 0, "x"), (0, 1, "")],
        ),
    ];
    check_traces(cases);
}

/// The header of a callout that ended at a border of tiles is told there
/// by the container that it is in, however deep: the line after it turns
/// lax and back, and is the first content of the callout each time.
#[test]
fn a_line_after_a_header_turns_lax_and_back() {
    let cases: &[Trace] = &[
        (
            "> [!note] title\n> line\n\nafter\n",
            &[(16, 18, ""), (16, 16, "> "), (16, 18, "")],
        ),
        (
            "> > [!note] title\n> > line\n\nafter\n",
            &[(20, 22, ""), (18, 20, ""), (18, 18, "> > ")],
        ),
        (
            "- > [!note] title\n  > line\n\nafter\n",
            &[(20, 22, ""), (18, 20, ""), (18, 18, "  > ")],
        ),
        (
            "> [!note] title\n> line\n> more\n",
            &[
                (16, 18, ""),
                (0, 0, "x"),
                (0, 1, ""),
                (9, 9, "\n"),
                (9, 10, ""),
            ],
        ),
    ];
    check_traces(cases);
}

/// A line is cut, or is whole, as its text alone tells: a place that it
/// was cut at before, which is no text of what the line is now, is none
/// to cut at, and what is after the title of a header is in its callout
/// whether the title is cut or not.
#[test]
fn a_line_is_cut_as_its_text_alone_tells() {
    let cases: &[Trace] = &[
        (
            "x\nl > [!note] C| a | b || d \\| e | f |\nt\n\nafter\n",
            &[(2, 3, ""), (2, 2, "l"), (2, 3, "")],
        ),
        (
            "> [!note] a title of words\nlax line of words\n> more\n\nafter\n",
            &[(12, 26, ""), (12, 12, "title of words"), (11, 26, "")],
        ),
    ];
    check_traces(cases);
}

/// A cell that is cut in its text, before a cell that is whole in its
/// piece, is whole in its row: a row that turns from lines of a paragraph
/// to a row of a table is told for the table around it.
#[test]
fn a_row_with_a_cut_cell_before_a_whole_one_is_told_its_table() {
    let source = "a| c1 | c2 |\n| - | - |\n| word word word wor| v2 |\nb\n";
    let mut session = open(source, DialectProfile::core(), true);
    let before = session.snapshot();
    let (after, diff) = session
        .submit_edits(before.revision(), &[Edit::replace(3, 8, "> ")])
        .expect("replace");
    assert_eq!(after.materialize_ast(), baseline_parse(&after.text()));
    diffs::check_diff(&after.text(), &before, &after, &diff);
}

/// The attributes that end a heading are fields of its node: a heading
/// that is cut in its line is told where they turn to text, and where
/// they name it otherwise.
#[test]
fn the_fields_of_a_heading_cut_in_its_line_are_of_its_tile() {
    let cases: &[Trace] = &[
        (
            "## He- d {#id?>}\nafter\n",
            &[(10, 11, "`"), (10, 11, "#"), (11, 12, "x"), (10, 11, ".")],
        ),
        (
            "> [!note] Read this {#n .c}\n> text\n",
            &[(22, 23, "m"), (21, 22, "."), (21, 22, "`")],
        ),
    ];
    check_traces(cases);
}

/// Raw text after a bracket that closes a label of the line before, with
/// no text in it there, pairs its sequences as its own: the text of the
/// label is a construct of the line though it holds nothing.
#[test]
fn raw_text_after_a_label_that_closes_with_no_text_pairs_its_own() {
    let cases: &[Trace] = &[
        ("a ^[b\n]%%c d\ne%% f\n", &[(9, 10, "x"), (13, 13, "%%")]),
        ("a ^[b\n]$$c d\ne$$ f\n", &[(9, 10, "x")]),
        ("a [b\n]`c d\ne` f\n", &[(8, 9, "x")]),
    ];
    check_traces(cases);
}

/// Runs of the lines of a group of citations pair in the part of a
/// citation that each is in: a key or a `;` of another line between two
/// runs ends the part that the first is in.
#[test]
fn runs_of_lines_pair_in_one_part_of_a_citation() {
    let cases: &[Trace] = &[
        (
            "x [a *b\nk c\nd* e]\n",
            &[(8, 8, "@"), (8, 9, ""), (8, 8, "@")],
        ),
        (
            "x [a\n@k *c\nd* e]\n",
            &[(0, 1, "z"), (5, 6, ""), (5, 5, "@")],
        ),
        (
            "x [a\n*b @k c\nd* e]\n",
            &[(0, 1, "z"), (8, 9, ""), (8, 8, "@")],
        ),
        ("x [a\n@k *c [u\nd* e] f]\n", &[(0, 1, "z"), (15, 16, "")]),
        (
            "x [a @k *b\n; c\nd* @k e]\n",
            &[(0, 1, "z"), (11, 12, ""), (11, 11, ";")],
        ),
        ("x [*a\n@k1 b; c @k2\nd* e]\n", &[(0, 1, "z"), (11, 12, "")]),
        ("x @a [b\n@k *c\nd* e]\n", &[(0, 1, "z"), (8, 9, "")]),
    ];
    check_traces(cases);
}

/// The last line of a text, with no line ending, ends where the text
/// does: what could open a container there, and does not, is the flow of
/// the line, which a tile ends before as before each line.
#[test]
fn a_last_line_that_opens_no_container_is_flow() {
    let cases: &[Trace] = &[
        ("x\na\n==\n", &[(7, 7, "["), (8, 8, "a"), (8, 9, "")]),
        ("x\na\n==\n", &[(7, 7, "[^a"), (7, 10, "1"), (7, 8, "::")]),
        ("> x\n> a\n> ==\n", &[(13, 13, "> ["), (15, 16, "-")]),
    ];
    check_traces(cases);
}

/// What is read for one edit can end where another edit ends: the tile
/// that the other edit is in is read again too.
#[test]
fn a_tile_that_another_edit_is_in_is_read() {
    let source = "P [id].\n\n[id]: /home\n";
    let mut session = Session::open(source, DialectProfile::core()).expect("open");
    let before = session.snapshot();
    let edits = [
        Edit::replace(1, 1, "{.cls # anchor}"),
        Edit::replace(9, 12, "\n"),
    ];
    let (after, diff) = session
        .submit_edits(before.revision(), &edits)
        .expect("replace");
    assert_eq!(after.materialize_ast(), baseline_parse(&after.text()));
    diffs::check_diff(&after.text(), &before, &after, &diff);
}

#[test]
fn fenced_code_and_formula_line_tiles_and_borders() {
    let mut code_src = String::with_capacity(5_000 * 28 + 64);
    code_src.push_str("```rust {. demo #code-id}\n");
    for idx in 0..5_000usize {
        code_src.push_str(&format!("let slot_{idx:05} = {idx};\n"));
    }
    code_src.push_str("```\n");

    let mut session = Session::open(&code_src, DialectProfile::core()).expect("open 5k code");
    let snap0 = session.snapshot();
    assert_eq!(snap0.block_count(), 1);
    assert_eq!(snap0.tile_count(), 5_002);
    assert_eq!(
        snap0.block_bounds_at(0),
        Some(Bounds::new(0, code_src.len() - 1))
    );

    let addr_head = snap0.shared_tile_addr(10).expect("code line 10");
    let addr_tail = snap0.shared_tile_addr(4_990).expect("code line 4990");
    let mid_bounds = snap0.tile_bounds_at(2_500).expect("code line 2500");

    // 1. Interior code line edit scans <= 6 lines and 0 inline hosts while reporting outer CodeBlock!
    let rev1 = snap0.revision();
    let (snap1, diff1) = session
        .submit_edits(
            rev1,
            &[Edit::replace(
                mid_bounds.start,
                mid_bounds.end,
                "let slot_02499 = 999_999;\n",
            )],
        )
        .expect("edit single code line");
    let cnt = snap1.counters();
    assert_eq!(cnt.full_fallbacks, 0);
    assert!(cnt.block_lines <= 6, "block_lines={}", cnt.block_lines);
    assert_eq!(cnt.inline_hosts, 0);
    // A line of code is its tile alone: no other reads otherwise.
    assert_eq!(replaced(&diff1).len(), 1);
    assert_eq!(diff1.tiles.len(), 1);
    diffs::check_diff("code line", &snap0, &snap1, &diff1);
    assert_eq!(snap1.shared_tile_addr(10), Some(addr_head));
    assert_eq!(snap1.shared_tile_addr(4_990), Some(addr_tail));
    assert_eq!(snap1.materialize_ast(), baseline_parse(&snap1.text()));

    // 2. Multi-line `formula` fence trims whitespace identically across tiles!
    let form_src = "```formula\n  \n  x^2 + 1 = 0\n  \n```\n";
    let mut f_sess = Session::open(form_src, DialectProfile::core()).expect("open formula");
    let fs0 = f_sess.snapshot();
    assert_eq!(fs0.materialize_ast(), baseline_parse(form_src));
    let f_pos = form_src.find("x^2").expect("find x^2");
    let (fs1, _) = f_sess
        .submit_edits(fs0.revision(), &[Edit::replace(f_pos, f_pos + 3, "x^3")])
        .expect("edit formula line");
    assert_eq!(fs1.counters().inline_hosts, 0);
    assert_eq!(fs1.materialize_ast(), baseline_parse(&fs1.text()));

    // 3. `:::` inside `CodeFenced` inside `DirectiveContainer` is literal code, not a directive closer!
    let dir_code = ":::note\n```rust\nlet a = 1;\n:::\nlet b = 2;\n```\n:::\n";
    let mut d_sess = Session::open(dir_code, DialectProfile::core()).expect("open dir code");
    let ds0 = d_sess.snapshot();
    assert_eq!(ds0.materialize_ast(), baseline_parse(dir_code));
    let b_pos = dir_code.find("let b = 2;").expect("find let b");
    let (ds1, _) = d_sess
        .submit_edits(
            ds0.revision(),
            &[Edit::replace(b_pos, b_pos + 10, "let b = 3;")],
        )
        .expect("edit code after :::");
    assert_eq!(ds1.materialize_ast(), baseline_parse(&ds1.text()));

    // 4. Container-enclosed unclosed fence with blank quote line before lazy exit + EOF prefix-only line!
    let quote_code = "> ```rust\n> let a = 1;\n>\nlazy paragraph\n";
    let mut q_sess = Session::open(quote_code, DialectProfile::core()).expect("open quote code");
    let qs0 = q_sess.snapshot();
    assert_eq!(qs0.materialize_ast(), baseline_parse(quote_code));
    let qa_pos = quote_code.find("let a = 1;").expect("find let a");
    let (qs1, _) = q_sess
        .submit_edits(
            qs0.revision(),
            &[Edit::replace(qa_pos, qa_pos + 10, "let a = 2;")],
        )
        .expect("edit unclosed quote code");
    assert_eq!(qs1.materialize_ast(), baseline_parse(&qs1.text()));

    let quote_eof = "> ```rust\n> let a = 1;\n>";
    let mut e_sess = Session::open(quote_eof, DialectProfile::core()).expect("open quote eof");
    let es0 = e_sess.snapshot();
    assert_eq!(es0.materialize_ast(), baseline_parse(quote_eof));
    let ea_pos = quote_eof.find("let a = 1;").expect("find let a eof");
    let (es1, _) = e_sess
        .submit_edits(
            es0.revision(),
            &[Edit::replace(ea_pos, ea_pos + 10, "let a = 9;")],
        )
        .expect("edit quote eof code");
    assert_eq!(es1.materialize_ast(), baseline_parse(&es1.text()));

    // 5. Blank line inside fenced code inside a list item does NOT make the outer list loose!
    let list_code = "- ```rust\n  let a = 1;\n\n  let b = 2;\n  ```\n- second item\n";
    let mut l_sess = Session::open(list_code, DialectProfile::core()).expect("open list code");
    let ls0 = l_sess.snapshot();
    assert_eq!(ls0.materialize_ast(), baseline_parse(list_code));
    let lb_pos = list_code.find("let b = 2;").expect("find let b in list");
    let (ls1, ldiff) = l_sess
        .submit_edits(
            ls0.revision(),
            &[Edit::replace(lb_pos, lb_pos + 10, "let b = 5;")],
        )
        .expect("edit list code");
    assert_eq!(ldiff.tiles.len(), 1, "{ldiff:?}");
    assert_eq!(ls1.materialize_ast(), baseline_parse(&ls1.text()));

    // 6. Unclosed container fences across blank-line exits preserve enclosing item bounds and anchor fusion!
    for sample in &[
        "- > ```\n\n\n",
        "- > ```\n  > a\n\n\n",
        "- ```\n  a\n\n- b\n",
        "[^1]: > ```\n\n\n",
        "> ```\n\n#id#\n",
        "> ```\n\n#id#\n\nafter\n",
        "> ```\n> a\n>\n#id#\n",
        "> ```\n> a\n>\n\n#id#\n",
        "- > ```\n\n#id#\n",
        "\n#id#\n",
        // A list that took an identifier line takes no further item.
        "- a\n\n#id#\n- b\n",
        "- a\n\n#id#\n\n- b\n",
        "- a\n- b\n\n#id#\n- c\n\n#k#\n",
        "> [!note]\n> x\n\n#id#\n- b\n",
        "| a |\n| - |\n| 1 |\n\n#id#\n| 2 |\n",
        "- a\n\n  x\n\n#id#\n- b\n\n  y\n",
    ] {
        let sess = Session::open(sample, DialectProfile::core()).expect("open container fence");
        let snap = sess.snapshot();
        let expected = baseline_parse(sample);
        let actual = snap.materialize_ast();
        assert_eq!(actual, expected, "AST mismatch on {sample:?}");
        assert_eq!(
            dump(&actual, sample),
            dump(&expected, sample),
            "dump mismatch on {sample:?}"
        );
        check_snap_block_bounds(&snap, &actual).expect("block_count and block_bounds_at match AST");
    }

    // Incremental toggle of blank line between `> ```\n` and `#id#\n\nafter\n`!
    let mut anc_sess =
        Session::open("> ```\n#id#\n\nafter\n", DialectProfile::core()).expect("open unanchored");
    let as0 = anc_sess.snapshot();
    assert_eq!(as0.block_count(), 3);
    check_snap_block_bounds(&as0, &as0.materialize_ast()).expect("unanchored bounds");
    let (as1, _) = anc_sess
        .submit_edits(as0.revision(), &[Edit::insert(6, "\n")])
        .expect("insert blank line before #id#");
    assert_eq!(as1.text(), "> ```\n\n#id#\n\nafter\n");
    assert_eq!(as1.block_count(), 2);
    assert_eq!(as1.materialize_ast(), baseline_parse(&as1.text()));
    check_snap_block_bounds(&as1, &as1.materialize_ast()).expect("anchored bounds");
    let (as2, _) = anc_sess
        .submit_edits(as1.revision(), &[Edit::delete(6, 7)])
        .expect("delete blank line before #id#");
    assert_eq!(as2.block_count(), 3);
    assert_eq!(as2.materialize_ast(), baseline_parse(&as2.text()));
    check_snap_block_bounds(&as2, &as2.materialize_ast()).expect("restored unanchored bounds");

    // 7. Deleting complete interior code lines reports the enclosing fence in `semantic_owners`!
    let mut del_sess =
        Session::open("```\na\nb\nc\n```\n", DialectProfile::core()).expect("open 3-line code");
    let del_s0 = del_sess.snapshot();
    let (del_s1, del_diff) = del_sess
        .submit_edits(del_s0.revision(), &[Edit::delete(6, 8)])
        .expect("delete interior code line b");
    assert_eq!(del_s1.materialize_ast(), baseline_parse(&del_s1.text()));
    assert_eq!(removed(&del_diff).len(), 1);
    assert!(replaced(&del_diff).is_empty());
    assert_eq!(del_diff.tiles.len(), 1, "{del_diff:?}");
    diffs::check_diff("line deletion", &del_s0, &del_s1, &del_diff);

    // Deleting ALL remaining interior code lines (`"a\nc\n"`) also reports enclosing fence!
    let (del_s2, all_diff) = del_sess
        .submit_edits(del_s1.revision(), &[Edit::delete(4, 8)])
        .expect("delete all interior code lines");
    assert_eq!(del_s2.materialize_ast(), baseline_parse(&del_s2.text()));
    assert_eq!(removed(&all_diff).len(), 2, "{all_diff:?}");
    assert_eq!(all_diff.tiles.len(), 2);
    diffs::check_diff("all lines deleted", &del_s1, &del_s2, &all_diff);

    // 8. Deleting a second adjacent fenced code block does NOT falsely invalidate the first!
    let pair_code = "```\na\n```\n```\nb\n```\n\nafter\n";
    let mut pair_sess = Session::open(pair_code, DialectProfile::core()).expect("open pair code");
    let pair_s0 = pair_sess.snapshot();
    let (pair_s1, pair_diff) = pair_sess
        .submit_edits(pair_s0.revision(), &[Edit::delete(10, 21)])
        .expect("delete second code block");
    assert_eq!(pair_s1.materialize_ast(), baseline_parse(&pair_s1.text()));
    assert!(replaced(&pair_diff).is_empty());
    assert!(inserted(&pair_diff).is_empty());
    assert!(remote(&pair_diff).is_empty());

    // Merging two fenced code blocks by deleting `"```\n```\n"` reports the fused block!
    let mut fuse_code_sess =
        Session::open(pair_code, DialectProfile::core()).expect("open pair code for fuse");
    let fc_s0 = fuse_code_sess.snapshot();
    let (fc_s1, fc_diff) = fuse_code_sess
        .submit_edits(fc_s0.revision(), &[Edit::delete(6, 14)])
        .expect("fuse two fenced code blocks");
    assert_eq!(fc_s1.materialize_ast(), baseline_parse(&fc_s1.text()));
    diffs::check_diff("fused code", &fc_s0, &fc_s1, &fc_diff);

    // 9. Shrinking a 2-tile loose list to 1 reused tile (`false -> true`) and nested container list flips!
    let mut sl_sess = Session::open("- a\n\n- b\n\nafter\n", DialectProfile::core())
        .expect("open 2-item loose list");
    let sl_s0 = sl_sess.snapshot();
    let (sl_s1, sl_diff) = sl_sess
        .submit_edits(sl_s0.revision(), &[Edit::delete(5, 10)])
        .expect("delete second list item");
    assert_eq!(sl_s1.materialize_ast(), baseline_parse(&sl_s1.text()));
    assert!(replaced(&sl_diff).is_empty());
    assert!(inserted(&sl_diff).is_empty());
    assert!(held(&sl_diff).is_empty(), "{sl_diff:?}");
    assert!(sl_diff.tiles[0].causes.has(Cause::Structure), "{sl_diff:?}");
    diffs::check_diff("shrunk list", &sl_s0, &sl_s1, &sl_diff);

    let deep_lead = "a\n\n> - item 1\n> - item 2\n> - item 3\n";
    let mut dl_sess = Session::open(deep_lead, DialectProfile::core()).expect("open deep lead");
    let dl_s0 = dl_sess.snapshot();
    let (dl_s1, dl_diff) = dl_sess
        .submit_edits(
            dl_s0.revision(),
            &[Edit::replace(0, 14, "b\n\n> - item 1\n>\n")],
        )
        .expect("replace lead block and flip nested callout list tight");
    assert_eq!(dl_s1.materialize_ast(), baseline_parse(&dl_s1.text()));
    assert_eq!(held(&dl_diff).len(), 1, "{dl_diff:?}");
    diffs::check_diff(deep_lead, &dl_s0, &dl_s1, &dl_diff);
}

/// An identifier line is a paragraph where no block takes its identifier,
/// and none of its own where one does: the tile of the line reads
/// otherwise when the block before it comes or goes.
#[test]
fn anchor_line_that_attaches_is_a_structure_cause() {
    for short in [false, true] {
        let steps = [FuzzStep::Lone(Edit::replace(1, 8, ":::\n"))];
        check_trace("> a\n:::a\n#id#\n", &steps, short).unwrap();
    }
}

/// The frontmatter ends with the line that closes it, and its last piece
/// before the line after that: the metadata is in no container, whatever
/// that line opens.
#[test]
fn metadata_is_in_no_container_of_a_path() {
    for source in [
        "---\n---\n- ",
        "---\n---\n\n- ",
        "---\n---\n1. ",
        "---\na: b\n---\n- ",
        "---\n---\n> ",
    ] {
        for short in [false, true] {
            let snapshot = open(source, DialectProfile::core(), short).snapshot();
            checks::check_nodes(source, &snapshot);
            checks::check_tokens(source, &snapshot);
            let opens = source.trim_end().rfind('\n').expect("a line") + 1;
            let last = snapshot.tile_at_byte(opens - 1).expect("a tile");
            let nodes = snapshot.tile_nodes(last).expect("a tile");
            assert!(nodes.bounds.end <= opens, "tiles of {source:?}");
        }
    }
}

/// The lines of a paragraph that a tile has each of are a node of it, and
/// those of a paragraph with a line in another tile are in a container: a
/// tile reads otherwise when the line before it takes its lines in.
#[test]
fn lines_that_another_tile_takes_in_are_a_structure_cause() {
    for short in [false, true] {
        let steps = [FuzzStep::Lone(Edit::replace(4, 6, "- x"))];
        check_trace(":::box\ninn{.cls # anchor}:\n", &steps, short).unwrap();
    }
}

/// A text, and edits of it in turn: each replaces the bytes from the
/// first offset to the second.
type Trace<'a> = (&'a str, &'a [(usize, usize, &'a str)]);

/// Each text of `cases` reads as the oracle reads it, in lines and in
/// short pieces, and so after each of its edits.
fn check_traces(cases: &[Trace]) {
    for (source, edits) in cases {
        for short in [false, true] {
            let snapshot = open(source, DialectProfile::core(), short).snapshot();
            assert_eq!(snapshot.materialize_ast(), baseline_parse(source));
            checks::check_nodes(source, &snapshot);
            let steps: Vec<FuzzStep> = edits
                .iter()
                .map(|(start, end, text)| FuzzStep::Lone(Edit::replace(*start, *end, *text)))
                .collect();
            check_trace(source, &steps, short)
                .unwrap_or_else(|(step, what)| panic!("{source:?} step {step}: {what}"));
        }
    }
}

/// A title that the end of a line stops is asked of the text after it:
/// it forms, is refused, or stays as the line reads it alone, and reads
/// again when that text settles it otherwise, wherever the edit is: at
/// what closes it, after that, between the two, or where the paragraph is
/// cut or goes on.
#[test]
fn a_title_that_a_line_stops_reads_as_the_text_after_settles_it() {
    let cases: &[Trace] = &[
        // Formed, then with no end, then formed again.
        (
            "a [t](u \"x\nb c\")\nd\n",
            &[(14, 15, ""), (14, 14, "\""), (15, 15, " e"), (15, 17, "")],
        ),
        // The end comes, is kept by a backslash, and is refused.
        (
            "a [t](u \"x\nb c\nd\n",
            &[(14, 14, "\")"), (14, 14, "\\"), (14, 15, ""), (15, 15, "e")],
        ),
        // A line between shows no end and tells nothing.
        (
            "[t](u 'x\nb\nc' )\n",
            &[(9, 10, "bb"), (9, 11, "'"), (9, 10, "(")],
        ),
        // The paragraph is cut before the end, and goes on to it again.
        (
            "[t](u \"x\nb\nc\")\n",
            &[(10, 10, "\n"), (10, 11, ""), (9, 9, "- "), (9, 11, "")],
        ),
        // An end that goes, where the line with the title stays.
        ("a\n[t](u \"x\n~~\"\nb\n", &[(13, 14, ""), (13, 13, "\")")]),
        // Two titles, the one in the other's reach.
        (
            "[t](u \"x\n[s](v \"y\nz\")\n",
            &[(20, 21, ""), (20, 20, "\""), (9, 9, "\")"), (9, 11, "")],
        ),
        // The title is in lines that a code span unites, and lines that a
        // bracket unites hold its end.
        (
            "`\n`[t](u \"\n![[e\ned.\")ng]]\n",
            &[(11, 12, ""), (11, 11, "!"), (22, 22, "x"), (0, 1, "")],
        ),
        // A code span that lines unite holds the start: the end that comes
        // forms no title.
        ("a\n`[t](u \"x\n` b\nc\n", &[(17, 17, "\")")]),
        // The title starts before lines that a code span united.
        ("x\n`a\nb`\nc\")\n", &[(0, 0, "[t](u \""), (0, 1, "")]),
        // A title in parentheses.
        (
            "[t](u (x\nb)) c\n",
            &[(10, 11, ""), (10, 10, ")"), (8, 8, " (")],
        ),
    ];
    check_traces(cases);
}

/// Code that the end of a line stops goes on in the lines after it, to
/// the first that shows a run of its size: each line is read alone, as
/// text that starts in the code, and is read again when what the lines
/// before it end in is other.
#[test]
fn code_that_a_line_stops_reads_on_in_the_lines_after_it() {
    let cases: &[Trace] = &[
        // Formed, then with no end, then formed again.
        (
            "a `x\nb c` d\ne\n",
            &[(8, 9, ""), (8, 8, "`"), (6, 6, "*"), (0, 0, "*")],
        ),
        // A line between is all code, and the end moves to it.
        (
            "a ``x\n  b *c*\n d`` e\n",
            &[(9, 9, "y"), (9, 9, "`"), (9, 9, "`"), (9, 11, "")],
        ),
        // The opener goes: each line after it is text again.
        (
            "a `x\nb [c](d)\ne` f `g\nh` i\n",
            &[(2, 3, ""), (2, 2, "`")],
        ),
        // A space at each end is the sequences', of all the lines.
        ("` a\nb `{.c}\n", &[(3, 3, "d")]),
        // The lines are of a container.
        (
            "> a `x\n> b` c\n\n- `d\n  e`\n",
            &[(9, 9, "y"), (2, 2, "`")],
        ),
        // The paragraph ends before the end comes.
        ("a `x\nb\n\nc` d\n", &[(7, 8, ""), (7, 7, "\n")]),
        // The paragraph is cut after the line that opens.
        ("> a `x\n> y` b\n", &[(7, 7, "\n\nprobe\n\n")]),
        // Runs of other sizes are of the code.
        ("a ``x `\nb ``` c\nd`` e\n", &[(11, 12, ""), (11, 11, "`")]),
    ];
    check_traces(cases);
}

/// A title that no text after closes costs what its line costs: the text
/// between it and the first that shows what could close it is not read,
/// however long the line.
#[test]
fn a_title_with_no_end_reads_no_more_of_a_wide_line() {
    let cost = |words: usize, end: bool| {
        let mut source: String = (0..words).map(|word| format!("word {word:05} ")).collect();
        let at = source.len() / 2;
        if end {
            source.push_str("\" x)");
        }
        source.push('\n');
        let mut session = Session::open(&source, DialectProfile::core()).expect("open");
        let mut most = 0;
        for (count, text) in ["[", "t", "]", "(", "u", " ", "\"", "x", "y"]
            .iter()
            .enumerate()
        {
            let rev = session.snapshot().revision();
            let (snapshot, _) = session
                .submit_edits(rev, &[Edit::insert(at + count, *text)])
                .expect("edit");
            assert_eq!(snapshot.materialize_ast(), baseline_parse(&snapshot.text()));
            most = most.max(snapshot.counters().inline_bytes);
        }
        most
    };
    for end in [false, true] {
        for words in [4_000, 32_000] {
            let most = cost(words, end);
            assert!(most <= 16 << 10, "end {end}: {most} bytes of {words} words");
        }
    }
}

/// A comment that the end of a line stops goes on in the lines after it,
/// to the first that shows `%%`, as code does: what opens first holds the
/// other.
#[test]
fn a_comment_that_a_line_stops_reads_on_in_the_lines_after_it() {
    let cases: &[Trace] = &[
        // Formed, then with no end, then formed again.
        (
            "a %%x\nb *c%% d\ne\n",
            &[(10, 12, ""), (10, 10, "%%"), (2, 3, ""), (2, 2, "%")],
        ),
        // A line between is all comment, after spaces that are not its.
        (
            "a %%x\n   b `c`\n d%% e\n",
            &[(9, 9, "y"), (9, 9, "%"), (9, 9, "%"), (9, 11, "")],
        ),
        // Code in the comment, and a comment in code.
        (
            "a %%x `y\nz%% w` v\n",
            &[(6, 7, ""), (2, 4, ""), (2, 2, "`")],
        ),
        ("a `x %%y\nz` w%% v\n", &[(2, 3, ""), (4, 4, "`")]),
        // A lone sign closes nothing.
        ("%%a\n50% b\nc %%\n", &[(7, 7, "%"), (7, 8, "")]),
        // The lines are of a container.
        ("> a %%x\n> b%% c\n", &[(7, 7, "\n")]),
    ];
    check_traces(cases);
}

/// A formula that its closer alone ends, and that the end of a line
/// stops, goes on in the lines after it as code does. One in single
/// dollars ends by what is around its closer too, and is read as one with
/// the lines that could hold it.
#[test]
fn a_formula_that_a_line_stops_reads_on_in_the_lines_after_it() {
    let cases: &[Trace] = &[
        // Formed, then with no end, then formed again.
        (
            "a $$x\nb *c$$ d\ne\n",
            &[(10, 12, ""), (10, 10, "$$"), (2, 3, ""), (2, 2, "$")],
        ),
        // A line between is all formula, and spaces at the ends go.
        (
            "a $$ x\n   b `c`\n d $$ e\n",
            &[(10, 10, "y"), (10, 10, "$"), (10, 10, "$"), (10, 12, "")],
        ),
        // The forms in backslashes, and a bracket that a backslash holds.
        (
            "a \\\\(x\nb \\) c\nd\\\\) e\n",
            &[(19, 20, ""), (19, 19, ")"), (2, 3, "")],
        ),
        (
            "a \\\\[x\nb ] c\nd\\\\] e\n",
            &[(9, 9, "\\\\"), (9, 11, ""), (3, 3, "\\")],
        ),
        // Code in the formula, and a formula in code.
        (
            "a $$x `y\nz$$ w` v\n",
            &[(6, 7, ""), (2, 4, ""), (2, 2, "`")],
        ),
        ("a `x $$y\nz` w$$ v\n", &[(2, 3, ""), (4, 4, "`")]),
        // Single dollars.
        ("a $x\nb$ c $$d\ne$ f$$\n", &[(6, 7, ""), (6, 6, "$")]),
    ];
    check_traces(cases);
}

/// HTML that its closer alone ends (a comment, character data, an
/// instruction), and that the end of a line stops, goes on in the lines
/// after it as code does. A tag does not: what it is turns on each byte.
#[test]
fn html_that_a_line_stops_reads_on_in_the_lines_after_it() {
    let cases: &[Trace] = &[
        // Formed, then with no end, then formed again.
        (
            "a <!--x\nb *c--> d\ne\n",
            &[(12, 15, ""), (12, 12, "-->"), (2, 3, ""), (2, 2, "<")],
        ),
        // A line between is all comment, after spaces that are not its.
        (
            "a <!-- x\n   b `c`\n d --> e\n",
            &[(12, 12, "y"), (12, 12, "--"), (14, 14, ">"), (12, 15, "")],
        ),
        // A comment that is empty, and one that ends at its opener.
        (
            "a <!-->x\nb--> c\n",
            &[(5, 6, ""), (5, 5, "-"), (5, 5, ">")],
        ),
        // Character data and an instruction.
        (
            "a <![CDATA[x\nb ]> c\nd]]> e\n",
            &[(15, 15, "]"), (15, 16, ""), (3, 4, "")],
        ),
        (
            "a <?x\nb > c\nd?> e\n",
            &[(8, 8, "?"), (8, 9, ""), (3, 4, "")],
        ),
        // Code in a comment, and a comment in code.
        (
            "a <!--x `y\nz--> w` v\n",
            &[(8, 9, ""), (2, 6, ""), (2, 2, "`")],
        ),
        ("a `x <!--y\nz` w--> v\n", &[(2, 3, ""), (4, 4, "`")]),
        // A tag, whose lines are read as one.
        ("a <b c=\"x\ny\"> d\n", &[(9, 9, ">"), (9, 10, "")]),
    ];
    check_traces(cases);
}

/// A tile that stays keeps its owner where lines before it are written
/// over from where a tile started: that tile started where the edit
/// wrote, and the one that stays after what it wrote.
#[test]
fn a_tile_after_lines_that_are_written_over_keeps_its_owner() {
    let steps = [
        FuzzStep::Lone(Edit::replace(59, 59, ":::box\ninner\n:::\n")),
        FuzzStep::SwitchProfile(2),
        FuzzStep::Dual(
            Edit::replace(16, 19, "| c1 | c2 |\n| - | - |\n| v1 | v2 |\n"),
            Edit::replace(57, 60, "[t](u \""),
        ),
        FuzzStep::Lone(Edit::replace(0, 38, "\n\n````\n`\n\r\n | x")),
        FuzzStep::Lone(Edit::replace(5, 5, "```rust\n")),
        FuzzStep::Lone(Edit::replace(4, 7, "[^fn]")),
        FuzzStep::Lone(Edit::replace(20, 25, "~~~\n")),
        FuzzStep::Lone(Edit::replace(15, 20, ":::box\ninner\n:::\n")),
    ];
    let source = "---\ntitle: Seed\n---\n\n# Intro\n\nParagraph [id].\n\n[id]: /home\n";
    check_trace(source, &steps, false).unwrap_or_else(|(step, what)| panic!("step {step}: {what}"));
}

/// A letter that comes in code costs what its piece costs, however wide
/// the line the code is in and however much lines it has: the pieces
/// around the one with the letter are not read.
#[test]
fn a_letter_in_code_reads_no_more_of_wide_code() {
    let cost = |words: usize, lines: bool| {
        let end = if lines { "\n" } else { " " };
        let body: String = (0..words)
            .map(|word| format!("word {word:05}{end}"))
            .collect();
        let source = format!("a `{body}` b\n");
        let at = source.len() / 2;
        let mut session = Session::open(&source, DialectProfile::core()).expect("open");
        let mut most = 0;
        for (count, text) in ["x", "*", "[", "y"].iter().enumerate() {
            let rev = session.snapshot().revision();
            let (snapshot, _) = session
                .submit_edits(rev, &[Edit::insert(at + count, *text)])
                .expect("edit");
            assert_eq!(snapshot.materialize_ast(), baseline_parse(&snapshot.text()));
            most = most.max(snapshot.counters().inline_bytes);
        }
        most
    };
    for lines in [false, true] {
        for words in [1 << 10, 1 << 14] {
            let most = cost(words, lines);
            assert!(
                most <= 16 << 10,
                "lines {lines}: {most} bytes of {words} words"
            );
        }
    }
}

/// The fence of a line with a backtick after it is no fence: the first
/// piece of a long line reads otherwise when that backtick goes or comes,
/// far in the line.
#[test]
fn a_fence_line_turns_on_a_backtick_far_in_it() {
    for short in [false, true] {
        let steps = [
            FuzzStep::Lone(Edit::replace(28, 29, "")),
            FuzzStep::Lone(Edit::replace(20, 20, "`")),
        ];
        check_trace("a\n\n```one two three four fi`e six\nb\n", &steps, short).unwrap();
    }
}

/// An identifier on the first line of a list item, in its first block,
/// names the item, in whatever piece of the line it is: it names the
/// paragraph when a line before it is of the paragraph too, and when the
/// item has other content first.
#[test]
fn an_identifier_far_in_the_first_line_of_an_item_names_the_item() {
    let cases: &[Trace] = &[
        (
            "- one two three four five six seven #id#

after
",
            &[
                (36, 40, ""),
                (35, 35, " #id#"),
                (
                    10, 10, "\
  ",
                ),
                (10, 14, ""),
            ],
        ),
        (
            "- - one two three four five six seven #id#
",
            &[(2, 4, ""), (2, 2, "> "), (2, 4, "- ")],
        ),
        (
            "1. one two three four
   five six seven eight #id#
",
            &[(21, 25, " "), (21, 22, "\n   ")],
        ),
    ];
    check_traces(cases);
}

/// Runs of attention markers pair across the pieces of a paragraph, and
/// across its lines, as they do in one text: each piece is read alone,
/// and those whose runs pair with runs elsewhere are told so, wherever
/// the edit is that makes a pair, takes one away, or turns it to another.
#[test]
fn runs_of_markers_pair_across_the_pieces_of_a_paragraph() {
    let cases: &[Trace] = &[
        // A pair in one line: its closer goes and comes.
        (
            "*aaaa bbbb cccc dddd* eeee\n",
            &[(20, 21, ""), (20, 20, "*"), (0, 1, ""), (0, 0, "*")],
        ),
        // A pair across lines, and a letter between its runs.
        (
            "*aaaa bbbb\ncccc dddd* eeee\nffff\n",
            &[(13, 13, "x"), (20, 21, ""), (20, 20, "*"), (0, 1, "_")],
        ),
        // The run that closes one pair opens no other: each run of a piece
        // tells, and none of them alone.
        (
            "*xxxx yyyy**zzzz* wwww**\n",
            &[(0, 1, ""), (0, 0, "*"), (22, 24, ""), (22, 22, "**")],
        ),
        // A pair in a pair.
        (
            "**aaaa *bbbb\ncccc* dddd** eeee\n",
            &[(17, 18, ""), (17, 17, "*"), (23, 25, ""), (0, 2, "")],
        ),
        // A pair takes the opener between its runs away.
        (
            "*aaaa _bbbb cccc* dddd_\n",
            &[(16, 17, ""), (16, 16, "*"), (0, 1, ""), (0, 0, "*")],
        ),
        // A word body holds no whitespace, and no line ending.
        (
            "x^aaaa\nbbbb^ cccc ~dddd eeee~\n",
            &[(6, 7, ""), (6, 6, " "), (6, 7, "\n")],
        ),
        // Three lines, and runs that the rule of three tells apart.
        (
            "***aaaa bbbb\ncccc** dddd\neeee* ffff\n",
            &[(17, 19, ""), (17, 17, "**"), (29, 30, ""), (0, 3, "*")],
        ),
        // The whitespace that starts a line and that ends one is the
        // paragraph's, in a node that the line before left open too.
        (
            "==aaaa  \n  bbbb== cccc\n",
            &[(11, 11, "x"), (0, 2, ""), (0, 0, "=="), (8, 9, " ")],
        ),
        // In a quote and in an item of a list.
        (
            "> *aaaa bbbb\n> cccc dddd* eeee\n\n- ~~aaaa bbbb\n  cccc~~ dddd\n",
            &[(24, 25, ""), (24, 24, "*"), (53, 55, ""), (53, 53, "~~")],
        ),
    ];
    check_traces(cases);
}

/// Words with no markers, `count` of them: a line of them is cut where
/// its words tell, and holds more than a label does when `count` is
/// `900`.
fn words(count: usize) -> String {
    (0..count)
        .map(|at| format!("w{} ", at * 7919 % 1000))
        .collect()
}

/// A text, the places of its bytes to take out and put back, and the
/// edits of it: from where, to where, and the text to put there.
type Marked<'a> = (String, Vec<usize>, Vec<(usize, usize, &'a str)>);

/// Each text of `cases` reads as the oracle reads it, in lines and in
/// short pieces: as it is, with each of its bytes at `marks` taken out
/// and put back in turn, and after each of its edits.
fn check_marks(cases: &[Marked<'_>]) {
    for (source, marks, edits) in cases {
        for short in [false, true] {
            let snapshot = open(source, DialectProfile::core(), short).snapshot();
            assert_eq!(snapshot.materialize_ast(), baseline_parse(source));
            checks::check_nodes(source, &snapshot);
            checks::check_tokens(source, &snapshot);
            let mut steps: Vec<FuzzStep> = vec![];
            for at in marks {
                steps.push(FuzzStep::Lone(Edit::delete(*at, *at + 1)));
                steps.push(FuzzStep::Lone(Edit::insert(*at, &source[*at..=*at])));
            }
            for (start, end, text) in edits {
                steps.push(FuzzStep::Lone(Edit::replace(*start, *end, *text)));
            }
            check_trace(source, &steps, short).unwrap_or_else(|(step, what)| {
                let what: String = what.chars().take(400).collect();
                panic!("{:.40} step {step}: {what}", source)
            });
        }
    }
}

/// Brackets pair across the pieces of a paragraph, each piece read
/// alone: a label start and a `]` more than a label apart make a link,
/// an image, a span or an inline note, as the text after the `]` tells,
/// and nothing that a label names. The runs of attention markers pair in
/// the node of the label they are in, a link in the label leaves its
/// start no link, and a link with no brackets is none after a start that
/// is open.
#[test]
fn brackets_pair_across_the_pieces_of_a_paragraph() {
    let far = words(900);
    let lines: String = (0..220)
        .map(|at| format!("some words in line {at}\n"))
        .collect();
    let end = |head: &str| head.len() + far.len();
    let cases = vec![
        // A link, whose resource the text after the `]` holds.
        (
            format!("[a {far}b](http://x.z \"t\") c\n"),
            vec![0, end("[a ") + 1, end("[a ") + 2, end("[a ") + 14],
            vec![(1, 1, "[x](v) "), (1, 8, ""), (1, 1, "*"), (0, 2, "[")],
        ),
        // One over lines.
        (
            format!("x [a\n{lines}b](u) *c\n{lines}d* e\n"),
            vec![2, 5 + lines.len() + 1, 5 + lines.len() + 7],
            vec![(40, 40, "]"), (40, 41, ""), (40, 40, "[")],
        ),
        // Runs pair in the label, and around it.
        (
            format!("*a [b {far}c* d](u) e*\n"),
            vec![0, 3, end("*a [b ") + 1, end("*a [b ") + 4],
            vec![],
        ),
        (
            format!("[a {far}*b {far}c](u) d* e\n"),
            vec![0, end("[a "), 2 * end("[a ") + 1],
            vec![],
        ),
        // An image with dimensions, a span, an inline note.
        (
            format!("![alt {far}|100x200](src) c\n"),
            vec![0, 1, end("![alt "), end("![alt ") + 8],
            vec![],
        ),
        (
            format!("[a {far}b]{{.cls}} c\n"),
            vec![0, end("[a ") + 1, end("[a ") + 2],
            vec![],
        ),
        (
            format!("^[note {far}end] after\n"),
            vec![0, 1, end("^[note ") + 3],
            vec![],
        ),
        // A full reference, and what a label alone would name.
        (
            format!("[a {far}b][ref] c\n\n[ref]: /url\n"),
            vec![0, end("[a ") + 1, end("[a ") + 2],
            vec![],
        ),
        (
            format!("[a {far}b] c [^n {far}d](u) e\n"),
            vec![0, end("[a ") + 1],
            vec![],
        ),
        // A link in the label, and a label in a label.
        (
            format!("[a [b](c) {far}d](e) f\n"),
            vec![0, 3, 5, end("[a [b](c) ") + 1],
            vec![],
        ),
        (
            format!("[a {far}[b {far}c](u) {far}d](v) e\n"),
            vec![0, end("[a "), 2 * end("[a ") + 1, 3 * end("[a ") + 8],
            vec![],
        ),
        (
            format!("a {far}] b {far}[c {far}d](u) e] f\n"),
            vec![end("a "), 2 * end("a ") + 2, 3 * end("a ") + 4],
            vec![],
        ),
        // A link with no brackets is none in a label that is open.
        (
            format!("[a {far}www.example.com b\n{far}http://x.z c\n"),
            vec![0],
            vec![(end("[a ") + 18, end("[a ") + 18, "]"), (0, 1, "^[")],
        ),
        // A start and a `]` that come to be a label apart, and less.
        (
            format!("[a {}b](u) c\n", words(500)),
            vec![0],
            vec![
                (3, 3, "more words "),
                (3, 3, &far),
                (3, 3 + far.len(), ""),
                (3, 14, ""),
            ],
        ),
    ];
    check_marks(&cases);
}

/// A bracket is a group of citations, or the tail of a key, whatever it
/// holds and however much: what is between its start and its `]` tells
/// with none of it read again, and each `;` and each key of it that comes
/// or goes tells anew.
#[test]
fn citations_pair_across_the_pieces_of_a_paragraph() {
    let far = words(900);
    let end = |head: &str| head.len() + far.len();
    let cases = vec![
        // A group, whose keys are far from each other and from its ends.
        (
            format!("x [see @a, p. 1 {far}; {far}@b and {far}] y\n"),
            vec![
                2,
                end("x [see @a, p. 1 "),
                2 * far.len() + 18,
                3 * far.len() + 25,
            ],
            vec![(7, 8, ""), (7, 7, "@"), (2, 3, ""), (2, 2, "![")],
        ),
        // A section with no key leaves it brackets, and a tail.
        (
            format!("[@a; {far}no key {far}; @c]\n"),
            vec![0, 3, 2 * far.len() + 12],
            vec![],
        ),
        (
            format!("x @a [p. 1 {far}; {far}@b] y\n"),
            vec![2, 5, end("x @a [p. 1 "), 2 * far.len() + 15],
            vec![(2, 2, "["), (2, 3, "")],
        ),
        // Brackets in a group are held in it, as they are closed or not.
        (
            format!("[@a [b; {far}c](u) {far}; see [x; {far}y] @b {far}] z\n"),
            vec![0, 4, end("[@a [b; ") + 1],
            vec![],
        ),
        (
            format!("[@a; [@b {far}; @c]; {far}@d]\n"),
            vec![0, 5, end("[@a; [@b ")],
            vec![],
        ),
        // An inline note holds more than spaces and tabs.
        (
            format!("a ^[ {far}] b ^[ \t ] c\n"),
            vec![2, 3],
            vec![(5, 5 + far.len(), ""), (5, 5, "x")],
        ),
    ];
    check_marks(&cases);
}

/// A `www.` that the whitespace after it ends in a piece is a link, as
/// the word that the next piece starts with is the text after it.
#[test]
fn a_bare_link_ends_where_a_piece_ends() {
    for source in ["a www. x.am b\n", "x[i](u) 1  www. x.am **\n"] {
        for short in [true, false] {
            let snapshot = open(source, DialectProfile::core(), short).snapshot();
            assert_eq!(
                snapshot.materialize_ast(),
                baseline_parse(source),
                "{source:?} {short}"
            );
        }
    }
}

/// A citation that a line ends before starts with the first of what it
/// holds, after the whitespace that the line of that starts with, and
/// after what continues the containers of that line.
#[test]
fn a_citation_starts_after_the_whitespace_of_its_line() {
    let cases = [
        ("See [\n  @doe2024]", vec!["2:3..2:10"]),
        ("See [\n@doe2024]", vec!["2:1..2:8"]),
        ("See [@a;\n  @doe2024]", vec!["1:6..1:7", "2:3..2:10"]),
        ("See [x\n  @doe2024]", vec!["1:6..2:10"]),
        (
            "See [\n  see @a; \n  @b\n  p. 1\n]",
            vec!["2:3..2:8", "3:3..4:6"],
        ),
        ("> See [\n>   @doe2024]", vec!["2:5..2:12"]),
        ("See [\n\t-@a]", vec!["2:2..2:4"]),
        ("See [\n  see\n  @a]", vec!["2:3..3:4"]),
        (
            "See [@a;\n  see\n  @b\n  p. 1]",
            vec!["1:6..1:7", "2:3..4:6"],
        ),
        ("See [x @a\n  p. 1;\n  @b]", vec!["1:6..2:6", "3:3..3:4"]),
        ("See [\n  @a\n  p. 1]", vec!["2:3..3:6"]),
    ];
    for (source, scopes) in cases {
        let session = Session::open(source, DialectProfile::core()).expect("open");
        let ast = session.snapshot().materialize_ast();
        assert_eq!(ast, baseline_parse(source), "{source:?}");
        let text = dump(&ast, source);
        let found: Vec<&str> = text
            .lines()
            .filter_map(|line| line.split_once("Citation scope=")?.1.split(' ').next())
            .collect();
        assert_eq!(found, scopes, "{source:?}");
    }
}

/// A scan that the end of a line stops is asked of the text after it as
/// the line was read: in the label that is open before it, where a bare
/// link is none and leaves the opener of raw text one.
#[test]
fn a_scan_is_asked_in_the_brackets_around_it() {
    for source in ["d[\nwww.`\n`", "d[\nwww.x$$\n|$$\n", "d[\nwww.x%%\n|%%\n"] {
        for short in [true, false] {
            let snapshot = open(source, DialectProfile::core(), short).snapshot();
            assert_eq!(
                snapshot.materialize_ast(),
                baseline_parse(source),
                "{source:?} {short}"
            );
        }
    }
}

/// A title that the text after its tile closes forms in the pass that
/// reads a tile before it line by line again: raw text opens in that one.
#[test]
fn a_scan_settles_while_a_tile_is_read_apart() {
    let steps = [FuzzStep::Lone(Edit::replace(23, 24, "[t](u \""))];
    if let Err((_, detail)) = check_trace("word r[%% o]rd word word w\")rd ", &steps, true) {
        panic!("{detail}");
    }
}

/// Brackets that chain, each start a label or less before a `]` in a
/// piece after it, are each read in their own piece, which is told what
/// is open before it, however the text was cut when it was read first.
#[test]
fn brackets_that_chain_are_read_in_their_pieces() {
    let steps = [FuzzStep::Lone(Edit::replace(2, 7, "<![CDATA["))];
    if let Err((_, detail)) = check_trace(": ord wod w][  f\n]\n)", &steps, true) {
        panic!("{detail}");
    }
}

/// An identifier line is content with the line after it: where a tile
/// ends between the two, the line is read as what interrupts that
/// content, or goes on with it, and before a lax line the containers of
/// the identifier line stay open.
#[test]
fn a_lax_line_is_read_after_an_identifier_line() {
    for source in [
        ">#d#\nh|||\n>-|-|-\n>x\n",
        ">#d#\nh|||\n>-|-|-\n",
        ">#d#\nh\n>x\n",
        ">#d#\n>h|||\n>-|-|-\n",
        ">#d#\n# h\n",
        ">#d#\n- h\n>x\n",
        // What interrupts content interrupts an identifier line, in a
        // line that is in each container of it too: an indented line
        // after one is no code.
        "#id#\n    | a |\n| - |\n",
        "> #id#\n>     | a |\n> | - |\n",
        "- #id#\n      | a |\n  | - |\n",
        "#id#\n    code\n",
    ] {
        for short in [true, false] {
            let snapshot = open(source, DialectProfile::core(), short).snapshot();
            assert_eq!(
                snapshot.materialize_ast(),
                baseline_parse(source),
                "{source:?} {short}"
            );
        }
    }
}

/// A start that is text where the suffix of a citation starts, in a
/// piece before the one of its `]`, is in that suffix: a bracket right
/// after the first key of a section of a group around it is no tail.
#[test]
fn a_start_that_is_text_is_in_the_suffix_it_starts() {
    let far = words(400);
    for source in [
        format!("[a @k [6 {far}w]] c\n"),
        format!("[a @k [6 {far}w]; @b] c\n"),
        format!("[a @k [6 {far}w] {far}] c\n"),
        format!("[@k [6 {far}w]] c\n"),
        format!("@i [a @k [6 {far}w]] c\n"),
        format!("[a {far} @k [6 {far}w]]>89 b](u) c\n"),
        "`Term\n[@a [x] Def\nng]]=|<\r\nDAT](u) c\n".to_string(),
    ] {
        for short in [true, false] {
            let snapshot = open(&source, DialectProfile::core(), short).snapshot();
            assert_eq!(
                snapshot.materialize_ast(),
                baseline_parse(&source),
                "{:.40} {short}",
                source
            );
        }
    }
}

/// A piece that was told of a bracket around it, whose text turns to
/// raw text that holds none of the bracket, is told so: the key of a
/// group, a start that a `]` far after it closed, in a code span that
/// an edit opens before them.
#[test]
fn a_piece_that_turns_raw_is_told_no_bracket() {
    let far = words(300);
    for source in [
        format!("[a w2 {far} @k [3 {far} w` {far} w3]] c\n"),
        format!("[a w2 {far} @k {far} w` {far} w3] c\n"),
        format!("[a w2 {far} @k w` {far} w3] c\n"),
        format!("[a w2 {far} [3 {far} w` {far} w3](u)](v) c\n"),
    ] {
        for short in [true, false] {
            let steps = [
                FuzzStep::Lone(Edit::insert(5, "`")),
                FuzzStep::Lone(Edit::delete(5, 6)),
            ];
            check_trace(&source, &steps, short).unwrap_or_else(|(step, what)| {
                let what: String = what.chars().take(400).collect();
                panic!("{:.40} step {step}: {what}", source)
            });
        }
    }
}

/// The citations of a group that a part of its tile holds, read alone,
/// have the fields that the group gives them where the tile is read
/// whole: a stretch with no key has the key that ends it, a key that a
/// bracket going on through a part starts with is no author in the text,
/// and the call of a footnote has its label in each part. An edit of a key
/// or a label lists each part that holds a citation of it.
#[test]
fn citations_read_in_parts_have_the_fields_of_their_group() {
    let far = words(900);
    let cases: Vec<Marked<'_>> = vec![
        (
            format!("[@a, {far}; @b, {far}; @c, {far}]\n"),
            vec![1, far.len() + 7],
            vec![],
        ),
        (
            format!("[see {far}@first; @second]\n"),
            vec![5 + far.len()],
            vec![],
        ),
        (
            format!("[a w2 {far} @k [3 {far} w` {far} w3]] c\n"),
            vec![7 + far.len()],
            vec![],
        ),
        (
            format!("[^fn]: n\n\n{far} w[^\nfn] m {far}\n"),
            vec![],
            vec![],
        ),
    ];
    for (source, _, _) in &cases {
        let snapshot = Session::open(source, DialectProfile::core())
            .expect("open")
            .snapshot();
        for tile in 0..snapshot.tile_count() {
            let whole = snapshot.tile_nodes(tile).expect("a tile");
            let mut at = whole.bounds.start;
            while at < whole.bounds.end {
                let part = snapshot
                    .tile_nodes_in(tile, Bounds::new(at, at))
                    .expect("a part");
                let theirs = referents(&whole.nodes);
                for (span, referent) in referents(&part.nodes) {
                    let found = theirs
                        .iter()
                        .find(|(other, _)| other.start <= span.start && span.start <= other.end)
                        .or_else(|| {
                            theirs
                                .iter()
                                .rev()
                                .find(|(other, _)| other.start <= span.start)
                        });
                    assert_eq!(
                        found.map(|(_, referent)| referent),
                        Some(&referent),
                        "the citation at {span:?} of {:?} in {:.40}",
                        part.bounds,
                        source
                    );
                }
                at = part.bounds.end;
            }
        }
    }
    check_marks(&cases);
}

/// The citations of the groups of `nodes`, with where each is.
fn referents(nodes: &[Node]) -> Vec<(Bounds, Referent)> {
    let mut out = vec![];
    let mut left: Vec<&Node> = nodes.iter().rev().collect();
    while let Some(node) = left.pop() {
        if let Kind::Citation { referent, .. } = &node.kind {
            out.push((node.span, referent.clone()));
        }
        left.extend(node.owned().into_iter().rev());
    }
    out
}

/// A section of citations that ends with the piece before its key
/// holds what is before the whitespace that the piece ends with: a
/// space after a backslash is of it, and the spaces before a line
/// ending are not.
#[test]
fn a_section_ends_before_the_whitespace_of_its_piece() {
    let far = words(300);
    for source in [
        "[ [W. \n@k]]".to_string(),
        "[ [W.  \n@k]]".to_string(),
        "[ [W.\\\n@k]]".to_string(),
        "[ [W.\\   \n@k]]".to_string(),
        "[ [W.\\ \n@k]]".to_string(),
        "[ [W. \\ \n@k]]".to_string(),
        "[ [W. \\\t\n@k]]".to_string(),
        format!("[{far}W\\  @k]"),
        format!("[{far}W  @k]"),
        format!("[{far}W \n@k]"),
        format!("[{far}W\t \n@k; {far} \n ; @b {far} \n ]"),
    ] {
        for short in [true, false] {
            let snapshot = open(&source, DialectProfile::core(), short).snapshot();
            assert_eq!(
                snapshot.materialize_ast(),
                baseline_parse(&source),
                "{:.40} {short}",
                source
            );
        }
    }
}

/// A link with no brackets is none in a label that is open: after a
/// `]` of its text that closes a start of the text before, the start
/// below that one tells.
#[test]
fn a_bare_link_is_told_the_start_that_a_close_leaves_open() {
    for source in [
        "[@a ^[w\nlia] www.ex.am x",
        "[^[w\nlia] www.ex.am x",
        "[@a [w\nlia] www.ex.am x",
        "^[a [w\nlia] www.ex.am x",
        "[a [b [w\nlia] c] www.ex.am x",
        "[@a\nlia www.ex.am x",
    ] {
        for short in [true, false] {
            let snapshot = open(source, DialectProfile::core(), short).snapshot();
            assert_eq!(
                snapshot.materialize_ast(),
                baseline_parse(source),
                "{source:?} {short}"
            );
        }
    }
}

/// A key after the first of its section has its tail: where the first
/// is in a piece before, the piece of the tail is told so.
#[test]
fn a_tail_in_a_section_that_has_its_key_is_a_tail() {
    for source in [
        "x [@a\n@k [a]]\n",
        "x [@a u\n@k [%a]]\n",
        "[b @a\n@k [a]; @c]\n",
        "[b @a\nc @k [a]]\n",
        "[b @a\n@k [a]\nc]\n",
        "[b\n@k [a]\nc]\n",
        "[b\n@k [a]]\n",
        "[b @a;\n@k [a]]\n",
        "@i [b @a\n@k [a]]\n",
        "@i [b\n@k [a]]\n",
    ] {
        for short in [true, false] {
            let snapshot = open(source, DialectProfile::core(), short).snapshot();
            assert_eq!(
                snapshot.materialize_ast(),
                baseline_parse(source),
                "{source:?} {short}"
            );
        }
    }
}

/// A tile that united lines, for a `]` whose attributes go on in the
/// line after, is told that a `]` before it closed the start: its lines
/// are read alone again, and are tiles of their own with no such scan.
#[test]
fn a_tile_told_no_start_unites_its_lines_no_more() {
    let steps = [
        FuzzStep::Lone(Edit::replace(15, 20, "^[")),
        FuzzStep::Lone(Edit::replace(16, 16, "]")),
        FuzzStep::Lone(Edit::replace(85, 85, "![[embed.png]]")),
        FuzzStep::Lone(Edit::replace(85, 90, "]{.c}")),
        FuzzStep::Lone(Edit::replace(65, 75, "- ")),
        FuzzStep::Lone(Edit::replace(11, 14, "$$")),
        FuzzStep::Dual(
            Edit::replace(3, 6, "- > ```\n"),
            Edit::replace(81, 84, "=="),
        ),
        FuzzStep::Dual(
            Edit::replace(15, 18, "~"),
            Edit::replace(83, 86, "> [!note] Callout\n"),
        ),
        FuzzStep::Dual(
            Edit::replace(54, 54, "]"),
            Edit::replace(65, 71, "[[Wiki|Alias]]"),
        ),
    ];
    if let Err((_, detail)) = check_trace(&"word ".repeat(300), &steps, true) {
        let detail: String = detail.chars().take(400).collect();
        panic!("{detail}");
    }
}

/// A line with a `]` that was told a start before it, which an edit
/// takes away, is told so before what it scanned for after the `]`
/// ties it to the lines after it.
#[test]
fn a_line_is_told_no_start_before_its_scan_ties_it() {
    let steps = [
        FuzzStep::Lone(Edit::replace(1734, 1738, "![[embed.png]]")),
        FuzzStep::Lone(Edit::replace(3704, 3707, "\n\n[^fn]: note text\n\n")),
        FuzzStep::Lone(Edit::replace(
            0,
            50,
            "e\u{301}ATA[: ~猫inner\n::[t](++u \"\n1. [~~ki|Alias]~~",
        )),
        FuzzStep::Dual(
            Edit::replace(25, 25, "\r\n"),
            Edit::replace(40, 41, "][id]"),
        ),
        FuzzStep::Lone(Edit::replace(28, 31, "^")),
        FuzzStep::Lone(Edit::replace(17, 22, "::: box\ninner\n:::\n")),
        FuzzStep::Dual(
            Edit::replace(4, 7, "#id#\n"),
            Edit::replace(43, 46, ":::box\ninner\n:::\n"),
        ),
    ];
    let source = format!("[a {}b](u) c\n", words(900));
    if let Err((_, detail)) = check_trace(&source, &steps, false) {
        let detail: String = detail.chars().take(400).collect();
        panic!("{detail}");
    }
}

/// A key has its tail past the spaces of a hard break and its line
/// ending: the line of the key offers it to the line after.
#[test]
fn a_key_before_a_hard_break_has_its_tail() {
    for source in [
        "@a  \n[x] ",
        "'-[@a  \n[x] ",
        "@a   \n [x; @b] c",
        "@a\\\n[x]",
        "@a  \n\n[x]",
    ] {
        for short in [true, false] {
            let snapshot = open(source, DialectProfile::core(), short).snapshot();
            assert_eq!(
                snapshot.materialize_ast(),
                baseline_parse(source),
                "{source:?} {short}"
            );
        }
    }
}

/// A line that ends with a key offers it to a bracket that starts the
/// line after, whatever the line was told of the bracket around the
/// key: the lines are tied as they are when each is read first.
#[test]
fn a_key_is_offered_in_a_bracket_that_is_told() {
    for short in [true, false] {
        let steps = [FuzzStep::Lone(Edit::replace(22, 23, "[t](u \""))];
        let source = "[`[@a \n[^ ]]a](u) t\" \nx\n";
        if let Err((_, detail)) = check_trace(source, &steps, short) {
            let detail: String = detail.chars().take(400).collect();
            panic!("{detail}");
        }
    }
}

/// A bracket that starts a line is the tail of the key that ends the
/// line before it, as it is in one text: the bracket is told of the key
/// and tells what it is, and the lines are read each alone, tied in no
/// tile of the two.
#[test]
fn a_tail_that_starts_a_line_is_of_the_key_before_it() {
    let cases: &[Trace] = &[
        (
            "a @k\n[p. 3] b\n",
            &[
                (5, 6, ""),
                (5, 5, "["),
                (3, 4, ""),
                (3, 3, "@"),
                (4, 4, " "),
            ],
        ),
        (
            "a @k  \n[p. 3]\n",
            &[(12, 13, ""), (12, 12, "]"), (7, 7, "x")],
        ),
        ("a @k\n[@b; c] d\n", &[(6, 7, ""), (6, 6, "@"), (8, 9, "")]),
        ("a @k\n[p](u) d\n", &[(8, 11, ""), (8, 8, "(u)")]),
        (
            "[x @a\n[p]; @b] z\n",
            &[(0, 1, ""), (0, 0, "["), (9, 10, "")],
        ),
        ("[x @a and @c\n[p]; @b] z\n", &[(13, 14, ""), (13, 13, "[")]),
        (
            "a @k\n[p\nq] d\n",
            &[(9, 10, ""), (9, 9, "]"), (5, 6, ""), (5, 5, "[")],
        ),
        ("a @k\n[p. *3*] b *c\nd* e\n", &[(5, 6, ""), (5, 5, "[")]),
        ("a @k\nb [p. 3]\n", &[(5, 7, ""), (5, 5, "b ")]),
        ("a @k\n[^p. 3]\n", &[(6, 7, ""), (6, 6, "^")]),
        ("a @k\n[p. 3\n", &[(10, 10, "]"), (10, 11, "")]),
        ("@k\n[p] @m\n[q]\n", &[(7, 8, ""), (7, 7, "@"), (3, 4, "")]),
        ("> a @k\n> [p. 3] b\n", &[(9, 10, ""), (9, 9, "[")]),
        ("a @k\n[@b c] d\n", &[(6, 7, ""), (6, 6, "@"), (10, 11, "")]),
        ("a @k\n[@b c\nd] e\n", &[(12, 13, ""), (12, 12, "]")]),
        ("a @k\n[p\nq\nr] d\n", &[(7, 8, "*"), (9, 10, "*")]),
        (
            "[x; \ny @a\n[p]; @b] z\n",
            &[(10, 11, ""), (10, 10, "["), (2, 3, ""), (2, 2, ";")],
        ),
        ("a @k\n[p [l](u) q] d\n", &[(7, 8, ""), (7, 7, "[")]),
        ("a @k [@b c] d @m [p] e\n", &[(5, 6, ""), (5, 5, "[")]),
        ("a @k\n\t [p] d\n", &[(5, 7, ""), (5, 5, "  ")]),
        (
            "a @k\n[\nc] d\n",
            &[
                (6, 6, " "),
                (8, 8, "\t"),
                (6, 7, "x"),
                (5, 6, ""),
                (5, 5, "["),
            ],
        ),
        ("a @k\n[ \n]\n", &[(8, 8, "c\n"), (8, 10, "")]),
        ("a @k\n[p] d\n", &[(4, 4, "\n"), (4, 5, ""), (2, 5, "\n\n")]),
    ];
    check_traces(cases);
    for source in ["a @k\n[p. 3] b\n", "a @k\n[p\nq] d\n"] {
        let snapshot = open(source, DialectProfile::core(), false).snapshot();
        let lines = source.lines().count();
        assert_eq!(snapshot.piece_count(), lines, "pieces of {source:?}");
    }
}

/// Raw text that goes across lines holds each bracket of them as it is
/// written: one that starts such a line is the tail of no key and pairs
/// with no bracket. Raw text in the tail of a key that ends the line
/// before is of the suffix that the tail is, in each line that it holds.
#[test]
fn raw_text_holds_a_bracket_that_starts_a_line() {
    let cases: &[Trace] = &[
        (
            "a[`\n[^[\n`]\n",
            &[(4, 5, ""), (4, 4, "["), (2, 3, ""), (2, 2, "`")],
        ),
        (
            "[[^fn][W%%\n[[Wiki^[\nx%%i s]]\n",
            &[(11, 12, ""), (11, 11, "["), (8, 10, ""), (8, 8, "%%")],
        ),
        (
            "a @k\n[`\nb\n`c]\n",
            &[(8, 9, "[b]"), (8, 11, "b"), (6, 7, ""), (6, 6, "`")],
        ),
        ("a @k\n[x; @m `\nb\n`c]\n", &[(15, 16, ""), (15, 15, "[")]),
        ("a @k\n[%%\n[^[\n%% c]\n", &[(9, 10, ""), (9, 9, "[")]),
    ];
    check_traces(cases);
}

/// A line that is told other brackets than before has other runs of
/// markers, and pairs those: how the runs that it had paired is not told
/// to it with the brackets.
#[test]
fn runs_pair_anew_where_the_brackets_around_them_turn() {
    let cases: &[Trace] = &[
        (
            "a[~~@a*`\n$*]\n#$",
            &[(7, 8, ""), (7, 7, "`"), (9, 10, ""), (9, 9, "$")],
        ),
        ("a[~~@a*`\n$*]\n#$\n", &[(13, 14, ""), (13, 13, "\n")]),
    ];
    check_traces(cases);
}

/// A definition in the body of a definition ends with its last line, in
/// whichever tile that line is: a line that goes on its text lazily ends
/// both, with none of the line ending after it.
#[test]
fn a_definition_in_a_definition_ends_with_its_last_line() {
    let cases: &[Trace] = &[
        (
            "a\n: b\n\t: c\nx\n\n",
            &[(12, 12, "z"), (11, 13, ""), (11, 11, "x\n\ny")],
        ),
        ("a\n: b\n\t: c\n\t\t: d\ny\n\nz\n", &[(17, 18, "")]),
        ("> a\n> : b\n> \t: c\nx\n\ny\n", &[(17, 17, "w")]),
    ];
    check_traces(cases);
}

/// A section that holds nothing in the piece it starts in ends where
/// it starts: the citation of a key whose tail has its `]` in the line
/// after ends where the bracket opens.
#[test]
fn a_section_that_holds_none_ends_where_it_starts() {
    for source in [
        "@k [\n]",
        "@k [ \n ]",
        "x @k [\n] x",
        "@k [;\n]",
        "[@a; \n]",
        "[@a; \n; ]",
        "[ \n @a]",
        "[x; \n@a]",
    ] {
        for short in [true, false] {
            let snapshot = open(source, DialectProfile::core(), short).snapshot();
            assert_eq!(
                snapshot.materialize_ast(),
                baseline_parse(source),
                "{source:?} {short}"
            );
        }
    }
}

/// The brackets of the lines are paired once what each line scans for
/// is settled: a `[` in raw text that the lines after close is no start
/// that a `]` after it is told.
#[test]
fn brackets_pair_after_raw_text_is_settled() {
    let steps = [
        FuzzStep::Dual(
            Edit::replace(229, 232, "{.cls # anchor}"),
            Edit::replace(833, 836, "][id]"),
        ),
        FuzzStep::Lone(Edit::replace(
            0,
            106,
            "\n![*\n[!~~~\n| b || d \\| e | f |\n::: box\ninner\n:::\ne#id#\n[Wiki|A==; ias]]a=b\n$$~~t](\" \nd\"[x\r)p[x] g\\\"]]",
        )),
        FuzzStep::Lone(Edit::replace(1, 2, "[x] ")),
        FuzzStep::Dual(
            Edit::replace(32, 35, "<![CDATA["),
            Edit::replace(59, 62, "::: box\ninner\n:::\n"),
        ),
        FuzzStep::Lone(Edit::replace(66, 71, "]]>")),
        FuzzStep::Lone(Edit::replace(3, 7, "*")),
        FuzzStep::Lone(Edit::replace(2, 5, "```\n\n")),
        FuzzStep::Lone(Edit::replace(11, 13, "> ")),
    ];
    if let Err((_, detail)) = check_trace(&"word ".repeat(300), &steps, true) {
        let detail: String = detail.chars().take(400).collect();
        panic!("{detail}");
    }
}

/// Each part of a delimiter row tells the alignments of its cells, and no
/// tile holds those of the whole table: a part of a row shows the columns
/// that it has cells in, and a colon typed in the delimiter row tells
/// each tile of the table that shows its column.
#[test]
fn a_part_of_a_delimiter_row_tells_its_columns() {
    let source = "| a | b | c | d | e |\n| - | - | - | - | - |\n| 1 | 2 | 3 | 4 | 5 |\n| 6 | 7 |\n| 1 | 2 | 3 | 4 | 5 |\n\nend\n";
    let rule = source.find("| -").expect("the delimiter row");
    for short in [true, false] {
        for column in 0..5 {
            let mut session = open(source, DialectProfile::core(), short);
            let mut before = session.snapshot();
            checks::check_nodes(source, &before);
            // A colon before the dashes of the column, then one after
            // them, then the first one goes.
            let at = rule + 4 * column + 2;
            let edits = [
                Edit::insert(at, ":"),
                Edit::insert(at + 2, ":"),
                Edit::delete(at, at + 1),
            ];
            for (step, edit) in edits.into_iter().enumerate() {
                let (after, diff) = session
                    .submit_edits(before.revision(), &[edit])
                    .expect("edit the delimiter row");
                let now = after.text();
                let told = format!("{now:?} column {column} step {step} short {short}");
                assert_eq!(after.materialize_ast(), baseline_parse(&now), "{told}");
                let fresh = open(&now, DialectProfile::core(), short);
                checks::check_same(&now, &after, &fresh.snapshot());
                checks::check_nodes(&now, &after);
                diffs::check_diff(&now, &before, &after, &diff);
                before = after;
            }
        }
    }
}

/// A colon typed in a cell of the delimiter row of a wide table reads
/// again the piece it is in and the first piece of the head row, which
/// asks whether the two rows make a table: the alignments of the other
/// columns are in the pieces that tell them.
#[test]
fn a_colon_in_a_wide_delimiter_row_is_read_in_its_piece() {
    const CELLS: usize = 1_000;
    let mut source = String::new();
    for cell in ["| h00000 ", "| ------ ", "| c00000 ", "| d "] {
        source.push_str(&cell.repeat(CELLS));
        source.push_str("|\n");
    }
    let line = 9 * CELLS + 2;
    let mut session = Session::open(&source, DialectProfile::core()).expect("open");
    let mut before = session.snapshot();
    for column in [0, 63, 64, 500, 999] {
        let at = line + 9 * column + 2;
        let (after, diff) = session
            .submit_edits(before.revision(), &[Edit::replace(at, at + 1, ":")])
            .expect("edit the delimiter row");
        let now = after.text();
        assert_eq!(after.materialize_ast(), baseline_parse(&now), "{column}");
        let fresh = Session::open(&now, DialectProfile::core()).expect("open");
        checks::check_same(&now, &after, &fresh.snapshot());
        checks::check_nodes(&now, &after);
        diffs::check_diff(&now, &before, &after, &diff);
        let counters = after.counters();
        assert_eq!(counters.full_fallbacks, 0);
        assert!(
            counters.scanned_bytes <= 3 * 1_024,
            "column {column} scanned {}",
            counters.scanned_bytes
        );
        before = after;
    }
}

/// A piece of a long line of a paragraph that the line goes on after has
/// more than 512 bytes and no more than 2048, wherever its words fall:
/// but for a word that is longer, which is in one piece. A letter typed
/// in the line leaves it cut as a line that was never edited is.
#[test]
fn a_piece_of_a_line_is_of_a_bound_size() {
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut source = String::new();
    while source.len() < 400_000 {
        let size = 1 + next() % 9;
        for _ in 0..size {
            source.push(char::from(
                b'a' + u8::try_from(next() % 26).expect("a letter"),
            ));
        }
        source.push(' ');
    }
    let word = source.len();
    source.push_str(&"w".repeat(5_000));
    source.push_str(" end of the line\n");
    let sizes = |snapshot: &Snapshot, text: &str| {
        let count = snapshot.piece_count();
        for piece in 0..count {
            let bounds = snapshot.piece_bounds_at(piece).expect("piece");
            let size = bounds.end - bounds.start;
            let wide = text[bounds.start..bounds.end].contains("wwww");
            assert!(size <= 2_048 || wide, "piece {piece} has {size} bytes");
            assert!(size > 512 || piece + 1 == count, "piece {piece} has {size}");
            assert!(
                !wide || size <= 5_000 + 2 * 2_048,
                "piece {piece} has {size}"
            );
        }
        count
    };
    let mut session = Session::open(&source, DialectProfile::core()).expect("open");
    let mut before = session.snapshot();
    assert!(sizes(&before, &source) >= word / 2_048);
    assert_eq!(before.materialize_ast(), baseline_parse(&source));
    for at in [word / 2, 600, word - 3, word + 2_500] {
        let (after, diff) = session
            .submit_edits(before.revision(), &[Edit::insert(at, "x")])
            .expect("edit the line");
        let now = after.text();
        sizes(&after, &now);
        assert_eq!(after.materialize_ast(), baseline_parse(&now), "{at}");
        let fresh = Session::open(&now, DialectProfile::core()).expect("open");
        checks::check_same(&now, &after, &fresh.snapshot());
        diffs::check_diff(&now, &before, &after, &diff);
        before = after;
    }
}

/// A line of the same words over and over tells no best place to cut it
/// at, and is cut where it was before: bytes typed in it move no cut
/// after them, so the pieces after the one they are in are kept.
#[test]
fn a_line_of_the_same_words_is_cut_where_it_was() {
    let source = format!("{}end\n", "word ".repeat(20_000));
    let mut session = Session::open(&source, DialectProfile::core()).expect("open");
    let mut before = session.snapshot();
    assert!(before.piece_count() >= source.len() / 2_048);
    let edits = [
        Edit::insert(50_002, "abc"),
        Edit::insert(50_002, "abc"),
        Edit::insert(20_000, " new word"),
        Edit::delete(70_001, 70_009),
        Edit::insert(3, "xyz"),
        Edit::insert(99_990, "abc"),
    ];
    for (step, edit) in edits.into_iter().enumerate() {
        let (after, diff) = session
            .submit_edits(before.revision(), &[edit])
            .expect("edit the line");
        let now = after.text();
        assert_eq!(after.materialize_ast(), baseline_parse(&now), "step {step}");
        let fresh = Session::open(&now, DialectProfile::core()).expect("open");
        checks::check_same(&now, &after, &fresh.snapshot());
        diffs::check_diff(&now, &before, &after, &diff);
        let counters = after.counters();
        assert_eq!(counters.full_fallbacks, 0);
        assert!(
            counters.scanned_bytes <= 4 * 2_048,
            "step {step} scanned {}",
            counters.scanned_bytes
        );
        for piece in 0..after.piece_count() {
            let bounds = after.piece_bounds_at(piece).expect("piece");
            assert!(
                bounds.end - bounds.start <= 2_048,
                "step {step} piece {piece}"
            );
        }
        before = after;
    }
}

/// A body line of a fenced block is cut as a line of a paragraph is: an
/// edit in it reads the pieces around it, and the block reads as it does
/// whole.
#[test]
fn a_line_of_a_fenced_block_is_cut_in_its_line() {
    let mut seed = 0x2545_F491_4F6C_DD1D_u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut line = String::new();
    while line.len() < 60_000 {
        let size = 1 + next() % 9;
        for _ in 0..size {
            line.push(char::from(
                b'a' + u8::try_from(next() % 26).expect("a letter"),
            ));
        }
        line.push(if next() % 7 == 0 { '\t' } else { ' ' });
    }
    let cases = [
        ("```rust\n", "\nlast line\n```\n\nafter\n"),
        ("> - ~~~\n>   first\n>   ", "\n>   ~~~\n"),
        ("$$\n", "\n$$\n\nafter\n"),
        ("```\n", ""),
    ];
    for (head, tail) in cases {
        let source = format!("before\n\n{head}{line}end{tail}");
        let mut session = Session::open(&source, DialectProfile::core()).expect("open");
        let mut before = session.snapshot();
        assert!(
            before.piece_count() >= line.len() / 2_048,
            "{head:?} has {} pieces",
            before.piece_count()
        );
        assert_eq!(
            before.materialize_ast(),
            baseline_parse(&source),
            "{head:?}"
        );
        let fresh = Session::open(&source, DialectProfile::core()).expect("open");
        checks::check_same(&source, &before, &fresh.snapshot());
        let from = 8 + head.len();
        // The line is one token, however it is cut.
        let tile = before.tile_at_byte(from + 100).expect("a tile");
        let tokens = before.tile_tokens(tile).expect("tokens");
        let token = tokens
            .iter()
            .find(|token| token.bounds.start <= from + 100 && from + 100 < token.bounds.end)
            .expect("a token");
        assert_eq!(
            (token.bounds.start, token.bounds.end),
            (from, from + line.len() + 3),
            "{head:?}"
        );
        let edits = [
            Edit::insert(from + 30_001, "abc"),
            Edit::delete(from + 10_000, from + 10_007),
            Edit::insert(from + 2, "x y"),
            Edit::insert(from + 59_000, "\n"),
            Edit::insert(from + 45_000, "```"),
        ];
        for (step, edit) in edits.into_iter().enumerate() {
            let (after, diff) = session
                .submit_edits(before.revision(), &[edit])
                .expect("edit the line");
            let now = after.text();
            assert_eq!(
                after.materialize_ast(),
                baseline_parse(&now),
                "{head:?} step {step}"
            );
            let fresh = Session::open(&now, DialectProfile::core()).expect("open");
            checks::check_same(&now, &after, &fresh.snapshot());
            diffs::check_diff(&now, &before, &after, &diff);
            let counters = after.counters();
            assert_eq!(counters.full_fallbacks, 0);
            assert!(
                counters.scanned_bytes <= 6 * 2_048,
                "{head:?} step {step} scanned {}",
                counters.scanned_bytes
            );
            for piece in 0..after.piece_count() {
                let bounds = after.piece_bounds_at(piece).expect("piece");
                assert!(
                    bounds.end - bounds.start <= 2_048,
                    "{head:?} step {step} piece {piece}"
                );
            }
            before = after;
        }
    }
}

/// Code (indented) is a leaf of lines that are kept as written, in pieces:
/// a piece ends at a line of it or in one, a blank line is with the line
/// before it, and an edit in a line reads the piece of that line.
#[test]
fn lines_of_indented_code_are_pieces() {
    let shapes = [
        "    a\n    b\n    c\n",
        "    a\n\n\n    b\n\n",
        "    a\n      \n    b\n      \n",
        "    a\n  \n\tb\n \tc\nd\n",
        "> \ta\n>     b\n>\n>     c\nd\n",
        "-     a\n\n      b\n      c\n- d\n",
        "1.      a\n        b\n\n   c\n",
        "    a\n    b\n\nc\n\n    d\n    e",
        "    a\n    b\n> c\n",
        "    a\n    - b\n    > c\n    # d\n",
        "a\n\n    b\n    c\n***\n",
    ];
    for source in shapes {
        let session = Session::open(source, DialectProfile::core()).expect("open");
        let snapshot = session.snapshot();
        assert_eq!(
            snapshot.materialize_ast(),
            baseline_parse(source),
            "{source:?}"
        );
        assert!(snapshot.piece_count() >= 2, "pieces of {source:?}");
        for at in 0..=source.len() {
            for text in ["x", " ", "\n", "    "] {
                let mut session = Session::open(source, DialectProfile::core()).expect("open");
                let before = session.snapshot();
                let (after, diff) = session
                    .submit_edits(before.revision(), &[Edit::insert(at, text)])
                    .expect("edit");
                let now = after.text();
                assert_eq!(
                    after.materialize_ast(),
                    baseline_parse(&now),
                    "{source:?} with {text:?} at {at}"
                );
                let fresh = Session::open(&now, DialectProfile::core()).expect("open");
                checks::check_same(&now, &after, &fresh.snapshot());
                diffs::check_diff(&now, &before, &after, &diff);
            }
            if at < source.len() {
                let mut session = Session::open(source, DialectProfile::core()).expect("open");
                let before = session.snapshot();
                let (after, diff) = session
                    .submit_edits(before.revision(), &[Edit::delete(at, at + 1)])
                    .expect("edit");
                let now = after.text();
                assert_eq!(
                    after.materialize_ast(),
                    baseline_parse(&now),
                    "{source:?} less the byte at {at}"
                );
                let fresh = Session::open(&now, DialectProfile::core()).expect("open");
                checks::check_same(&now, &after, &fresh.snapshot());
                diffs::check_diff(&now, &before, &after, &diff);
            }
        }
    }

    // A line of it that is wide is cut in the line.
    let mut wide = String::new();
    while wide.len() < 40_000 {
        wide.push_str("let value = other + 1; ");
    }
    for (head, tail) in [
        ("    ", "\n    last\n\nafter\n"),
        ("> -     first\n>       ", "\n"),
    ] {
        let source = format!("before\n\n{head}{wide}{tail}");
        let mut session = Session::open(&source, DialectProfile::core()).expect("open");
        let mut before = session.snapshot();
        assert!(
            before.piece_count() >= wide.len() / 2_048,
            "{head:?} has {} pieces",
            before.piece_count()
        );
        assert_eq!(
            before.materialize_ast(),
            baseline_parse(&source),
            "{head:?}"
        );
        let from = 8 + head.len();
        for (step, edit) in [
            Edit::insert(from + 20_001, "abc"),
            Edit::delete(from + 10_000, from + 10_007),
            Edit::insert(from + 30_000, "\n"),
        ]
        .into_iter()
        .enumerate()
        {
            let (after, diff) = session
                .submit_edits(before.revision(), &[edit])
                .expect("edit the line");
            let now = after.text();
            assert_eq!(
                after.materialize_ast(),
                baseline_parse(&now),
                "{head:?} step {step}"
            );
            let fresh = Session::open(&now, DialectProfile::core()).expect("open");
            checks::check_same(&now, &after, &fresh.snapshot());
            diffs::check_diff(&now, &before, &after, &diff);
            let counters = after.counters();
            assert_eq!(counters.full_fallbacks, 0);
            assert!(
                counters.scanned_bytes < 16_384,
                "{head:?} step {step} scanned {} bytes",
                counters.scanned_bytes
            );
            before = after;
        }
    }

    // An edit in a line of much code reads that line.
    let mut source = String::new();
    for index in 0..3_000 {
        source.push_str(&format!("    line {index} of it\n"));
        if index % 7 == 0 {
            source.push('\n');
        }
    }
    let mut session = Session::open(&source, DialectProfile::core()).expect("open");
    let before = session.snapshot();
    let at = source[..source.len() / 2].rfind("line").expect("a line");
    let (after, diff) = session
        .submit_edits(before.revision(), &[Edit::insert(at, "z")])
        .expect("edit");
    let now = after.text();
    assert_eq!(after.materialize_ast(), baseline_parse(&now));
    diffs::check_diff(&now, &before, &after, &diff);
    assert!(
        after.counters().scanned_bytes < 400,
        "scanned {} bytes",
        after.counters().scanned_bytes
    );
}

/// HTML is a leaf of lines that are kept as written, in pieces: a piece
/// ends at a line of it or in one, and it is a comment when the piece it
/// ends in shows what closes one.
#[test]
fn lines_of_html_are_pieces() {
    let shapes = [
        "<div>\na\nb\n</div>\n\nc\n",
        "<script>\na\n\nb\n</script> x\nc\n",
        "<!-- a\nb\nc -->\nd\n",
        "<!-- a\nb\nc --> x\nd\n",
        "<!-- a\nb\n\nc\n",
        "  <!--\n-->  \n<!-- a -->\n",
        "<!-->\na\n",
        "<!--->\na\nb\n",
        "<?php\na\n?>\nb\n",
        "<!DOCTYPE x\ny>\nz\n",
        "<![CDATA[\na\n]]>\nb\n",
        "<a href=\"x\">\nb\nc\n\nd\n",
        "> <div>\n> a\nb\n",
        "- <div>\n  a\n\n  b\n- c\n",
        "> <!--\n> a\n> -->\n",
        "- <!--\n  a\n\n  b -->\nc\n",
        "a\n<div>\nb\n<x>\n",
    ];
    for source in shapes {
        let session = Session::open(source, DialectProfile::core()).expect("open");
        let snapshot = session.snapshot();
        assert_eq!(
            snapshot.materialize_ast(),
            baseline_parse(source),
            "{source:?}"
        );
        checks::check_nodes(source, &snapshot);
        checks::check_tokens(source, &snapshot);
        assert!(snapshot.piece_count() >= 2, "pieces of {source:?}");
        for at in 0..=source.len() {
            for text in ["x", " ", "\n", "-", ">", "<"] {
                let mut session = Session::open(source, DialectProfile::core()).expect("open");
                let before = session.snapshot();
                let (after, diff) = session
                    .submit_edits(before.revision(), &[Edit::insert(at, text)])
                    .expect("edit");
                let now = after.text();
                assert_eq!(
                    after.materialize_ast(),
                    baseline_parse(&now),
                    "{source:?} with {text:?} at {at}"
                );
                let fresh = Session::open(&now, DialectProfile::core()).expect("open");
                checks::check_same(&now, &after, &fresh.snapshot());
                diffs::check_diff(&now, &before, &after, &diff);
            }
            if at < source.len() {
                let mut session = Session::open(source, DialectProfile::core()).expect("open");
                let before = session.snapshot();
                let (after, diff) = session
                    .submit_edits(before.revision(), &[Edit::delete(at, at + 1)])
                    .expect("edit");
                let now = after.text();
                assert_eq!(
                    after.materialize_ast(),
                    baseline_parse(&now),
                    "{source:?} less the byte at {at}"
                );
                let fresh = Session::open(&now, DialectProfile::core()).expect("open");
                checks::check_same(&now, &after, &fresh.snapshot());
                diffs::check_diff(&now, &before, &after, &diff);
            }
        }
    }

    // A line of it that is wide is cut in the line.
    let mut wide = String::new();
    while wide.len() < 40_000 {
        wide.push_str("let value = other - 1; ");
    }
    for (head, tail) in [
        ("<div> ", "\n</div>\n\nafter\n"),
        ("<!-- ", "-->\nafter\n"),
        ("<!-- a --> ", "\nafter\n"),
        ("> - <script>\n>   ", "</script>\n"),
    ] {
        let source = format!("before\n\n{head}{wide}{tail}");
        let mut session = Session::open(&source, DialectProfile::core()).expect("open");
        let mut before = session.snapshot();
        assert!(
            before.piece_count() >= wide.len() / 2_048,
            "{head:?} has {} pieces",
            before.piece_count()
        );
        assert_eq!(
            before.materialize_ast(),
            baseline_parse(&source),
            "{head:?}"
        );
        checks::check_nodes(&source, &before);
        checks::check_tokens(&source, &before);
        let from = 8 + head.len();
        for (step, edit) in [
            Edit::insert(from + 20_001, "abc"),
            Edit::delete(from + 10_000, from + 10_007),
            Edit::insert(from + 30_000, "\n"),
            Edit::insert(from + 25_000, "-->"),
        ]
        .into_iter()
        .enumerate()
        {
            let (after, diff) = session
                .submit_edits(before.revision(), &[edit])
                .expect("edit the line");
            let now = after.text();
            assert_eq!(
                after.materialize_ast(),
                baseline_parse(&now),
                "{head:?} step {step}"
            );
            let fresh = Session::open(&now, DialectProfile::core()).expect("open");
            checks::check_same(&now, &after, &fresh.snapshot());
            diffs::check_diff(&now, &before, &after, &diff);
            let counters = after.counters();
            assert_eq!(counters.full_fallbacks, 0);
            // What closes it makes the lines after it another thing.
            assert!(
                step == 3 || counters.scanned_bytes < 16_384,
                "{head:?} step {step} scanned {} bytes",
                counters.scanned_bytes
            );
            before = after;
        }
    }

    // An edit in a line of much HTML reads that line.
    for (head, tail) in [("<pre>\n", "</pre>\n"), ("<!--\n", "-->\n")] {
        let mut source = String::from(head);
        for index in 0..3_000 {
            source.push_str(&format!("line {index} of it\n"));
        }
        source.push_str(tail);
        let mut session = Session::open(&source, DialectProfile::core()).expect("open");
        let before = session.snapshot();
        let at = source[..source.len() / 2].rfind("line").expect("a line");
        let (after, diff) = session
            .submit_edits(before.revision(), &[Edit::insert(at, "z")])
            .expect("edit");
        let now = after.text();
        assert_eq!(after.materialize_ast(), baseline_parse(&now));
        diffs::check_diff(&now, &before, &after, &diff);
        assert!(
            after.counters().scanned_bytes < 400,
            "{head:?} scanned {} bytes",
            after.counters().scanned_bytes
        );
    }
}

/// A comment block and frontmatter are leaves of lines that are kept as
/// written, in pieces: a piece ends at a line of one or in one, and the
/// line that opens one is asked of the text whether a line closes it.
#[test]
fn lines_of_comments_and_frontmatter_are_pieces() {
    let shapes = [
        "%%\na\nb\n%%\nc\n",
        "%%\na\n\nb\n%%\n\n%%\nc\n%%\n",
        " %%  \n> a\n- b\n   %%\t\nc\n",
        "%%\na\nb\n",
        "a\n\n%%\nb\n%%\n%%\nc\n",
        "> %%\n> a\n> %%\nb\n",
        "- %%\n  a\n\n  b\n  %%\n- c\n",
        "%%\n<!-- a -->\n%%\n",
        "---\na: 1\nb: 2\n---\nc\n",
        "---\ntitle: x\n---\n---\nd\n---\n",
        "---\na: 1\nb\n",
        "---\n---\na\n",
        "---\na: 1\n\n%%\nb\n---\n%%\n",
        "%%\n---\na\n---\n%%\n",
        // A line that opens one where a line closes it is a line of the
        // paragraph before it where none does.
        "b\n%%\n\nx\n",
        ">b\n%%\n\n\nx\n",
        ">(\n>b\n%%\n\n\n- %%\n  %\n  a\n\n",
    ];
    for source in shapes {
        let session = Session::open(source, DialectProfile::core()).expect("open");
        let snapshot = session.snapshot();
        assert_eq!(
            snapshot.materialize_ast(),
            baseline_parse(source),
            "{source:?}"
        );
        checks::check_nodes(source, &snapshot);
        checks::check_tokens(source, &snapshot);
        assert!(snapshot.piece_count() >= 2, "pieces of {source:?}");
        for at in 0..=source.len() {
            for text in ["x", " ", "\n", "-", "%", ">", "%%\n", "---\n"] {
                let mut session = Session::open(source, DialectProfile::core()).expect("open");
                let before = session.snapshot();
                let (after, diff) = session
                    .submit_edits(before.revision(), &[Edit::insert(at, text)])
                    .expect("edit");
                let now = after.text();
                assert_eq!(
                    after.materialize_ast(),
                    baseline_parse(&now),
                    "{source:?} with {text:?} at {at}"
                );
                let fresh = Session::open(&now, DialectProfile::core()).expect("open");
                checks::check_same(&now, &after, &fresh.snapshot());
                diffs::check_diff(&now, &before, &after, &diff);
            }
            if at < source.len() {
                let mut session = Session::open(source, DialectProfile::core()).expect("open");
                let before = session.snapshot();
                let (after, diff) = session
                    .submit_edits(before.revision(), &[Edit::delete(at, at + 1)])
                    .expect("edit");
                let now = after.text();
                assert_eq!(
                    after.materialize_ast(),
                    baseline_parse(&now),
                    "{source:?} less the byte at {at}"
                );
                let fresh = Session::open(&now, DialectProfile::core()).expect("open");
                checks::check_same(&now, &after, &fresh.snapshot());
                diffs::check_diff(&now, &before, &after, &diff);
            }
        }
    }

    // An edit in a line of a leaf with much lines reads that line, and so
    // does one in a line after a line that opens none: no line closes it.
    for (head, tail) in [
        ("%%\n", "%%\n"),
        ("---\n", "---\n"),
        ("%%\n", ""),
        ("---\n", ""),
        ("a\n\n%%\n", "%%\n\n%%\n"),
    ] {
        let mut source = String::from(head);
        for index in 0..3_000 {
            source.push_str(&format!("line {index}: of it\n"));
            if tail.is_empty() {
                source.push('\n');
            }
        }
        source.push_str(tail);
        let mut session = Session::open(&source, DialectProfile::core()).expect("open");
        let before = session.snapshot();
        assert_eq!(before.materialize_ast(), baseline_parse(&source));
        let at = source[..source.len() / 2].rfind("line").expect("a line");
        let (after, diff) = session
            .submit_edits(before.revision(), &[Edit::insert(at, "z")])
            .expect("edit");
        let now = after.text();
        assert_eq!(after.materialize_ast(), baseline_parse(&now));
        diffs::check_diff(&now, &before, &after, &diff);
        assert_eq!(after.counters().full_fallbacks, 0);
        assert!(
            after.counters().scanned_bytes < 400,
            "{head:?} to {tail:?} scanned {} bytes",
            after.counters().scanned_bytes
        );
    }

    // A line of one that is wide is cut in the line.
    let mut wide = String::new();
    while wide.len() < 40_000 {
        wide.push_str("let value = other - 1; ");
    }
    for (head, tail) in [("%%\n", "\n%%\nafter\n"), ("---\nname: ", "\n---\nafter\n")] {
        let source = format!("{head}{wide}{tail}");
        let mut session = Session::open(&source, DialectProfile::core()).expect("open");
        let before = session.snapshot();
        assert!(
            before.piece_count() >= wide.len() / 2_048,
            "{head:?} has {} pieces",
            before.piece_count()
        );
        assert_eq!(before.materialize_ast(), baseline_parse(&source));
        checks::check_nodes(&source, &before);
        checks::check_tokens(&source, &before);
        let (after, diff) = session
            .submit_edits(
                before.revision(),
                &[Edit::insert(head.len() + 20_001, "abc")],
            )
            .expect("edit the line");
        let now = after.text();
        assert_eq!(after.materialize_ast(), baseline_parse(&now));
        diffs::check_diff(&now, &before, &after, &diff);
        assert!(
            after.counters().scanned_bytes < 16_384,
            "{head:?} scanned {} bytes",
            after.counters().scanned_bytes
        );
    }
}

/// Attributes that end the line of a heading are text where a token of
/// its text ends in them, also where that token starts in a line, or in
/// a piece of the line, before theirs: what scans or waits there ties
/// its lines to theirs, which are read as one.
#[test]
fn attributes_that_code_of_a_line_before_ends_in_are_text() {
    let mut wide = String::new();
    while wide.len() < 6_000 {
        wide.push_str("let value = other - 1; ");
    }
    let ends = [
        ("`", "`"),
        ("``", "``"),
        ("<a ", ">"),
        ("%%", "%%"),
        ("$", "$"),
        ("$$", "$$"),
        ("[", "]"),
        ("[@k ", "]"),
        ("^[", "]"),
        ("<!--", "-->"),
        ("<?", "?>"),
        ("<![CDATA[", "]]>"),
        ("\\\\(", "\\\\)"),
        ("[a](u \"", "\")"),
        ("[a](u '", "')"),
        ("[a](", ")"),
        ("*", "*"),
    ];
    for (open, close) in ends {
        let mut shapes = vec![];
        for tail in [
            format!("{{#y k={close}}}"),
            format!("{{#y {close}}}"),
            format!("{{{close}}}"),
            format!("{{#y k=\"{close}\"}}"),
            String::from("{#y k=z}"),
        ] {
            shapes.push(format!("a {open}x\nb {tail}\n===\n"));
            shapes.push(format!("a {open}x\nb\nc {tail}\n---\n\nd\n"));
            shapes.push(format!("a {open}x {wide} {tail}\n===\n"));
            shapes.push(format!("a {open}x {wide}\nb {tail}\n===\n"));
        }
        for source in shapes {
            let session = Session::open(&source, DialectProfile::core()).expect("open");
            let snapshot = session.snapshot();
            assert_eq!(
                snapshot.materialize_ast(),
                baseline_parse(&source),
                "{:?} to {:?}",
                &source[..source.len().min(24)],
                &source[source.len().saturating_sub(24)..]
            );
            checks::check_nodes(&source, &snapshot);
            checks::check_tokens(&source, &snapshot);
        }
        // The token comes to be, and is no more, as its ends are written.
        let source = format!("a {open}x\nb {{#y k={close}}}\n===\n");
        for at in 0..=source.len() {
            for text in ["x", "\n", "`", "}"] {
                let mut session = Session::open(&source, DialectProfile::core()).expect("open");
                let before = session.snapshot();
                let (after, diff) = session
                    .submit_edits(before.revision(), &[Edit::insert(at, text)])
                    .expect("edit");
                let now = after.text();
                assert_eq!(
                    after.materialize_ast(),
                    baseline_parse(&now),
                    "{source:?} with {text:?} at {at}"
                );
                let fresh = Session::open(&now, DialectProfile::core()).expect("open");
                checks::check_same(&now, &after, &fresh.snapshot());
                diffs::check_diff(&now, &before, &after, &diff);
            }
            if at < source.len() {
                let mut session = Session::open(&source, DialectProfile::core()).expect("open");
                let before = session.snapshot();
                let (after, diff) = session
                    .submit_edits(before.revision(), &[Edit::delete(at, at + 1)])
                    .expect("edit");
                let now = after.text();
                assert_eq!(
                    after.materialize_ast(),
                    baseline_parse(&now),
                    "{source:?} less the byte at {at}"
                );
                let fresh = Session::open(&now, DialectProfile::core()).expect("open");
                checks::check_same(&now, &after, &fresh.snapshot());
                diffs::check_diff(&now, &before, &after, &diff);
            }
        }
    }
}

/// The line of a heading is cut as a line of a paragraph is: the pieces
/// after its opening sequence go on with its text, and the last of them
/// has what closes it. An edit in the line reads the pieces around it,
/// and the heading reads as it does whole.
#[test]
fn a_line_of_a_heading_is_cut_in_its_line() {
    let cases: Vec<Marked<'_>> = [
        format!("## {}\n\npara\n", words(60)),
        format!("## {}##\n", words(60)),
        format!("## a *{}* b {{#id .c}}\n", words(40)),
        format!("> ### {}\n> x\n", words(50)),
        format!("- # {}`{}` {{.a}}\n", words(50), words(30)),
        format!("# a `{} {{.b}}`\n", words(40)),
        format!("###### {} # #\n", words(40)),
        format!("# [{}](u) x\n\n# {}\n", words(40), words(40)),
        format!("para\n# {}\\\n", words(40)),
        format!("# {}{{.a}} {}\n", words(30), words(30)),
        // A heading after a line that a paragraph could go on from is
        // no line of that paragraph.
        "- A\n#\n m\n".to_string(),
        format!("- A\n# {}\n m\n", words(40)),
    ]
    .into_iter()
    .map(|source| {
        let end = source.len();
        let mid = end / 2;
        let marks = vec![0, 1, 2, 3, mid, end - 2, end - 1];
        let edits = vec![
            (mid, mid, "x"),
            (mid, mid, "\n"),
            (mid, mid, " # "),
            (mid, mid, "`"),
            (end - 1, end - 1, " #"),
            (end - 1, end - 1, " {.z}"),
            (0, 0, "#"),
            (0, 0, "\\"),
        ];
        (source, marks, edits)
    })
    .collect();
    check_marks(&cases);

    let source = format!("para\n\n### {}end ###\n\nmore\n", "word ".repeat(80_000));
    let mut session = Session::open(&source, DialectProfile::core()).expect("open");
    let mut before = session.snapshot();
    assert!(before.piece_count() >= source.len() / 2_048);
    assert_eq!(before.materialize_ast(), baseline_parse(&source));
    checks::check_nodes(&source, &before);
    checks::check_tokens(&source, &before);
    let edits = [
        Edit::insert(200_002, "abc"),
        Edit::insert(200_002, "*"),
        Edit::insert(300_000, "*"),
        Edit::insert(20_000, " new word"),
        Edit::delete(70_001, 70_009),
        Edit::insert(source.len() - 12, "x"),
        Edit::insert(12, "x"),
    ];
    for (step, edit) in edits.into_iter().enumerate() {
        let (after, diff) = session
            .submit_edits(before.revision(), &[edit])
            .expect("edit the line");
        let now = after.text();
        assert_eq!(after.materialize_ast(), baseline_parse(&now), "step {step}");
        let fresh = Session::open(&now, DialectProfile::core()).expect("open");
        checks::check_same(&now, &after, &fresh.snapshot());
        diffs::check_diff(&now, &before, &after, &diff);
        let counters = after.counters();
        assert_eq!(counters.full_fallbacks, 0);
        assert!(
            counters.scanned_bytes <= 4 * 2_048,
            "step {step} scanned {}",
            counters.scanned_bytes
        );
        before = after;
    }
}

/// The title of a callout is cut as a line of a paragraph is: the pieces
/// after the first, which has the header, go on with the title, and the
/// last of them has the attributes that end the line. An edit in the
/// line reads the pieces around it, and the callout reads as it does
/// whole.
#[test]
fn a_title_of_a_callout_is_cut_in_its_line() {
    let cases: Vec<Marked<'_>> = [
        format!("> [!note] {}\n> body\n\npara\n", words(60)),
        format!("> [!tip]- a *{}* b {{#id .c}}\n> x\n", words(40)),
        format!("> [!note] {}\n", words(50)),
        format!("- > [!warn]+ {}`{}` {{.a}}\n  > y\n", words(50), words(30)),
        format!("> [!note] a `{} {{.b}}`\nlax\n", words(40)),
        format!("> > [!x] [{}](u) x\n> > in\n> out\n", words(40)),
        format!("para\n> [!note] {}\\\n", words(40)),
        format!("> [!note] {}{{.a}} {}\n> body\n", words(30), words(30)),
        format!(
            "> [!note] {} {{#a}}\n\n> [!note] {}\n",
            words(40),
            words(40)
        ),
        // No piece ends in what could be the attributes of the line.
        "> [!note] \0Read **this** {#n .c k=1}\n> body\n".to_string(),
        format!("> [!note] {} {{#n .c k=1 .d .e .f}}\nlax\n", words(20)),
    ]
    .into_iter()
    .map(|source| {
        let end = source.len();
        let mid = end / 2;
        let marks = vec![0, 1, 2, 3, 8, mid, end - 2, end - 1];
        let edits = vec![
            (mid, mid, "x"),
            (mid, mid, "\n"),
            (mid, mid, "\n> "),
            (mid, mid, "`"),
            (mid, mid, " {.z}"),
            (3, 3, "x"),
            (0, 0, "\\"),
        ];
        (source, marks, edits)
    })
    .collect();
    check_marks(&cases);

    let source = format!(
        "para\n\n> [!note] {}end {{#id}}\n> body\n\nmore\n",
        "word ".repeat(80_000)
    );
    let mut session = Session::open(&source, DialectProfile::core()).expect("open");
    let mut before = session.snapshot();
    assert!(before.piece_count() >= source.len() / 2_048);
    assert_eq!(before.materialize_ast(), baseline_parse(&source));
    checks::check_nodes(&source, &before);
    checks::check_tokens(&source, &before);
    let edits = [
        Edit::insert(200_002, "abc"),
        Edit::insert(200_002, "*"),
        Edit::insert(300_000, "*"),
        Edit::insert(20_000, " new word"),
        Edit::delete(70_001, 70_009),
        Edit::insert(source.len() - 30, "x"),
        Edit::insert(20, "x"),
    ];
    for (step, edit) in edits.into_iter().enumerate() {
        let (after, diff) = session
            .submit_edits(before.revision(), &[edit])
            .expect("edit the line");
        let now = after.text();
        assert_eq!(after.materialize_ast(), baseline_parse(&now), "step {step}");
        let fresh = Session::open(&now, DialectProfile::core()).expect("open");
        checks::check_same(&now, &after, &fresh.snapshot());
        diffs::check_diff(&now, &before, &after, &diff);
        let counters = after.counters();
        assert_eq!(counters.full_fallbacks, 0);
        assert!(
            counters.scanned_bytes <= 4 * 2_048,
            "step {step} scanned {}",
            counters.scanned_bytes
        );
        before = after;
    }
}

/// A cell of a row is cut in its text where it is more than a piece of a
/// line: the pieces go on with its text, as those of a line of a
/// paragraph do, and the piece that the cell ends in ends after its pipe.
/// An edit in the cell reads the pieces around it, and the table reads as
/// it does whole.
#[test]
fn a_cell_is_cut_in_its_text() {
    let cases: Vec<Marked<'_>> = [
        format!("| a | b |\n| - | - |\n| {}| c |\n", words(40)),
        format!("a | b\n- | -\n{}| c\n", words(40)),
        format!("| {}| b |\n| - | - |\n| c | d |\n", words(40)),
        format!(
            "| a | b |\n| - | - |\n| x *{}* y | `{}` |\n",
            words(30),
            words(20)
        ),
        format!("| a |\n| - |\n| b | {}|\n", words(40)),
        format!("| a | b |\n| - | - |\n| c | {}\n", words(40)),
        format!("> | a | b |\n> | - | - |\n> | {}| c |\n\npara\n", words(40)),
        format!("| a |\n| - |\n| {}\\| {}|\n", words(20), words(20)),
        format!(
            "| a | b |\n| - | - |\n| {}| {}|\n| d | e |\n",
            words(40),
            words(40)
        ),
        format!(
            "| a | b |\n| - | - |\n|      {}|[{}](u) |\n",
            words(30),
            words(30)
        ),
    ]
    .into_iter()
    .map(|source| {
        let end = source.len();
        let mid = end * 2 / 3;
        let row = source.find("w0").expect("the cell");
        let marks = vec![0, row - 1, row, mid, end - 3, end - 2];
        let edits = vec![
            (mid, mid, "x"),
            (mid, mid, " | "),
            (mid, mid, "\n"),
            (mid, mid, "`"),
            (end - 1, end - 1, " |"),
            (row, row, "*"),
            (0, 0, "\\"),
        ];
        (source, marks, edits)
    })
    .collect();
    check_marks(&cases);

    let source = format!(
        "| a | b | c |\n| - | - | - |\n| one | {}end | two |\n| x | y | z |\n",
        "word ".repeat(80_000)
    );
    let mut session = Session::open(&source, DialectProfile::core()).expect("open");
    let mut before = session.snapshot();
    assert!(before.piece_count() >= source.len() / 2_048);
    assert_eq!(before.materialize_ast(), baseline_parse(&source));
    checks::check_nodes(&source, &before);
    checks::check_tokens(&source, &before);
    let edits = [
        Edit::insert(200_002, "abc"),
        Edit::insert(200_002, "*"),
        Edit::insert(300_000, "*"),
        Edit::insert(20_000, " new word"),
        Edit::delete(70_001, 70_009),
        Edit::insert(source.len() - 30, "x"),
        Edit::insert(40, "x"),
    ];
    for (step, edit) in edits.into_iter().enumerate() {
        let (after, diff) = session
            .submit_edits(before.revision(), &[edit])
            .expect("edit the cell");
        let now = after.text();
        assert_eq!(after.materialize_ast(), baseline_parse(&now), "step {step}");
        let fresh = Session::open(&now, DialectProfile::core()).expect("open");
        checks::check_same(&now, &after, &fresh.snapshot());
        diffs::check_diff(&now, &before, &after, &diff);
        let counters = after.counters();
        assert_eq!(counters.full_fallbacks, 0);
        assert!(
            counters.scanned_bytes <= 4 * 2_048,
            "step {step} scanned {}",
            counters.scanned_bytes
        );
        before = after;
    }
}

/// Whether a `[` pairs with a `]` before a suffix that the end of the
/// text stops is a fact of the brackets of no construct, not of the
/// tokens or nodes of the tile: closing `[ ...` with `](` at the end of
/// the text reads the line before as it read, and the diff does not list
/// it.
#[test]
fn a_pair_before_a_suffix_cut_at_the_end_lists_no_line_before_it() {
    let source = format!("[ {}\na", "word ".repeat(250));
    for short in [false, true] {
        let mut session = open(&source, DialectProfile::core(), short);
        let before = session.snapshot();
        let (after, diff) = session
            .submit_edits(before.revision(), &[Edit::insert(source.len(), "](")])
            .expect("edit");
        let text = format!("{source}](");
        diffs::check_diff(&text, &before, &after, &diff);
        assert!(after.unresolved_in(0).is_empty());
        let first = after.tile_owner_at(0);
        let edited = after
            .tile_at_byte(source.len())
            .and_then(|tile| after.tile_owner_at(tile));
        if first != edited {
            assert!(
                diff.tiles.iter().all(|tile| Some(tile.owner) != first),
                "{diff:?}"
            );
        }
    }
}

/// A row holds cells, a column each, in every part of it: a cell that a
/// part has a share of is a node of the row there, with the inline nodes
/// of that share, and the table shows the columns of those cells alone.
/// So it is with one column, with three, with a cell past the columns of
/// the head, and with a head row that is cut.
#[test]
fn a_part_of_a_row_holds_its_cells_as_nodes() {
    let words = "word ".repeat(300);
    let cases = [
        (format!("| a |\n| - |\n| `x` *y* **{words}** |\n"), 1),
        (
            format!("| a | b | c |\n| :- | :-: | -: |\n| `x` *y* **{words}** | 2 | 3 |\n"),
            1,
        ),
        (
            format!("| a |\n| - |\n| ok | {} |\n", "excess ".repeat(300)),
            0,
        ),
        (
            format!("| `x` *y* **{words}** | b |\n| - | - |\n| c | d |\n"),
            1,
        ),
    ];
    for (source, cells) in cases {
        for short in [false, true] {
            let snapshot = open(&source, DialectProfile::core(), short).snapshot();
            assert_eq!(snapshot.materialize_ast(), baseline_parse(&source));
            checks::check_nodes(&source, &snapshot);
            checks::check_tokens(&source, &snapshot);
            let at = source
                .find("`x`")
                .or_else(|| source.find("excess"))
                .expect("a cell")
                + 1;
            let tile = snapshot.tile_at_byte(at).expect("the tile");
            let part = snapshot
                .tile_nodes_in(tile, Bounds::new(at, at))
                .expect("a part");
            assert!(
                matches!(
                    part.path.last().map(|head| &head.shell.kind),
                    Some(Kind::TableRow { .. })
                ),
                "{source:?}: {part:?}"
            );
            assert_eq!(part.nodes.len(), cells, "{source:?}: {part:?}");
            if cells == 1 {
                assert!(matches!(part.nodes[0].kind, Kind::TableCell { .. }));
                let shown = format!("{:?}", part.nodes[0]);
                assert!(shown.contains("Emphasis"), "{source:?}: {shown}");
                let Some(Kind::Table { columns, .. }) =
                    part.path.first().map(|head| &head.shell.kind)
                else {
                    panic!("{source:?}: {part:?}");
                };
                assert!(columns.is_empty(), "{source:?}: {part:?}");
                let (_, part_cols) = snapshot
                    .part_table_columns(tile, Bounds::new(at, at))
                    .expect("part_table_columns");
                assert_eq!(part_cols.len(), 1, "{source:?}: {part_cols:?}");
            }
        }
    }
}

/// A cell of a row cut in its text holds its inline nodes whole in each
/// part, as a line of a paragraph does: a link, an emphasis and a
/// citation that span pieces of the cell read in every part as they do in
/// the whole tile, and an edit of the destination in a later piece tells
/// the piece that the link opens in.
#[test]
fn a_construct_that_spans_pieces_of_a_cell_reads_whole_in_each_part() {
    let source = format!(
        "| a | b |\n| - | - |\n| [{}](https://example.com/1) *{}* @smith [p. 1 {}] |\n",
        "word ".repeat(250),
        "word ".repeat(250),
        "word ".repeat(250),
    );
    let session = open(&source, DialectProfile::core(), false);
    let snapshot = session.snapshot();
    assert!(snapshot.piece_count() > 3, "{}", snapshot.piece_count());
    assert_eq!(snapshot.materialize_ast(), baseline_parse(&source));
    checks::check_nodes(&source, &snapshot);
    checks::check_tokens(&source, &snapshot);
    let url = source.find("https://").expect("the url");
    let open = source.find("[word").expect("the link");
    let tile = snapshot.tile_at_byte(url).expect("the tile");
    let part = snapshot
        .tile_nodes_in(tile, Bounds::new(url, url))
        .expect("a part");
    let mut left: Vec<&Node> = part.nodes.iter().collect();
    left.extend(part.path.iter().map(|head| &head.shell));
    let mut found = false;
    while let Some(node) = left.pop() {
        if let Kind::Link { .. } = &node.kind {
            assert!(format!("{node:?}").contains("example.com/1"), "{node:?}");
            found = true;
        }
        left.extend(node.owned());
    }
    assert!(found, "{part:?}");
    let mut session = session;
    let (_, diff) = session
        .submit_edits(
            session.revision(),
            &[Edit::replace(url + 8, url + 15, "example.org")],
        )
        .expect("edit");
    let touched = diff
        .tiles
        .iter()
        .find_map(|tile| touched_hull(&tile.touched_parts))
        .expect("touched");
    assert!(touched.start <= open && touched.end > url, "{diff:?}");
    let steps = [
        FuzzStep::Lone(Edit::replace(url + 8, url + 15, "example.org")),
        FuzzStep::Lone(Edit::insert(open + 1, "*")),
        FuzzStep::Lone(Edit::insert(source.len() - 4, "\n")),
    ];
    for short in [false, true] {
        check_trace(&source, &steps, short).unwrap_or_else(|(_, what)| panic!("{what}"));
    }
}

/// What a line asks of the text far after where it starts, the text is
/// asked again after an edit there, and the piece that asked is read
/// again where the text tells otherwise: a head row of a table asks the
/// row of delimiters after it, a row asks its line for a cell, and each
/// line asks the lines after it for the marker of a definition. An edit
/// that leaves what was told as it is reads the pieces it is in, and no
/// piece before them.
#[test]
fn what_a_line_asked_is_asked_anew() {
    let cells = 3_000;
    let row = |mark: &str| -> String {
        let mut line: String = (0..cells)
            .map(|at| match mark {
                "-" => "| - ".to_string(),
                _ => format!("| {mark}{at:05} "),
            })
            .collect();
        line.push_str("|\n");
        line
    };
    let (head, rule, rest) = (row("h"), row("-"), row("c"));
    let source = format!("{head}{rule}{rest}\nafter\n");
    let far = |text: &str, cell: usize| {
        let at = text.find(&format!("{cell:05}")).expect("the cell");
        at + 5
    };
    // Each edit, and whether what was told stays as it was.
    let edits = [
        (Edit::insert(far(&head, 2_500), "x"), true),
        (Edit::insert(head.len() + rule.len() / 2 + 3, "-"), true),
        (
            Edit::insert(head.len() + rule.len() + far(&rest, 2_000), "x"),
            true,
        ),
        (Edit::insert(far(&head, 2_900), " | new"), false),
        (Edit::insert(far(&head, 2_800), " | more"), false),
        (Edit::insert(head.len() + 20, " | - | -"), false),
        (Edit::insert(source.len() + 20, "\n: body\n"), false),
    ];
    let mut session = Session::open(&source, DialectProfile::core()).expect("open");
    let mut before = session.snapshot();
    assert_eq!(before.materialize_ast(), baseline_parse(&source));
    for (step, (edit, kept)) in edits.into_iter().enumerate() {
        let (after, diff) = session
            .submit_edits(before.revision(), &[edit])
            .expect("edit the table");
        let now = after.text();
        assert_eq!(after.materialize_ast(), baseline_parse(&now), "step {step}");
        let fresh = Session::open(&now, DialectProfile::core()).expect("open");
        checks::check_same(&now, &after, &fresh.snapshot());
        diffs::check_diff(&now, &before, &after, &diff);
        let counters = after.counters();
        assert_eq!(counters.full_fallbacks, 0);
        if kept {
            assert!(
                counters.scanned_bytes <= 2_048,
                "step {step} scanned {}",
                counters.scanned_bytes
            );
        }
        before = after;
    }
}

/// HTML that starts as a comment and that no end closes has the tokens
/// that it has however its line is cut: an edit in the line keeps cuts
/// that a first read of it does not make.
#[test]
fn html_that_no_end_closes_has_the_same_tokens_however_cut() {
    let init = "<!--abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcdefghijkl";
    for at in [5, 45, 70] {
        let steps = [FuzzStep::Lone(Edit::replace(at, at, "]"))];
        if let Err((at, detail)) = check_trace(init, &steps, true) {
            panic!("step {at}: {detail}");
        }
    }
}

/// A bracket that the lines of a paragraph in a container leave open
/// holds the lines between: a key in them is of the bracket.
#[test]
fn a_bracket_in_a_container_holds_the_lines_between() {
    for init in [
        ">1 [T\nbo\n@k\nx]\n",
        ">1 [T\n>D\n>bo\n>@k\n>x]\n",
        "- 1 [T\n  bo\n  @k\n  x]\n",
        "> - 1 [T\nD\nbo\n@k\nx] *a\nb* [c\nd\n@e]\n",
    ] {
        for short in [false, true] {
            let steps = [FuzzStep::Lone(Edit::replace(0, 0, ""))];
            if let Err((at, detail)) = check_trace(init, &steps, short) {
                panic!("step {at} of {init:?}: {detail}");
            }
        }
    }
}

/// Raw text that a line opens holds the lines up to its end as they were
/// read: the tiles that they were are listed as no more, with no piece
/// of them read again.
#[test]
fn lines_that_raw_text_takes_in_are_listed_as_no_more() {
    let word = "abcdefhiklmnopqrstuvwxzABCDEFHIKLMNOPQRSTUVWXZ0123456789";
    let wide = format!("a |{word}| b || d> ```\n\\|<!--| f |- id#\n|| d \\| e | f |-->");
    for (init, at) in [("a\n\nb c d\ne <!-- f\nh -->\n", 5), (wide.as_str(), 21)] {
        let steps = [
            FuzzStep::Lone(Edit::replace(at, at, "<!--")),
            FuzzStep::Lone(Edit::replace(at, at + 4, "")),
        ];
        for short in [false, true] {
            if let Err((at, detail)) = check_trace(init, &steps, short) {
                panic!("step {at} of {init:?}: {detail}");
            }
        }
    }
}

/// A line that a leaf keeps as written shows the same whatever leaf
/// that is: where another leaf holds it, and it is cut otherwise, its
/// containers are others and it reads as it did.
#[test]
fn a_line_kept_as_written_reads_the_same_in_another_leaf() {
    for short in [false, true] {
        let init = "a\n\n:: %| c1 |- #id#\n ```\n ```rust\n\\\\[x\\\\]\\[x\\\\] - | - |\n| v1 | v2 |[id]\n[ma\n";
        let steps = vec![
            FuzzStep::Lone(Edit::replace(3, 7, "<![CDATA[")),
            FuzzStep::Lone(Edit::replace(3, 12, ":: %")),
        ];
        if let Err((at, detail)) = check_trace(init, &steps, short) {
            panic!("step {at}: {detail}");
        }
    }
}

/// Lines that are read as one are one tile, which ends where it is cut
/// when read so: past the lines where their block goes on, as a row of a
/// table does to the blank line after it. The tiles after it are read
/// from there, and from where the lines end when they are tiles again.
#[test]
fn a_tile_of_lines_read_as_one_ends_where_it_is_cut() {
    let cases: &[Trace] = &[
        (
            "| a | b |\n| - | - |\nxxxxxxxxxxxxxxxx[[Wi1. Alias]]e\n\nab\n",
            &[
                (36, 38, ""),
                (36, 36, "[["),
                (53, 53, "c\n"),
                (48, 50, ""),
                (48, 48, "]]"),
                (52, 53, ""),
            ],
        ),
        (
            "| a | b |\n| - | - |\nxxxxxxxxxxxxxxxx[[Wi1. Alias]]e\n\n- ab\n  c\n",
            &[(36, 38, ""), (36, 36, "[["), (52, 53, ""), (52, 52, "\n")],
        ),
    ];
    check_traces(cases);
}

/// A line opens a leaf that a later line closes where the text has such
/// a line in the containers of the first: the text is asked, and the
/// line reads again where a line that is written tells otherwise, in no
/// container and in one, near the line and far from it.
#[test]
fn a_line_that_a_later_line_closes_reads_as_the_text_tells() {
    let cases: &[Trace] = &[
        // A tab before the fence is as wide as code is: no closing line.
        (
            "%%\na\n\t%%\nb\n",
            &[(5, 6, ""), (5, 5, "  \t"), (5, 8, " ")],
        ),
        ("%%\na\n  \t%%\nb\n", &[(7, 8, "")]),
        // The closing line is none, and is one again; a line between is
        // in no container, is in one again, and closes.
        (
            "> %%\n> a\n> b\n> %%\n\nc\n",
            &[
                (17, 17, "x"),
                (17, 18, ""),
                (9, 11, ""),
                (9, 9, "> "),
                (11, 12, "%%"),
                (11, 13, "\t%%"),
            ],
        ),
        // The text ends with no closing line, and then with one.
        ("> %%\n> a\n> b", &[(12, 12, "\n> %%"), (13, 15, "")]),
        ("%%\na\nb\n", &[(7, 7, "%%\n"), (7, 8, "")]),
        ("---\na: b\nc\n", &[(11, 11, "---\n"), (11, 12, "")]),
        // In an item, and in a block quote of one.
        (
            "- %%\n  a\n  %%\n- b\n",
            &[(9, 11, ""), (9, 9, "  "), (5, 7, ""), (5, 5, "   ")],
        ),
        (
            "- > %%\n  > a\n  > %%\n  b\n",
            &[(13, 15, ""), (13, 13, "> "), (9, 10, ""), (9, 9, ">")],
        ),
    ];
    check_traces(cases);
    // Far from the line: more lines than a tile reads.
    for (head, line, tail) in [
        ("%%\n", "word\n", "%%\n\nafter\n"),
        ("> %%\n", "> word\n", "> %%\n\nafter\n"),
        ("- %%\n", "  word\n", "  %%\n\nafter\n"),
    ] {
        let source = format!("{head}{}{tail}", line.repeat(600));
        let mid = head.len() + 300 * line.len();
        let end = head.len() + 600 * line.len();
        let fence = end + tail.find("%%").expect("expected a fence");
        let edits = [
            // A line between is another, and one more.
            (mid + line.len() - 2, mid + line.len() - 1, "x"),
            (mid, mid, line),
            // The closing line is none, and is one again.
            (fence + 2, fence + 2, "x"),
            (fence + 2, fence + 3, ""),
            // A line between closes, and does not.
            (
                mid,
                mid,
                &tail[..tail.find('\n').expect("expected a line") + 1],
            ),
            (mid, mid + 1, "x"),
            // A line between is in no container.
            (mid, mid + line.len(), "x\n"),
        ];
        check_traces(&[(&source, &edits)]);
    }
}

#[test]
fn raw_text_holds_a_line_end_as_one_however_it_is_written() {
    // The formula holds the line between its ends as it is written, and
    // reads each line end as one: another line end is other text, and no
    // other node.
    for short in [false, true] {
        let init = "a$$\na=b\n$$x|:-|-:|:-:|----\n";
        let steps = vec![FuzzStep::Lone(Edit::replace(7, 8, "\r"))];
        if let Err((at, detail)) = check_trace(init, &steps, short) {
            panic!("step {at}: {detail}");
        }
    }
}

/// What a line ending that an edit writes leaves of its line is a line
/// of its own, which closes what the line before it opens when it is
/// such a line: at the top and in a container.
#[test]
fn a_line_that_an_edit_leaves_closes_what_is_open() {
    let cases: &[Trace] = &[
        ("---\nword **---\nafter\n", &[(11, 11, "```\n\n")]),
        ("%%\nword %%\nafter\n", &[(8, 8, "\n")]),
        ("> %%\n> word %%\nafter\n", &[(12, 12, "\n> ")]),
        ("---\nword\n---\nafter\n", &[(9, 9, "x\n"), (9, 10, "")]),
    ];
    check_traces(cases);
}

/// Where a line is cut in a word is told by the word as far as it is
/// read: a change there that leaves the line whole, or cuts it, is read
/// with the tile before it, which ends by where the line is cut.
#[test]
fn a_word_that_a_line_is_cut_in_is_read_as_far_as_it_tells() {
    let word = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcdefghijkl";
    for (source, at, (start, end, text)) in [
        ("> `[\r<!--)<!-- `~", 16, (69, 71, "[t](u \"")),
        ("> a\n<!-- ~", 9, (62, 63, "\"")),
    ] {
        for short in [false, true] {
            let steps = [
                FuzzStep::SwitchProfile(2),
                FuzzStep::Lone(Edit::replace(at, at, word)),
                FuzzStep::Lone(Edit::replace(start, end, text)),
            ];
            check_trace(source, &steps, short)
                .unwrap_or_else(|(step, what)| panic!("{source:?} step {step}: {what}"));
        }
    }
}

/// HTML that a line closes ends with that line, wherever the line is cut
/// after what closes it: right after it too.
#[test]
fn html_is_shut_where_its_line_is_cut_after_what_closes_it() {
    let rest = "f0123456789abcdef0123456789abcdef0123456789a";
    for (open_line, close) in [
        ("<![CDATA[", "]]>"),
        ("<!-- x", "-->"),
        ("<?x", "?>"),
        ("<!x", ">"),
        ("<script>", "</script>"),
    ] {
        for lead in 0..8 {
            let text = format!(
                "{open_line}\nr\n{}{close}{rest}\nDef\n\nafter\n",
                "a".repeat(lead)
            );
            for short in [true, false] {
                let snap = open(&text, DialectProfile::core(), short).snapshot();
                assert_eq!(
                    dump(&snap.materialize_ast(), &text),
                    dump(&baseline_parse(&text), &text),
                    "{text:?} (short rows: {short})"
                );
            }
        }
    }
}

/// The tiles of a container whose fields change are listed tile by tile
/// as the tree counts them: lines that a node of the text ties are one
/// tile there, of the owner of the first.
#[test]
fn lines_that_a_node_ties_are_listed_as_one_tile_of_a_container() {
    let init = "[a w0 w919 w838 w757 w676 w595 w514 w433 w352 w271 w190 w109 w28 w947 w866 w785 w704 w623 w542 w461 w380 w299 w218 w137 w56 w975 w894 w813 w732 w651 w570 w489 w408 w327 w246 w165 w84 w3 w922 w841 w760 w679 w598 w517 w436 w355 w274 w193 w112 w31 w950 w869 w788";
    let steps = vec![FuzzStep::Lone(Edit::replace(0,105,"@-->==^```\n][id]b; :::```\n box](u)$::: box\ninner\n:::\n+1```rust\n:\n[]```rust\n[^---\nid] note text\n\nd]")),
FuzzStep::Lone(Edit::replace(14,19,"\\\\(")),
FuzzStep::Dual(Edit::replace(3,6,"!["),Edit::replace(96,96,"[id]")),
FuzzStep::Dual(Edit::replace(32,35,"> "),Edit::replace(51,54,"|:-|-:|:-:|-|-|\n")),
FuzzStep::Dual(Edit::replace(45,48,"😀😀😀"),Edit::replace(99,102,"| c1 | c2 |\n| - | - |\n| v1 | v2 |\n")),
FuzzStep::Dual(Edit::replace(53,59,"![[embed.png]]"),Edit::replace(89,92,"{.cls # anchor}")),
FuzzStep::Lone(Edit::replace(114,116,"---\n"))];
    if let Err((at, detail)) = check_trace(init, &steps, false) {
        panic!("step {at}: {detail}");
    }
}

/// A link in a cell that its table has no column for is in no node: a
/// definition of it that comes or goes lists the row for what its tokens
/// are, and for no reference.
#[test]
fn a_link_in_a_cell_of_no_column_tells_of_no_reference() {
    let cases: &[Trace] = &[
        (
            "| a |\n|-|\n| 1 | [id] |\n\nafter\n",
            &[(24, 24, "\n[id]: /url\n"), (25, 37, "")],
        ),
        (
            "| a |\n|-|\n| [id] | [id] |\n\nafter\n",
            &[(27, 27, "\n[id]: /url\n"), (28, 40, "")],
        ),
    ];
    check_traces(cases);
}

/// Raw text that a later line closes forms, whatever waits after what
/// closes it: attributes that the end of the text stops are none of it.
#[test]
fn raw_text_forms_with_attributes_that_wait_after_it() {
    for text in [
        "x `r\ne`{\n",
        "x `r\ne`{.c\nmore\n",
        "x `r\ne`{.c\nmore}\n",
        "x ```rust\nex.```{.cls Term\n\nafter\n",
        "x $r\ne${\n",
        "x %%r\ne%%{\n",
    ] {
        for short in [true, false] {
            let snap = open(text, DialectProfile::core(), short).snapshot();
            assert_eq!(
                dump(&snap.materialize_ast(), text),
                dump(&baseline_parse(text), text),
                "{text:?} (short rows: {short})"
            );
        }
    }
}

/// What waits after raw text closed, at the end of the text, keeps what
/// was asked of the raw text as it is: the text is read once more and
/// no more, where it is told again and again that the raw text is none.
#[test]
fn raw_text_that_is_asked_of_is_settled_once() {
    let init = "";
    let steps = vec![FuzzStep::Lone(Edit::replace(0,0,"===")),
FuzzStep::Lone(Edit::replace(2,3,"- ")),
FuzzStep::Lone(Edit::replace(1,3," @b; ")),
FuzzStep::Lone(Edit::replace(6,6,"^[")),
FuzzStep::Lone(Edit::replace(4,4,"🦀")),
FuzzStep::Lone(Edit::replace(2,2,"👨\u{200d}👩\u{200d}👧\u{200d}👦")),
FuzzStep::Lone(Edit::replace(1,16,"|:-|-:|:-:|-|-|\n")),
FuzzStep::Dual(Edit::replace(1,4,"\\\""),Edit::replace(30,30,"@ex.am")),
FuzzStep::Lone(Edit::replace(16,27,"@ex.am")),
FuzzStep::Lone(Edit::replace(36,36,":::box\ninner\n:::\n")),
FuzzStep::Dual(Edit::replace(13,16,"1,2,3,\"k\":4,"),Edit::replace(43,43,":::box\ninner\n:::\n")),
FuzzStep::Dual(Edit::replace(11,14,"\n"),Edit::replace(59,62,"| a | b || d \\| e | f |\n")),
FuzzStep::Lone(Edit::replace(70,73,"\n\n[^fn]: note text\n\n")),
FuzzStep::Dual(Edit::replace(53,56,"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcdefghijkl"),Edit::replace(100,103,"<![CDATA[")),
FuzzStep::Lone(Edit::replace(19,19,"http://")),
FuzzStep::Lone(Edit::replace(0,147,"\\- \\a?>0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef01234567|A-->liah$$tp:| c1 \"  c2 |\n1.  - |\n| v1 $$\na=b\n$$\n| v2 |\n [s~~]][x] ")),
FuzzStep::Lone(Edit::replace(51,56,"👨\u{200d}👩\u{200d}👧\u{200d}👦")),
FuzzStep::Lone(Edit::replace(123,126,"$$\na=b\n$$\n")),
FuzzStep::Lone(Edit::replace(14,17,"\n\n[^fn]: note text\n\n")),
FuzzStep::Lone(Edit::replace(115,115,"$x+1$"))];
    for short in [false, true] {
        check_trace(init, &steps, short)
            .unwrap_or_else(|(step, what)| panic!("step {step}: {what}"));
    }
}

/// Lines that raw text holds no more are text again, as they were read when
/// they were text last. A line of them with a `]` that a start before it
/// turned then is told anew: the start may be in what the raw text holds
/// still.
#[test]
fn lines_that_raw_text_holds_no_more_are_told_of_no_start_in_it() {
    let init = "word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word ";
    let steps = vec![
        FuzzStep::Lone(Edit::replace(258, 258, "```\n")),
        FuzzStep::Lone(Edit::replace(97, 100, "[")),
        FuzzStep::Lone(Edit::replace(469, 472, "$$\na=b\n$$\n")),
        FuzzStep::Lone(Edit::replace(172, 172, "](u)")),
        FuzzStep::Lone(Edit::replace(62, 62, "```rust\n")),
        FuzzStep::Dual(
            Edit::replace(165, 168, "```\n\n"),
            Edit::replace(1395, 1398, "<![CDATA["),
        ),
    ];
    check_trace(init, &steps, true).unwrap_or_else(|(step, what)| panic!("step {step}: {what}"));
}

/// How much lines a tile that reads on comes to hold is told by the
/// lines, wherever each of them is cut: a piece reads on in its line, and
/// a tile of whole lines with as much lines as it holds.
#[test]
fn a_tile_that_reads_on_holds_the_lines_that_its_lines_tell() {
    let init = "> - > 1. Deep container\n\n```ts\nconst x = 1;\n```\n";
    let steps = vec![FuzzStep::Lone(Edit::replace(15,18,"#id#\n")),
FuzzStep::Dual(Edit::replace(17,17,"@k ["),Edit::replace(28,31,"**")),
FuzzStep::Lone(Edit::replace(2,5,"![[embed.png]]")),
FuzzStep::Lone(Edit::replace(1,2,"## Head {#id}\n")),
FuzzStep::Lone(Edit::replace(54,57,"1,2,3,\"k\":4,")),
FuzzStep::Lone(Edit::replace(54,58,"## Head {#id}\n")),
FuzzStep::Lone(Edit::replace(86,89,"#id#\n")),
FuzzStep::Lone(Edit::replace(40,45,"![[embed.png]]")),
FuzzStep::Lone(Edit::replace(0,107,">## Head {#id}\n!%%[embed.png]] 1. Deep c#i@k [d\n\nainer\n## Head[id}\n3,\"k\":4,*s\nc---\n x #id#\n;\n``$$\n")),
FuzzStep::Lone(Edit::replace(41,42,"](u)")),
FuzzStep::Lone(Edit::replace(46,49,"$$\na=b\n$$\n")),
FuzzStep::Lone(Edit::replace(1,6,"|:-|-:|:-:|-|-|\n")),
FuzzStep::Lone(Edit::replace(65,70,"| a | b || d \\| e | f |\n")),
FuzzStep::Lone(Edit::replace(102,103,"@ex.am")),
FuzzStep::Dual(Edit::replace(64,65,"|:-|-:|:-:|-|-|\n"),Edit::replace(97,100,"- ")),
FuzzStep::Lone(Edit::replace(129,134,"-->")),
FuzzStep::Dual(Edit::replace(46,49,"🦀"),Edit::replace(85,88,"|20x30]")),
FuzzStep::Lone(Edit::replace(24,27,"\n")),
FuzzStep::Dual(Edit::replace(35,38,"## Head {#id}\n"),Edit::replace(122,125,"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef01234567")),
FuzzStep::Lone(Edit::replace(2,6,"> ")),
FuzzStep::Dual(Edit::replace(36,39,"[t](u \""),Edit::replace(203,206,"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef01234567")),
FuzzStep::Lone(Edit::replace(53,61,"---\n")),
FuzzStep::Lone(Edit::replace(255,258,"|:-|-:|:-:|-|-|\n")),
FuzzStep::Lone(Edit::replace(316,317,"]]>"))];
    check_trace(init, &steps, true).unwrap_or_else(|(step, what)| panic!("step {step}: {what}"));
}

/// The second `%` of a line in containers is written, and removed: whether
/// a line after it closes a comment block is told by the tiles that were
/// read before, of the lines that go on in the containers, and by the
/// lines that end as a fence does. A lax line, a line that no container
/// of the first goes on in, and the closing fence of a directive each end
/// the lines that a fence is looked for in; a fence in more containers is
/// none.
#[test]
fn a_fence_in_containers_is_looked_for_in_the_lines_that_tiles_hold() {
    let far = |head: &str, line: &str, tail: &str| {
        let mut text = String::from(head);
        for index in 0..200 {
            text.push_str(line);
            text.push_str(if index % 7 == 0 {
                " *more*\n"
            } else {
                " word\n"
            });
        }
        text.push_str(tail);
        text
    };
    let texts = [
        "> %\n> a\n> %%\n\nafter\n".to_string(),
        "> %\n> a\nlax\n> %%\n".to_string(),
        "> %\n> > %%\n> a\n>  %% \n> b\n".to_string(),
        "> %\n> a\n\n> %%\n".to_string(),
        "- %\n  a\n\n  b\n  %%\nout\n".to_string(),
        "- %\n  a\nb\n  %%\n".to_string(),
        "> - %\n>   a\n> b\n>   %%\n".to_string(),
        ":::note\n%\na\n:::\n%%\n".to_string(),
        ":::note\n%\na\n- b\n  :::\n%%\n:::\n".to_string(),
        ":::note\n%\n- b\n\n  :::\n\n%%\n:::\n".to_string(),
        "1. %\n   a\n   > b\n   c\n   %%\n".to_string(),
        far("> %\n", "> line", "> %%\n\nafter\n"),
        far("> %\n", "> line", "\n> %%\n"),
        far("> %\n", "> line", "lax\n> %%\n"),
        far("> %\n", "> > line", "> > %%\n> %%\nafter\n"),
        far("- %\n", "  line", "  %%\n"),
        far("- %\n", "  - line", "  %%\nout\n"),
        far(":::note\n%\n", "line", ":::\n%%\n"),
        far(":::note\n%\n", "- line", "  :::\n%%\n:::\n"),
        far("> %\n> a\n\n", "> line", "> %%\n"),
        far("%\n", "> line", "> %%\n"),
    ];
    for text in &texts {
        let at = text.find('%').expect("expected a mark") + 1;
        let steps = vec![
            FuzzStep::Lone(Edit::insert(at, "%")),
            FuzzStep::Lone(Edit::delete(at, at + 1)),
            FuzzStep::Lone(Edit::insert(at, "%")),
            FuzzStep::Lone(Edit::insert(0, "> ")),
            FuzzStep::Lone(Edit::delete(0, 2)),
        ];
        check_trace(text, &steps, true)
            .unwrap_or_else(|(step, what)| panic!("{text:?} step {step}: {what}"));
    }
}

/// The unresolved references of a text, as the parser itself tells them:
/// each `[text][label]` or `[label][]` (or of an image) whose brackets the
/// parser all read as `Unresolved`, and that a definition of the label,
/// put before the text, makes a link or an image of.
///
/// The definition is written from the text alone: the label as it is
/// written, with no container prefix on its lines, after a space, which
/// changes nothing of the label but that `[^` starts no footnote.
fn references_as_parsed(source: &str, profile: &DialectProfile) -> Vec<UnresolvedReference> {
    let snapshot = Session::open(source, profile.clone())
        .expect("open")
        .snapshot();
    let mut marks = vec![];
    for tile in 0..snapshot.tile_count() {
        for token in snapshot.tile_tokens(tile).expect("tokens") {
            // Brackets that the end of the text stopped after are
            // candidates too: a definition may make a link of them.
            if let Class::Delimiter(mark) = token.class {
                let at = token.bounds.start;
                let bracket = matches!(source.as_bytes()[at], b'[' | b']' | b'!' | b'^');
                if mark.state == MarkState::Unresolved
                    || (mark.state == MarkState::Unclosed && bracket)
                {
                    // The `]` of such a pair is inner to what it waits for.
                    if source.as_bytes()[at] == b']' {
                        marks.push((Bounds::new(at, at + 1), MarkRole::Close));
                    } else {
                        marks.push((token.bounds, mark.role));
                    }
                }
            }
        }
    }
    let opens: Vec<Bounds> = marks
        .iter()
        .filter(|(_, role)| *role == MarkRole::Open)
        .map(|(bounds, _)| *bounds)
        .collect();
    let closes: Vec<Bounds> = marks
        .iter()
        .filter(|(_, role)| *role == MarkRole::Close)
        .map(|(bounds, _)| *bounds)
        .collect();
    let mut out = vec![];
    for first in &opens {
        for middle in closes.iter().filter(|close| close.start >= first.end) {
            let Some(second) = opens
                .iter()
                .find(|open| open.start == middle.end && source.as_bytes()[open.start] == b'[')
            else {
                continue;
            };
            for last in closes.iter().filter(|close| close.start >= second.end) {
                let label = if second.end < last.start {
                    Bounds::new(second.end, last.start)
                } else {
                    Bounds::new(first.end, middle.start)
                };
                let whole = Bounds::new(first.start, last.end);
                // A label on lines in containers is read with no prefix.
                // The definition goes before the text: a block that the
                // text leaves open would hold it after.
                let mut written = String::new();
                for (index, line) in source[label.start..label.end]
                    .split_inclusive('\n')
                    .enumerate()
                {
                    written.push_str(if index == 0 {
                        line
                    } else {
                        line.trim_start_matches([' ', '\t', '>'])
                    });
                }
                // A `[^` that starts no footnote call is looked up as `^`
                // and the rest with no whitespace before it, where its own
                // text is the label: that is defined too.
                let mut labels = vec![written.clone()];
                if let Some(rest) = written.strip_prefix('^') {
                    if label.start == first.end {
                        labels.push(format!("^{}", rest.trim_start()));
                        // The shortest such label writes each run of
                        // whitespace in it as a line ending, which is none
                        // of its size.
                        let lines: Vec<&str> = rest
                            .split([' ', '\t', '\n', '\r'])
                            .filter(|word| !word.is_empty())
                            .collect();
                        labels.push(format!("^{}", lines.join("\n")));
                    }
                }
                let formed = labels.into_iter().find(|written| {
                    // A line ending and an indent before the label are none of its
                    // size, and keep a `^` that starts it from starting a
                    // footnote; whitespace that starts the label is none of
                    // its normal form.
                    let definition = format!(
                        "[\n {}]: https://example.com\n\n",
                        written.trim_start_matches([' ', '\t', '\n', '\r'])
                    );
                    let defined = format!("{definition}{source}");
                    let shift = definition.len();
                    let tree = Session::open(&defined, profile.clone())
                        .expect("open")
                        .snapshot()
                        .materialize_ast();
                    let mut formed = false;
                    let mut left = vec![&tree];
                    while let Some(node) = left.pop() {
                        formed |= node.span == Bounds::new(whole.start + shift, whole.end + shift)
                            && matches!(node.kind, Kind::Link { .. } | Kind::Embed { .. });
                        left.extend(node.owned());
                    }
                    formed
                });
                if let Some(written) = formed {
                    let key = normalize_label(&written);
                    out.push(UnresolvedReference { whole, label, key });
                }
            }
        }
    }
    out.sort_by_key(|found| found.whole.start);
    out.dedup();
    out
}

/// The unresolved references that `snapshot` tells, each once, in source
/// order: those of a pass that asks one tile of each run of tiles that
/// brackets span. Each tile tells those of them that have bytes in it, and
/// each byte of a tile those of the tile that meet it.
fn references_told(snapshot: &Snapshot) -> Vec<UnresolvedReference> {
    let (mut passed, mut out) = (0, vec![]);
    for tile in 0..snapshot.tile_count() {
        if tile >= passed {
            let (run, found) = snapshot.unresolved_around(tile);
            assert!(run.contains(&tile), "{run:?} holds {tile}");
            passed = run.end;
            out.extend(found);
        }
    }
    for tile in 0..snapshot.tile_count() {
        let bounds = snapshot.tile_bounds_at(tile).expect("a tile");
        let within: Vec<_> = out
            .iter()
            .filter(|found| found.whole.start < bounds.end && bounds.start < found.whole.end)
            .cloned()
            .collect();
        assert_eq!(snapshot.unresolved_in(tile), within, "told by tile {tile}");
        for at in bounds.start..bounds.end {
            let part = Bounds::new(at, at + 1);
            let meets: Vec<_> = within
                .iter()
                .filter(|found| found.whole.start <= part.end && part.start <= found.whole.end)
                .cloned()
                .collect();
            assert_eq!(
                snapshot.unresolved_at(tile, part),
                meets,
                "at {at} of tile {tile}"
            );
        }
    }
    out
}

/// A label on lines in containers is read with no prefix, as the parser
/// reads it: a definition names it so.
#[test]
fn unresolved_labels_have_no_container_prefix() {
    let snapshot = Session::open("> [a][b\n> c]\n\n> [d][\n> ]\n", DialectProfile::core())
        .expect("open")
        .snapshot();
    let labels: Vec<String> = references_told(&snapshot)
        .into_iter()
        .map(|found| found.key)
        .collect();
    assert_eq!(labels, ["b c"]);
}

#[test]
fn unresolved_references_are_those_the_parser_reads() {
    let far = words(300);
    let sources = [
        format!("[start {far} [inner](https://example.com) {far} end][undef]\n"),
        format!("[start {far} end][undef] and [two {far}][]\n"),
        "[a ^[[inner](https://example.com)]][undef]\n".to_owned(),
        "^[   ][undef]\n".to_owned(),
        "![alt [inner](https://example.com)][undef]\n".to_owned(),
        "[a\nb][undef]\n".to_owned(),
        "[a][un\ndef]\n".to_owned(),
        "[label\n][]\n".to_owned(),
        "[a][b] [c][] ![d][] ![e][f] [g] [h]\n".to_owned(),
        "[a][b][c]\n".to_owned(),
        "[x [a][b] y][c] [x ^[[a][b]] y][c]\n".to_owned(),
        "[[a]][b]\n".to_owned(),
        "[a\\]][b] [a][b\\]] [x][ ] [ ][]\n".to_owned(),
        "[a][d]\n\n[d]: /u\n".to_owned(),
        "[^x][y] [a ^[n] b][c]\n".to_owned(),
        "> [a\n> b][c]\n\n- [d][\n  e]\n".to_owned(),
        "| [a][b] | [c][] |\n| - | - |\n| [d][e] | x | [f][g] |\n".to_owned(),
        format!("| a | b |\n| - | - |\n| {far} [x][y] | z | [p][q] |\n"),
        "# [a][b]\n\n[c][d\n\ne]\n".to_owned(),
        format!("[a][{}]\n", "x".repeat(1000)),
        "[[a][ ]][a] [[b][ ]][c]\n".to_owned(),
        "[![a][b]][b] [![c][d]](/u)\n".to_owned(),
        format!("{}z\n{}", "[a][\n".repeat(6), "]\n".repeat(6)),
        "> [a][b\n> c]\n\n> [d][\n> ]\n\n> > [e\n> > f][]\n".to_owned(),
        "- [a][b\n  c]\n".to_owned(),
        "[x ^[a] [b]][b] ".repeat(5),
        "[a][\u{a0}] [b][\u{3000}] [c][ \t]\n".to_owned(),
        // An inline note on lines of its own walls off the link in it,
        // and one around a start walls off none.
        "[outer ^[\n[a][b]\n]][b]\n".to_owned(),
        "^[[outer\n[a][b]][b]]\n".to_owned(),
        format!("[outer ^[{far}\n[a][b] {far}\n]][b]\n"),
        format!("^[[outer {far} [a][b]][b] {far}]\n"),
        // A label of `^` and more, which `[ ^b]:` defines.
        "[a][^b]\n".to_owned(),
        "[^b][]\n".to_owned(),
        "[^ b][] [^ c] [d][^ e]\n".to_owned(),
        // A footnote start whose `]` is on a line after it.
        "\\(\n[^`x\n^][]^ ()!]^]".to_owned(),
        // A line ending and the indent after it are none of the size of
        // a label.
        format!("[a][{}\n   {}]\n", "x".repeat(500), "x".repeat(498)),
        format!("[a][{}\n   {}]\n", "x".repeat(500), "x".repeat(500)),
        // A shortcut pair whose resource suffix is unclosed walls a pair
        // around it.
        "[[a](][a]\n".to_owned(),
        // Whitespace that starts a line of a label is none of its size.
        format!("[a][b\n{}c]\n", " ".repeat(5000)),
        // A collapsed reference is defined where its written text fits a
        // label, line endings and indents read as one space each.
        format!("[b\n{}c][]\n", " ".repeat(5000)),
        format!("[{}\n   {}][]\n", "x".repeat(500), "x".repeat(498)),
        format!("[{}\n   {}][]\n", "x".repeat(500), "x".repeat(495)),
        format!("[^   {}][]\n", "x".repeat(996)),
        format!("[^   {}][]\n", "x".repeat(997)),
        // The size of a label is that of what is written: case folding
        // makes the key of these longer than a label can be.
        format!("[{}][]\n", "ß".repeat(500)),
        format!("[^ {}][]\n", "ß".repeat(600)),
        format!("[^ {}][]\n", "x".repeat(998)),
        // A space of a `[^` label can be a line ending in its definition,
        // which is none of its size.
        format!("[^{}\n{}][]\n", "x".repeat(499), "x".repeat(499)),
        format!("[^{} {}][]\n", "x".repeat(499), "x".repeat(499)),
        format!("[^{} {}][]\n", "x".repeat(499), "x".repeat(500)),
        // A label after a pair is read as the parser reads it: in the text
        // of its host, with no container prefix, and not past the end of
        // that text.
        format!(
            "> > > > > [outer [a][c\n{}> > > > > c]{{.cls}}][a]\n",
            "> > > > > c\n".repeat(700)
        ),
        "> [a][b\n>\n> c]\n".to_owned(),
        "> [o [a][b]\n>\n> [c]][d]\n".to_owned(),
        "| [o [a][b] | [c]][d] |\n| - | - |\n".to_owned(),
        // A `[^` with nothing after it is a label of `^`, which `[ ^]:`
        // defines; the pair it closes walls the one around it.
        "[^][]\n".to_owned(),
        "[^  ][]\n".to_owned(),
        "[outer [^][]][^]\n".to_owned(),
        // A `^` and a label that only fits written on lines of its own.
        format!("[^{}][]\n", "x".repeat(998)),
        // A label whose key folds longer than what is written.
        format!("[^ss{}][]\n", "x".repeat(996)),
        format!("[^ß{}][]\n", "x".repeat(996)),
        // A shortcut pair whose attributes end an inner link still walls
        // the pair around it.
        "[outer [a][b]{.cls}][a]\n".to_owned(),
    ];
    for profile in [DialectProfile::core(), DialectProfile::commonmark()] {
        for source in &sources {
            let snapshot = Session::open(source, profile.clone())
                .expect("open")
                .snapshot();
            let told = references_told(&snapshot);
            assert_eq!(told, references_as_parsed(source, &profile), "{source:?}");
            // Typed a byte at a time from the end, the text tells the same.
            let mut session = Session::open("", profile.clone()).expect("open");
            for (at, c) in source.char_indices() {
                session
                    .submit_edits(session.revision(), &[Edit::insert(at, c.to_string())])
                    .expect("edit");
            }
            assert_eq!(
                references_told(&session.snapshot()),
                references_told(&snapshot),
                "typed {source:?}"
            );
        }
    }
}

/// Short texts of brackets and what is around them tell the unresolved
/// references that the parser reads, in each profile.
#[test]
fn unresolved_references_of_bracket_soup_are_those_the_parser_reads() {
    let alphabet: Vec<char> = env::var("SOUP_ALPHABET")
        .unwrap_or_else(|_| "[]![]^a ]\n\\(x)[`".to_owned())
        .chars()
        .collect();
    let mut seed: u64 = 0x2545_F491_4F6C_DD1D;
    let rounds = env::var("SOUP_ROUNDS").map_or(600, |count| count.parse().expect("a count"));
    let most = env::var("SOUP_LENGTH").map_or(11, |count| count.parse().expect("a count"));
    for _ in 0..rounds {
        let mut source = String::new();
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let count = 4 + (seed % most) as usize;
        for _ in 0..count {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            source.push(alphabet[(seed % alphabet.len() as u64) as usize]);
        }
        for profile in [DialectProfile::core(), DialectProfile::commonmark()] {
            let snapshot = Session::open(&source, profile.clone())
                .expect("open")
                .snapshot();
            let told = references_told(&snapshot);
            assert_eq!(told, references_as_parsed(&source, &profile), "{source:?}");
            // Each byte taken out and put back, the text tells the same.
            for (at, c) in source.char_indices() {
                let mut session = Session::open(&source, profile.clone()).expect("open");
                for edit in [
                    Edit::delete(at, at + c.len_utf8()),
                    Edit::insert(at, c.to_string()),
                ] {
                    session
                        .submit_edits(session.revision(), &[edit])
                        .expect("edit");
                }
                assert_eq!(
                    references_told(&session.snapshot()),
                    told,
                    "{source:?} at {at}"
                );
            }
        }
    }
}

/// The partner that a place tells is the one that the index of its token
/// among those of the whole tile tells.
#[test]
fn a_place_tells_the_partner_its_token_does() {
    let far = words(400);
    let sources = [
        format!("**a {far} b** and `c {far} d`\n"),
        format!("[x {far}](https://example.com) $$ {far} $$\n"),
        format!("| a | b |\n| - | - |\n| *{far}* | `z` |\n"),
        format!("> **a\n> {far}\n> b**\n\n```\ncode\n```\n"),
        "# head {#id}\n\n- [a](b) ~~c~~\n".to_owned(),
    ];
    for source in &sources {
        let snapshot = Session::open(source, DialectProfile::core())
            .expect("open")
            .snapshot();
        let mut seen = 0;
        for tile in 0..snapshot.tile_count() {
            let tokens = snapshot.tile_tokens(tile).expect("tokens");
            for (index, token) in tokens.iter().enumerate() {
                let Class::Delimiter(_) = token.class else {
                    continue;
                };
                let whole = snapshot
                    .partner_of(tile, u32::try_from(index).expect("an index"))
                    .map(|(other, at)| {
                        let far = snapshot.tile_tokens(other).expect("tokens");
                        (other, far[at as usize].bounds)
                    });
                let here = snapshot
                    .partner_at(tile, token.bounds.start)
                    .map(|(other, found)| (other, found.bounds));
                assert_eq!(here, whole, "{source:?} at {:?}", token.bounds);
                seen += usize::from(here.is_some());
            }
        }
        assert!(seen > 0, "{source:?}");
    }
}

/// Fuzz seed 31030 (300 steps), shrunk: a tile after an edit that
/// opens a processing instruction is one tile, before and after.
#[test]
fn seed_31030_keeps_a_tile_after_an_instruction() {
    let far = words(900);
    let init = format!("*x ^[n {far}www.ex.am d] e* [f\n");
    let steps = [
        FuzzStep::Lone(Edit::replace(3234, 3235, "%%comment%%")),
        FuzzStep::Lone(Edit::replace(2616, 2618, "| c1 | c2 |\n| - | - |\n| v1 | v2 |\n")),
        FuzzStep::Lone(Edit::replace(3115, 3116, "[t](u \"")),
        FuzzStep::Dual(Edit::replace(1298, 1301, "@ex.am"), Edit::replace(3089, 3092, "```rust\n")),
        FuzzStep::Lone(Edit::replace(3525, 3526, "http://")),
        FuzzStep::Lone(Edit::replace(388, 393, "| c1 | c2 |\n| - | - |\n| v1 | v2 |\n")),
        FuzzStep::Dual(Edit::replace(1789, 1792, "<![CDATA["), Edit::replace(4442, 4445, "| a | b || d \\| e | f |\n")),
        FuzzStep::Lone(Edit::replace(0, 317, "@[[Wik::~~~\n[embed.pn\"1. ~~box\ninnerabcd*hijklmnop$x==ex.amvwxyzABCDEFG| c1 | c2 |\n| - | - |\n🦀| v2 |\n]>ote]][id]labcdefghijklmnopqrstuvwxyzA@ex.amGHIJKLMNOPQ[x] UVWXYZ0123456789abcdefghijklout\nLMN```rust\nRSTUVWXYZ012http://56789👨\u{200d}👩\u{200d}👧\u{200d}[t](u \"b[ghi```\n\nAli\" ]]> ## ::: box\ninner\n:::\nd ~c}\n`][~")),
        FuzzStep::Lone(Edit::replace(70, 75, "<?x")),

    ];
    check_trace(&init, &steps, true).unwrap_or_else(|(step, what)| panic!("step {step}: {what}"));
}

/// Fuzz seed 30360 (300 steps), shrunk: a line whose image opened on the
/// line before reads alone once a blank line comes between them.
#[test]
fn seed_30360_reads_a_line_alone_after_a_blank_line_comes() {
    let steps = [
        FuzzStep::Lone(Edit::replace(0, 0, "mailto:")),
        FuzzStep::Lone(Edit::replace(5, 6, "]{.c}")),
        FuzzStep::Lone(Edit::replace(0, 0, "\\\\(")),
        FuzzStep::Lone(Edit::replace(2, 4, "| a | b || d \\| e | f |\n")),
        FuzzStep::Dual(
            Edit::replace(1, 3, "\n\n[id]: /url \"title\"\n\n"),
            Edit::replace(10, 13, ":::box\ninner\n:::\n"),
        ),
        FuzzStep::Lone(Edit::replace(
            24,
            28,
            "| c1 | c2 |\n| - | - |\n| v1 | v2 |\n",
        )),
        FuzzStep::Lone(Edit::replace(
            51,
            56,
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef01234567",
        )),
        FuzzStep::Lone(Edit::replace(
            0,
            0,
            "]%@```r1. ![[embed][id]g]]am. ![[em[t](u \"pnTerm\n:   Def\n]]",
        )),
        FuzzStep::Lone(Edit::replace(12, 15, "\r\n")),
        FuzzStep::Lone(Edit::replace(48, 48, "\n")),
        FuzzStep::Lone(Edit::replace(11, 12, "---\n")),
    ];
    check_trace("", &steps, true).unwrap_or_else(|(step, what)| panic!("step {step}: {what}"));
}

/// Fuzz seed 30516 (300 steps), shrunk: a cut that raw text held, and
/// holds no more, is in a topic that reads on past it.
#[test]
fn seed_30516_reads_as_it_is() {
    let init = "word ".repeat(300);
    let steps = [
        FuzzStep::Lone(Edit::replace(788, 788, "@ex.am")),
        FuzzStep::Lone(Edit::replace(1169, 1169, "?>")),
        FuzzStep::Lone(Edit::replace(892, 896, "Term\n:   Def\n")),
        FuzzStep::Dual(Edit::replace(44, 47, "👨\u{200d}👩\u{200d}👧\u{200d}👦"), Edit::replace(1022, 1025, "~~")),
        FuzzStep::Lone(Edit::replace(311, 314, "\\\\[x\\\\]")),
        FuzzStep::Dual(Edit::replace(90, 93, "%%comment%%"), Edit::replace(1008, 1011, "'")),
        FuzzStep::Lone(Edit::replace(785, 786, "[[Wiki|Alias]]")),
        FuzzStep::Lone(Edit::replace(1179, 1182, "1,2,3,\"k\":4,")),
        FuzzStep::Lone(Edit::replace(242, 243, "$x+1$")),
        FuzzStep::Lone(Edit::replace(1377, 1377, "猫")),
        FuzzStep::Dual(Edit::replace(292, 295, "```\n\n"), Edit::replace(1401, 1404, "%%comment%%")),
        FuzzStep::Lone(Edit::replace(568, 570, "#id#\n")),
        FuzzStep::Lone(Edit::replace(1080, 1085, "\n\n[^fn]: note text\n\n")),
        FuzzStep::Dual(Edit::replace(11, 18, "["), Edit::replace(34, 34, "\n\n[^fn]: note text\n\n")),
        FuzzStep::Lone(Edit::replace(5, 8, "\n\n[^fn]: note text\n\n")),
        FuzzStep::Lone(Edit::replace(46, 50, "mailto:")),
        FuzzStep::Dual(Edit::replace(42, 43, "<?x"), Edit::replace(92, 92, "~")),
        FuzzStep::Lone(Edit::replace(0, 107, "@\" am > `%%commen[t](u|:-|-:|:-:|-|-|\n\"t%%@a> [id] <![[em<?xed🦀.pn\\\\[x\\mailto: @b; $x+[x] $u ][id==```\n-->~")),
        FuzzStep::Lone(Edit::replace(50, 50, "猫")),
        FuzzStep::Lone(Edit::replace(0, 32, "```\n## Head {#id}\n\n")),
        FuzzStep::Dual(Edit::replace(7, 7, "^["), Edit::replace(26, 29, "<![CDATA[")),
        FuzzStep::Lone(Edit::replace(22, 26, "{.cls # anchor}")),
        FuzzStep::Lone(Edit::replace(4, 9, "@ex.am")),
        FuzzStep::Dual(Edit::replace(7, 10, "]"), Edit::replace(49, 50, "## Head {#id}\n")),
        FuzzStep::Dual(Edit::replace(14, 17, "'"), Edit::replace(67, 67, "?>")),
        FuzzStep::Lone(Edit::replace(3, 6, "1,2,3,\"k\":4,")),
        FuzzStep::Dual(Edit::replace(13, 16, "](u)"), Edit::replace(47, 50, "++")),
        FuzzStep::Lone(Edit::replace(22, 27, " www.ex.am ")),
        FuzzStep::Lone(Edit::replace(22, 27, " ")),
        FuzzStep::Lone(Edit::replace(38, 39, "|20x30]")),
        FuzzStep::Lone(Edit::replace(73, 74, "[x] ")),
        FuzzStep::Lone(Edit::replace(58, 60, "```\n\n")),
        FuzzStep::Lone(Edit::replace(1, 1, "[[Wiki|Alias]]")),
        FuzzStep::Dual(Edit::replace(45, 47, "[x] "), Edit::replace(85, 88, "===")),
        FuzzStep::Lone(Edit::replace(30, 30, "![[embed.png]]")),
        FuzzStep::Dual(Edit::replace(36, 39, "-->"), Edit::replace(86, 89, "|:-|-:|:-:|-|-|\n")),
        FuzzStep::Lone(Edit::replace(68, 71, "👨\u{200d}👩\u{200d}👧\u{200d}👦")),
        FuzzStep::Lone(Edit::replace(18, 19, "$$\na=b\n$$\n")),
        FuzzStep::Lone(Edit::replace(9, 9, "]")),
        FuzzStep::Dual(Edit::replace(57, 59, "[x] "), Edit::replace(145, 148, "\\\\[x\\\\]")),
        FuzzStep::Lone(Edit::replace(10, 15, "- ")),
        FuzzStep::Lone(Edit::replace(59, 64, "::: box\ninner\n:::\n")),
        FuzzStep::SwitchProfile(1),
        FuzzStep::Lone(Edit::replace(22, 26, "`")),
        FuzzStep::Lone(Edit::replace(44, 48, "> ```\n")),

    ];
    check_trace(&init, &steps, true).unwrap_or_else(|(step, what)| panic!("step {step}: {what}"));
}

/// The least traces of seeds 30360 and 30516: a line that a bracket on
/// the line before told of it is read again once a blank line parts
/// them, and a topic that a code span held, and holds no more, reads on
/// past the cut in it.
#[test]
fn least_traces_of_seeds_30360_and_30516() {
    let cases: [(&str, Vec<FuzzStep>); 2] = [
        (
            "a[\n]\n\n: x\n|",
            vec![FuzzStep::Lone(Edit::replace(1, 2, "\n\n"))],
        ),
        (
            "``2[x] s #👨👩``",
            vec![
                FuzzStep::SwitchProfile(1),
                FuzzStep::Lone(Edit::replace(2, 2, "`")),
            ],
        ),
    ];
    for (source, steps) in &cases {
        for short in [false, true] {
            check_trace(source, steps, short)
                .unwrap_or_else(|(step, what)| panic!("{source:?} step {step}: {what}"));
        }
    }
}

/// Fuzz seed 20126 (300 steps), least: a citation whose empty suffix is
/// on the line after its key ends after the bracket that opens it.
#[test]
fn a_bare_suffix_on_the_next_line_ends_its_citation() {
    for source in [
        "@k\n[]",
        "@k \n[]",
        "::: box=@ex.am\n[]\\\\)]]>[-\\\":\n===",
    ] {
        for short in [false, true] {
            let snapshot = open(source, DialectProfile::core(), short).snapshot();
            assert_eq!(
                snapshot.materialize_ast(),
                baseline_parse(source),
                "{source:?}"
            );
        }
    }
}

/// A `$` formula is raw text that scans for its closer: the text after a
/// line that it is open at the end of is read from the first that shows
/// a `$` that could close it, and on where that one does not (fuzz seed
/// 7604, least, and a `$` that a backslash holds, that is right after a
/// line ending, or that ends a run of three there, as in seed 859).
#[test]
fn dollar_formulas_scan_for_their_closers() {
    let mut cases: Vec<(String, Vec<FuzzStep>)> = vec![(
        "word ".repeat(300),
        vec![
            FuzzStep::Dual(
                Edit::replace(325, 328, "> "),
                Edit::replace(1233, 1236, "\\\\[x\\\\]"),
            ),
            FuzzStep::Lone(Edit::replace(927, 932, "> [!note] Callout\n")),
            FuzzStep::Lone(Edit::replace(0, 0, "$$\na=b\n$$\n")),
            FuzzStep::Dual(Edit::replace(1, 3, "\")"), Edit::replace(8, 11, "~")),
            FuzzStep::Lone(Edit::replace(6, 6, "@ex.am")),
        ],
    )];
    for line in ["x\\$~ord ", "$~ord ", " $ ord ", "\\$$$ ord ", "$$$ ord "] {
        cases.push((
            format!("$\")a=b\n{line}{}", "word ".repeat(300)),
            vec![
                FuzzStep::Lone(Edit::replace(6, 6, "@ex.am")),
                FuzzStep::Lone(Edit::replace(0, 1, "")),
                FuzzStep::Lone(Edit::replace(0, 0, "$")),
            ],
        ));
    }
    for (source, steps) in &cases {
        for short in [false, true] {
            check_trace(source, steps, short)
                .unwrap_or_else(|(step, what)| panic!("{short} step {step}: {what}"));
        }
    }
}

#[test]
/// Seed 30426: a scan that read ahead before a line was told of the
/// brackets around it is asked anew once it is: the `==` in the citation
/// that `A[` opens ties no line after it.
fn seed_30426_reads_ahead_anew_once_a_line_is_told() {
    let step = [FuzzStep::Lone(Edit::replace(20, 22, "=="))];
    check_trace("A[\n[](@x==]:éé\n-T} \n", &step, true)
        .unwrap_or_else(|(step, what)| panic!("least step {step}: {what}"));
    let init = "> - > 1. Deep container\n\n```ts\nconst x = 1;\n```\n";
    let steps = vec![ FuzzStep::Lone( Edit::replace(48, 48, "| c1 | c2 |\n| - | - |\n| v1 | v2 |\n"), ), FuzzStep::Lone( Edit::replace(79, 80, "[x] "), ), FuzzStep::Dual( Edit::replace(12, 15, "["), Edit::replace(84, 84, " www.ex.am "), ), FuzzStep::Lone( Edit::replace(81, 81, "@k"), ), FuzzStep::Lone( Edit::replace(25, 28, "| a | b || d \\| e | f |\n"), ), FuzzStep::Lone( Edit::replace(77, 80, "|:-|-:|:-:|-|-|\n"), ), FuzzStep::Lone( Edit::replace(65, 65, "Term\n:   Def\n"), ), FuzzStep::Dual( Edit::replace(23, 26, "猫"), Edit::replace(90, 93, "[^fn]"), ), FuzzStep::Lone( Edit::replace(59, 62, "👨\u{200d}👩\u{200d}👧\u{200d}👦"), ), FuzzStep::Lone( Edit::replace(6, 6, "]{.c}"), ), FuzzStep::Lone( Edit::replace(149, 153, "👨\u{200d}👩\u{200d}👧\u{200d}👦"), ), FuzzStep::Lone( Edit::replace(102, 107, "'"), ), FuzzStep::Lone( Edit::replace(152, 170, "^["), ), FuzzStep::Dual( Edit::replace(8, 8, "\")"), Edit::replace(155, 158, "{.cls # anchor}"), ), FuzzStep::Lone( Edit::replace(38, 38, "<![CDATA["), ), FuzzStep::Lone( Edit::replace(149, 150, "http://"), ), FuzzStep::Lone( Edit::replace(145, 149, "|:-|-:|:-:|-|-|\n"), ), FuzzStep::Dual( Edit::replace(107, 108, "1,2,3,\"k\":4,"), Edit::replace(147, 150, "]"), ), FuzzStep::Lone( Edit::replace(0, 220, "\"):\\\\)]{\"@k}** |\n| - | - |\n|猫 | v2<![C> TA[ |\n::b[t](@ex.a==d]|20x30]:👨\u{200d}👩\u{200d}👧\u{200d}👦🦀`>Term1,2,3,\"k\":4,: '\n ``[ fn]\n[^fn]~~!<|:-|-:|:-:|-|1.|:]:|:-:|-|-|\np:/<!--(u \"👨\u{200d}^[-{.cls # anchor'|\")`- ``\n}\" "), ), FuzzStep::Dual( Edit::replace(20, 23, "[[Wiki|Alias]]"), Edit::replace(210, 213, "'"), ), FuzzStep::Lone( Edit::replace(97, 112, "$$\na=b\n$$\n"), ), FuzzStep::Dual( Edit::replace(105, 108, "-->"), Edit::replace(156, 159, "> "), ), FuzzStep::Lone( Edit::replace(123, 124, "]{.c}"), ), FuzzStep::Dual( Edit::replace(109, 112, "==="), Edit::replace(226, 228, "=="), ),];
    for short in [false, true] {
        check_trace(init, &steps, short)
            .unwrap_or_else(|(step, what)| panic!("{short} step {step}: {what}"));
    }
}

#[test]
/// Seed 31118: a row cut after a pipe in `[[Wiki|Alias]]` reads as the
/// row read whole: the pipe is a lone mark, which tells no construct.
fn seed_31118_a_lone_pipe_tells_no_construct() {
    let init = "*x ^[n w0 w919 w838 w757 w676 w595 w514 w433 w352 w271 w190 w109 w28 w947 w866 w785 w704 w623 w542 w461 w380 w299 w218 w137 w56 w975 w894 w813 w732 w651 w570 w489 w408 w327 w246 w165 w84 w3 w922 w841 w760 w679 w598 w517 w436 w355 w274 w193 w112 w31 w950 w869 w788 w707 w626 w545 w464 w383 w302 w221 w140 w59 w978 w897 w816 w735 w654 w573 w492 w411 w330 w249 w168 w87 w6 w925 w844 w763 w682 w601 w520 w439 w358 w277 w196 w115 w34 w953 w872 w791 w710 w629 w548 w467 w386 w305 w224 w143 w62 w981 w900 w819 w738 w657 w576 w495 w414 w333 w252 w171 w90 w9 w928 w847 w766 w685 w604 w523 w442 w361 w280 w199 w118 w37 w956 w875 w794 w713 w632 w551 w470 w389 w308 w227 w146 w65 w984 w903 w822 w741 w660 w579 w498 w417 w336 w255 w174 w93 w12 w931 w850 w769 w688 w607 w526 w445 w364 w283 w202 w121 w40 w959 w878 w797 w716 w635 w554 w473 w392 w311 w230 w149 w68 w987 w906 w825 w744 w663 w582 w501 w420 w339 w258 w177 w96 w15 w934 w853 w772 w691 w610 w529 w448 w367 w286 w205 w124 w43 w962 w881 w800 w719 w638 w557 w476 w395 w314 w233 w152 w71 w990 w909 w828 w747 w666 w585 w504 w423 w342 w261 w180 w99 w18 w937 w856 w775 w694 w613 w532 w451 w370 w289 w208 w127 w46 w965 w884 w803 w722 w641 w560 w479 w398 w317 w236 w155 w74 w993 w912 w831 w750 w669 w588 w507 w426 w345 w264 w183 w102 w21 w940 w859 w778 w697 w616 w535 w454 w373 w292 w211 w130 w49 w968 w887 w806 w725 w644 w563 w482 w401 w320 w239 w158 w77 w996 w915 w834 w753 w672 w591 w510 w429 w348 w267 w186 w105 w24 w943 w862 w781 w700 w619 w538 w457 w376 w295 w214 w133 w52 w971 w890 w809 w728 w647 w566 w485 w404 w323 w242 w161 w80 w999 w918 w837 w756 w675 w594 w513 w432 w351 w270 w189 w108 w27 w946 w865 w784 w703 w622 w541 w460 w379 w298 w217 w136 w55 w974 w893 w812 w731 w650 w569 w488 w407 w326 w245 w164 w83 w2 w921 w840 w759 w678 w597 w516 w435 w354 w273 w192 w111 w30 w949 w868 w787 w706 w625 w544 w463 w382 w301 w220 w139 w58 w977 w896 w815 w734 w653 w572 w491 w410 w329 w248 w167 w86 w5 w924 w843 w762 w681 w600 w519 w438 w357 w276 w195 w114 w33 w952 w871 w790 w709 w628 w547 w466 w385 w304 w223 w142 w61 w980 w899 w818 w737 w656 w575 w494 w413 w332 w251 w170 w89 w8 w927 w846 w765 w684 w603 w522 w441 w360 w279 w198 w117 w36 w955 w874 w793 w712 w631 w550 w469 w388 w307 w226 w145 w64 w983 w902 w821 w740 w659 w578 w497 w416 w335 w254 w173 w92 w11 w930 w849 w768 w687 w606 w525 w444 w363 w282 w201 w120 w39 w958 w877 w796 w715 w634 w553 w472 w391 w310 w229 w148 w67 w986 w905 w824 w743 w662 w581 w500 w419 w338 w257 w176 w95 w14 w933 w852 w771 w690 w609 w528 w447 w366 w285 w204 w123 w42 w961 w880 w799 w718 w637 w556 w475 w394 w313 w232 w151 w70 w989 w908 w827 w746 w665 w584 w503 w422 w341 w260 w179 w98 w17 w936 w855 w774 w693 w612 w531 w450 w369 w288 w207 w126 w45 w964 w883 w802 w721 w640 w559 w478 w397 w316 w235 w154 w73 w992 w911 w830 w749 w668 w587 w506 w425 w344 w263 w182 w101 w20 w939 w858 w777 w696 w615 w534 w453 w372 w291 w210 w129 w48 w967 w886 w805 w724 w643 w562 w481 w400 w319 w238 w157 w76 w995 w914 w833 w752 w671 w590 w509 w428 w347 w266 w185 w104 w23 w942 w861 w780 w699 w618 w537 w456 w375 w294 w213 w132 w51 w970 w889 w808 w727 w646 w565 w484 w403 w322 w241 w160 w79 w998 w917 w836 w755 w674 w593 w512 w431 w350 w269 w188 w107 w26 w945 w864 w783 w702 w621 w540 w459 w378 w297 w216 w135 w54 w973 w892 w811 w730 w649 w568 w487 w406 w325 w244 w163 w82 w1 w920 w839 w758 w677 w596 w515 w434 w353 w272 w191 w110 w29 w948 w867 w786 w705 w624 w543 w462 w381 w300 w219 w138 w57 w976 w895 w814 w733 w652 w571 w490 w409 w328 w247 w166 w85 w4 w923 w842 w761 w680 w599 w518 w437 w356 w275 w194 w113 w32 w951 w870 w789 w708 w627 w546 w465 w384 w303 w222 w141 w60 w979 w898 w817 w736 w655 w574 w493 w412 w331 w250 w169 w88 w7 w926 w845 w764 w683 w602 w521 w440 w359 w278 w197 w116 w35 w954 w873 w792 w711 w630 w549 w468 w387 w306 w225 w144 w63 w982 w901 w820 w739 w658 w577 w496 w415 w334 w253 w172 w91 w10 w929 w848 w767 w686 w605 w524 w443 w362 w281 w200 w119 w38 w957 w876 w795 w714 w633 w552 w471 w390 w309 w228 w147 w66 w985 w904 w823 w742 w661 w580 w499 w418 w337 w256 w175 w94 w13 w932 w851 w770 w689 w608 w527 w446 w365 w284 w203 w122 w41 w960 w879 w798 w717 w636 w555 w474 w393 w312 w231 w150 w69 w988 w907 w826 w745 w664 w583 w502 w421 w340 w259 w178 w97 w16 w935 w854 w773 w692 w611 w530 w449 w368 w287 w206 w125 w44 w963 w882 w801 w720 w639 w558 w477 w396 w315 w234 w153 w72 w991 w910 w829 w748 w667 w586 w505 w424 w343 w262 w181 www.ex.am d] e* [f\n";
    let steps = vec![
        FuzzStep::Lone(Edit::replace(313, 314, "]]>")),
        FuzzStep::Lone(Edit::replace(876, 880, "===")),
        FuzzStep::Dual(
            Edit::replace(96, 99, "-->"),
            Edit::replace(4365, 4368, "@k ["),
        ),
        FuzzStep::Dual(
            Edit::replace(1363, 1366, "|:-|-:|:-:|-|-|\n"),
            Edit::replace(2723, 2726, "mailto:"),
        ),
        FuzzStep::Lone(Edit::replace(1652, 1657, "mailto:")),
        FuzzStep::Lone(Edit::replace(2610, 2612, "1,2,3,\"k\":4,")),
        FuzzStep::Lone(Edit::replace(
            0,
            42,
            "| c1 | c2 |\n| - | - |\n| v1 |[[Wiki|Alias]]\n",
        )),
        FuzzStep::Lone(Edit::replace(37, 39, "> ")),
    ];
    for short in [false, true] {
        check_trace(init, &steps, short)
            .unwrap_or_else(|(step, what)| panic!("{short} step {step}: {what}"));
    }
}

/// Texts that the audit of the second round found read otherwise when cut
/// into pieces read as one: each, cut short and as it is, reads as the
/// parser reads it whole.
#[test]
fn cut_texts_read_as_the_parser_reads_them() {
    let far = words(300);
    let sources = [
        // A `$` formula in more pieces keeps the backticks of each.
        "$x\n`a`$\n".to_owned(),
        format!("$x {far}`a`$\n"),
        format!("$`a {far}`$ and $`b`$\n"),
        // The suffix of a citation of a key on the line before is the
        // citation's, with whitespace before its bracket.
        "01234567890123456789 @k\n []".to_owned(),
        format!("{} @k\n []\n", "word ".repeat(300)),
        "@k\n\t[p. 1]\n".to_owned(),
        // A domain whose label is long reads on where a piece is cut in it.
        format!("http://{}_{}.b.c.com\n", "a".repeat(1200), "猫".repeat(500)),
        format!("www.{}.{}_x.com\n", "a".repeat(1200), "猫".repeat(500)),
        format!(
            "{}@{}.{}.com\n",
            "a".repeat(600),
            "b".repeat(600),
            "猫".repeat(500)
        ),
    ];
    for source in &sources {
        for short in [true, false] {
            let snapshot = open(source, DialectProfile::core(), short).snapshot();
            assert_eq!(
                dump(&snapshot.materialize_ast(), source),
                dump(&baseline_parse(source), source),
                "{source:?} short {short}"
            );
            checks::check_nodes(source, &snapshot);
        }
    }
}

/// The causes of a tile are of the tile alone, however it is cut: a head
/// row that is typed in while its delimiter row turns tells the same
/// whether the row is one piece or more.
#[test]
fn the_causes_of_a_cut_head_row_are_those_of_a_whole_one() {
    let causes = |len: usize, short: bool| {
        let source = format!("| {} | b |\n| :- | :- |\n| v1 | v2 |\n", "a".repeat(len));
        let rule = source.find(":-").expect("a delimiter");
        let steps = [FuzzStep::Dual(
            Edit::insert(2, "xx"),
            Edit::replace(rule, rule + 2, "-:"),
        )];
        check_trace(&source, &steps, short).unwrap_or_else(|(_, what)| panic!("{len}: {what}"));
        let mut session = open(&source, DialectProfile::core(), short);
        let (_, diff) = session
            .submit_edits(
                session.revision(),
                &[Edit::insert(2, "xx"), Edit::replace(rule, rule + 2, "-:")],
            )
            .expect("edit");
        (
            [Cause::Text, Cause::Structure].map(|cause| diff.tiles[0].causes.has(cause)),
            !diff.containers.is_empty(),
        )
    };
    for short in [false, true] {
        assert_eq!(causes(10, short), causes(2500, short), "short {short}");
    }
}

/// A title line of a callout that is cut in pieces: its pieces after the
/// first hold the title, typing in one of them reads that piece alone,
/// and the nodes of its title are counted wherever the line is cut.
#[test]
fn a_cut_title_line_of_a_callout_reads_as_a_whole_one() {
    let far = words(300);
    let source = format!("> [!NOTE]+ {far}abcde {far}\n> body\n");
    let mid = source.find("abcde").expect("the mark");
    for short in [false, true] {
        let steps = [FuzzStep::Dual(
            Edit::replace(9, 10, "-"),
            Edit::replace(mid, mid + 5, "*abc*"),
        )];
        check_trace(&source, &steps, short).unwrap_or_else(|(_, what)| panic!("{what}"));
    }
    let source = format!("> [!NOTE] {}\n> body\n", "word ".repeat(1000));
    let mut session = Session::open(&source, DialectProfile::core()).expect("open");
    let snapshot = session.snapshot();
    let middle = Bounds::new(source.len() / 2, source.len() / 2);
    let path = snapshot.tile_nodes_in(0, middle).expect("a part").path;
    assert_eq!(path.last().map(|head| head.slot), Some(0), "{path:?}");
    let (_, diff) = session
        .submit_edits(session.revision(), &[Edit::insert(10, "x")])
        .expect("edit");
    let touched = touched_hull(&diff.tiles[0].touched_parts).expect("touched");
    assert!(touched.end - touched.start < 2 << 10, "{touched:?}");
}

/// A citation of an author in the text whose suffix goes on over lines:
/// the part of each line holds the key, and a key that turns touches
/// each line of the citation. So it is where the citation is in an
/// emphasis that the lines are of.
#[test]
fn a_suffix_on_lines_after_its_key_is_of_that_key() {
    for (source, key) in [("@smith\n[p. 1\ny]\n", 1), ("*@smith\n[p. 1\ny]*\n", 2)] {
        let mut session = Session::open(source, DialectProfile::core()).expect("open");
        let snapshot = session.snapshot();
        let whole = snapshot.tile_nodes(0).expect("the tile");
        let lines: Vec<usize> = source
            .match_indices('\n')
            .map(|(at, _)| at + 1)
            .filter(|at| *at < source.len())
            .collect();
        for at in [0].into_iter().chain(lines) {
            let part = snapshot
                .tile_nodes_in(0, Bounds::new(at, at))
                .expect("a part");
            let cite = |nodes: &[Node]| {
                let mut left: Vec<&Node> = nodes.iter().collect();
                while let Some(node) = left.pop() {
                    if let Kind::Citation { referent, .. } = &node.kind {
                        return Some(format!("{referent:?}"));
                    }
                    left.extend(node.owned());
                }
                None
            };
            let heads: Vec<String> = part
                .path
                .iter()
                .map(|head| format!("{:?}", head.shell.kind))
                .collect();
            assert!(
                cite(&part.nodes)
                    .or_else(|| heads.iter().find(|head| head.contains("Cite")).cloned())
                    .is_some_and(|found| found.contains("smith")),
                "{source:?} {at}: {part:?}"
            );
            // No part puts the suffix of the key in its prefix.
            let mut left: Vec<&Node> = part.nodes.iter().collect();
            while let Some(node) = left.pop() {
                if let Kind::Citation { prefix, .. } = &node.kind {
                    assert!(prefix.is_empty(), "{source:?} {at}: {part:?}");
                }
                left.extend(node.owned());
            }
        }
        assert!(!whole.nodes.is_empty());
        let edit = Edit::replace(key, key + 5, "jones");
        let (_, diff) = session
            .submit_edits(session.revision(), std::slice::from_ref(&edit))
            .expect("edit");
        assert_eq!(
            touched_hull(&diff.tiles[0].touched_parts),
            Some(Bounds::new(0, source.len())),
            "{source:?} {diff:?}"
        );
        let steps = [FuzzStep::Lone(edit)];
        for short in [false, true] {
            check_trace(source, &steps, short).unwrap_or_else(|(_, what)| panic!("{what}"));
        }
    }
}

/// The key that a suffix on lines after it is of is that of the innermost
/// citation that the text before ends in: one in an inline note, or in
/// the suffix of a citation of a group, and not the outer one.
#[test]
fn a_suffix_after_a_key_is_of_the_innermost_citation() {
    let pad = "word ".repeat(200);
    for (source, key, other) in [
        (
            format!("^[{pad} @smith\n[p. 1 {pad}\nend]]\n"),
            "smith",
            None,
        ),
        (
            format!("[@outer, cf. {pad} @jones\n[p. 1 {pad}\nend]; @second]\n"),
            "jones",
            Some("outer"),
        ),
    ] {
        let mut session = Session::open(&source, DialectProfile::core()).expect("open");
        let snapshot = session.snapshot();
        assert_eq!(snapshot.materialize_ast(), baseline_parse(&source));
        checks::check_nodes(&source, &snapshot);
        let at = source.find("end]").expect("the end");
        let tile = snapshot.tile_at_byte(at).expect("the tile");
        let part = snapshot
            .tile_nodes_in(tile, Bounds::new(at, at))
            .expect("a part");
        let shown = format!("{part:?}");
        assert!(shown.contains(&format!("key: \"{key}\"")), "{shown}");
        if let Some(other) = other {
            let lent = shown.matches(&format!("key: \"{other}\"")).count();
            assert_eq!(lent, 1, "{shown}");
        }
        let start = source.find(key).expect("the key");
        let edit = Edit::replace(start, start + key.len(), "allen");
        let (_, diff) = session
            .submit_edits(session.revision(), std::slice::from_ref(&edit))
            .expect("edit");
        let touched = touched_hull(&diff.tiles[0].touched_parts).expect("touched");
        assert!(touched.end > at, "{diff:?}");
        let steps = [FuzzStep::Lone(edit)];
        for short in [false, true] {
            check_trace(&source, &steps, short).unwrap_or_else(|(_, what)| panic!("{what}"));
        }
    }
}

/// A link in a group of citations that goes on through lines is a node
/// of the pieces that hold it: an edit of its destination touches those,
/// and not the piece that opens the group.
#[test]
fn a_link_in_a_group_of_citations_touches_its_own_pieces() {
    let far = "word ".repeat(300);
    let source = &format!("[@a {far};\n@b [hello {far}\nworld](url1)]\n");
    let mut session = Session::open(source, DialectProfile::core()).expect("open");
    assert!(session.snapshot().piece_count() > 3);
    let at = source.find("url1").expect("the url");
    let edit = Edit::replace(at + 3, at + 4, "2");
    let (_, diff) = session
        .submit_edits(session.revision(), std::slice::from_ref(&edit))
        .expect("edit");
    let touched = touched_hull(&diff.tiles[0].touched_parts).expect("touched");
    assert_eq!(
        touched.start,
        source.find("@b").expect("the key"),
        "{diff:?}"
    );
    let steps = [FuzzStep::Lone(edit)];
    for short in [false, true] {
        check_trace(source, &steps, short).unwrap_or_else(|(_, what)| panic!("{what}"));
    }
}

/// A braced key that a cut could fall in: the end of the text of a piece
/// could be before the `}`, so the key reads on over it, as the whole
/// text reads it.
#[test]
fn a_braced_key_reads_over_a_cut() {
    let source = format!("@{{{},\"{}\"}}\n", "a".repeat(1200), "猫".repeat(500));
    let session = Session::open(&source, DialectProfile::core()).expect("open");
    let snapshot = session.snapshot();
    assert_eq!(snapshot.materialize_ast(), baseline_parse(&source));
    checks::check_nodes(&source, &snapshot);
    let steps = [
        FuzzStep::Lone(Edit::insert(source.len() - 2, "x")),
        FuzzStep::Lone(Edit::delete(source.len() - 2, source.len() - 1)),
        FuzzStep::Lone(Edit::insert(source.len() - 1, "}")),
    ];
    for short in [false, true] {
        check_trace(&source, &steps, short).unwrap_or_else(|(_, what)| panic!("{what}"));
    }
}

/// A `[^ a][]` is the label `^a`, the same that `[ ^a]:` defines: a new
/// target of that definition lists the tile of the reference as one whose
/// definition changed.
#[test]
fn a_caret_label_with_a_space_is_the_one_its_definition_names() {
    for short in [false, true] {
        let source = "[ ^a]: /url1\n\n[^ a][]\n";
        let mut session = open(source, DialectProfile::core(), short);
        let at = source.find("url1").expect("the target");
        let (snapshot, diff) = session
            .submit_edits(session.revision(), &[Edit::replace(at, at + 4, "url2")])
            .expect("edit");
        let use_at = source.find("[^ a]").expect("the use");
        assert!(snapshot.tile_count() >= 2, "short {short}");
        let listed = diff.tiles.iter().any(|tile| {
            tile.causes.has(Cause::Reference)
                && tile
                    .after
                    .is_some_and(|after| after.start <= use_at && use_at < after.end)
        });
        assert!(listed, "short {short}: {:?}", diff.tiles);
        let check = [FuzzStep::Lone(Edit::replace(at, at + 4, "url2"))];
        check_trace(source, &check, short).unwrap_or_else(|(_, what)| panic!("{what}"));
    }
}

#[test]
fn next_adversarial_shapes_match_oracle_across_start_middle_and_end() {
    for short in [false, true] {
        for (name, _, build) in shapes::CASES.iter().chain(shapes::CASCADE_CASES.iter()) {
            let count = if *name == "wide-table-body-pipe" {
                48
            } else {
                24
            };
            let (source, middle) = build(count);
            for place in ["start", "middle", "end"] {
                if place != "middle"
                    && (shapes::FIXED.contains(name)
                        || shapes::CASCADE_CASES.iter().any(|(c, _, _)| c == name))
                {
                    continue;
                }
                let edit = shapes::edit_at(&source, middle.clone(), place);
                let steps = [FuzzStep::Lone(edit)];
                check_trace(&source, &steps, short)
                    .unwrap_or_else(|(_, what)| panic!("{name}@{place} short={short}: {what}"));
            }
        }

        // Sustained 64-step repeated BOF and exact-midpoint insertions (`G-PERF-1` order-key stress).
        let (bof_doc, _) = (shapes::CASES[0].2)(16);
        let bof_steps: Vec<FuzzStep> = (0..64)
            .map(|idx| FuzzStep::Lone(Edit::insert(0, format!("Head {idx:03} prose.\n\n"))))
            .collect();
        check_trace(&bof_doc, &bof_steps, short)
            .unwrap_or_else(|(_, what)| panic!("repeated-bof short={short}: {what}"));

        let (mid_doc, _) = (shapes::CASES[0].2)(16);
        let mid_pos = mid_doc.find("Paragraph 00008").expect("midpoint");
        let mid_steps: Vec<FuzzStep> = (0..64)
            .map(|idx| FuzzStep::Lone(Edit::insert(mid_pos, format!("Mid {idx:03} prose.\n\n"))))
            .collect();
        check_trace(&mid_doc, &mid_steps, short)
            .unwrap_or_else(|(_, what)| panic!("repeated-mid short={short}: {what}"));

        // Duplicate-definition winner delete / insert / update (`0` and `1` dependents).
        for has_dep in [false, true] {
            let mut dup_doc = String::new();
            if has_dep {
                dup_doc.push_str("Use [dup] here.\n\n");
            }
            let first_start = dup_doc.len();
            for idx in 0..16 {
                dup_doc.push_str(&format!("[dup]: /u{idx:02}\n"));
            }
            let first_line_end = first_start + "[dup]: /u00\n".len();
            let dup_steps = [
                FuzzStep::Lone(Edit::delete(first_start, first_line_end)),
                FuzzStep::Lone(Edit::insert(first_start, "[dup]: /u_top\n")),
                FuzzStep::Lone(Edit::replace(first_start + 7, first_start + 13, "/u_alt")),
            ];
            check_trace(&dup_doc, &dup_steps, short)
                .unwrap_or_else(|(_, what)| panic!("dup-def dep={has_dep} short={short}: {what}"));
        }

        // BOF `*` and `[` insert/delete across loose-end, nested-cross, and deferred-closer shapes
        // (including `deferred-closers-single` both without and with trailing `]` and `](/url)`).
        for shape_name in [
            "loose-end-paragraph",
            "nested-cross-pairs",
            "deferred-closers-single",
            "deferred-closers-nested",
        ] {
            let (_, _, builder) = shapes::CASES
                .iter()
                .find(|(each, _, _)| *each == shape_name)
                .expect("shape");
            let (doc, _) = builder(24);
            let marker_steps = [
                FuzzStep::Lone(Edit::insert(0, "*")),
                FuzzStep::Lone(Edit::delete(0, 1)),
                FuzzStep::Lone(Edit::insert(0, "[")),
                FuzzStep::Lone(Edit::delete(0, 1)),
            ];
            check_trace(&doc, &marker_steps, short)
                .unwrap_or_else(|(_, what)| panic!("{shape_name} bof-flips short={short}: {what}"));
            if shape_name == "deferred-closers-single" {
                let line_end = doc.find("\n\nafter\n").expect("tail");
                let mut closed_doc = doc.clone();
                closed_doc.insert(line_end, ']');
                check_trace(&closed_doc, &marker_steps, short)
                    .unwrap_or_else(|(_, what)| panic!("deferred-ket short={short}: {what}"));
                let eof_link_steps = [
                    FuzzStep::Lone(Edit::insert(line_end, "](/url)")),
                    FuzzStep::Lone(Edit::delete(line_end, line_end + 7)),
                ];
                check_trace(&doc, &eof_link_steps, short)
                    .unwrap_or_else(|(_, what)| panic!("deferred-eof-link short={short}: {what}"));
            }
        }

        // Email seam edits on `long-paragraph-with-email`.
        let (_, _, email_builder) = shapes::CASES
            .iter()
            .find(|(each, _, _)| *each == "long-paragraph-with-email")
            .expect("email shape");
        let (email_doc, _) = email_builder(24);
        let at_mark = email_doc.find("@example.com").expect("email @");
        let email_steps = [
            FuzzStep::Lone(Edit::insert(at_mark, " ")),
            FuzzStep::Lone(Edit::delete(at_mark, at_mark + 1)),
        ];
        check_trace(&email_doc, &email_steps, short)
            .unwrap_or_else(|(_, what)| panic!("email seam short={short}: {what}"));
    }
}

#[test]
fn eof_edits_under_unclosed_openers() {
    let cases: &[(&str, &[(&str, bool)])] = &[
        ("```rust\nlet x = 1;\n``", &[("x", false), ("`", true)]),
        ("~~~\nlet x = 1;\n~~", &[("x", false), ("~", true)]),
        (":::note\ninner\n::", &[("x", false), (":", true)]),
        ("$$\nx + 1\n$", &[("x", false), ("$", true)]),
        ("\\[\nx + 1\n\\", &[("x", false), ("]", true)]),
        ("---\ntitle: a\n--", &[("x", false), ("-", true)]),
        ("---\ntitle: a\n..", &[("x", false), (".", true)]),
        ("%%\nhidden\n%", &[("x", false), ("%", true)]),
        ("<!-- comment\n--", &[("x", false), (">", true)]),
        ("<?pi\n?", &[("x", false), (">", true)]),
        ("<![CDATA[raw\n]]", &[("x", false), (">", true)]),
        (
            "<script>\nlet a = 1;\n</scrip",
            &[("x", false), ("t>", true)],
        ),
        ("<pre>\ntext\n</pr", &[("x", false), ("e>", true)]),
        ("<style>\na{}\n</styl", &[("x", false), ("e>", true)]),
        ("<textarea>\ntext\n</textare", &[("x", false), ("a>", true)]),
        ("<div>\nopen html", &[("x", false), ("\n\nafter", true)]),
    ];

    for short in [false, true] {
        for &(base, tails) in cases {
            for &(append, _) in tails {
                let at = base.len();
                let steps = [
                    FuzzStep::Lone(Edit::insert(at, append)),
                    FuzzStep::Lone(Edit::delete(at, at + append.len())),
                ];
                check_trace(base, &steps, short).unwrap_or_else(|(_, what)| {
                    panic!("eof-opener base={base:?} append={append:?} short={short}: {what}")
                });
            }
        }
        // Neighbor-deletion completions (` ``x` ` -> ` ``` ` and `x---` -> `---`).
        for (doc, del_at) in [
            ("```\nbody\n``x`\n", 11usize),
            ("---\na: 1\nx---\n", 9usize),
        ] {
            let steps = [
                FuzzStep::Lone(Edit::delete(del_at, del_at + 1)),
                FuzzStep::Lone(Edit::insert(del_at, "x")),
            ];
            check_trace(doc, &steps, short)
                .unwrap_or_else(|(_, what)| panic!("neighbor-del {doc:?} short={short}: {what}"));
        }
    }
}

#[test]
fn round_two_incremental_and_diff_cases() {
    let mut failures: Vec<String> = Vec::new();
    let cases: &[(&str, Edit, bool)] = &[
        // Short-mode UTF-8 boundary before multi-byte scalar inside autolink literal
        (
            "2345234567😀😀😀de3456789abcde",
            Edit::insert(0, "http://"),
            true,
        ),
        // 6 incremental vs fresh parse cases
        ("$$b\n$$~\n#i#", Edit::delete(10, 11), false),
        ("[==p\n@e\n^==[][]", Edit::insert(15, "]"), false),
        ("[d]:l \"\"\n\"d", Edit::insert(7, "\\"), false),
        ("::[ ]", Edit::insert(2, "'"), false),
        ("$\n::^[ ]", Edit::insert(0, "$$"), false),
        ("[@m`\n;\n@k[]]", Edit::insert(7, "`"), false),
        // EditDiff completeness & tightness cases
        (
            "[id]: /u\n\n# h\n\n![a\nb\nc][id]\n",
            Edit::insert(3, "x"),
            false,
        ),
        ("~~t", Edit::replace(0, 2, "=="), false),
        ("<!--a\n-->", Edit::replace(4, 5, "b"), false),
        ("- ~~~rs\n2", Edit::replace(5, 7, "js"), false),
        ("> ```\n", Edit::insert(6, "\n"), false),
        ("> ```\n", Edit::insert(6, "x"), false),
        ("[^n]:\n", Edit::insert(6, "x"), false),
        (
            "Term\n: \n\n[^fn]: note text\n\n\n",
            Edit::insert(28, "**"),
            false,
        ),
        // Short-mode block-Read-Ahead `#id#`, Callout slot transition, multi-line refdef title, & excess table cells
        ("n$x+1$ [\n#d#", Edit::delete(11, 12), true),
        ("%%ent%%u\n#i#", Edit::delete(11, 12), true),
        ("$$b\n$$~\n#i#", Edit::delete(10, 11), true),
        ("> [!note] t1\n> [!tip] t2\n", Edit::delete(0, 13), false),
        ("[d]:l \"\\\"\nfoo\nbar", Edit::insert(14, "\""), false),
        ("[d]: /u\n\"\\\"\n\"d", Edit::delete(13, 14), false),
        (
            "| a | ** |\n| - | - |\n| c | ** |\n",
            Edit::delete(15, 19),
            false,
        ),
        (
            "| a234567890123456 | ** |\n| - | - |\n| b234567890123456 | ** |\n",
            Edit::insert(38, "x | "),
            true,
        ),
        ("n$x+12345$ [\n#d#", Edit::delete(15, 16), true),
        ("n$x+1$  \nmore", Edit::delete(9, 13), true),
        ("\n\n```rust\nbody\n", Edit::replace(6, 8, "**"), false),
        (
            "\n\n```rust {.c1}\nbody\n",
            Edit::replace(13, 14, "2"),
            false,
        ),
        (
            "word word wo| c1 \n c2 |\n| - | - |\n| v1 | v2 |\n",
            Edit::replace(29, 34, "\n\n"),
            false,
        ),
    ];

    for &(init, ref ed, short) in cases {
        let res =
            std::panic::catch_unwind(|| check_trace(init, &[FuzzStep::Lone(ed.clone())], short));
        match res {
            Ok(Ok(())) => {}
            Ok(Err((_, what))) => {
                failures.push(format!(
                    "CASE init={init:?} ed={ed:?} short={short} -> ERR: {what}"
                ));
            }
            Err(err_box) => {
                let text = err_box
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_string())
                    .or_else(|| err_box.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "unknown panic".to_string());
                failures.push(format!(
                    "CASE init={init:?} ed={ed:?} short={short} -> PANIC: {text}"
                ));
            }
        }
    }

    assert!(
        failures.is_empty(),
        "Round 2 cases failed ({}):\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}

#[test]
fn seed_50009_sub_inline_reference_cause() {
    let init = "---\ntitle: Seed\n---\n\n# Intro\n\nParagraph [id].\n\n[id]: /home\n";
    let steps = vec![
        FuzzStep::Dual(
            Edit::replace(25, 25, "| c1 | c2 |\n| - | - |\n| v1 | v2 |\n"),
            Edit::replace(51, 52, "|20x30]"),
        ),
        FuzzStep::Lone(Edit::replace(1, 1, "> [!note] Callout\n")),
        FuzzStep::Lone(Edit::replace(84, 86, "Term\n:   Def\n")),
        FuzzStep::Dual(
            Edit::replace(37, 40, "| c1 | c2 |\n| - | - |\n| v1 | v2 |\n"),
            Edit::replace(75, 78, "http://"),
        ),
        FuzzStep::Lone(Edit::replace(
            0,
            149,
            ":> [!note] Callout\n::>]]#id#\nnote]\\\\)| c1 | c2 |\n| - | - |\n| v1 | v2 |\nlou| c1 |# c2 |\n| - | - |\n| v1 | v2http://t[\n[id]: /# \"t\\\\(\"\n\n:::\n|20x3 @b; ]",
        )),
        FuzzStep::Lone(Edit::replace(83, 88, "\n")),
        FuzzStep::Dual(
            Edit::replace(55, 57, "#id#\n"),
            Edit::replace(91, 94, "\\\\)"),
        ),
        FuzzStep::Lone(Edit::replace(15, 19, "![")),
        FuzzStep::Lone(Edit::replace(25, 29, "👨\u{200d}👩\u{200d}👧\u{200d}👦")),
        FuzzStep::Lone(Edit::replace(87, 91, " ")),
        FuzzStep::Lone(Edit::replace(137, 138, "]")),
        FuzzStep::Lone(Edit::replace(92, 94, "$x+1$")),
        FuzzStep::Lone(Edit::replace(100, 104, "| a | b || d \\| e | f |\n")),
        FuzzStep::Lone(Edit::replace(5, 6, "| a | b || d \\| e | f |\n")),
        FuzzStep::Lone(Edit::replace(0, 4, "# ")),
        FuzzStep::Dual(
            Edit::replace(40, 41, "[[Wiki|Alias]]"),
            Edit::replace(163, 166, "\n\n[id]: /url \"title\"\n\n"),
        ),
        FuzzStep::Lone(Edit::replace(238, 238, "> [!note] Callout\n")),
        FuzzStep::Dual(
            Edit::replace(17, 20, "```\n"),
            Edit::replace(238, 241, ":::box\ninner\n:::\n"),
        ),
        FuzzStep::Lone(Edit::replace(54, 54, "Term\n:   Def\n")),
        FuzzStep::Lone(Edit::replace(70, 70, "$$\na=b\n$$\n")),
    ];
    check_trace(init, &steps, false).unwrap();

    // Direct minimal invariant: removing or changing a reference definition referenced
    // inside a multi-line or single-line sub-inline construct (`:dir[\n[id]: ]`) must
    // report `Cause::Reference` on the surviving tile and wake the probing piece!
    check_trace(
        "[id]: /url \"title\"\n\nttp://t[\n[id]: ]# \"t\\\\(\"\n\n",
        &[FuzzStep::Lone(Edit::replace(0, 0, "$$\na=b\n$$\n"))],
        false,
    )
    .unwrap();
    check_trace(
        "ttp://t[\n[id]: ]# \"t\\\\(\"\n\n",
        &[
            FuzzStep::Lone(Edit::replace(0, 0, "[id]: /url\n\n")),
            FuzzStep::Lone(Edit::replace(0, 12, "[id]: /next\n\n")),
            FuzzStep::Lone(Edit::replace(0, 13, "")),
        ],
        false,
    )
    .unwrap();

    // Unclosed fenced CodeBlock opener delimiter swap (` ``` ` <-> ` ~~~ `) does not alter
    // `TileNodes` or `Token` classes on the opener tile, whereas HTML flow opener delimiter
    // swap (`<!--` <-> `<?xx`) alters `TileNodes.piece.literal` and MUST report `Cause::Structure`!
    for short in [false, true] {
        check_trace(
            "```\na@k [",
            &[FuzzStep::Dual(
                Edit::replace(0, 3, "~~~\n"),
                Edit::replace(6, 8, "<!--"),
            )],
            short,
        )
        .unwrap();
        check_trace(
            "<!--\nbody\n",
            &[FuzzStep::Lone(Edit::replace(0, 4, "<?xx"))],
            short,
        )
        .unwrap();
    }

    // Split delimiter run across piece border in `old_tree` (`Deep==$` | `$tain`) broken at
    // the piece border (`$tai` -> `` ` ``) must include the prior fused prefix piece in `touched_parts`!
    check_trace(
        "> - > 1. Deep container\n\n```ts\nconst x = 1;\n```\n",
        &[
            FuzzStep::Dual(Edit::replace(13, 14, "=="), Edit::replace(32, 35, "]")),
            FuzzStep::Lone(Edit::replace(1, 3, "# ")),
            FuzzStep::Lone(Edit::replace(28, 28, "👨\u{200d}👩\u{200d}👧\u{200d}👦")),
            FuzzStep::Lone(Edit::replace(23, 27, "\n\n")),
            FuzzStep::Lone(Edit::replace(23, 24, "\\\"")),
            FuzzStep::Dual(
                Edit::replace(15, 18, "$$"),
                Edit::replace(34, 45, "::: box\ninner\n:::\n"),
            ),
            FuzzStep::Lone(Edit::replace(44, 46, "[@a ")),
            FuzzStep::Lone(Edit::replace(16, 20, "`")),
        ],
        true,
    )
    .unwrap();

    // Multi-piece `TableCell` (`ElemState::default().aux == NONE_LINK`) with an inline citation
    // `@b` on a later piece must never alias `aux.texts[0]` on piece 0 when woken by a neighbor edit!
    let wide_cell_doc = format!(
        ":::\n| - |\n{} @b; {}\nnext row\n",
        "word ".repeat(30),
        "tail ".repeat(30)
    );
    check_trace(
        &wide_cell_doc,
        &[
            FuzzStep::Lone(Edit::replace(0, 0, "[t](u \"\n\n")),
            FuzzStep::Lone(Edit::replace(
                wide_cell_doc.len() + 9,
                wide_cell_doc.len() + 9,
                ":::box\ninner\n:::\n",
            )),
        ],
        true,
    )
    .unwrap();

    // Flipping `Kind::Definition.compact` (`ShellField::Tight` in `ContainerDelta`) by inserting or
    // removing a blank line between `DefTerm` and `DefBody` must not over-report `Cause::Structure`
    // on untouched `DefTerm` or `DefBody` tiles (including 2-piece `:   Def\n\r` tiles)!
    for short in [false, true] {
        check_trace(
            "*x ^[n w0~Term\n:   Def\n\r after\n",
            &[
                FuzzStep::Lone(Edit::replace(12, 14, "## Head {#id}\n")),
                FuzzStep::Lone(Edit::replace(26, 27, "")),
            ],
            short,
        )
        .unwrap();
        let wide_term = format!("{}Term\n:   Def\n\r after\n", "word ".repeat(20));
        let sep_at = wide_term.find('\n').unwrap() + 1;
        check_trace(
            &wide_term,
            &[
                FuzzStep::Lone(Edit::replace(sep_at, sep_at, "\n")),
                FuzzStep::Lone(Edit::replace(sep_at, sep_at + 1, "")),
            ],
            short,
        )
        .unwrap();

        // Containers that retain continued tail blank lines (`DirectiveContainer` and `BlockQuote`,
        // unlike `Footnote`) must keep their `line_no_eol` span in `block_bounds_at` and
        // `container_bounds` when closed by an outer `DefBody` ending before EOF.
        check_trace(
            "---\ntitle: Seed\n---\n\n# Intro\n\nParagraph [id].\n\n[id]: /home\n",
            &[
                FuzzStep::Lone(Edit::replace(0, 24, "Term\n:   Def\n")),
                FuzzStep::Dual(
                    Edit::replace(7, 8, ":::box\ninner\n:::\n"),
                    Edit::replace(19, 19, "\\\""),
                ),
                FuzzStep::Lone(Edit::replace(12, 12, "```\n\n")),
            ],
            short,
        )
        .unwrap();
        check_trace(
            "Term\n: > a\n  >   \nx\n",
            &[FuzzStep::Lone(Edit::replace(15, 16, "    "))],
            short,
        )
        .unwrap();
        check_trace(
            "Term\n: [^a]: body\n      \nx\n",
            &[FuzzStep::Lone(Edit::replace(18, 20, "    "))],
            short,
        )
        .unwrap();

        // Parser-internal marker variants (```` ``` ```` vs `~~~`, `$$` vs `\\[`, `---` vs `***`,
        // `-` vs `*` on a 1-tile list, and `"  \n"` vs `"\t \n"` on a blank line) that leave
        // `tile_nodes` and `tile_tokens` identical must report `Cause::Text` only, never `Cause::Structure`.
        check_trace(
            "> ```\n\n~",
            &[FuzzStep::Lone(Edit::replace(2, 5, "~~~\n"))],
            short,
        )
        .unwrap();
        check_trace(
            "$$\n\nx\n",
            &[FuzzStep::Lone(Edit::replace(0, 2, "\\["))],
            short,
        )
        .unwrap();
        check_trace(
            "---\n",
            &[FuzzStep::Lone(Edit::replace(0, 3, "***"))],
            short,
        )
        .unwrap();
        check_trace("- a\n", &[FuzzStep::Lone(Edit::replace(0, 1, "*"))], short).unwrap();
        check_trace(
            "a\n  \nb\n",
            &[FuzzStep::Lone(Edit::replace(2, 4, "\t "))],
            short,
        )
        .unwrap();
        check_trace(
            "",
            &[
                FuzzStep::Lone(Edit::replace(0, 0, " ")),
                FuzzStep::Lone(Edit::replace(0, 0, "> ```\n")),
            ],
            short,
        )
        .unwrap();
        check_trace(
            "",
            &[
                FuzzStep::Lone(Edit::replace(0, 0, "#id#\n")),
                FuzzStep::Lone(Edit::replace(0, 0, "\n\n[id]: /url \"title\"\n\n")),
            ],
            short,
        )
        .unwrap();
        check_trace(
            "a\n \r\nb\n",
            &[FuzzStep::Lone(Edit::replace(3, 4, " "))],
            short,
        )
        .unwrap();
        check_trace(
            "a\n\n ",
            &[FuzzStep::Lone(Edit::replace(3, 3, "\n\n[^fn]: note\n\n"))],
            short,
        )
        .unwrap();
        check_trace(
            "```\nab\n```\n",
            &[FuzzStep::Lone(Edit::replace(4, 6, "a\n"))],
            short,
        )
        .unwrap();
        let wide_pad_a: String = (0..120).map(|i| format!("w{i} ")).collect();
        let wide_pad_b: String = (120..260).map(|i| format!("w{i} ")).collect();
        let veil_src = format!("lead {wide_pad_a}mid {wide_pad_b}1,2,3,\"k\":4, tail\n");
        let mid_at = 5 + wide_pad_a.len();
        let close_at = mid_at + 100;
        check_trace(
            &veil_src,
            &[
                FuzzStep::Lone(Edit::replace(mid_at, mid_at, "[t](u \"")),
                FuzzStep::Lone(Edit::replace(close_at, close_at, "``` ")),
                FuzzStep::Lone(Edit::replace(5, 5, "```")),
            ],
            short,
        )
        .unwrap();
        check_trace(
            "  @k.ex.am \n[[id]n]\ne\u{301}@a```\n \"title\"\\\\[]{.c}: n~~ot|e text\n\nf\n",
            &[FuzzStep::Lone(Edit::replace(42, 44, "猫"))],
            short,
        )
        .unwrap();
        for mode in [false, short] {
            let esc_tick_doc = format!("{}\\```b``{}\n", "+".repeat(1021), "+".repeat(2000));
            check_trace(
                &esc_tick_doc,
                &[
                    FuzzStep::Lone(Edit::delete(1021, 1022)),
                    FuzzStep::Lone(Edit::insert(1021, "\\")),
                ],
                mode,
            )
            .unwrap();
            let esc_em_doc = format!("{}\\***b**{}\n", "+".repeat(1021), "+".repeat(2000));
            check_trace(
                &esc_em_doc,
                &[
                    FuzzStep::Lone(Edit::delete(1021, 1022)),
                    FuzzStep::Lone(Edit::insert(1021, "\\")),
                ],
                mode,
            )
            .unwrap();
            let esc_plain_tick_doc = format!("{}\\```b``{}\n", "a".repeat(1021), "a".repeat(2000));
            check_trace(
                &esc_plain_tick_doc,
                &[
                    FuzzStep::Lone(Edit::delete(1021, 1022)),
                    FuzzStep::Lone(Edit::insert(1021, "\\")),
                ],
                mode,
            )
            .unwrap();
            for lead_n in 32..56 {
                let split_strong_doc =
                    format!("{} **hello** {}\n", "w".repeat(lead_n), "z".repeat(80));
                check_trace(
                    &split_strong_doc,
                    &[FuzzStep::Lone(Edit::insert(lead_n + 4, "!"))],
                    mode,
                )
                .unwrap();
            }
        }
        let split_cell_doc = format!(
            "| {} | *bold* {} | tail |\n|:---|:---:|---:|\n",
            "a".repeat(1100),
            "b".repeat(1100)
        );
        let sess = Session::open(&split_cell_doc, DialectProfile::core()).unwrap();
        let snap = sess.snapshot();
        assert_eq!(snap.cell_column_at(0, 0), None);
        for probe in [1usize, 2, 512, 1101, 1102] {
            assert_eq!(snap.cell_column_at(0, probe), Some(0), "probe={probe}");
        }
        assert_eq!(snap.cell_column_at(0, 1103), None);
        for probe in [1104usize, 1106, 1112, 1800, 2212] {
            assert_eq!(snap.cell_column_at(0, probe), Some(1), "probe={probe}");
        }
        assert_eq!(snap.cell_column_at(0, 2213), None);
        assert_eq!(snap.cell_column_at(0, 2215), Some(2));
        check_trace(
            &split_cell_doc,
            &[FuzzStep::Lone(Edit::insert(2, "z"))],
            short,
        )
        .unwrap();
    }
}

#[test]
fn round_three_incremental_and_seam_cases() {
    // 1a & 1b: Fresh `parse()` and `Session` across CDC piece boundaries.
    let esc_no_eol = format!("{}\\```b``{}", "+".repeat(1021), "+".repeat(2000));
    assert_eq!(
        markdown_core::parse(&esc_no_eol),
        baseline_parse(&esc_no_eol)
    );

    let nested_cite_seam = format!(
        "{}[[{}@k{}]({}@k]{}",
        "+".repeat(2358),
        "+".repeat(16),
        "+".repeat(59),
        "+".repeat(10),
        "+".repeat(27)
    );
    assert_eq!(
        markdown_core::parse(&nested_cite_seam),
        baseline_parse(&nested_cite_seam)
    );

    for short in [false, true] {
        let cite_snap = open(&nested_cite_seam, DialectProfile::core(), short).snapshot();
        assert_eq!(
            cite_snap.materialize_ast(),
            baseline_parse(&nested_cite_seam)
        );
        checks::check_nodes(&nested_cite_seam, &cite_snap);
        checks::check_tokens(&nested_cite_seam, &cite_snap);

        // 2a: Citation floor-probe metadata across incremental edit.
        check_trace(
            "[==p\n@e\n:\n^==[][]",
            &[FuzzStep::Lone(Edit::insert(17, "]"))],
            short,
        )
        .unwrap();

        // 2b: Multiline reference definition escaped quote completion.
        check_trace(
            "[d]:l \"\n[",
            &[FuzzStep::Lone(Edit::insert(7, "\\\""))],
            short,
        )
        .unwrap();

        // 2c: Reference definition formed after unclosed HTML comment inside list item.
        check_trace(
            "- <!--\n[}\n",
            &[FuzzStep::Lone(Edit::insert(10, "]:u"))],
            short,
        )
        .unwrap();

        // 2d: Pierced container opening-line trailing space and `block_bounds_at(0)`.
        check_trace("a: - \n ", &[FuzzStep::Lone(Edit::insert(1, "\n"))], short).unwrap();
        let mut sess_d = open("a: - \n ", DialectProfile::core(), short);
        let (snap_d, _) = sess_d
            .submit_edits(sess_d.revision(), &[Edit::insert(1, "\n")])
            .unwrap();
        assert_eq!(snap_d.block_bounds_at(0), Some(Bounds::new(0, 6)));

        // 3a: Multi-tile ListItem task status deletion updates all tiles reading outer ListItem shell.
        for (lo, hi) in [(6usize, 8usize), (7usize, 9usize)] {
            check_trace(
                "- 1. [x] c\n😀",
                &[FuzzStep::Lone(Edit::delete(lo, hi))],
                short,
            )
            .unwrap();
            let mut sess_a = open("- 1. [x] c\n😀", DialectProfile::core(), short);
            let (snap_a, diff_a) = sess_a
                .submit_edits(sess_a.revision(), &[Edit::delete(lo, hi)])
                .unwrap();
            assert_eq!(snap_a.tile_count(), 2);
            assert_eq!(diff_a.tiles.len(), 2, "lo={lo} hi={hi}: {:?}", diff_a.tiles);
        }

        // 3b: Surviving tiles whose lowered AST, LeafPiece, and Tokens are unchanged emit no false Cause::Structure.
        let non_struct_cases: &[(&str, usize, usize, &str)] = &[
            (" i``` f```", 5, 6, "\n"),
            ("```st\n\r ", 3, 6, "!["),
            ("[d]: ]", 4, 5, "\n"),
            (">```\n~", 4, 6, "\r"),
        ];
        for &(src, start, end, txt) in non_struct_cases {
            check_trace(
                src,
                &[FuzzStep::Lone(Edit::replace(start, end, txt))],
                short,
            )
            .unwrap();
            let mut sess_b = open(src, DialectProfile::core(), short);
            let (_, diff_b) = sess_b
                .submit_edits(sess_b.revision(), &[Edit::replace(start, end, txt)])
                .unwrap();
            assert!(!diff_b.tiles.is_empty(), "src={src:?}: {:?}", diff_b.tiles);
            assert!(
                !diff_b.tiles[0].causes.has(Cause::Structure),
                "unexpected Cause::Structure on {src:?} ({start}..{end} -> {txt:?}): {:?}",
                diff_b.tiles
            );
        }

        // 4a: Padded trailing `TableCell` bounds & `cell_column_at` when `\n\n` shares the row tail piece.
        check_trace(
            "| c1 | c2 |\n| - | - |\n| v1 | v2 |\nx+^[@a 1abcde#id <!-- xi==nopqrstuvwxyz0123456789\n\n[^fn]: note\n",
            &[FuzzStep::Lone(Edit::insert(41, "{.cls} "))],
            short,
        )
        .unwrap();

        // 4b: Top-level `FoldedVeilSubtree` unveiling across `SwitchProfile` and line-start whitespace.
        let veil_doc = format!(
            "*x ```\n{}::: box\ninner\n:::\n {} ![[embed.png]] {} ``` e*\n",
            "w1234 ".repeat(40),
            "w5678 ".repeat(12),
            "w9012 ".repeat(40),
        );
        check_trace(
            &veil_doc,
            &[
                FuzzStep::SwitchProfile(2),
                FuzzStep::SwitchProfile(0),
                FuzzStep::Lone(Edit::insert(15, "```\n")),
            ],
            short,
        )
        .unwrap();

        // 4c: `next_active_inline_piece` `!all_plain_prose` monoid homomorphism inside multi-piece `Cite`.
        let cite_doc = format!(
            "@k [{} @kd {}] {}\n",
            "word ".repeat(80),
            "word ".repeat(60),
            "word ".repeat(10),
        );
        let cite_pos = cite_doc.len() - 75;
        check_trace(
            &cite_doc,
            &[
                FuzzStep::Lone(Edit::replace(cite_pos, cite_pos + 3, "e\u{301}")),
                FuzzStep::Lone(Edit::replace(15, 18, "1. ")),
            ],
            short,
        )
        .unwrap();
    }
}

#[test]
fn seam_construct_set_matches_baseline() {
    let snippets: &[&str] = &[
        "[[p @k s](u @k]",
        "[@a [p. 4]; [[@b](x @c]]",
        "\\```b``",
        "\\***b**",
        "\\~~~b~~",
        "\\==b==",
        "[label *em*](https://ex.am \"t\")",
        "![alt](pic.avif){.cls #id k=\"v\"}",
        "![[note|alias]]",
        "`` a ` b ``",
        "$x + 1$",
        "$$a + b$$",
        "<https://ex.am/a>",
        "user.name+1@ex.am",
        "@#sec-id#",
    ];
    for &pad_ch in &["+", "a"] {
        for &snippet in snippets {
            // 1. Short CDC mode (~32..64-byte piece seams): slide across every offset 0..48.
            for lead_n in 0..48usize {
                let full = format!("{}{snippet}{}", pad_ch.repeat(lead_n), pad_ch.repeat(64));
                let expected = baseline_parse(&full);
                let open_snap = open(&full, DialectProfile::core(), true).snapshot();
                assert_eq!(
                    open_snap.materialize_ast(),
                    expected,
                    "short seam mismatch pad={pad_ch:?} lead={lead_n} snippet={snippet:?}"
                );
            }
            // 2. Default CDC mode (~512..1024-byte piece seams): slide across 1004..1036.
            for step_i in 0..=16usize {
                let lead_n = 1004 + step_i * 2;
                let full = format!("{}{snippet}{}", pad_ch.repeat(lead_n), pad_ch.repeat(1100));
                let expected = baseline_parse(&full);
                assert_eq!(
                    markdown_core::parse(&full),
                    expected,
                    "default parse seam mismatch pad={pad_ch:?} lead={lead_n} snippet={snippet:?}"
                );
            }
        }
    }
}

#[test]
fn omit_skeleton_and_wide_quoted_holes_hold() {
    // 1. OmitText vs Full structural identity on anchor attachment, HTML comments, topics, and frontmatter.
    let cases: &[&str] = &[
        "## Heading {#first}\n\n#second#\n",
        "a\nb {#c}\n---\n",
        "[span]{#id .cls} [span]{.cls#notid} `code`{#cid .cls}\n",
        "- #item_id# {#attr_id}\n",
        "<!-- sole comment -->\n",
        "<!-- multi\nline\ncomment -->\n",
        "---\ntitle: hello\n---\n\n#topic and [[Note]]{.\tliteral} ![[Note|20x30]]{width=50%}\n",
    ];
    for &doc in cases {
        let session = open(doc, DialectProfile::core(), true);
        let snap = session.snapshot();
        assert_eq!(
            snap.materialize_ast(),
            baseline_parse(doc),
            "AST on {doc:?}"
        );
        checks::check_nodes(doc, &snap);
        checks::check_tokens(doc, &snap);
    }

    // 2. Uncapped container-prefix hole horizon (> 20 KB and > 30 pieces inside nested blockquotes)
    //    across code spans, HTML comments, inline formulas, and autolinks.
    let mut quoted_body = String::new();
    for line_idx in 0..400usize {
        quoted_body.push_str(&format!(
            "> > segment_{line_idx:03}_alpha_beta_delta_epsilon_zeta_eta_theta\n"
        ));
    }
    assert!(quoted_body.len() > 20_000);

    let wide_code = format!("> > ``start\n{quoted_body}> > end``\n");
    let wide_comment = format!("> > <!-- start\n{quoted_body}> > end -->\n");
    let wide_formula = format!("> > $start\n{quoted_body}> > end$\n");
    let mut wide_url = String::from("> > https://example.com/");
    for idx in 0..950usize {
        wide_url.push_str(&format!("path_{idx:03}_segment_value/"));
    }
    wide_url.push_str("\n> > after\n");

    for doc in [&wide_code, &wide_comment, &wide_formula, &wide_url] {
        assert!(doc.len() > 20_000);
        let session = Session::open(doc, DialectProfile::core()).expect("open wide quoted");
        let snap = session.snapshot();
        assert!(snap.piece_count() >= 16);
        assert_eq!(snap.materialize_ast(), baseline_parse(doc));
        checks::check_nodes(doc, &snap);
        checks::check_tokens(doc, &snap);
    }
}

#[test]
fn veiled_middle_piece_clears_prior_cross_delim_opener() {
    let prev_doc =
        "e*猫 1. n) l](\nu`\ne|#*e*[l](u)  > q\n -*e*  |> 1. 1. n\n\n*e* 猫猫`c` q\n# h- |\n |\n# h q`c`猫\n";
    let needle = " 1. n\n\n*e*";
    let cut_at = prev_doc.find(needle).expect("needle");
    let cut_end = cut_at + needle.len();
    for short in [false, true] {
        check_trace(
            prev_doc,
            &[
                FuzzStep::Lone(Edit::replace(cut_at, cut_end, "[l](u) ")),
                FuzzStep::Lone(Edit::replace(cut_at, cut_at + "[l](u) ".len(), needle)),
            ],
            short,
        )
        .unwrap();
    }
}

#[test]
fn tail_attributes_and_block_ids_have_no_candidate_or_horizon_caps() {
    let codex_doc = format!("# {{key=\"{}{}\"}}\n", "x{".repeat(4), "b".repeat(1200));
    let wide_quoted = format!(
        "# {} {{key=\"{}{}\" .cls #anc}}\n",
        "word ".repeat(320),
        "x{".repeat(40),
        "b".repeat(1400)
    );
    let wide_squote = format!(
        "# {} {{key='{}{}'}}\n",
        "word ".repeat(300),
        "x{".repeat(32),
        "b".repeat(1200)
    );
    let wide_unquoted = format!(
        "# {} {{key={}{}}}\n",
        "word ".repeat(300),
        "x{".repeat(32),
        "b".repeat(1200)
    );
    let quote_alias = format!(
        "# {} {{a=\" {{b='\"}}{}'}}\n",
        "word ".repeat(300),
        "b".repeat(1200)
    );
    let deep_setext = format!(
        "{}{} {{key=\"{}{}\"}}\n{}===\n",
        "> ".repeat(40),
        "word ".repeat(300),
        "x{".repeat(20),
        "b".repeat(1200),
        "> ".repeat(40),
    );
    let wide_block_id = format!("{} #{}#\n", "word ".repeat(320), "a".repeat(400));
    let adv_dquote = format!("# {} bad }}\n", "{a=\"x".repeat(96));
    let adv_unq = format!("# {} bad }}\n", "{a={b=".repeat(96));

    for doc in [
        &codex_doc,
        &wide_quoted,
        &wide_squote,
        &wide_unquoted,
        &quote_alias,
        &deep_setext,
        &wide_block_id,
        &adv_dquote,
        &adv_unq,
    ] {
        assert_eq!(markdown_core::parse(doc), baseline_parse(doc));
        let session = Session::open(doc, DialectProfile::core()).expect("open tail doc");
        let snap = session.snapshot();
        assert_eq!(snap.materialize_ast(), baseline_parse(doc));
        checks::check_nodes(doc, &snap);
        checks::check_tokens(doc, &snap);
    }

    for doc in [&codex_doc, &wide_quoted, &wide_unquoted, &wide_block_id] {
        let tail_close = doc.len() - 2;
        let mid_pos = doc.len() / 2;
        for short in [false, true] {
            check_trace(
                doc,
                &[
                    FuzzStep::Lone(Edit::delete(tail_close, tail_close + 1)),
                    FuzzStep::Lone(Edit::insert(tail_close, &doc[tail_close..tail_close + 1])),
                    FuzzStep::Lone(Edit::insert(mid_pos, "z")),
                    FuzzStep::Lone(Edit::delete(mid_pos, mid_pos + 1)),
                ],
                short,
            )
            .unwrap();
        }
    }
}

#[test]
fn unicode_label_subhost_email_and_link_wake_invariants() {
    let wide_alt_doc = format!(
        "{}![#标签 1](a.png) ![#标签 说明](a.png) ![😀 1](a.png)\n",
        "word ".repeat(300)
    );
    let cases = [
        "![#标签 1](a.png)\n",
        "![#标签 说明](a.png)\n",
        "![#标签|100x200](a.png)\n",
        "![😀 1](a.png)\n",
        "![😀|80](a.png)\n",
        "![*标签*100](a.png)\n",
        "![*标签*|100](a.png)\n",
        ":x[me@example.com]\n",
        ":x[mail me@example.com]\n",
        ":^[me@example.com]\n",
        ":x[$a$ me@example.com]\n",
        wide_alt_doc.as_str(),
    ];
    for case in cases {
        assert_eq!(markdown_core::parse(case), baseline_parse(case));
        let session = Session::open(case, DialectProfile::core()).expect("open case");
        let snap = session.snapshot();
        assert_eq!(snap.materialize_ast(), baseline_parse(case));
        checks::check_nodes(case, &snap);
        checks::check_tokens(case, &snap);
    }

    let link_doc = "[contact\nme@example.com\n](/u)";
    let close_at = link_doc.find("](/u)").expect("close bracket");
    let dual_doc = "lead\n[\nme@example.com\n](/u)";
    let open_line_at = dual_doc.find("[\n").expect("open line");
    let close_line_at = dual_doc.find("](/u)").expect("close line");
    let ref_doc = "[contact\nme@example.com\n][ref]\n\n[ref]: /u\n";
    let def_at = ref_doc.find("[ref]: /u\n").expect("def line");
    for short in [false, true] {
        check_trace(
            link_doc,
            &[
                FuzzStep::Lone(Edit::delete(0, 1)),
                FuzzStep::Lone(Edit::insert(0, "[")),
                FuzzStep::Lone(Edit::insert(1, "\n\n")),
                FuzzStep::Lone(Edit::delete(1, 3)),
                FuzzStep::Lone(Edit::delete(close_at, close_at + 1)),
                FuzzStep::Lone(Edit::insert(close_at, "]")),
                FuzzStep::Dual(Edit::delete(0, 1), Edit::delete(close_at, close_at + 1)),
                FuzzStep::Dual(Edit::insert(0, "["), Edit::insert(close_at - 1, "]")),
            ],
            short,
        )
        .unwrap();
        check_trace(
            dual_doc,
            &[
                FuzzStep::Dual(
                    Edit::delete(open_line_at, open_line_at + 2),
                    Edit::delete(close_line_at, dual_doc.len()),
                ),
                FuzzStep::Dual(
                    Edit::insert(open_line_at, "[\n"),
                    Edit::insert(close_line_at - 2, "](/u)"),
                ),
            ],
            short,
        )
        .unwrap();
        check_trace(
            ref_doc,
            &[
                FuzzStep::Lone(Edit::delete(def_at, ref_doc.len())),
                FuzzStep::Lone(Edit::insert(def_at, "[ref]: /u\n")),
            ],
            short,
        )
        .unwrap();
        check_trace(
            &wide_alt_doc,
            &[
                FuzzStep::Lone(Edit::insert(10, "x")),
                FuzzStep::Lone(Edit::delete(10, 11)),
            ],
            short,
        )
        .unwrap();
    }

    let short_open_doc = "[😀😀]=$$$1$";
    for short in [false, true] {
        let short_session = open(short_open_doc, DialectProfile::core(), short);
        let short_snap = short_session.snapshot();
        assert_eq!(short_snap.materialize_ast(), baseline_parse(short_open_doc));
        checks::check_nodes(short_open_doc, &short_snap);
        checks::check_tokens(short_open_doc, &short_snap);
    }

    let list_atx_doc = "-\n\n#i";
    let cite_doc = "k [@ko Deep \\| a| b || d \\| e 👦o]()t+1$` ";
    let after_ko = cite_doc.find("@ko").expect("ko") + 3;
    for short in [false, true] {
        check_trace(
            list_atx_doc,
            &[
                FuzzStep::Lone(Edit::insert(list_atx_doc.len(), "# ")),
                FuzzStep::Lone(Edit::delete(list_atx_doc.len(), list_atx_doc.len() + 2)),
            ],
            short,
        )
        .unwrap();
        check_trace(
            cite_doc,
            &[
                FuzzStep::Lone(Edit::insert(after_ko, "`")),
                FuzzStep::Lone(Edit::delete(after_ko, after_ko + 1)),
            ],
            short,
        )
        .unwrap();
    }
}

#[test]
fn split_veiled_suffix_and_atom_opaque_balance_invariants() {
    for pad_len in [
        16usize, 100, 300, 600, 1100, 2050, 3200, 4093, 4300, 5500, 7200, 9000,
    ] {
        let pad_a = "a".repeat(pad_len);
        let pad_b = "b".repeat(pad_len.min(1600));
        let cases = [
            format!("[]{{{pad_a} }}x@y.com"),
            format!("[]{{.{pad_a}}}x@y.com"),
            format!("[]{{k=\"{pad_a} in@side.com \"}}x@y.com"),
            format!("[a](/u \"{pad_a}\") me@example.com"),
            format!("[a](<https://example.com/{pad_a}>) me@example.com"),
            format!("[a](/{pad_a}) me@example.com"),
            format!("![a](/u \"{pad_a}\") me@example.com"),
            format!("![a](<https://example.com/{pad_a}>) me@example.com"),
            format!("![a](/{pad_a}) me@example.com"),
            format!("[](/{pad_a})x@y.com"),
            format!("[](/u \"{pad_a} in@side.com \")x@y.com"),
            format!("![](/{pad_a})x@y.com"),
            format!("![](/u \"{pad_a} in@side.com \")x@y.com"),
            format!(":x[{pad_b}]{{.{pad_a} }}x@y.com"),
            format!(":x{{.{pad_a} }}x@y.com"),
        ];
        for doc in &cases {
            let expected = baseline_parse(doc);
            for short in [false, true] {
                if short && pad_len > 2050 {
                    continue;
                }
                let session = open(doc, DialectProfile::core(), short);
                let snap = session.snapshot();
                assert_eq!(
                    snap.materialize_ast(),
                    expected,
                    "len={pad_len} short={short}"
                );
                checks::check_nodes(doc, &snap);
                checks::check_tokens(doc, &snap);
            }
        }
    }

    for doc in [
        "[a]{id}".to_string(),
        "[a]{idx}".to_string(),
        "[a]{.cls id}".to_string(),
        "[a]{id .cls}".to_string(),
        "[a]{#anc}".to_string(),
        format!("[a]{{{} id {} }}", ".c ".repeat(400), ".d ".repeat(400)),
        "*a*{id}".to_string(),
        "*a*{idx}".to_string(),
        ":x[a]{id}".to_string(),
    ] {
        for short in [false, true] {
            let session = open(&doc, DialectProfile::core(), short);
            let snap = session.snapshot();
            assert_eq!(snap.materialize_ast(), baseline_parse(&doc));
            checks::check_nodes(&doc, &snap);
            checks::check_tokens(&doc, &snap);
        }
    }

    for short in [false, true] {
        let char_ref_doc = "&amp; x@y.com";
        let session = open(char_ref_doc, DialectProfile::core(), short);
        let snap = session.snapshot();
        assert_eq!(snap.materialize_ast(), baseline_parse(char_ref_doc));
        checks::check_nodes(char_ref_doc, &snap);
        checks::check_tokens(char_ref_doc, &snap);
    }

    for short in [false, true] {
        for base in ["-->", "--->", "!--->", "--!--->"] {
            check_trace(
                base,
                &[
                    FuzzStep::Lone(Edit::insert(0, "<!--")),
                    FuzzStep::Lone(Edit::delete(0, 4)),
                ],
                short,
            )
            .unwrap();
        }
    }

    let pad_a = "a".repeat(4500);
    let flip_doc = format!("[label](/{{{pad_a} }})x@y.com");
    let open_sfx_at = flip_doc.find("(/{").expect("open suffix");
    check_trace(
        &flip_doc,
        &[
            FuzzStep::Dual(
                Edit::delete(open_sfx_at, open_sfx_at + 2),
                Edit::delete(flip_doc.len() - 8, flip_doc.len() - 7),
            ),
            FuzzStep::Dual(
                Edit::insert(open_sfx_at, "(/"),
                Edit::insert(flip_doc.len() - 10, ")"),
            ),
        ],
        false,
    )
    .unwrap();

    let split_plus_lead = format!("{} [{}", "a-b ".repeat(27), "+".repeat(2258));
    let split_plus_at = split_plus_lead.len();
    let split_plus_doc = format!("{split_plus_lead}{}}}é", "+".repeat(1737));
    check_trace(
        &split_plus_doc,
        &[
            FuzzStep::Lone(Edit::insert(split_plus_at, "[")),
            FuzzStep::Lone(Edit::delete(split_plus_at, split_plus_at + 1)),
        ],
        false,
    )
    .unwrap();

    let dir_doc = format!("$:x[k=v {}{}]", "k=v ".repeat(128), "+".repeat(1016));
    check_trace(
        &dir_doc,
        &[
            FuzzStep::Lone(Edit::replace(7, 8, "@k")),
            FuzzStep::Lone(Edit::replace(7, 9, " ")),
        ],
        false,
    )
    .unwrap();

    let id_lead = format!("[]{{{}", "#i ".repeat(111));
    let id_at = id_lead.len();
    let id_doc = format!("{id_lead}#i{} }}x@y", " #i".repeat(398));
    check_trace(
        &id_doc,
        &[
            FuzzStep::Lone(Edit::replace(id_at, id_at + 2, "#t")),
            FuzzStep::Lone(Edit::replace(id_at, id_at + 2, "#i")),
        ],
        false,
    )
    .unwrap();
}
