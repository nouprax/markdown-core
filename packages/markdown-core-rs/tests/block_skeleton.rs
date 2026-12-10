//! Stage 2 verification gate: 100% full-AST & block-skeleton equivalence
//! between isolated `L2`/`L3` [`parse_with_kernel`] and the production parser
//! across all `4,199` shared fixtures, `676` upstream `CommonMark`/GFM examples,
//! `CommonMark` profile mode, and dedicated scheduler invariants.

use markdown_core::element::{commonmark_phase_table, core_phase_table};
use markdown_core::kernel::walk::parse_with_kernel;
use markdown_core::session::{Base, DialectProfile, ProfileChoice, Session};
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
            if actual == case.expected {
                file_passed += 1;
            } else if shown < show {
                shown += 1;
                println!(
                    "--- {} example {} (line {})\n{:?}\n--- expected\n{}--- actual\n{}",
                    name, case.number, case.line, case.markdown, case.expected, actual
                );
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

    println!("{report}{passed}/{total} fixture examples match parse_with_kernel");
    assert_eq!(
        passed, total,
        "every shared fixture must match parse_with_kernel"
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
            // 1. Core profile equivalence
            total += 1;
            let base_core = markdown_core::parse(&case.markdown);
            let exp_core = markdown_core::dump::dump(&base_core, &case.markdown);
            let out_core = parse_with_kernel(&case.markdown, &core_table);
            let act_core = markdown_core::dump::dump(&out_core.root, &case.markdown);
            if act_core == exp_core {
                passed += 1;
            } else if shown < show {
                shown += 1;
                println!(
                    "--- upstream/{suite} (Core) example {} (line {})\n{:?}\n--- expected\n{}--- actual\n{}",
                    case.number, case.line, case.markdown, exp_core, act_core
                );
            }

            // 2. CommonMark profile equivalence on all 652 CommonMark examples
            if suite == "commonmark" {
                total += 1;
                let base_cm = Session::open(&case.markdown, cm_profile.clone())
                    .expect("cm session")
                    .snapshot()
                    .materialize_ast();
                let exp_cm = markdown_core::dump::dump(&base_cm, &case.markdown);
                let out_cm = parse_with_kernel(&case.markdown, &cm_table);
                let act_cm = markdown_core::dump::dump(&out_cm.root, &case.markdown);
                if act_cm == exp_cm {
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

    println!("{passed}/{total} upstream Core + CommonMark profile examples match");
    assert_eq!(
        passed, total,
        "all upstream examples must match baseline AST"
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
    ];

    for source in cases {
        let expected_doc = markdown_core::parse(source);
        let expected = markdown_core::dump::dump(&expected_doc, source);
        let out = parse_with_kernel(source, &table);
        let actual = markdown_core::dump::dump(&out.root, source);
        assert_eq!(actual, expected, "mismatch on invariant source: {source:?}");
    }

    // With `Footnotes` disabled (`CommonMark` profile), `![^a](u)` forms an `Embed` (`Image`).
    let cm_table = commonmark_phase_table();
    let cm_out = parse_with_kernel("![^a](u)", &cm_table);
    let markdown_core::ast::Kind::Document {
        content: ref cm_blocks,
        ..
    } = cm_out.root.kind
    else {
        panic!("expected Document");
    };
    let markdown_core::ast::Kind::Paragraph {
        content: ref cm_inlines,
    } = cm_blocks[0].kind
    else {
        panic!("expected Paragraph");
    };
    assert_eq!(cm_inlines.len(), 1);
    assert!(matches!(
        cm_inlines[0].kind,
        markdown_core::ast::Kind::Embed { .. }
    ));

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
