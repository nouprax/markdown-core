//! The adversarial document shapes of the editor gates
//! (`docs/architecture/editor-integration.md` §7): the sublinear example
//! measures them, and the tests of local edits run over them.

use markdown_core::session::Edit;

pub type Case = (&'static str, usize, fn(usize) -> (String, Edit));

/// The adversarial shapes: each builds a document of a size, and the edit
/// of its middle.
pub const CASES: &[Case] = &[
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
    ("rule-first", 1_000, |n| {
        // A first line of `---` that nothing closes is a rule, and stays
        // one whatever is edited under it.
        let mut doc = String::with_capacity(n * 48 + 8);
        doc.push_str("---\n");
        for idx in 0..n {
            doc.push_str(&format!(
                "\nParagraph {idx:05} holds plain deterministic text.\n"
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
    ("definition-list", 1_000, |n| {
        let mut doc = String::with_capacity(n * 48);
        for idx in 0..n {
            doc.push_str(&format!("Term {idx:05}\n: Definition of term {idx:05}\n\n"));
        }
        let needle = format!("of term {:05}", n / 2);
        let pos = doc.find(&needle).expect("expected middle definition");
        (doc, Edit::replace(pos, pos + 13, "of term XXXXX"))
    }),
    ("definition-bodies", 1_000, |n| {
        let mut doc = String::with_capacity(n * 28 + 8);
        doc.push_str("Term\n");
        for idx in 0..n {
            doc.push_str(&format!(": Definition number {idx:05}\n"));
        }
        let needle = format!("number {:05}", n / 2);
        let pos = doc.find(&needle).expect("expected middle definition");
        (doc, Edit::replace(pos, pos + 12, "number XXXXX"))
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
    ("ten-dependents", 1_000, |n| {
        let mut doc = String::with_capacity(n * 42 + 64);
        for idx in 0..n {
            if idx % (n / 10) == 0 {
                doc.push_str(&format!("Host block {idx:05} names [shared-id] here.\n\n"));
            } else {
                doc.push_str(&format!("Filler block {idx:05} without links.\n\n"));
            }
        }
        let pos = doc.len();
        (doc, Edit::insert(pos, "[shared-id]: /url-one\n"))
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
    ("html-block", 1_000, |n| {
        raw_lines(n, "<div>\n", ("<b>line ", "</b>\n"), "</div>\n")
    }),
    ("indented-code", 1_000, |n| {
        raw_lines(n, "", ("    code line ", "\n"), "")
    }),
    ("comment-block", 1_000, |n| {
        raw_lines(n, "%%\n", ("comment line ", "\n"), "%%\n")
    }),
    ("metadata", 1_000, |n| {
        raw_lines(n, "---\n", ("- item ", "\n"), "---\n")
    }),
    // A comment block in a container: what closes it is a line in the
    // containers of the line that opens it.
    ("quoted-comment", 1_000, |n| {
        raw_lines(n, "> %%\n", ("> comment line ", "\n"), "> %%\n")
    }),
    // A line in a container that no line closes as a comment block.
    ("quoted-comment-open", 1_000, |n| {
        raw_lines(n, "> %%\n", ("> line ", "\n"), "")
    }),
    // The second `%` of a line in a container, which could open a comment
    // block, is written: no line after it closes one, and none of them
    // is read to tell so.
    ("quoted-comment-first", 1_000, |n| {
        let (doc, _) = raw_lines(n, "> %\n", ("> line ", "\n"), "");
        (doc, Edit::insert(3, "%"))
    }),
    // The same, and it is removed: what the text told of the line is
    // kept with no tile.
    ("quoted-comment-undone", 1_000, |n| {
        let (doc, _) = raw_lines(n, "> %%\n", ("> line ", "\n"), "");
        (doc, Edit::delete(3, 4))
    }),
    // The same, with a `%%` line in a container after the one that the
    // line is in: the tiles tell that the lines between go on, and where
    // they end.
    ("quoted-comment-apart", 1_000, |n| {
        let (doc, _) = raw_lines(n, "> %\n", ("> line ", "\n"), "\n> %%\n");
        (doc, Edit::insert(3, "%"))
    }),
    // The same in a list item, which its lines go on in with spaces.
    ("listed-comment-first", 1_000, |n| {
        let (doc, _) = raw_lines(n, "- %\n", ("  line ", "\n"), "");
        (doc, Edit::insert(3, "%"))
    }),
    // A comment block in a container, of one long line.
    ("quoted-comment-line", 4_000, |n| {
        one_line(n, "> %%\n> ", "word", "\n> %%\n\nafter\n")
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
    // A cell of the head row of a wide table is typed in.
    ("wide-table-head", 1_000, |n| {
        let source = wide_table(n);
        let needle = format!("h{:05}", n / 2);
        at_first(source, &needle, 1, "X")
    }),
    // A `|` is put before the first cell of a row of a wide table.
    ("wide-table-pipe", 1_000, |n| {
        let source = wide_table(n);
        let at = source.rfind("\n| c").expect("expected a row") + 1;
        (source, Edit::insert(at, "|"))
    }),
    ("long-line", 4_000, |n| {
        one_line(n, "", "word", "\n\nafter\n")
    }),
    // A long line of a paragraph that a line after turns into a heading.
    ("long-line-setext", 4_000, |n| {
        at_last(one_line(n, "", "word", "\nx\n\nafter\n").0, "\nx\n", 1, "=")
    }),
    // A long heading of a line after it that turns into a paragraph.
    ("long-line-unsetext", 4_000, |n| {
        at_last(one_line(n, "", "word", "\n=\n\nafter\n").0, "\n=\n", 1, "x")
    }),
    // A long heading whose identifier at its end is edited.
    ("long-line-anchor", 4_000, |n| {
        at_last(
            one_line(n, "# ", "word", " {#id}\n\nafter\n").0,
            "{#id}",
            3,
            "e",
        )
    }),
    // A long link whose opening and closing brackets are edited.
    ("long-link-open", 4_000, |n| {
        let source = one_line(n, "[", "word", "](https://example.com)\n\nafter\n").0;
        at_first(source, "[", 0, "x")
    }),
    ("long-link-close", 4_000, |n| {
        let source = one_line(n, "[", "word", "](https://example.com)\n\nafter\n").0;
        at_last(source, "](", 0, "x")
    }),
    // A long group of citations with fields, both of whose ends are edited.
    ("long-cite-open", 4_000, |n| {
        let source = one_line(n, "[@key, ", "word", "]{#id}\n\nafter\n").0;
        at_first(source, "[", 0, "x")
    }),
    ("long-cite-close", 4_000, |n| {
        let source = one_line(n, "[@key, ", "word", "]{#id}\n\nafter\n").0;
        at_last(source, "]{", 0, "x")
    }),
    // A long formula, both of whose ends are edited.
    ("long-formula-open", 4_000, |n| {
        let source = one_line(n, "$$", "word", "$$\n\nafter\n").0;
        at_first(source, "$$", 0, "x")
    }),
    ("long-formula-close", 4_000, |n| {
        let source = one_line(n, "$$", "word", "$$\n\nafter\n").0;
        at_last(source, "$$", 1, "x")
    }),
    // A line of pipes that the line after makes no head row of.
    ("long-line-pipes", 4_000, |n| {
        one_line(n, "", "| cell", "\n| - | - |\n\nafter\n")
    }),
    // A line that the line after makes a heading.
    ("long-line-heading", 4_000, |n| {
        one_line(n, "", "word", "\n===\n\nafter\n")
    }),
    // A line that is a heading from its first mark on.
    ("long-line-atx", 4_000, |n| {
        one_line(n, "# ", "word", "\n\nafter\n")
    }),
    // A line that is one cell of a row.
    ("long-line-cell", 4_000, |n| {
        one_line(n, "| h |\n| - |\n| ", "word", " |\n\nafter\n")
    }),
    // A line that is the title of a callout.
    ("long-line-title", 4_000, |n| {
        one_line(n, "> [!note] ", "word", "\n> text\n\nafter\n")
    }),
    // A line that is one node of its text from its start to its end.
    ("long-line-emphasis", 4_000, |n| {
        one_line(n, "*", "word", "*\n\nafter\n")
    }),
    // A line of runs of markers of which the first two are a pair, and
    // each of the others could end a node and ends none.
    ("long-line-runs", 4_000, |n| {
        one_line(n, "*", "x* word", "\n\nafter\n")
    }),
    // A line of references that no definition resolves.
    ("long-line-unresolved", 4_000, |n| {
        one_line(n, "", "[w][missing]", "\n\nafter\n")
    }),
    // A line that is one reference that no definition resolves.
    ("long-link-unresolved", 4_000, |n| {
        one_line(n, "[", "word", "][missing]\n\nafter\n")
    }),
    // A line of links that formed, and one reference that no definition
    // resolves at its end: the brackets of the links are walls of no
    // pair, and a read passes them by their summary.
    ("long-links-unresolved", 4_000, |n| {
        one_line(n, "", "[w](/u)", " [a][undef]\n\nafter\n")
    }),
    // A line with no space in it: fields that commas part.
    ("long-solid", 4_000, |n| solid(n, "", ";k,", "\n\nafter\n")),
    // A line with no space in it: fields that semicolons part.
    ("long-solid-fields", 4_000, |n| {
        solid(n, "", ";k", "\n\nafter\n")
    }),
    // A line with no space in it: pairs that an equals sign ties.
    ("long-solid-pairs", 4_000, |n| {
        solid(n, "", "&k=", "\n\nafter\n")
    }),
    // A line of characters that are no letters, with a space before each
    // and no word that starts after one.
    ("long-line-marks", 4_000, |n| {
        solid(n, "", " \u{1F600}x", "\n\nafter\n")
    }),
    // A line that is one word of letters and digits.
    ("long-solid-word", 4_000, |n| {
        solid(n, "", "word", "\n\nafter\n")
    }),
    // A line with no space in it, of characters that are no letters.
    ("long-solid-wide", 4_000, |n| {
        solid(n, "", "\u{1F600}\u{4E2D}", "\n\nafter\n")
    }),
    // A line with no space in it that is kept as written.
    ("long-solid-code", 4_000, |n| {
        solid(n, "```\n", ";k,", "\n```\n\nafter\n")
    }),
    // A line with no space in it that is one cell of a row.
    ("long-solid-cell", 4_000, |n| {
        solid(n, "| h |\n| - |\n| ", ";k,", " |\n\nafter\n")
    }),
];

/// A document of a leaf whose lines are kept as written: `head`, `n`
/// numbered lines that are `line.0`, the number and `line.1`, and `tail`,
/// and the edit of its middle line.
fn raw_lines(n: usize, head: &str, line: (&str, &str), tail: &str) -> (String, Edit) {
    let mut doc = String::with_capacity(n * 24 + 16);
    doc.push_str(head);
    for idx in 0..n {
        doc.push_str(&format!("{}{idx:05}{}", line.0, line.1));
    }
    doc.push_str(tail);
    let needle = format!("{}{:05}", line.0, n / 2);
    let pos = doc.find(&needle).expect("expected middle line") + line.0.len();
    (doc, Edit::replace(pos, pos + 5, "XXXXX"))
}

/// A document of one line that starts with `head`, of `n` numbered parts
/// that start with `part`, with `tail` after it, and the edit of its
/// middle part.
fn one_line(n: usize, head: &str, part: &str, tail: &str) -> (String, Edit) {
    let mut doc = String::with_capacity(n * 16 + 64);
    doc.push_str("lead\n\n");
    doc.push_str(head);
    for idx in 0..n {
        doc.push_str(&format!("{part} {idx:05} "));
    }
    doc.push_str("end");
    doc.push_str(tail);
    let needle = format!("{part} {:05}", n / 2);
    let pos = doc.find(&needle).expect("expected middle part") + part.len() + 1;
    (doc, Edit::replace(pos, pos + 5, "XXXXX"))
}

/// `source`, with the byte `skip` after the first place of `needle`
/// replaced with `with`.
fn at_first(source: String, needle: &str, skip: usize, with: &str) -> (String, Edit) {
    let at = source.find(needle).expect("expected the needle") + skip;
    (source, Edit::replace(at, at + 1, with))
}

/// `source`, with the byte `skip` after the last place of `needle`
/// replaced with `with`.
fn at_last(source: String, needle: &str, skip: usize, with: &str) -> (String, Edit) {
    let at = source.rfind(needle).expect("expected the needle") + skip;
    (source, Edit::replace(at, at + 1, with))
}

/// A table of a head row, a delimiter row and one row, each of `n` cells.
fn wide_table(n: usize) -> String {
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
    doc
}

/// A document of one line with no space in it that starts with `head`, of
/// `n` numbered parts that start with `part`, with `tail` after it, and
/// the edit of its middle part.
fn solid(n: usize, head: &str, part: &str, tail: &str) -> (String, Edit) {
    let mut doc = String::with_capacity(n * 16 + 64);
    doc.push_str("lead\n\n");
    doc.push_str(head);
    for idx in 0..n {
        doc.push_str(&format!("{part}{idx:05}"));
    }
    doc.push_str(tail);
    let needle = format!("{part}{:05}", n / 2);
    let pos = doc.find(&needle).expect("expected middle part") + part.len();
    (doc, Edit::replace(pos, pos + 5, "XXXXX"))
}

/// Shapes whose one edit is not in the text of a block: they are edited
/// where they say alone, not at the start and the end too.
pub const FIXED: &[&str] = &[
    "long-line-setext",
    "long-line-unsetext",
    "long-line-anchor",
    "long-link-open",
    "long-link-close",
    "long-cite-open",
    "long-cite-close",
    "long-formula-open",
    "long-formula-close",
    "wide-table-head",
    "wide-table-pipe",
    "quoted-comment-first",
    "quoted-comment-undone",
    "quoted-comment-apart",
    "listed-comment-first",
    "nested-list-tight-flip",
    "table-align-flip",
    "remote-reference",
    "ten-dependents",
];

/// Shapes of one long line: where a line is cut turns on what is in it,
/// so what one edit costs turns on where it is. Such a shape is edited at
/// `SPREAD_EDITS` places from its start to its end, a transaction each,
/// and what is held to the limit is what all of them cost.
pub const SPREAD: &[&str] = &[
    "long-line",
    "long-line-pipes",
    "long-line-heading",
    "long-line-atx",
    "long-line-cell",
    "long-line-title",
    "long-line-emphasis",
    "long-line-runs",
    "long-solid",
    "long-solid-fields",
    "long-solid-pairs",
    "long-line-marks",
    "long-solid-word",
    "long-solid-wide",
    "long-solid-code",
    "long-solid-cell",
    "long-line-unresolved",
    "long-link-unresolved",
    "long-links-unresolved",
];

/// Shapes of one line as long as the shape is big: a tile of it is the
/// line, so it is read a part at a time, and not whole.
pub const LINES: &[&str] = &[
    "wide-table",
    "long-line",
    "long-line-pipes",
    "long-line-heading",
    "long-line-atx",
    "long-line-cell",
    "long-line-title",
    "long-line-emphasis",
    "long-line-runs",
    "long-solid",
    "long-solid-fields",
    "long-solid-pairs",
    "long-line-marks",
    "long-solid-word",
    "long-solid-wide",
    "long-solid-code",
    "long-solid-cell",
    "quoted-comment-line",
    "long-line-unresolved",
    "long-link-unresolved",
    "long-links-unresolved",
];

/// Shapes of one long line with few references that no definition
/// resolves: the diagnostics of the line, every unresolved reference of
/// the run of tiles that its brackets span, read in time of the pieces
/// with brackets of no construct, and not of the line.
pub const AROUND: &[&str] = &["long-link-unresolved", "long-links-unresolved"];

/// How much places a shape of one long line is edited at.
pub const SPREAD_EDITS: usize = 16;

/// The edits of a shape of one long line: each replaces a digit of a
/// number, from the first of the document to the last.
pub fn spread(source: &str) -> Vec<Edit> {
    let bytes = source.as_bytes();
    let number = |at: &usize| bytes[*at..].iter().take(5).all(u8::is_ascii_digit);
    let first = (0..bytes.len() - 5)
        .find(number)
        .expect("expected a number");
    let last = (0..bytes.len() - 5)
        .rev()
        .find(number)
        .expect("expected a number");
    (0..SPREAD_EDITS)
        .map(|step| {
            let from = first + (last - first) * step / (SPREAD_EDITS - 1);
            let at = (from..=last).find(number).expect("expected a number");
            Edit::replace(at, at + 1, "X")
        })
        .collect()
}

/// Shapes whose one edit changes a field of a container: each tile of the
/// container is listed, so the diff is as long as the container is. The
/// edit is held to the limit as each other is, but for a fixed cost of
/// each tile that it lists more at the larger size: the tiles are walked
/// once, and none of them is read.
pub const LISTED: &[&str] = &["nested-list-tight-flip", "table-align-flip"];

/// What is written, a character a transaction, in a shape (A3.4).
pub const SCRIPT: &str = "**x** [x](u \"t\") `x`";

/// The shape of 16 edits spread over a document in one transaction.
pub const BATCH: (&str, usize) = ("batch", 1_000);

/// The edit of `source` at `place`: `middle` is `edit`, and `start` and
/// `end` replace a digit of the first and the last number of the document.
pub fn edit_at(source: &str, edit: Edit, place: &str) -> Edit {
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

/// Stage 0–4 constant-output local adversarial shapes (`|delta_pieces| = O(1)`).
pub const NEXT_CASES: &[Case] = &[
    ("repeated-bof-insert", 1_000, |n| {
        let mut doc = String::with_capacity(n * 48);
        for idx in 0..n {
            if idx > 0 {
                doc.push_str("\n\n");
            }
            doc.push_str(&format!(
                "Paragraph {idx:05} holds plain deterministic text."
            ));
        }
        (doc, Edit::insert(0, "Head 00000 paragraph.\n\n"))
    }),
    ("repeated-midpoint-insert", 1_000, |n| {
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
        let mid = doc.find(&needle).expect("expected midpoint paragraph");
        (doc, Edit::insert(mid, "Mid 00000 paragraph.\n\n"))
    }),
    ("duplicate-def-winner-edit", 1_000, |n| {
        let mut doc = String::with_capacity(n * 28 + 32);
        doc.push_str("Consumer [dup] at top.\n\n");
        let first_url = doc.len() + 8;
        for idx in 0..n {
            doc.push_str(&format!("[dup]: /url_{idx:05}\n"));
        }
        (doc, Edit::replace(first_url, first_url + 9, "url_XXXXX"))
    }),
    ("fenced-info-edit", 1_000, |n| {
        let mut doc = String::with_capacity(n * 28 + 32);
        doc.push_str("```rust\n");
        for idx in 0..n {
            doc.push_str(&format!("let item_{idx:05} = {idx};\n"));
        }
        doc.push_str("```\n");
        (doc, Edit::replace(3, 7, "ts"))
    }),
    ("callout-header-edit", 1_000, |n| {
        let mut doc = String::with_capacity(n * 44 + 32);
        doc.push_str("> [!NOTE] Callout\n");
        for idx in 0..n {
            doc.push_str(&format!(">\n> Callout block {idx:05} text.\n"));
        }
        (doc, Edit::replace(4, 8, "TIP"))
    }),
    ("trailing-anchor-attach", 1_000, |n| {
        let mut doc = String::with_capacity(n * 32 + 16);
        for idx in 0..n {
            doc.push_str(&format!("- Item {idx:05} text.\n"));
        }
        doc.push_str("#list-id\n");
        let at = doc.len() - 1;
        (doc, Edit::insert(at, "#"))
    }),
    ("wide-table-body-pipe", 40_000, |n| {
        let source = wide_table(n);
        let at = source.rfind("\n| c").expect("expected body row") + 4;
        (source, Edit::insert(at, " | "))
    }),
    ("long-dest-line", 4_000, |n| {
        let mut doc = String::with_capacity(n * 16 + 64);
        doc.push_str("lead\n\n[label](/path/");
        for idx in 0..n {
            doc.push_str(&format!("part_{idx:05}/"));
        }
        doc.push_str("end)\n\nafter\n");
        let needle = format!("part_{:05}", n / 2);
        let pos = doc.find(&needle).expect("expected middle destination") + 5;
        (doc, Edit::replace(pos, pos + 5, "XXXXX"))
    }),
    ("long-attr-line", 4_000, |n| {
        let mut doc = String::with_capacity(n * 16 + 64);
        doc.push_str("lead\n\n[span]{");
        for idx in 0..n {
            doc.push_str(&format!(".cls_{idx:05} "));
        }
        doc.push_str("#end}\n\nafter\n");
        let needle = format!(".cls_{:05}", n / 2);
        let pos = doc.find(&needle).expect("expected middle class") + 5;
        (doc, Edit::replace(pos, pos + 5, "XXXXX"))
    }),
    ("long-wide-backtick-code", 4_000, |n| {
        let ticks = "`".repeat(72);
        let head = format!("{ticks} ");
        let tail = format!(" {ticks}\n\nafter\n");
        one_line(n, &head, "code", &tail)
    }),
    ("long-paragraph-with-email", 1_000, |n| {
        let mut doc = String::with_capacity(n * 44 + 64);
        let mid = n / 2;
        for idx in 0..n {
            if idx == mid {
                doc.push_str(&format!("line {idx:05} contact user@example.com in text\n"));
            } else {
                doc.push_str(&format!("line {idx:05} plain words without mail\n"));
            }
        }
        let needle = format!("line {:05}", mid / 2);
        let pos = doc.find(&needle).expect("expected quarter line") + 5;
        (doc, Edit::replace(pos, pos + 5, "XXXXX"))
    }),
    ("long-unbroken-word-no-at", 4_000, |n| {
        solid(n, "", "atextword", "\n\nafter\n")
    }),
    ("loose-end-paragraph", 1_000, |n| {
        let mut doc = String::with_capacity(n * 48);
        for idx in 0..n {
            doc.push_str(&format!("line {idx:05} with [ open and * star\n"));
        }
        let needle = format!("line {:05}", n / 2);
        let pos = doc.find(&needle).expect("expected middle line") + 5;
        (doc, Edit::replace(pos, pos + 5, "XXXXX"))
    }),
    ("nested-cross-pairs", 500, |n| {
        let half = (n / 2).max(2);
        let mut doc = String::with_capacity(half * 64);
        for idx in 0..half {
            doc.push_str(&format!("**a {idx:05} [open\n"));
        }
        for idx in 0..half {
            doc.push_str(&format!("close] b {:05}**\n", half + idx));
        }
        let needle = format!("**a {:05}", half / 2);
        let pos = doc.find(&needle).expect("expected middle opener") + 4;
        (doc, Edit::replace(pos, pos + 5, "XXXXX"))
    }),
    ("deferred-closers-single", 1_000, |n| {
        let mut doc = String::with_capacity(n * 12 + 32);
        doc.push_str("*a 00000 [ ");
        for idx in 1..=n {
            doc.push_str(&format!("b{idx:05}* "));
        }
        doc.push_str("\n\nafter\n");
        let needle = format!("b{:05}*", n / 2);
        let pos = doc.find(&needle).expect("expected middle closer") + 1;
        (doc, Edit::replace(pos, pos + 5, "XXXXX"))
    }),
    ("deferred-closers-nested", 500, |n| {
        let half = (n / 2).max(2);
        let mut doc = String::with_capacity(half * 24 + 32);
        for idx in 0..half {
            doc.push_str(&format!("*a{idx:05} "));
        }
        doc.push_str("[ ");
        for idx in 0..half {
            doc.push_str(&format!("b{:05}* ", half + idx));
        }
        doc.push_str("\n\nafter\n");
        let needle = format!("b{:05}*", half + half / 2);
        let pos = doc.find(&needle).expect("expected middle closer") + 1;
        (doc, Edit::replace(pos, pos + 5, "XXXXX"))
    }),
    ("eof-append-under-unclosed", 1_000, |n| {
        let mut doc = String::with_capacity(n * 44 + 48);
        doc.push_str("> %%\n> open 00000\n\n");
        for idx in 1..=n {
            doc.push_str(&format!("Tail block {idx:05} plain text.\n\n"));
        }
        let at = doc.len();
        (doc, Edit::insert(at, "z"))
    }),
    ("titled-reference-defs", 1_000, |n| {
        let mut doc = String::with_capacity(n * 42 + 32);
        for idx in 0..n {
            doc.push_str(&format!("[k{idx:05}]: /url \"title {idx:05}\" {{.cls}}\n"));
        }
        doc.push_str("Tail prose line.\n");
        let needle = format!("title {:05}", n / 2);
        let pos = doc.find(&needle).expect("expected middle title") + 6;
        (doc, Edit::replace(pos, pos + 5, "XXXXX"))
    }),
    ("quoted-inline-paragraph", 1_000, |n| {
        let mut doc = String::with_capacity(n * 32);
        for idx in 0..n {
            doc.push_str(&format!("> `c{idx:05}` [a{idx:05}](u)\n"));
        }
        let needle = format!("`c{:05}`", n / 2);
        let pos = doc.find(&needle).expect("expected middle quoted code") + 2;
        (doc, Edit::replace(pos, pos + 5, "XXXXX"))
    }),
];

/// Genuinely cascading adversarial shapes (`|delta_pieces| = Theta(K)`), gated on
/// bounded instructions per changed piece/part and oracle-exact diff tightness.
pub const CASCADE_CASES: &[Case] = &[
    ("wide-cell-pipe-split", 1_000, |n| {
        let mut doc = String::with_capacity(n * 14 + 64);
        doc.push_str("| H1 | H2 |\n| - | - |\n| *a ");
        let split_at = doc.len();
        for idx in 0..n {
            doc.push_str(&format!("word {idx:05} "));
        }
        doc.push_str("b* | tail |\n");
        (doc, Edit::insert(split_at, "| "))
    }),
    ("wide-table-col-count-change", 1_000, |n| {
        let head = "| H1 | H2 |\n| - | - |\n";
        let mut doc = String::with_capacity(n * 36 + 32);
        doc.push_str(head);
        for idx in 0..n {
            doc.push_str(&format!("| a{idx:05} | b{idx:05} | c{idx:05} |\n"));
        }
        (
            doc,
            Edit::replace(0, head.len(), "| H1 | H2 | H3 |\n| - | - | - |\n"),
        )
    }),
    ("setext-underline-toggle", 1_000, |n| {
        let mut doc = String::with_capacity(n * 36 + 16);
        for idx in 0..n {
            doc.push_str(&format!("line {idx:05} of multi-tile prose\n"));
        }
        let at = doc.len();
        doc.push_str("x\n\nafter\n");
        (doc, Edit::replace(at, at + 1, "==="))
    }),
    ("toggle-leading-backtick", 1_000, |n| {
        let mut doc = String::with_capacity(n * 10 + 16);
        for idx in 0..n {
            doc.push_str(&format!("`c{idx:05}` "));
        }
        doc.push('\n');
        (doc, Edit::insert(0, "`"))
    }),
    ("toggle-leading-emphasis", 1_000, |n| {
        let mut doc = String::with_capacity(n * 10 + 16);
        for idx in 0..n {
            doc.push_str(&format!("*e{idx:05}* "));
        }
        doc.push('\n');
        (doc, Edit::insert(0, "*"))
    }),
    ("unclosed-bof-fence-toggle", 1_000, |n| {
        let mut doc = String::with_capacity(n * 44 + 16);
        doc.push_str("``\n\n");
        for idx in 0..n {
            doc.push_str(&format!("Paragraph {idx:05} under toggled fence.\n\n"));
        }
        (doc, Edit::insert(2, "`"))
    }),
];

/// `NEXT_CASES` shapes whose primary edit targets a fixed structural boundary.
pub const NEXT_FIXED: &[&str] = &[
    "repeated-bof-insert",
    "repeated-midpoint-insert",
    "duplicate-def-winner-edit",
    "fenced-info-edit",
    "callout-header-edit",
    "trailing-anchor-attach",
    "wide-table-body-pipe",
    "eof-append-under-unclosed",
];

/// `NEXT_CASES` shapes of one long line evaluated across `SPREAD_EDITS` positions.
pub const NEXT_SPREAD: &[&str] = &[
    "long-dest-line",
    "long-attr-line",
    "long-wide-backtick-code",
    "long-unbroken-word-no-at",
    "deferred-closers-single",
    "deferred-closers-nested",
];
