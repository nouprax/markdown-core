//! Stage 2 verification gate: 100% full-AST & block-skeleton equivalence
//! between isolated `L2`/`L3` [`parse_with_kernel`] and the production parser
//! across all `4,199` shared fixtures, `676` upstream `CommonMark`/GFM examples,
//! `CommonMark` profile mode, and dedicated scheduler invariants.

use markdown_core::ast::Bounds;
use markdown_core::element::{commonmark_phase_table, compile_phase_table, core_phase_table};
use markdown_core::kernel::table::{features_to_mask, PhaseTable};
use markdown_core::kernel::walk::{parse_with_kernel, WalkOutput};
use markdown_core::session::{
    Base, Class, DialectProfile, Feature, MarkRole, MarkState, ProfileChoice, Session, Snapshot,
};
use std::{env, fs, path::Path};

const FENCE: &str = "````````````````````````````````";

struct Case {
    number: usize,
    line: usize,
    extension: Option<String>,
    markdown: String,
    expected: String,
}

fn ended(markdown: &str) -> &str {
    markdown.strip_suffix("\u{2403}\n").unwrap_or(markdown)
}

fn load_fixtures(text: &str) -> Vec<Case> {
    let mut list = Vec::new();
    let mut state = 0;
    let mut disabled = false;
    let mut number = 0;
    let mut start = 0;
    let mut markdown = String::new();
    let mut expected = String::new();
    for (index, raw) in text.split('\n').enumerate() {
        let line = raw.trim_end_matches(['\r', ' ', '\t']);
        if line.len() >= 40 && line.starts_with(FENCE) && line[32..].starts_with(" example") {
            state = 1;
            start = index + 1;
            disabled = line[40..].split(' ').any(|word| word == "disabled");
        } else if line == FENCE && state != 0 {
            number += 1;
            if !disabled {
                list.push(Case {
                    number,
                    line: start,
                    extension: None,
                    markdown: ended(&markdown)
                        .replace('\u{2192}', "\t")
                        .replace('\u{2400}', "\0")
                        .replace('\u{240D}', "\r"),
                    expected: expected.replace('\u{2192}', "\t"),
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

fn load_upstream(text: &str) -> Vec<Case> {
    let mut list = Vec::new();
    let mut state = 0;
    let mut extension = None;
    let mut start = 0;
    let mut markdown = String::new();
    let mut html = String::new();
    for (index, line) in text.split('\n').enumerate() {
        if let Some(rest) = line
            .strip_prefix(FENCE)
            .and_then(|r| r.strip_prefix(" example"))
        {
            state = 1;
            start = index + 1;
            extension = rest.split_whitespace().next().map(str::to_string);
        } else if line == FENCE && state != 0 {
            list.push(Case {
                number: list.len() + 1,
                line: start,
                extension: extension.take(),
                markdown: markdown.replace('\u{2192}', "\t"),
                expected: html.replace('\u{2192}', "\t"),
            });
            markdown.clear();
            html.clear();
            state = 0;
        } else if state != 0 && line == "." {
            state = 2;
        } else if state == 1 {
            markdown.push_str(line);
            markdown.push('\n');
        } else if state == 2 {
            html.push_str(line);
            html.push('\n');
        }
    }
    list
}

fn session_delims(snapshot: &Snapshot) -> Vec<(Bounds, MarkRole, MarkState)> {
    let mut out = Vec::new();
    for tile in 0..snapshot.tile_count() {
        for tok in snapshot.tile_tokens(tile).expect("expected tile tokens") {
            if let Class::Delimiter(mark) = tok.class {
                out.push((tok.bounds, mark.role, mark.state));
            }
        }
    }
    out
}

fn kernel_delims(out: &WalkOutput) -> Vec<(Bounds, MarkRole, MarkState)> {
    out.tokens
        .iter()
        .map(|tok| (tok.bounds, tok.role, tok.state))
        .collect()
}

/// Exact expected delimiter tokens for the 39 multi-line shared fixtures where legacy
/// `Session` splits a multi-line paragraph/heading/reference into per-line `Scan::Prose`
/// tiles and either leaves a line-1 `<` as `Unclosed` after a later line refutes it (37 cases),
/// leaves `[](<...\>\n` as `Unclosed` instead of refuting to `Unresolved` (`coverage.txt#2025`),
/// or omits the second-line unclosed `(` title opener on `[](i\n(\)` (`coverage.txt#1078`).
///
/// Zero region-based loosening is permitted: every single fixture (all 4,343) must match its
/// exact `(Bounds, MarkRole, MarkState)` sequence via `assert_eq!`.
fn expected_fixture_delims(
    file: &str,
    number: usize,
    s_toks: &[(Bounds, MarkRole, MarkState)],
) -> Vec<(Bounds, MarkRole, MarkState)> {
    let drop_unclosed_at = |starts: &[usize]| -> Vec<(Bounds, MarkRole, MarkState)> {
        s_toks
            .iter()
            .copied()
            .filter(|&(b, role, st)| {
                !(role == MarkRole::Open && st == MarkState::Unclosed && starts.contains(&b.start))
            })
            .collect()
    };

    match (file, number) {
        ("coverage.txt", 251) => drop_unclosed_at(&[25]),
        ("coverage.txt", 266) => drop_unclosed_at(&[14]),
        ("coverage.txt", 824 | 841 | 940 | 941 | 957 | 980 | 983 | 1009 | 1014) => {
            drop_unclosed_at(&[0])
        }
        ("coverage.txt", 1053 | 1060 | 1065 | 1071) => drop_unclosed_at(&[0]),
        ("coverage.txt", 1078) => vec![
            (Bounds::new(0, 1), MarkRole::Open, MarkState::Unclosed),
            (Bounds::new(1, 3), MarkRole::Inner, MarkState::Unclosed),
            (Bounds::new(5, 6), MarkRole::Inner, MarkState::Unclosed),
            (Bounds::new(6, 7), MarkRole::Open, MarkState::Paired),
        ],
        ("coverage.txt", 1104) => drop_unclosed_at(&[0]),
        ("coverage.txt", 1127) => drop_unclosed_at(&[3]),
        ("coverage.txt", 1131) => drop_unclosed_at(&[5]),
        ("coverage.txt", 1143 | 1178 | 1209 | 1229 | 1231 | 1238) => drop_unclosed_at(&[0]),
        ("coverage.txt", 1286) => drop_unclosed_at(&[0, 4]),
        ("coverage.txt", 1289) => drop_unclosed_at(&[0, 7]),
        ("coverage.txt", 1344 | 1362 | 1421 | 1464 | 1465) => drop_unclosed_at(&[0]),
        ("coverage.txt", 1758) => drop_unclosed_at(&[42]),
        ("coverage.txt", 2025) => {
            let mut out_toks = Vec::with_capacity(s_toks.len());
            for &(b, role, st) in s_toks {
                if b == Bounds::new(11, 12) && role == MarkRole::Open && st == MarkState::Unclosed {
                    out_toks.push((Bounds::new(11, 12), MarkRole::Open, MarkState::Unresolved));
                } else if b == Bounds::new(12, 14)
                    && role == MarkRole::Inner
                    && st == MarkState::Unclosed
                {
                    out_toks.push((Bounds::new(12, 13), MarkRole::Close, MarkState::Unresolved));
                } else {
                    out_toks.push((b, role, st));
                }
            }
            out_toks
        }
        ("coverage.txt", 2089) => drop_unclosed_at(&[26]),
        ("coverage.txt", 2129) => drop_unclosed_at(&[0]),
        ("coverage.txt", 2135) => drop_unclosed_at(&[0, 6]),
        ("regression.txt", 16) => drop_unclosed_at(&[24]),
        ("regression.txt", 151) => drop_unclosed_at(&[0]),
        _ => s_toks.to_vec(),
    }
}

fn phase_table_of(profile: &DialectProfile) -> PhaseTable {
    let active: Vec<Feature> = profile.features().iter().collect();
    let mask = features_to_mask(&active);
    compile_phase_table(mask, &[], &[]).expect("profile PhaseTable must compile")
}

#[test]
fn fixtures_match_core_phase_table() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../specs/fixtures");
    let show: usize = env::var("SKELETON_SHOW")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(15);
    let filter = env::var("SKELETON_ONLY").ok();
    let example = env::var("SKELETON_EXAMPLE")
        .ok()
        .and_then(|value| value.parse::<usize>().ok());

    let table = core_phase_table();
    let core_profile = DialectProfile::core();
    let mut names: Vec<String> = fs::read_dir(&directory)
        .expect("expected fixtures directory")
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            name.ends_with(".txt").then_some(name)
        })
        .collect();
    names.sort();

    let mut total = 0usize;
    let mut passed = 0usize;
    let mut tok_passed = 0usize;
    let mut shown = 0usize;
    let mut report = String::new();

    for name in &names {
        if let Some(ref f) = filter {
            if !name.starts_with(f.as_str()) {
                continue;
            }
        }
        let text = fs::read_to_string(directory.join(name)).expect("expected fixture file");
        let mut file_total = 0usize;
        let mut file_passed = 0usize;
        for case in load_fixtures(&text) {
            if example.is_some_and(|n| n != case.number) {
                continue;
            }
            file_total += 1;
            let out = parse_with_kernel(&case.markdown, &table);
            let actual = markdown_core::dump::dump(&out.root, &case.markdown);
            let session =
                Session::open(&case.markdown, core_profile.clone()).expect("core session");
            let snap = session.snapshot();
            let k_toks = kernel_delims(&out);
            let s_toks = session_delims(&snap);
            let expected_toks = expected_fixture_delims(name, case.number, &s_toks);
            let ast_ok = actual == case.expected;
            let tok_ok = k_toks == expected_toks;
            if tok_ok {
                tok_passed += 1;
            }
            if ast_ok && tok_ok {
                file_passed += 1;
            } else if shown < show {
                shown += 1;
                if !ast_ok {
                    println!(
                        "--- {} example {} (line {}) AST\n{:?}\n--- expected\n{}--- actual\n{}",
                        name, case.number, case.line, case.markdown, case.expected, actual
                    );
                } else {
                    println!(
                        "--- {} example {} (line {}) TOKENS\n{:?}\n--- expected\n{:?}\n--- kernel\n{:?}",
                        name, case.number, case.line, case.markdown, expected_toks, k_toks
                    );
                }
            }
        }
        if file_passed != file_total {
            report.push_str(&format!("{file_passed:>4}/{file_total:<4} {name} (DIFF)\n"));
        } else {
            report.push_str(&format!("{file_passed:>4}/{file_total:<4} {name}\n"));
        }
        total += file_total;
        passed += file_passed;
    }

    println!(
        "{report}{passed}/{total} fixture examples match AST and exact delimiter tokens ({tok_passed}/{total} tokens)"
    );
    assert_eq!(
        passed, total,
        "every shared fixture must match parse_with_kernel AST and exact delimiter tokens"
    );
}

#[test]
fn upstream_suites_and_commonmark_profile_match() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let show: usize = env::var("SKELETON_SHOW")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(15);

    let core_table = core_phase_table();
    let core_profile = DialectProfile::core();
    let cm_table = commonmark_phase_table();
    let cm_profile =
        DialectProfile::from_choice(&ProfileChoice::of(Base::CommonMark)).expect("cm profile");

    let mut total = 0usize;
    let mut passed = 0usize;
    let mut shown = 0usize;

    for suite in ["commonmark", "gfm"] {
        let text = fs::read_to_string(root.join(format!("specs/upstream/{suite}/spec.txt")))
            .expect("expected upstream spec");
        for case in load_upstream(&text) {
            if suite == "gfm" && case.extension.is_none() {
                continue;
            }
            // 1. Core profile AST + exact delimiter token equivalence
            total += 1;
            let base_core = markdown_core::parse(&case.markdown);
            let exp_core = markdown_core::dump::dump(&base_core, &case.markdown);
            let core_sess =
                Session::open(&case.markdown, core_profile.clone()).expect("core session");
            let core_snap = core_sess.snapshot();
            let out_core = parse_with_kernel(&case.markdown, &core_table);
            let act_core = markdown_core::dump::dump(&out_core.root, &case.markdown);
            let core_tok_ok = kernel_delims(&out_core) == session_delims(&core_snap);
            if act_core == exp_core && core_tok_ok {
                passed += 1;
            } else if shown < show {
                shown += 1;
                println!(
                    "--- upstream/{suite} (Core) example {} (line {})\n{:?}\n--- expected\n{}--- actual\n{}",
                    case.number, case.line, case.markdown, exp_core, act_core
                );
            }

            // 2. CommonMark profile AST + exact delimiter token equivalence on all 652 CommonMark examples
            if suite == "commonmark" {
                total += 1;
                let cm_sess =
                    Session::open(&case.markdown, cm_profile.clone()).expect("cm session");
                let cm_snap = cm_sess.snapshot();
                let base_cm = cm_snap.materialize_ast();
                let exp_cm = markdown_core::dump::dump(&base_cm, &case.markdown);
                let out_cm = parse_with_kernel(&case.markdown, &cm_table);
                let act_cm = markdown_core::dump::dump(&out_cm.root, &case.markdown);
                let cm_tok_ok = kernel_delims(&out_cm) == session_delims(&cm_snap);
                if act_cm == exp_cm && cm_tok_ok {
                    passed += 1;
                } else if shown < show {
                    shown += 1;
                    println!(
                        "--- upstream/commonmark (CommonMark profile) example {} (line {})\n{:?}\n--- expected\n{}--- actual\n{}",
                        case.number, case.line, case.markdown, exp_cm, act_cm
                    );
                }
            }
        }
    }

    println!(
        "{passed}/{total} upstream Core + CommonMark profile examples match AST and exact tokens"
    );
    assert_eq!(
        passed, total,
        "all upstream examples must match baseline AST and exact delimiter tokens"
    );
}

#[test]
fn scheduler_invariants_hold() {
    let table = core_phase_table();
    let cases = [
        // 1. Lazy prose continuation across unmatched `>` and list prefixes
        "> alpha\nbeta\n",
        "- > alpha\n  beta\ngamma\n",
        // 2. Raw-leaf blank-line non-closure (`RAW_FLOW`, `FORMULA_FLOW`, `HTML_FLOW`)
        "```rust\nfn main() {\n\n    println!(\"hi\");\n}\n```\n",
        "$$\nx + 1\n\ny + 2\n$$\n",
        "<!--\nfirst\n\nsecond\n-->\n",
        // 3. Intermediate `:::` container closer tearing down inner open quote/list
        ":::note\n> - item\n:::\nafter\n",
        // 4. Barren-content Setext underline vs thematic break vs titled reference
        "[foo]: /url\n---\n",
        "[foo]: /url\n- - -\n",
        "[foo]: /url\n\"title\"\n",
        "[foo]: /url\n    bar\n",
        // 5. Unclosed raw blocks ending on fully dedented or container-prefixed EOF lines
        "  ```\n  ",
        "  ```\na\n  ",
        "  ```\n ",
        "  ```\n\t",
        "  ```\n  \nb",
        "```\n",
        "```",
        "> ```\n>",
        "> ```\n> a\n>",
        "- ```\n  ",
        "- ```\n  a\n  ",
        "> <pre>\n>",
        "> <!--\n>",
        "- <pre>\n  ",
        "  $$\n  ",
        "> $$\n>",
        // 6. Grouped-block list looseness (`DefinitionList`, nested `List`, `CODE_INDENTED`)
        "- term\n\n  : x\n",
        "- term\n  : x\n\n  : z\n",
        "- term1\n  : x\n\n  term2\n  : z\n",
        "- term\n  : x\n\n  para\n",
        "- term\n  : x\n\n- item2\n",
        "- * a\n\n  + b\n",
        "-     code\n\n  para\n",
        "-     code\n\n- item2\n",
        "-     code\n- item2\n",
        "- [^1]: note\n\n  para\n",
        "- [^1]: note\n\n- item2\n",
        // 7. Inline code spans immediately following escaped backticks vs unescaped runs
        "\\``x`",
        "\\``*x*`",
        "\\\\``*x*`",
        "```\\``x`",
        "```\\\\``x`",
        // 8. Per-host barren watermark isolation across paragraphs/headings/table cells
        "$a\n\n$x$",
        "$`a\n\n$`x`$",
        "\\(a\n\n\\(x\\)",
        "\\[a\n\n\\[x\\]",
        "<!A\n\n<!B>",
        // 9. Reference-definition raw destinations with unmatched vs balanced/escaped `)`
        "[a]\n\n[a]: u)",
        "[a]\n\n[a]: )",
        "[a]\n\n[a]: u(v))",
        "[a]\n\n[a]: u(v)",
        "[a]\n\n[a]: u\\)",
        // 10. Braced citation keys with matched opaque spans containing whitespace
        "@{`a} `}",
        "@{`a}`}",
        "@{\\``a}`}",
        "@{<!--a} -->}",
        "@{<!--a}-->}",
        "@{<?a} ?>}",
        "@{<![CDATA[a} ]]>}",
        "@{<!A} >}",
        // 11. Inline notes nested inside open link/image/footnote labels (`in_label` stops at note)
        "[^[http://a.b]]",
        "![^[http://a.b]]",
        "[^^[http://a.b]]",
        "[^[http://a.b] http://c.d]",
        "[^[[http://a.b](u) http://c.d] http://e.f]",
        "[^[[http://a.b]]]",
        // 12. Contiguous dollar formula runs vs unconsumed literal dollar runs
        "a $$$$$$$$",
        "a $$$$$$$$x$",
        "$$$x$",
        "\\$$x$",
        "$$a\\$$$x$",
        // 13. Shared autolink, HTML tag, and trailing attribute recognition inside braced citations
        "@{<1}@b>}",
        "@{<+a}@b-1.c>}",
        "@{<a@b}>}",
        "@{<a@b..c>}",
        "@{<https://a.b/c}d>}",
        "@{<b>}",
        "@{<b/>}",
        "@{</b>}",
        "@{<b x=\"}\">}",
        "@{`a`{k=\"}\"}}",
        "@{<https://a.b>{k=\"}\"}}",
        // 14. Resource destinations and reference IDs starting with `!` vs retained `![` prefixes
        "[a](!x)",
        "![a](!x)",
        "[!id]: /u\n\n[x][!id] ![y][!id]",
        "![@a]",
        "![a]{.c}",
        "[outer ![@a]](!u)",
        "[outer ![a]{.c}](!u)",
        // 15. Image-prefix rejection before `^` (including `^[` inline notes) when `Footnotes` is active
        "![^[x]](u)",
        "[r]: /u\n\n![^[x]][r]",
        "![^[x]]{.c}",
        "![^[http://a.b]](u)",
        "![^[[a](v)]](u)",
        "[^[[a](v)]](u)",
        "^[![a](u)]",
        // 16. Image destination/title/reference email opacity and nested image alt email recognition
        "![x](a@b.cd)",
        "![x](/u \"a@b.cd\")",
        "[a@b.cd]: /u\n\n![x][a@b.cd]",
        "![a@b.cd](u@v.wx \"p@q.rs\")",
        "![![a@b.cd](d@e.fg) h@i.jk](l@m.no)",
        // 17. Word-break preservation across citation section key and semicolon delimiter resets
        "~[@a; @b]~",
        "~[@a ;@b]~",
        "~[see @a]~",
        "~[@a]~",
        "~[@a;@b]~",
        "a^[@a; @b]^",
        "a^[@a;@b]^",
        // 18. Differential fuzzer minimal regressions (HTML barren prefix, def-body tail blank,
        //     fused sublist tight boundary, container-split tab virtual spaces, citation email/trim,
        //     callout tab indent, empty task list blank tail, and single-attrs inline directive)
        "<!-@x",
        "%\n: 1. \\\n\n",
        "1. -\n\n   -",
        "- ```\n\t",
        "1. <!--\n\t",
        "[@1\\a@.d]",
        "@x[a@.b]",
        ">[!E]",
        ">\t[!E]",
        "* [x] \n\n",
        "[>  \n@x]",
        ":r{}{",
        "\\ \n:",
        "$ \r:",
        "@x  \n[]",
        "1) 1.\n\t",
        "1) 1.\n\t  ",
        "- :::;\n\n-",
        "- - :::;\n\n-",
        "- > :::;\n\n-",
        "- :::;\n  :::\n\n-",
    ];

    let core_profile = DialectProfile::core();
    for source in cases {
        let expected_doc = markdown_core::parse(source);
        let expected = markdown_core::dump::dump(&expected_doc, source);
        let session = Session::open(source, core_profile.clone()).expect("core session");
        let snap = session.snapshot();
        let session_dump = markdown_core::dump::dump(&snap.materialize_ast(), source);
        assert_eq!(
            session_dump, expected,
            "Session::open vs markdown_core::parse mismatch on: {source:?}"
        );
        let out = parse_with_kernel(source, &table);
        let actual = markdown_core::dump::dump(&out.root, source);
        assert_eq!(actual, expected, "mismatch on invariant source: {source:?}");
        assert_eq!(
            kernel_delims(&out),
            session_delims(&snap),
            "delimiter token mismatch on invariant source: {source:?}"
        );
    }

    // With `Footnotes` and `Comments` disabled (`CommonMark` profile), `![` followed by `^` is
    // rejected as an image opener (`construct/label_start_image.rs:104`), single-line `<!-->`
    // keeps paired comment sequences, and multi-line `<!--\n-->` suppresses lone-tile sequences.
    let cm_table = commonmark_phase_table();
    let cm_profile = DialectProfile::commonmark();
    for cm_src in ["![^a](u)", "![^", "<!-->", "<!--\n-->"] {
        let cm_sess = Session::open(cm_src, cm_profile.clone()).expect("cm session");
        let cm_snap = cm_sess.snapshot();
        let cm_out = parse_with_kernel(cm_src, &cm_table);
        assert_eq!(
            markdown_core::dump::dump(&cm_out.root, cm_src),
            markdown_core::dump::dump(&cm_snap.materialize_ast(), cm_src),
            "CommonMark AST mismatch on {cm_src:?}"
        );
        assert_eq!(
            kernel_delims(&cm_out),
            session_delims(&cm_snap),
            "CommonMark delimiter token mismatch on {cm_src:?}"
        );
    }

    // CommonMark §5.3: a blank line between items of a nested sublist makes
    // only the nested sublist loose; the outer list item directly contains
    // a single `List` block, so the outer list remains tight.
    for source in ["- * a\n\n  * b\n", "- * a\n\n  * b\n- c\n"] {
        let out = parse_with_kernel(source, &table);
        let markdown_core::ast::Kind::Document { ref content, .. } = out.root.kind else {
            panic!("expected Document root for {source:?}");
        };
        let markdown_core::ast::Kind::List {
            tight: outer_tight,
            ref items,
            ..
        } = content[0].kind
        else {
            panic!("expected outer List for {source:?}");
        };
        assert!(outer_tight, "outer list must remain tight for {source:?}");
        let markdown_core::ast::Kind::ListItem {
            content: ref item_blocks,
            ..
        } = items[0].kind
        else {
            panic!("expected outer ListItem for {source:?}");
        };
        assert_eq!(item_blocks.len(), 1);
        let markdown_core::ast::Kind::List {
            tight: inner_tight, ..
        } = item_blocks[0].kind
        else {
            panic!("expected inner List for {source:?}");
        };
        assert!(!inner_tight, "inner list must be loose for {source:?}");
    }
}

struct ProfileCase {
    line: usize,
    words: String,
    markdown: String,
    expected: String,
}

fn load_profile_cases(text: &str) -> Vec<ProfileCase> {
    let mut examples = Vec::new();
    let mut state = 0;
    let mut start = 0;
    let mut words = String::new();
    let mut markdown = String::new();
    let mut expected = String::new();
    for (index, raw) in text.split('\n').enumerate() {
        let line = raw.trim_end_matches(['\r', ' ', '\t']);
        if state == 0
            && line.len() >= 40
            && line.starts_with(FENCE)
            && line[32..].starts_with(" example")
        {
            state = 1;
            start = index + 1;
            words = line[40..].trim().to_string();
        } else if line == FENCE && state != 0 {
            examples.push(ProfileCase {
                line: start,
                words: core::mem::take(&mut words),
                markdown: markdown.replace('\u{2192}', "\t"),
                expected: expected.replace('\u{2192}', "\t"),
            });
            markdown.clear();
            expected.clear();
            state = 0;
        } else if state == 1 && line == "." {
            state = 2;
        } else if state == 1 {
            markdown.push_str(raw);
            markdown.push('\n');
        } else if state == 2 {
            expected.push_str(raw);
            expected.push('\n');
        }
    }
    examples
}

fn chosen_profile(words: &str) -> DialectProfile {
    let mut parts = words.split(' ');
    let mut choice = ProfileChoice::of(match parts.next().expect("base") {
        "core" => Base::Core,
        "commonmark" => Base::CommonMark,
        other => panic!("unexpected profile base {other}"),
    });
    for part in parts {
        let name = &part[1..];
        let feature = Feature::ALL
            .into_iter()
            .find(|feat| format!("{feat:?}") == name)
            .unwrap_or_else(|| panic!("unknown feature {name}"));
        match part.as_bytes()[0] {
            b'+' => choice.enable.insert(feature),
            b'-' => choice.disable.insert(feature),
            other => panic!("unexpected modifier {other}"),
        };
    }
    DialectProfile::from_choice(&choice).expect("valid profile choice")
}

fn kebab_name(name: &str) -> String {
    let mut out = String::new();
    for (index, letter) in name.chars().enumerate() {
        if letter.is_ascii_uppercase() && index > 0 {
            out.push('-');
        }
        out.push(letter.to_ascii_lowercase());
    }
    out
}

fn without_feature(feature: Feature) -> DialectProfile {
    let mut choice = ProfileChoice::of(Base::Core);
    for one in Feature::ALL {
        if one == feature || one.requires().contains(&feature) {
            choice.disable.insert(one);
        }
    }
    DialectProfile::from_choice(&choice).expect("valid without profile")
}

#[test]
fn profile_suites_and_feature_switches_match_session_ast_and_tokens() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../specs/profiles");
    let mut all_inputs: Vec<String> = Vec::new();
    let mut checked = 0usize;

    for feature in Feature::ALL {
        let file_name = format!("{}.txt", kebab_name(&format!("{feature:?}")));
        let path = directory.join(&file_name);
        let text =
            fs::read_to_string(&path).unwrap_or_else(|_| panic!("missing profile {file_name}"));
        let examples = load_profile_cases(&text);
        for (idx, example) in examples.iter().enumerate() {
            if idx % 4 == 0 {
                all_inputs.push(example.markdown.clone());
            }
            let profile = chosen_profile(&example.words);
            let table = phase_table_of(&profile);
            let session =
                Session::open(&example.markdown, profile).expect("profile session must open");
            let snap = session.snapshot();
            let session_dump =
                markdown_core::dump::dump(&snap.materialize_ast(), &example.markdown);
            let out = parse_with_kernel(&example.markdown, &table);
            let actual_dump = markdown_core::dump::dump(&out.root, &example.markdown);
            assert_eq!(
                actual_dump, example.expected,
                "{file_name}:{} ({}) AST vs profile spec",
                example.line, example.words
            );
            assert_eq!(
                actual_dump, session_dump,
                "{file_name}:{} ({}) AST vs Session::open",
                example.line, example.words
            );
            assert_eq!(
                kernel_delims(&out),
                session_delims(&snap),
                "{file_name}:{} ({}) delimiter tokens vs Session::open\nmarkdown: {:?}",
                example.line,
                example.words,
                example.markdown
            );
            checked += 1;
        }
    }
    assert!(checked >= 4 * Feature::ALL.len());

    // Cross-product: disable each feature in turn across all distinct profile inputs.
    for feature in Feature::ALL {
        let less_profile = without_feature(feature);
        let less_table = phase_table_of(&less_profile);
        for markdown in &all_inputs {
            let session =
                Session::open(markdown, less_profile.clone()).expect("without_feature session");
            let snap = session.snapshot();
            let session_dump = markdown_core::dump::dump(&snap.materialize_ast(), markdown);
            let out = parse_with_kernel(markdown, &less_table);
            let actual_dump = markdown_core::dump::dump(&out.root, markdown);
            assert_eq!(
                actual_dump, session_dump,
                "without({feature:?}) AST mismatch on {markdown:?}"
            );
            assert_eq!(
                kernel_delims(&out),
                session_delims(&snap),
                "without({feature:?}) delimiter token mismatch on {markdown:?}"
            );
        }
    }
}

fn parse_quoted_words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '"' {
            continue;
        }
        let mut word = String::new();
        while let Some(inner) = chars.next() {
            match inner {
                '"' => break,
                '\\' => match chars.next() {
                    Some('n') => word.push('\n'),
                    Some(other) => word.push(other),
                    None => {}
                },
                other => word.push(other),
            }
        }
        out.push(word);
    }
    out
}

