//! Executable target contract suite (E01-E11 and W01-W02).
//!
//! Keeps `SpecExpected`, `PriorObserved`, `NewFullActual`, and `IncActual`
//! strictly distinct, explains expected outcomes without invoking the prior
//! parser, validates `DialectProfile` order invariants, and drives
//! `DocumentSession` through every locked target fixture.

use markdown_core::ast::{Bounds, Destination, Kind, Node};
use markdown_core::session::{
    CustomInlineMatch, DialectProfile, DocumentSession, Edit, Feature, Phase, ProfileBuilder,
    ProfileError, Revision, RuleId, RuleSpec, SessionError,
};
use std::fs;
use std::path::Path;

/// Hand-locked specification expectation (never produced by running a parser).
#[derive(Clone, Debug, Eq, PartialEq)]
struct SpecExpected {
    doc_span: Bounds,
    blocks: Vec<BlockExpect>,
}

/// Observation recorded from the pre-rewrite batch parser (Stage 1+ comparison only).
#[allow(dead_code)]
#[derive(Clone, Debug, Eq, PartialEq)]
struct PriorObserved {
    doc_span: Bounds,
    blocks: Vec<BlockExpect>,
}

/// Fresh full parse produced by opening a clean `DocumentSession`.
#[derive(Clone, Debug, Eq, PartialEq)]
struct NewFullActual {
    doc_span: Bounds,
    blocks: Vec<BlockExpect>,
}

