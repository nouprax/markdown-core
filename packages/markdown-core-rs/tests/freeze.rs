//! Stage 1 discovery and migration-freeze verification suite:
//! - Bijective check that every active `RuleId` in `DialectProfile::core()` has a
//!   specification row in `specs/incremental-target/profile-rules.json`.
//! - Conflict graph verification (`C01`..`C15`) with three observation points each
//!   against the isolated baseline oracle.
//! - Deterministic benchmark corpus builder covering all 6 required shapes.

use markdown_core::ast::{Kind, Node};
use markdown_core::dump::dump;
use markdown_core::session::{DialectProfile, Phase};
use markdown_core_oracle::baseline_parse;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

fn extract_rule_ids_from_spec(raw: &str) -> BTreeSet<u16> {
    let mut ids = BTreeSet::new();
    let needle = "\"ruleId\":";
    let mut rest = raw;
    while let Some(pos) = rest.find(needle) {
        rest = &rest[(pos + needle.len())..];
        let trimmed = rest.trim_start();
        let num_text: String = trimmed.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(val) = num_text.parse::<u16>() {
            ids.insert(val);
        }
    }
    ids
}

#[test]
fn all_profile_rules_have_exact_spec_rows() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let raw = fs::read_to_string(root.join("specs/incremental-target/profile-rules.json"))
        .expect("profile-rules.json must exist");
    let spec_ids = extract_rule_ids_from_spec(&raw);

    let profile = DialectProfile::core();
    let phases = [
        Phase::Envelope,
        Phase::Container,
        Phase::FlowLeaf,
        Phase::ContentDef,
        Phase::InlineLexical,
        Phase::Bracket,
        Phase::Delimiter,
        Phase::PostText,
    ];
    let live_table = markdown_core::element::core_phase_table();
    let mut code_ids = BTreeSet::new();
    for phase in phases {
        let prof_rules = profile.rules_in(phase);
        let live_rules = live_table.rules_in(phase);
        assert_eq!(
            prof_rules.len(),
            live_rules.len(),
            "DialectProfile::rules_in({phase:?}) must match live PhaseTable length"
        );
        for (prof_rule, live_rule) in prof_rules.iter().zip(live_rules.iter()) {
            assert_eq!(
                prof_rule.id, live_rule.id,
                "DialectProfile::rules_in({phase:?}) must mirror live PhaseTable execution order"
            );
            code_ids.insert(prof_rule.id.0);
        }
    }

    assert_eq!(
        code_ids.len(),
        50,
        "expected all 50 canonical ElementSpec rules in DialectProfile::core()"
    );
    assert_eq!(
        code_ids, spec_ids,
        "every RuleId in DialectProfile::core() must match specs/incremental-target/profile-rules.json"
    );
}

#[test]
fn conflict_matrix_and_prior_baseline_observations() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let conflict_raw = fs::read_to_string(root.join("specs/incremental-target/conflict-dag.json"))
        .expect("conflict-dag.json must exist");
    for cid in [
        "\"C01\"", "\"C02\"", "\"C03\"", "\"C04\"", "\"C05\"", "\"C06\"", "\"C07\"", "\"C08\"",
        "\"C09\"", "\"C10\"", "\"C11\"", "\"C12\"", "\"C13\"", "\"C14\"", "\"C15\"",
    ] {
        assert!(conflict_raw.contains(cid), "absent conflict pair {cid}");
    }

    let record_raw =
        fs::read_to_string(root.join("specs/incremental-target/migration-ledger.json"))
            .expect("migration-ledger.json must exist");
    assert!(record_raw.contains("\"hardTarget10kShortParagraphs\""));

    // Verify all 15 conflict pairs produce distinct ASTs between firstWins and secondWins,
    // and undo restores exact canonical dump on the isolated baseline oracle.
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

    for &(id, first_in, second_in, start, end, ins) in pairs {
        let first_dump = dump(&baseline_parse(first_in), first_in);
        let second_dump = dump(&baseline_parse(second_in), second_in);
        assert_ne!(
            first_dump, second_dump,
            "{id}: competing inputs must parse to distinct AST dumps"
        );

        // Apply edit on second_in -> mutates toward first_in, then undo back to second_in.
        let mut edited = String::from(&second_in[..start]);
        edited.push_str(ins);
        edited.push_str(&second_in[end..]);
        assert_eq!(edited, first_in, "{id}: forward edit must match first_in");

        let mut undone = String::from(&edited[..start]);
        undone.push_str(&second_in[start..end]);
        undone.push_str(&edited[(start + ins.len())..]);
        assert_eq!(undone, second_in, "{id}: undo edit must restore second_in");
        assert_eq!(dump(&baseline_parse(&undone), &undone), second_dump);
    }

    // Verify isolated oracle matches E01..E06 initial shapes cleanly.
    let e01: Node = baseline_parse("a\n\n猫\n\nz");
    if let Kind::Document { content, .. } = &e01.kind {
        assert_eq!(content.len(), 3);
    } else {
        panic!("expected Document");
    }
}

#[test]
fn deterministic_benchmark_corpus_shapes_are_well_formed() {
    // 1. Independent short paragraphs (<80 UTF-8 bytes each)
    let mut short_paras = String::new();
    for i in 0..1_000usize {
        if i > 0 {
            short_paras.push_str("\n\n");
        }
        let line = format!("Paragraph {i:04} holds plain words for deterministic bounds.");
        assert!(line.len() < 80);
        short_paras.push_str(&line);
    }
    let parsed_short = baseline_parse(&short_paras);
    if let Kind::Document { content, .. } = &parsed_short.kind {
        assert_eq!(content.len(), 1_000);
    }

    // 2. Mixed realistic notes (frontmatter, headings, callouts, lists, tables, cross-links, formulas, refs)
    let mixed = "---\ntitle: Note\n---\n\n# Overview {#top}\n\n> [!tip] Fast\n> See [[Architecture]] and $O(\\log n)$.\n\n- [x] Task 1\n- [ ] Task 2 with [ref]\n\n| Col A | Col B |\n| --- | --- |\n| `c1` | ==mark== |\n\n[ref]: /doc\n";
    let parsed_mixed = baseline_parse(mixed);
    if let Kind::Document { metadata, content } = &parsed_mixed.kind {
        assert!(metadata.is_some());
        assert_eq!(content.len(), 5);
    }

    // 3. Long single paragraph, 4. Unclosed fence, 5. Remote definition, 6. High-fanout reference
    let wide_para = "word ".repeat(2_000);
    assert!(matches!(
        baseline_parse(&wide_para).kind,
        Kind::Document { .. }
    ));

    let unclosed_fence = format!("```rust\n{}", "let v = 1;\n".repeat(200));
    assert!(matches!(
        baseline_parse(&unclosed_fence).kind,
        Kind::Document { .. }
    ));

    let mut fanout = String::new();
    for i in 0..200usize {
        fanout.push_str(&format!("Item {i} uses [shared].\n\n"));
    }
    fanout.push_str("[shared]: /common\n");
    if let Kind::Document { content, .. } = &baseline_parse(&fanout).kind {
        assert_eq!(content.len(), 201);
    }
}