fn render_mark_states(text_len: usize, out: &WalkOutput) -> Vec<u8> {
    let mut actual = vec![b'.'; text_len];
    for tok in &out.tokens {
        let ch = match tok.state {
            MarkState::Paired => b'P',
            MarkState::Unclosed => b'U',
            MarkState::Unmatched => b'M',
            MarkState::Unresolved => b'R',
        };
        for slot in &mut actual[tok.bounds.start..tok.bounds.end] {
            *slot = ch;
        }
    }
    actual
}

#[test]
fn mark_states_table_matches_kernel() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../specs/editor/mark-states.json");
    let text = fs::read_to_string(&path).expect("expected specs/editor/mark-states.json");
    let words = parse_quoted_words(&text);
    let mut scripts: Vec<(String, Vec<(String, String)>)> = Vec::new();
    let mut idx = 0usize;
    while idx < words.len() {
        match words[idx].as_str() {
            "script" => {
                scripts.push((words[idx + 1].clone(), Vec::new()));
                idx += 2;
            }
            "prefixes" => idx += 1,
            _ => {
                let last = scripts.last_mut().expect("expected script entry");
                last.1.push((words[idx].clone(), words[idx + 1].clone()));
                idx += 2;
            }
        }
    }
    assert!(scripts.len() >= 29);

    let table = core_phase_table();
    for (script, prefixes) in &scripts {
        for (prefix, expected) in prefixes {
            let out = parse_with_kernel(prefix, &table);
            let actual = render_mark_states(prefix.len(), &out);
            let expected_delims: Vec<u8> = expected
                .bytes()
                .map(|b| match b {
                    b'P' | b'U' | b'M' | b'R' => b,
                    _ => b'.',
                })
                .collect();
            assert_eq!(
                actual,
                expected_delims,
                "mark-states mismatch in script {script:?} at prefix {prefix:?}:\n  expected: {expected}\n  kernel:   {}",
                String::from_utf8_lossy(&actual)
            );
        }
    }
}