/// Incremental snapshot produced by `DocumentSession::submit_edits`.
#[derive(Clone, Debug, Eq, PartialEq)]
struct IncActual {
    doc_span: Bounds,
    blocks: Vec<BlockExpect>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum BlockExpect {
    Paragraph {
        span: Bounds,
        inlines: Vec<InlineExpect>,
    },
    Heading {
        level: u8,
        span: Bounds,
        inlines: Vec<InlineExpect>,
    },
    CodeBlock {
        span: Bounds,
        fenced: bool,
        closed: bool,
        literal: String,
    },
    Callout {
        span: Bounds,
        children: Vec<BlockExpect>,
    },
    Reference {
        span: Bounds,
        label: String,
        url: String,
    },
    Other {
        span: Bounds,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum InlineExpect {
    Text {
        span: Bounds,
        literal: String,
    },
    SoftBreak {
        span: Bounds,
    },
    Code {
        span: Bounds,
        literal: String,
    },
    Emphasis {
        span: Bounds,
        children: Vec<InlineExpect>,
    },
    Link {
        span: Bounds,
        ref_label: Option<String>,
        url: Option<String>,
        children: Vec<InlineExpect>,
    },
    CrossLink {
        span: Bounds,
        path: String,
        anchor: Option<String>,
        label: Option<String>,
    },
    Other {
        span: Bounds,
    },
}

fn map_inline(node: &Node) -> InlineExpect {
    match &node.kind {
        Kind::Text { literal } => InlineExpect::Text {
            span: node.span,
            literal: literal.clone(),
        },
        Kind::SoftBreak => InlineExpect::SoftBreak { span: node.span },
        Kind::Code { literal } => InlineExpect::Code {
            span: node.span,
            literal: literal.clone(),
        },
        Kind::Emphasis { content } => InlineExpect::Emphasis {
            span: node.span,
            children: content.iter().map(map_inline).collect(),
        },
        Kind::Link { dest, content, .. } => {
            let (ref_label, url) = match dest {
                Destination::Reference(id) => (Some(id.clone()), None),
                Destination::Url(u) => (None, Some(u.clone())),
                Destination::Cross { .. } => (None, None),
            };
            InlineExpect::Link {
                span: node.span,
                ref_label,
                url,
                children: content.iter().map(map_inline).collect(),
            }
        }
        Kind::CrossLink { dest, label } => {
            let (path, anchor) = match dest {
                Destination::Cross { path, anchor } => (path.clone(), anchor.clone()),
                _ => (String::new(), None),
            };
            InlineExpect::CrossLink {
                span: node.span,
                path,
                anchor,
                label: label.clone(),
            }
        }
        _ => InlineExpect::Other { span: node.span },
    }
}

fn map_block(node: &Node) -> BlockExpect {
    match &node.kind {
        Kind::Paragraph { content } => BlockExpect::Paragraph {
            span: node.span,
            inlines: content.iter().map(map_inline).collect(),
        },
        Kind::Heading { level, content } => BlockExpect::Heading {
            level: *level,
            span: node.span,
            inlines: content.iter().map(map_inline).collect(),
        },
        Kind::CodeBlock {
            literal,
            fenced,
            closed,
            ..
        } => BlockExpect::CodeBlock {
            span: node.span,
            fenced: *fenced,
            closed: *closed,
            literal: literal.clone(),
        },
        Kind::Callout { content, .. } => BlockExpect::Callout {
            span: node.span,
            children: content.iter().map(map_block).collect(),
        },
        Kind::Reference { label, dest, .. } => {
            let url = match dest {
                Destination::Url(u) => u.clone(),
                _ => String::new(),
            };
            BlockExpect::Reference {
                span: node.span,
                label: label.clone(),
                url,
            }
        }
        _ => BlockExpect::Other { span: node.span },
    }
}

fn map_doc(doc: &Node) -> (Bounds, Vec<BlockExpect>) {
    match &doc.kind {
        Kind::Document { content, .. } => (doc.span, content.iter().map(map_block).collect()),
        _ => (doc.span, Vec::new()),
    }
}

fn fresh_actual(source: &str, profile: DialectProfile) -> Result<NewFullActual, SessionError> {
    let session = DocumentSession::open(source, profile)?;
    let snap = session.snapshot();
    let ast = snap.materialize_ast();
    let (doc_span, blocks) = map_doc(&ast);
    Ok(NewFullActual { doc_span, blocks })
}

#[test]
fn spec_file_and_profile_invariants_without_old_parser() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let spec_path = root.join("specs/incremental-target/fixtures.json");
    let raw = fs::read_to_string(&spec_path).expect("target fixtures JSON must exist");
    assert!(raw.contains("\"authority\": \"hand-authored-from-written-specs\""));
    for id in [
        "\"E01\"", "\"E02\"", "\"E03\"", "\"E04\"", "\"E05\"", "\"E06\"", "\"E07\"", "\"E08\"",
        "\"E09\"", "\"E10\"", "\"E11\"", "\"W01\"", "\"W02\"",
    ] {
        assert!(raw.contains(id), "absent fixture {id}");
    }

    let e01_initial = "a\n\n猫\n\nz";
    assert_eq!(e01_initial.len(), 9);
    assert_eq!(&e01_initial[3..6], "猫");
    let e01_edited = "a\n\n猫咪\n\nz";
    assert_eq!(e01_edited.len(), 12);
    assert_eq!(&e01_edited[3..9], "猫咪");
    assert_eq!(&e01_edited[11..12], "z");

    let core = DialectProfile::core();
    let cm = DialectProfile::commonmark();
    assert_ne!(core.id(), cm.id());
    assert!(core.has(Feature::CrossLinks));
    assert!(!cm.has(Feature::CrossLinks));

    // 1. Duplicate RuleId must fail.
    let dup = ProfileBuilder::core()
        .register_rule(RuleSpec {
            id: RuleId::CODE_INLINE,
            name: "dup_code",
            phase: Phase::InlineLexical,
            feature: None,
            starters: b"`",
            before: Vec::new(),
            after: Vec::new(),
            requires: Vec::new(),
            can_interrupt_paragraph: false,
            schema_version: 1,
            custom_inline: None,
        })
        .build();
    assert_eq!(
        dup.unwrap_err(),
        ProfileError::DuplicateRule(RuleId::CODE_INLINE)
    );

    // 2. Absent required rule must fail.
    let absent_res = ProfileBuilder::core()
        .set_feature(Feature::Footnotes, false)
        .register_rule(RuleSpec {
            id: RuleId(900),
            name: "needs_footnote",
            phase: Phase::InlineLexical,
            feature: None,
            starters: b"~",
            before: Vec::new(),
            after: Vec::new(),
            requires: vec![RuleId::FOOTNOTE_DEF],
            can_interrupt_paragraph: false,
            schema_version: 1,
            custom_inline: None,
        })
        .build();
    assert_eq!(
        absent_res.unwrap_err(),
        ProfileError::AbsentRequired {
            rule: RuleId(900),
            absent: RuleId::FOOTNOTE_DEF,
        }
    );

    // 3. Order loop must fail.
    let looped = ProfileBuilder::core()
        .register_rule(RuleSpec {
            id: RuleId(901),
            name: "loop_a",
            phase: Phase::InlineLexical,
            feature: None,
            starters: b"?",
            before: vec![RuleId(902)],
            after: Vec::new(),
            requires: Vec::new(),
            can_interrupt_paragraph: false,
            schema_version: 1,
            custom_inline: None,
        })
        .register_rule(RuleSpec {
            id: RuleId(902),
            name: "loop_b",
            phase: Phase::InlineLexical,
            feature: None,
            starters: b"?",
            before: vec![RuleId(901)],
            after: Vec::new(),
            requires: Vec::new(),
            can_interrupt_paragraph: false,
            schema_version: 1,
            custom_inline: None,
        })
        .build();
    assert_eq!(
        looped.unwrap_err(),
        ProfileError::OrderLoop(Phase::InlineLexical)
    );

    // 4. Unordered shared-starter conflict must fail.
    let unordered = ProfileBuilder::core()
        .register_rule(RuleSpec {
            id: RuleId(903),
            name: "unord_a",
            phase: Phase::InlineLexical,
            feature: None,
            starters: b"!",
            before: Vec::new(),
            after: Vec::new(),
            requires: Vec::new(),
            can_interrupt_paragraph: false,
            schema_version: 1,
            custom_inline: None,
        })
        .build();
    assert!(matches!(
        unordered.unwrap_err(),
        ProfileError::UnorderedConflict {
            phase: Phase::InlineLexical,
            byte: b'!',
            ..
        }
    ));
}

#[test]
fn e01_middle_paragraph_text_replacement() {
    let mut session = DocumentSession::open("a\n\n猫\n\nz", DialectProfile::core())
        .expect("E01 open must succeed");
    let old_snap = session.snapshot();
    assert_eq!(old_snap.block_bounds_at(2), Some(Bounds::new(8, 9)));
    let old_first = old_snap.shared_block_addr(0).expect("block 0 addr");
    let old_last = old_snap.shared_block_addr(2).expect("block 2 addr");

    let (new_snap, _diff) = session
        .submit_edits(old_snap.revision(), &[Edit::replace(3, 6, "猫咪")])
        .expect("E01 edit must succeed");

    let spec = SpecExpected {
        doc_span: Bounds::new(0, 12),
        blocks: vec![
            BlockExpect::Paragraph {
                span: Bounds::new(0, 1),
                inlines: vec![InlineExpect::Text {
                    span: Bounds::new(0, 1),
                    literal: "a".to_string(),
                }],
            },
            BlockExpect::Paragraph {
                span: Bounds::new(3, 9),
                inlines: vec![InlineExpect::Text {
                    span: Bounds::new(3, 9),
                    literal: "猫咪".to_string(),
                }],
            },
            BlockExpect::Paragraph {
                span: Bounds::new(11, 12),
                inlines: vec![InlineExpect::Text {
                    span: Bounds::new(11, 12),
                    literal: "z".to_string(),
                }],
            },
        ],
    };

    let (inc_span, inc_blocks) = map_doc(&new_snap.materialize_ast());
    let inc = IncActual {
        doc_span: inc_span,
        blocks: inc_blocks,
    };
    let full = fresh_actual("a\n\n猫咪\n\nz", DialectProfile::core()).unwrap();

    assert_eq!(inc.doc_span, spec.doc_span);
    assert_eq!(inc.blocks, spec.blocks);
    assert_eq!(full.blocks, inc.blocks);

    assert_eq!(old_snap.block_bounds_at(2), Some(Bounds::new(8, 9)));
    assert_eq!(new_snap.shared_block_addr(0), Some(old_first));
    assert_eq!(new_snap.shared_block_addr(2), Some(old_last));
    assert_eq!(new_snap.counters().inline_hosts, 1);
    assert_eq!(new_snap.counters().full_fallbacks, 0);
}

#[test]
fn e02_setext_heading_promotion_and_undo() {
    let mut session = DocumentSession::open("Title\n\nend", DialectProfile::core())
        .expect("E02 open must succeed");
    let s0 = session.snapshot();
    let end_addr = s0.shared_block_addr(1).expect("end block addr");

    let (s1, diff1) = session
        .submit_edits(s0.revision(), &[Edit::insert(6, "---\n")])
        .expect("E02 insert underline");
    let (_, blocks1) = map_doc(&s1.materialize_ast());
    assert_eq!(
        blocks1,
        vec![
            BlockExpect::Heading {
                level: 2,
                span: Bounds::new(0, 9),
                inlines: vec![InlineExpect::Text {
                    span: Bounds::new(0, 5),
                    literal: "Title".to_string(),
                }],
            },
            BlockExpect::Paragraph {
                span: Bounds::new(11, 14),
                inlines: vec![InlineExpect::Text {
                    span: Bounds::new(11, 14),
                    literal: "end".to_string(),
                }],
            },
        ]
    );
    assert_eq!(s1.shared_block_addr(1), Some(end_addr));
    assert!(!diff1.removed_owners.is_empty() || !diff1.replaced_owners.is_empty());
    assert_eq!(
        fresh_actual("Title\n---\n\nend", DialectProfile::core())
            .unwrap()
            .blocks,
        blocks1
    );

    let (s2, _) = session
        .submit_edits(s1.revision(), &[Edit::delete(6, 10)])
        .expect("E02 undo underline");
    let (_, blocks2) = map_doc(&s2.materialize_ast());
    assert_eq!(
        blocks2,
        vec![
            BlockExpect::Paragraph {
                span: Bounds::new(0, 5),
                inlines: vec![InlineExpect::Text {
                    span: Bounds::new(0, 5),
                    literal: "Title".to_string(),
                }],
            },
            BlockExpect::Paragraph {
                span: Bounds::new(7, 10),
                inlines: vec![InlineExpect::Text {
                    span: Bounds::new(7, 10),
                    literal: "end".to_string(),
                }],
            },
        ]
    );
    assert_eq!(s2.shared_block_addr(1), Some(end_addr));
}

#[test]
fn e03_remote_unresolved_reference_activation_and_undo() {
    let mut session = DocumentSession::open("A [id].\n\nend", DialectProfile::core())
        .expect("E03 open must succeed");
    let s0 = session.snapshot();
    let end_inline = s0.shared_inline_addr(1).expect("end inline addr");

    let (s1, _) = session
        .submit_edits(s0.revision(), &[Edit::insert(12, "\n\n[id]: /x")])
        .expect("E03 append ref");
    let (_, blocks1) = map_doc(&s1.materialize_ast());
    assert_eq!(
        blocks1[0],
        BlockExpect::Paragraph {
            span: Bounds::new(0, 7),
            inlines: vec![
                InlineExpect::Text {
                    span: Bounds::new(0, 2),
                    literal: "A ".to_string(),
                },
                InlineExpect::Link {
                    span: Bounds::new(2, 6),
                    ref_label: Some("id".to_string()),
                    url: None,
                    children: vec![InlineExpect::Text {
                        span: Bounds::new(3, 5),
                        literal: "id".to_string(),
                    }],
                },
                InlineExpect::Text {
                    span: Bounds::new(6, 7),
                    literal: ".".to_string(),
                },
            ],
        }
    );
    assert_eq!(
        s1.resolve_reference("id").map(|r| r.destination),
        Some("/x".to_string())
    );
    assert_eq!(s1.shared_inline_addr(1), Some(end_inline));
    assert!(s1.counters().remote_hosts >= 1);
    assert_eq!(s1.counters().inline_hosts, 1);

    let (s2, _) = session
        .submit_edits(s1.revision(), &[Edit::delete(12, 22)])
        .expect("E03 undo ref");
    let (_, blocks2) = map_doc(&s2.materialize_ast());
    assert_eq!(
        blocks2[0],
        BlockExpect::Paragraph {
            span: Bounds::new(0, 7),
            inlines: vec![InlineExpect::Text {
                span: Bounds::new(0, 7),
                literal: "A [id].".to_string(),
            }],
        }
    );
    assert_eq!(s2.shared_inline_addr(1), Some(end_inline));
}

#[test]
fn e04_delete_closing_fence_extends_paragraph_to_eof() {
    let mut session = DocumentSession::open("~~~\nx\n~~~\n\nafter", DialectProfile::core())
        .expect("E04 open must succeed");
    let s0 = session.snapshot();
    assert_eq!(s0.block_owners().len(), 2);

    let (s1, _) = session
        .submit_edits(s0.revision(), &[Edit::delete(6, 9)])
        .expect("E04 delete closing fence");
    let (_, blocks1) = map_doc(&s1.materialize_ast());
    assert_eq!(
        blocks1,
        vec![BlockExpect::CodeBlock {
            span: Bounds::new(0, 13),
            fenced: true,
            closed: false,
            literal: "x\n\n\nafter\n".to_string(),
        }]
    );
    assert_eq!(s1.counters().full_fallbacks, 0);
    assert_eq!(
        fresh_actual("~~~\nx\n\n\nafter", DialectProfile::core())
            .unwrap()
            .blocks,
        blocks1
    );
}

#[test]
fn e05_blockquote_multiline_emphasis_pieces_and_spans() {
    let mut session =
        DocumentSession::open("> *a\n> b*", DialectProfile::core()).expect("E05 open must succeed");
    let s0 = session.snapshot();
    let (s1, _) = session
        .submit_edits(s0.revision(), &[Edit::replace(7, 8, "c")])
        .expect("E05 replace b->c");
    assert_eq!(
        s1.host_pieces_at(0),
        vec![Bounds::new(2, 5), Bounds::new(7, 9)]
    );
    let (_, blocks1) = map_doc(&s1.materialize_ast());
    assert_eq!(
        blocks1,
        vec![BlockExpect::Callout {
            span: Bounds::new(0, 9),
            children: vec![BlockExpect::Paragraph {
                span: Bounds::new(2, 9),
                inlines: vec![InlineExpect::Emphasis {
                    span: Bounds::new(2, 9),
                    children: vec![
                        InlineExpect::Text {
                            span: Bounds::new(3, 4),
                            literal: "a".to_string(),
                        },
                        InlineExpect::SoftBreak {
                            span: Bounds::new(4, 5),
                        },
                        InlineExpect::Text {
                            span: Bounds::new(7, 8),
                            literal: "c".to_string(),
                        },
                    ],
                }],
            }],
        }]
    );
}

#[test]
fn e06_duplicate_definition_winner_and_restore() {
    let mut session = DocumentSession::open(
        "[id]\n\nmid\n\n[id]: /a\n\n[id]: /b",
        DialectProfile::core(),
    )
    .expect("E06 open must succeed");
    let s0 = session.snapshot();
    assert_eq!(
        s0.resolve_reference("id").map(|r| r.destination),
        Some("/a".to_string())
    );
    let mid_inline = s0.shared_inline_addr(1).expect("mid inline addr");

    let (s1, _) = session
        .submit_edits(s0.revision(), &[Edit::delete(11, 21)])
        .expect("E06 delete winning /a");
    assert_eq!(
        s1.resolve_reference("id").map(|r| r.destination),
        Some("/b".to_string())
    );
    assert_eq!(s1.shared_inline_addr(1), Some(mid_inline));
    assert!(s1.counters().semantic_key_count <= 1);

    let (s2, _) = session
        .submit_edits(s1.revision(), &[Edit::insert(11, "[id]: /a\n\n")])
        .expect("E06 restore /a");
    assert_eq!(
        s2.resolve_reference("id").map(|r| r.destination),
        Some("/a".to_string())
    );
    assert_eq!(s2.shared_inline_addr(1), Some(mid_inline));
}

#[test]
fn e07_hundred_thousand_paragraphs_dual_end_edit_bounds() {
    let count = 100_000usize;
    let mut source = String::with_capacity(count * 20);
    let mut offsets = Vec::with_capacity(count);
    for i in 0..count {
        if i > 0 {
            source.push_str("\n\n");
        }
        offsets.push(source.len());
        source.push_str(&format!("p{i:06}alpha"));
    }

    let mut session =
        DocumentSession::open(&source, DialectProfile::core()).expect("E07 open must succeed");
    let s0 = session.snapshot();
    let mid_addr = s0.shared_block_addr(50_000).expect("mid block addr");
    let first_edit_at = offsets[2] + 7;
    let last_edit_at = offsets[count - 3] + 7;

    let (s1, _) = session
        .submit_edits(
            s0.revision(),
            &[
                Edit::replace(last_edit_at, last_edit_at + 5, "omega"),
                Edit::replace(first_edit_at, first_edit_at + 5, "omega"),
            ],
        )
        .expect("E07 dual batch edit must succeed");

    assert_eq!(
        s0.slice(Bounds::new(first_edit_at, first_edit_at + 5)),
        "alpha"
    );
    assert_eq!(
        s0.slice(Bounds::new(last_edit_at, last_edit_at + 5)),
        "alpha"
    );
    assert_eq!(
        s1.slice(Bounds::new(first_edit_at, first_edit_at + 5)),
        "omega"
    );
    assert_eq!(
        s1.slice(Bounds::new(last_edit_at, last_edit_at + 5)),
        "omega"
    );
    assert_eq!(s1.shared_block_addr(50_000), Some(mid_addr));
    assert!(s1.counters().inline_hosts <= 2);
    assert!(s1.counters().block_lines <= 32);
    assert_eq!(s1.counters().full_fallbacks, 0);
}

#[test]
fn e08_atomic_error_refusal_and_e09_noop_zero_work() {
    let mut session = DocumentSession::open("hi 😀 ok", DialectProfile::core()).expect("E08 open");
    let s0 = session.snapshot();

    assert_eq!(
        session
            .submit_edits(s0.revision(), &[Edit::replace(4, 5, "x")])
            .unwrap_err(),
        SessionError::NotCharBorder { offset: 4 }
    );
    assert_eq!(
        session
            .submit_edits(Revision(s0.revision().0 + 99), &[Edit::replace(0, 2, "yo")])
            .unwrap_err(),
        SessionError::StaleRevision {
            expected: s0.revision(),
            actual: Revision(s0.revision().0 + 99),
        }
    );
    assert_eq!(
        session
            .submit_edits(
                s0.revision(),
                &[Edit::replace(0, 2, "yo"), Edit::replace(5, 6, "z")],
            )
            .unwrap_err(),
        SessionError::NotCharBorder { offset: 5 }
    );
    assert_eq!(session.snapshot().revision(), s0.revision());
    assert_eq!(session.snapshot().text(), "hi 😀 ok");

    let (s1, _) = session
        .submit_edits(s0.revision(), &[Edit::replace(8, 10, "fine")])
        .expect("valid edit after errors must succeed on original revision");
    assert_eq!(s1.text(), "hi 😀 fine");

    let (noop1, diff1) = session
        .submit_edits(s1.revision(), &[])
        .expect("empty batch");
    assert_eq!(noop1.revision(), s1.revision());
    assert!(diff1.is_vacant());
    assert_eq!(noop1.counters().block_lines, 0);
    assert_eq!(noop1.counters().inline_hosts, 0);
    assert_eq!(noop1.counters().full_fallbacks, 0);

    let (noop2, diff2) = session
        .submit_edits(s1.revision(), &[Edit::replace(0, 2, "hi")])
        .expect("identity replacement");
    assert_eq!(noop2.revision(), s1.revision());
    assert!(diff2.is_vacant());
    assert_eq!(noop2.counters().block_lines, 0);
    assert_eq!(noop2.counters().inline_hosts, 0);
}

fn twin_mark_rule(input: &[u8], cursor: usize) -> Result<CustomInlineMatch, usize> {
    if input.get(cursor) != Some(&b'!') || input.get(cursor + 1) != Some(&b'!') {
        return Err(cursor + 1);
    }
    let mut at = cursor + 2;
    while at + 1 < input.len() {
        if input[at] == b'\n' || input[at] == b'\r' {
            return Err(at);
        }
        if input[at] == b'!' && input[at + 1] == b'!' && at > cursor + 2 {
            let literal = String::from_utf8_lossy(&input[(cursor + 2)..at]).into_owned();
            return Ok(CustomInlineMatch {
                consumed: (at + 2) - cursor,
                read_end: at + 2,
                literal,
                as_code: true,
            });
        }
        at += 1;
    }
    Err(input.len())
}

#[test]
fn e10_extension_profile_switch_and_e11_custom_rule_hook() {
    let text = "See [[Page#Sec|Label]] and `[[code]]` and [[broken\n\n[Page#Sec|Label]: /fallback";
    let enabled = fresh_actual(text, DialectProfile::core()).expect("E10 enabled");
    let disabled_profile = ProfileBuilder::core()
        .set_feature(Feature::CrossLinks, false)
        .build()
        .expect("profile without CrossLinks");
    let disabled = fresh_actual(text, disabled_profile).expect("E10 disabled");

    assert_eq!(
        enabled.blocks[0],
        BlockExpect::Paragraph {
            span: Bounds::new(0, 50),
            inlines: vec![
                InlineExpect::Text {
                    span: Bounds::new(0, 4),
                    literal: "See ".to_string(),
                },
                InlineExpect::CrossLink {
                    span: Bounds::new(4, 22),
                    path: "Page".to_string(),
                    anchor: Some("Sec".to_string()),
                    label: Some("Label".to_string()),
                },
                InlineExpect::Text {
                    span: Bounds::new(22, 27),
                    literal: " and ".to_string(),
                },
                InlineExpect::Code {
                    span: Bounds::new(27, 37),
                    literal: "[[code]]".to_string(),
                },
                InlineExpect::Text {
                    span: Bounds::new(37, 50),
                    literal: " and [[broken".to_string(),
                },
            ],
        }
    );

    assert_eq!(
        disabled.blocks[0],
        BlockExpect::Paragraph {
            span: Bounds::new(0, 50),
            inlines: vec![
                InlineExpect::Text {
                    span: Bounds::new(0, 5),
                    literal: "See [".to_string(),
                },
                InlineExpect::Link {
                    span: Bounds::new(5, 21),
                    ref_label: Some("page#sec|label".to_string()),
                    url: None,
                    children: vec![InlineExpect::Text {
                        span: Bounds::new(6, 20),
                        literal: "Page#Sec|Label".to_string(),
                    }],
                },
                InlineExpect::Text {
                    span: Bounds::new(21, 27),
                    literal: "] and ".to_string(),
                },
                InlineExpect::Code {
                    span: Bounds::new(27, 37),
                    literal: "[[code]]".to_string(),
                },
                InlineExpect::Text {
                    span: Bounds::new(37, 50),
                    literal: " and [[broken".to_string(),
                },
            ],
        }
    );

    let custom_id = RuleId(800);
    let custom_on = ProfileBuilder::core()
        .register_rule(RuleSpec {
            id: custom_id,
            name: "test_double_bang",
            phase: Phase::InlineLexical,
            feature: None,
            starters: b"!",
            before: vec![RuleId::CROSS_LINK],
            after: Vec::new(),
            requires: Vec::new(),
            can_interrupt_paragraph: false,
            schema_version: 1,
            custom_inline: Some(twin_mark_rule),
        })
        .build()
        .expect("custom profile");

    let mut session = DocumentSession::open("hi !!one!! and !!open\n\ntail", custom_on.clone())
        .expect("E11 open");
    let s0 = session.snapshot();
    let tail_addr = s0.shared_block_addr(1).expect("tail addr");
    let (s1, _) = session
        .submit_edits(s0.revision(), &[Edit::replace(5, 8, "two")])
        .expect("E11 edit inside custom token");
    assert_eq!(s1.shared_block_addr(1), Some(tail_addr));
    let (_, blocks1) = map_doc(&s1.materialize_ast());
    assert_eq!(
        blocks1[0],
        BlockExpect::Paragraph {
            span: Bounds::new(0, 21),
            inlines: vec![
                InlineExpect::Text {
                    span: Bounds::new(0, 3),
                    literal: "hi ".to_string(),
                },
                InlineExpect::Code {
                    span: Bounds::new(3, 10),
                    literal: "two".to_string(),
                },
                InlineExpect::Text {
                    span: Bounds::new(10, 21),
                    literal: " and !!open".to_string(),
                },
            ],
        }
    );

    let custom_off = ProfileBuilder::core()
        .register_rule(RuleSpec {
            id: custom_id,
            name: "test_double_bang",
            phase: Phase::InlineLexical,
            feature: None,
            starters: b"!",
            before: vec![RuleId::CROSS_LINK],
            after: Vec::new(),
            requires: Vec::new(),
            can_interrupt_paragraph: false,
            schema_version: 1,
            custom_inline: Some(twin_mark_rule),
        })
        .set_rule_enabled(custom_id, false)
        .build()
        .expect("custom rule disabled");
    let off_res = fresh_actual("hi !!two!! and !!open\n\ntail", custom_off).expect("E11 off");
    assert_eq!(
        off_res.blocks[0],
        BlockExpect::Paragraph {
            span: Bounds::new(0, 21),
            inlines: vec![InlineExpect::Text {
                span: Bounds::new(0, 21),
                literal: "hi !!two!! and !!open".to_string(),
            }],
        }
    );
}