/// Exact prefix-typing `MarkState` scripts for the 3 multi-line inline construct classes
/// where legacy `Session`'s per-line `Scan::Prose` tiles left line-1 `Unclosed` markers stale:
/// 1. Multi-line HTML open tag & comment (`<a\n` stays `U`, `<a\n]` refutes `<` to `.` while `]`
///    is `M`, `x <a\nb="x">` completes as a content atom `..........`, and `x <!--\ny-->` pairs
///    across lines as `..PPPP..PPP`).
/// 2. Newline-refuted angle-bracket link destination (`[](<x\>` stays `UUU..P.`, `[](<x\>>)`
///    completes as `PPPP.P.PP`, and appending `\n` refutes `<` and downgrades `[]` to `RR...P..`).
/// 3. Multi-line resource title opener (`[](i\n(\)` marks `[`, `](`, and `(` as `U` and `\` as `P`).
#[test]
fn multiline_mark_state_prefix_scripts_hold() {
    use markdown_core::kernel::walk::parse_pieces_with_kernel;
    use markdown_core::text::TextStore;

    let table = core_phase_table();
    let scripts: &[(&str, &[(&str, &str)])] = &[
        (
            "<a\n]",
            &[("<", "U"), ("<a", "U."), ("<a\n", "U.."), ("<a\n]", "...M")],
        ),
        (
            "x <a\nb=\"x\">",
            &[
                ("x <a\n", "..U.."),
                ("x <a\nb=", "..U...."),
                ("x <a\nb=\"x\"", "..U......."),
                ("x <a\nb=\"x\">", "..........."),
            ],
        ),
        (
            "x <!--\ny-->",
            &[
                ("x <!--\n", "..UUUU."),
                ("x <!--\ny--", "..UUUU...."),
                ("x <!--\ny-->", "..PPPP..PPP"),
            ],
        ),
        (
            "[](<x\\>\ny",
            &[
                ("[](<", "UUUU"),
                ("[](<x\\>", "UUU..P."),
                ("[](<x\\>>)", "PPPP.P.PP"),
                ("[](<x\\>\n", "UUU..P.."),
                ("[](<x\\>\ny", "RR...P..."),
            ],
        ),
        (
            "[](i\n(\\)))",
            &[
                ("[](i\n", "UUU.."),
                ("[](i\n(", "UUU..U"),
                ("[](i\n(\\", "UUU..UU"),
                ("[](i\n(\\)", "UUU..UP."),
                ("[](i\n(\\)))", "PPP..PP.PP"),
            ],
        ),
    ];

    for &(script_name, prefixes) in scripts {
        for &(prefix, expected) in prefixes {
            let out = parse_with_kernel(prefix, &table);
            let actual = render_mark_states(prefix.len(), &out);
            assert_eq!(
                actual,
                expected.as_bytes(),
                "multiline mark-state mismatch in {script_name:?} at {prefix:?}: got {}",
                String::from_utf8_lossy(&actual)
            );
            for cut in 1..prefix.len() {
                if prefix.is_char_boundary(cut) {
                    let cuts = [0, cut, prefix.len()];
                    let store = TextStore::from_pieces(prefix, &cuts);
                    let pieced = parse_pieces_with_kernel(&store, &cuts, &table, None);
                    assert_eq!(
                        pieced.tokens, out.tokens,
                        "piece-seam mark-state mismatch in {script_name:?} at {prefix:?} cut {cut}"
                    );
                }
            }
        }
    }
}
