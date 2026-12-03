//! Edits that are local stay local, in each of the adversarial shapes, and
//! edits that are not list the tiles that changed and no other
//! (`docs/architecture/editor-integration.md` A1.5, A2.2, A2.2a, A3.1, A3.2,
//! A4.1, A4.2, A7.2).
//!
//! After each transaction the session's tiles are those of a session opened
//! on the same text, and the diff is checked beside both snapshots
//! (`diffs::check_diff`).

mod checks;
mod diffs;
#[allow(dead_code)]
mod shapes;

use markdown_core::ast::Bounds;
use markdown_core::session::{
    Cause, Class, DialectProfile, Edit, EditDiff, Session, Snapshot, Unit,
};

/// The size of each shape here: the shapes are the same at each size.
const SIZE: usize = 24;

/// Both predefined profiles (A8.5).
fn profiles() -> [DialectProfile; 2] {
    [DialectProfile::core(), DialectProfile::commonmark()]
}

/// Commit `edits`, and check what the session reads and what the diff
/// lists beside a session opened on the new text.
fn commit(session: &mut Session, profile: &DialectProfile, edits: &[Edit]) -> EditDiff {
    let before = session.snapshot();
    let (after, diff) = session
        .submit_edits(before.revision(), edits)
        .expect("expected a valid edit");
    let text = after.text();
    let fresh = Session::open(&text, profile.clone()).expect("expected a session");
    let fresh = fresh.snapshot();
    checks::check_nodes(&text, &after);
    checks::check_tokens(&text, &after);
    checks::check_same(&text, &after, &fresh);
    diffs::check_diff(&text, &before, &after, &diff);
    assert!(
        after.counters().fallback_reasons.is_empty(),
        "a whole pass in {text:?}"
    );
    diff
}

/// A small deterministic source of numbers.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, below: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from((self.0 >> 33) % (below as u64)).expect("expected a small number")
    }
}

/// Where each number of five digits starts in `source`.
fn numbers(source: &str) -> Vec<usize> {
    let bytes = source.as_bytes();
    (0..bytes.len().saturating_sub(4))
        .filter(|at| {
            bytes[*at..*at + 5].iter().all(u8::is_ascii_digit)
                && (*at == 0 || !bytes[*at - 1].is_ascii_digit())
        })
        .collect()
}

/// The shapes whose one edit is in the text of a block.
fn local_shapes() -> impl Iterator<Item = &'static shapes::Case> {
    shapes::CASES
        .iter()
        .filter(|(name, _, _)| !shapes::FIXED.contains(name))
}

/// A2.2: one character whose effect is local lists two tiles at most, in
/// each shape, at its start, its middle and its end.
#[test]
fn one_character_lists_two_tiles_at_most() {
    for profile in profiles() {
        for (name, _, build) in local_shapes() {
            let (source, middle) = build(SIZE);
            for place in ["start", "middle", "end"] {
                let at = match place {
                    "middle" => *numbers(&source)
                        .iter()
                        .find(|at| **at >= middle.range.start)
                        .unwrap_or(&middle.range.start),
                    _ => shapes::edit_at(&source, middle.clone(), place).range.start,
                };
                let mut session =
                    Session::open(&source, profile.clone()).expect("expected a session");
                for edit in [
                    Edit::replace(at, at + 1, "X"),
                    Edit::insert(at + 1, "z"),
                    Edit::delete(at, at + 1),
                ] {
                    let diff = commit(&mut session, &profile, &[edit]);
                    assert!(diff.tiles.len() <= 2, "{name} at {place}: {:?}", diff.tiles);
                    assert!(
                        diff.tiles
                            .iter()
                            .all(|tile| !tile.causes.has(Cause::Container)),
                        "{name} at {place}: {:?}",
                        diff.tiles
                    );
                }
            }
        }
    }
}

/// The inline scripts of A3.1, each with its marker bytes (`m`).
const INLINE: &[(&str, &str)] = &[
    ("*x*", "m.m"),
    ("**x**", "mm.mm"),
    ("_x_", "m.m"),
    ("__x__", "mm.mm"),
    ("~~x~~", "mm.mm"),
    ("~x~", "m.m"),
    ("^x^", "m.m"),
    ("==x==", "mm.mm"),
    ("++x++", "mm.mm"),
    ("`x`", "m.m"),
    ("``x``", "mm.mm"),
    ("[x](u \"t\")", "m.mm..m.mm"),
    ("![x](u)", "mm.mm.m"),
    ("[x][r]", "m.mm.m"),
    ("[^n]", "mm.m"),
    ("^[n]", "mm.m"),
    ("[[x]]", "mm.mm"),
    ("$x$", "m.m"),
    ("$$x$$", "mm.mm"),
    ("<https://x>", "m.........m"),
    ("%%x%%", "mm.mm"),
    ("<!--x-->", "........"),
    ("[x]{.c}", "m.mm..m"),
];

/// The block openers of A3.1.
const OPENERS: &[&str] = &["```\n", "~~~\n", "$$\n", ":::\n", "> [!note]\n", "---\n"];

/// Shapes whose numbers are in the lines of a code or formula block: what
/// is written there is the block's text, and marks nothing.
const VERBATIM: &[&str] = &["fenced-code", "list-fenced-code", "formula-block"];

/// The class of the token of `snapshot` that holds the byte at `at`.
fn class_at(snapshot: &Snapshot, at: usize) -> Class {
    let tile = snapshot.tile_at_byte(at).expect("expected a tile");
    let tokens = snapshot.tile_tokens(tile).expect("expected a tile");
    tokens
        .iter()
        .find(|token| token.bounds.start <= at && at < token.bounds.end)
        .map(|token| token.class)
        .expect("expected a token at each byte")
}

/// A3.1, A3.2: each inline script, written one character a transaction
/// before a number picked with dice in each shape. At each prefix the
/// session reads what a fresh parse reads, each marker byte written so far
/// is a delimiter with a state or literal and not content, and the diff
/// lists the host's tile alone.
#[test]
fn inline_scripts_in_each_shape() {
    let mut dice = Dice(0x5eed);
    for profile in profiles() {
        for (name, _, build) in local_shapes() {
            let (source, _) = build(SIZE);
            let places = numbers(&source);
            for (script, marks) in INLINE {
                let at = places[dice.roll(places.len())];
                let mut session =
                    Session::open(&source, profile.clone()).expect("expected a session");
                for count in 0..script.len() {
                    let diff = commit(
                        &mut session,
                        &profile,
                        &[Edit::insert(at + count, &script[count..=count])],
                    );
                    let snapshot = session.snapshot();
                    let host = snapshot.tile_at_byte(at).expect("expected a tile");
                    let host = snapshot.tile_bounds_at(host);
                    assert!(
                        diff.tiles.len() == 1 && diff.tiles[0].new == host,
                        "{name}: {:?} of {script:?} lists {:?}",
                        &script[..=count],
                        diff.tiles
                    );
                    // The marks of the scripts are those of the core dialect.
                    if VERBATIM.contains(name) || profile.id() != DialectProfile::core().id() {
                        continue;
                    }
                    for (index, mark) in marks.bytes().take(count + 1).enumerate() {
                        let class = class_at(&snapshot, at + index);
                        assert!(
                            mark != b'm' || matches!(class, Class::Delimiter(_) | Class::Literal),
                            "{name}: byte {index} of {:?} of {script:?} is {class:?}",
                            &script[..=count]
                        );
                    }
                }
            }
        }
    }
}

/// A3.1, A4.2: each block opener, written one character a transaction at
/// the start of a line picked with dice in each shape, and then removed
/// the same way. Each diff lists the tiles whose reading changed and no
/// other (`commit` checks it beside a fresh parse), and with the opener
/// removed the document reads as it did.
#[test]
fn block_openers_in_each_shape() {
    let mut dice = Dice(0x0b10c);
    for profile in profiles() {
        for (name, _, build) in shapes::CASES {
            let (source, _) = build(SIZE);
            let lines: Vec<usize> = std::iter::once(0)
                .chain(source.match_indices('\n').map(|(at, _)| at + 1))
                .filter(|at| *at < source.len())
                .collect();
            for opener in OPENERS {
                for at in [0, lines[dice.roll(lines.len())]] {
                    let mut session =
                        Session::open(&source, profile.clone()).expect("expected a session");
                    let first = session.snapshot();
                    for count in 0..opener.len() {
                        commit(
                            &mut session,
                            &profile,
                            &[Edit::insert(at + count, &opener[count..=count])],
                        );
                    }
                    for count in (0..opener.len()).rev() {
                        commit(
                            &mut session,
                            &profile,
                            &[Edit::delete(at + count, at + count + 1)],
                        );
                    }
                    let last = session.snapshot();
                    assert_eq!(last.text(), source, "{name}: {opener:?} at {at}");
                    checks::check_same(&source, &last, &first);
                }
            }
        }
    }
}

/// A4.2: a fence, an HTML block, a formula block, a directive, a comment
/// block and frontmatter, opened before the rest of a document and closed
/// after one line of it. Opened, each lists the tiles that read otherwise
/// and no other; closed, the tiles after it read as they did.
#[test]
fn constructs_that_open_and_close() {
    let rest: String = (0..40).map(|at| format!("Line {at:05} *x*.\n\n")).collect();
    for profile in profiles() {
        for (open, close) in [
            ("```\n", "```\n"),
            ("~~~\n", "~~~\n"),
            ("<div>\n", "</div>\n\n"),
            ("<!--\n", "-->\n\n"),
            ("$$\n", "$$\n"),
            (":::box\n", ":::\n"),
            ("%%\n", "%%\n"),
            ("---\n", "---\n"),
        ] {
            let source = format!("Lead.\n\n{rest}");
            for at in [0, 7] {
                let mut session =
                    Session::open(&source, profile.clone()).expect("expected a session");
                let first = session.snapshot();
                let opened = commit(&mut session, &profile, &[Edit::insert(at, open)]);
                let line = at + open.len() + source[at..].find('\n').expect("expected a line") + 1;
                let closed = commit(&mut session, &profile, &[Edit::insert(line, close)]);
                // What reads otherwise when the construct closes is what
                // read otherwise when it opened: no more is read.
                assert!(
                    closed.tiles.len() <= opened.tiles.len() + 2,
                    "{open:?}: {} tiles, then {}",
                    opened.tiles.len(),
                    closed.tiles.len()
                );
                commit(
                    &mut session,
                    &profile,
                    &[Edit::delete(line, line + close.len())],
                );
                commit(&mut session, &profile, &[Edit::delete(at, at + open.len())]);
                checks::check_same(&source, &session.snapshot(), &first);
            }
        }
    }
}

/// A1.5: the first tile of a quote and of a list of 10,000 lines is
/// written anew: the diff lists that tile, and at most the one after it,
/// not the tiles of the lines that hold later prefixes.
#[test]
fn first_tile_of_a_container_of_10000_lines() {
    for (first, line) in [
        ("> Quote line 00000\n>\n", "> Quote line"),
        ("- List item 00000\n", "- List item"),
        ("1. List item 00000\n", "1. List item"),
        ("> - Item 00000\n", "> - Item"),
    ] {
        let mut source = String::from(first);
        let lines = 10_000 / first.matches('\n').count();
        for at in 1..lines {
            source.push_str(&first.replace("00000", &format!("{at:05}")));
        }
        let mut session =
            Session::open(&source, DialectProfile::core()).expect("expected a session");
        let before = session.snapshot();
        let tile = before.tile_bounds_at(0).expect("expected a tile");
        let (after, diff) = session
            .submit_edits(
                before.revision(),
                &[Edit::replace(
                    tile.start,
                    tile.end,
                    first.replace("00000", "other *words*"),
                )],
            )
            .expect("expected a valid edit");
        assert!(diff.tiles.len() <= 2, "{line}: {:?}", diff.tiles);
        assert_eq!(diff.tiles[0].old, Some(tile));
        diffs::check_diff(line, &before, &after, &diff);
        assert!(after.counters().fallback_reasons.is_empty());
    }
}

/// The tiles of `diff` with `Cause::Container`, as their new bounds.
fn contained(diff: &EditDiff) -> Vec<Bounds> {
    diff.tiles
        .iter()
        .filter(|tile| tile.causes.has(Cause::Container))
        .filter_map(|tile| tile.new)
        .collect()
}

/// A2.2a: an identifier line that comes after a list, a callout and a
/// table, and goes, and the attributes of an opener that become others:
/// each tile of that container is listed with `Cause::Container`, and the
/// path of each reads as a fresh parse's (`commit` checks both).
#[test]
fn container_fields_reach_each_tile() {
    let profile = DialectProfile::core();
    for (name, body, tiles) in [
        ("list", "- one\n- two\n- three\n", 3),
        ("callout", "> [!note] Title\n> one\n>\n> two\n", 2),
        ("table", "| a | b |\n| - | - |\n| 1 | 2 |\n| 3 | 4 |\n", 3),
    ] {
        let source = format!("Lead.\n\n{body}\nTail.\n");
        let mut session = Session::open(&source, profile.clone()).expect("expected a session");
        let at = 7 + body.len();
        let line = "\n#name#\n";
        let came = commit(&mut session, &profile, &[Edit::insert(at, line)]);
        assert!(
            contained(&came).len() >= tiles,
            "{name}: an identifier came: {:?}",
            came.tiles
        );
        assert!(
            contained(&came)
                .iter()
                .all(|tile| tile.start >= 7 && tile.end <= at + 1),
            "{name}: {:?}",
            came.tiles
        );
        let went = commit(&mut session, &profile, &[Edit::delete(at, at + line.len())]);
        assert!(
            contained(&went).len() >= tiles,
            "{name}: an identifier went: {:?}",
            went.tiles
        );
    }

    let source = ":::box{.one}\nfirst\n\nsecond\n\nthird\n:::\n\nTail.\n";
    let mut session = Session::open(source, profile.clone()).expect("expected a session");
    let at = source.find("one").expect("expected the class");
    let diff = commit(&mut session, &profile, &[Edit::replace(at, at + 3, "two")]);
    assert!(contained(&diff).len() >= 3, "attributes: {:?}", diff.tiles);
}

/// What a link of `snapshot` named `label` leads to.
fn leads(snapshot: &Snapshot, label: &str) -> Option<String> {
    snapshot
        .resolve_reference(label)
        .map(|found| format!("{:?}", found.destination))
}

/// The tiles of `diff` with `Cause::Reference`.
fn referred(diff: &EditDiff) -> usize {
    diff.tiles
        .iter()
        .filter(|tile| tile.causes.has(Cause::Reference))
        .count()
}

/// A4.1: a definition added, shadowed, relabelled (case, inner space) and
/// removed inside each container, with its two hosts outside: each
/// transaction that makes the label lead elsewhere lists both hosts with
/// `Cause::Reference`, and one that does not lists neither.
#[test]
fn definitions_inside_each_container() {
    let profile = DialectProfile::core();
    for (name, open, prefix, close) in [
        ("document", "", "", ""),
        ("quote", "", "> ", ""),
        ("list", "- item\n\n", "  ", ""),
        ("ordered list", "1. item\n\n", "   ", ""),
        ("callout", "> [!note] Title\n", "> ", ""),
        ("directive", ":::box\n", "", ":::\n"),
        ("footnote", "[^note]: text\n\n", "    ", ""),
        ("definition", "Term\n:   text\n\n", "    ", ""),
        ("quoted list", "> - item\n>\n", ">   ", ""),
    ] {
        let hosts = "See [The Name] here.\n\nAnd [the  name][] there.\n\n";
        let source = format!("{hosts}{open}{prefix}words\n{close}\nTail [^note].\n");
        let mut session = Session::open(&source, profile.clone()).expect("expected a session");
        let at = hosts.len() + open.len();
        let step = |session: &mut Session, edit: Edit, moves: bool, what: &str| {
            let before = leads(&session.snapshot(), "the name");
            let diff = commit(session, &profile, &[edit]);
            let after = leads(&session.snapshot(), "the name");
            assert_eq!(before != after, moves, "{name}: {what}");
            assert_eq!(
                referred(&diff),
                if moves { 2 } else { 0 },
                "{name}: {what}: {:?}",
                diff.tiles
            );
        };
        let first = format!("{prefix}[the name]: /one\n\n");
        step(&mut session, Edit::insert(at, &first), true, "added");
        // An earlier definition of the same label wins.
        let other = format!("{prefix}[THE NAME]: /two\n\n");
        step(&mut session, Edit::insert(at, &other), true, "shadowed");
        // The label of the winner in another case and with inner space
        // is the same label.
        let label = at + prefix.len() + 1;
        step(
            &mut session,
            Edit::replace(label, label + 8, "The   Name"),
            false,
            "relabelled alike",
        );
        // With another label the first definition wins again.
        step(
            &mut session,
            Edit::replace(label, label + 10, "another"),
            true,
            "relabelled",
        );
        let size = other.len() - 1;
        step(
            &mut session,
            Edit::delete(at, at + size),
            false,
            "an unused one removed",
        );
        step(
            &mut session,
            Edit::delete(at, at + first.len()),
            true,
            "removed",
        );
        assert_eq!(session.snapshot().text(), source, "{name}");
    }
}

/// A4.1: a footnote definition added and removed, and a definition in an
/// open fence that then closes before it.
#[test]
fn footnotes_and_a_definition_behind_a_fence() {
    let profile = DialectProfile::core();
    let source = "Host [^n] and [name].\n\nMiddle.\n\n";
    let mut session = Session::open(source, profile.clone()).expect("expected a session");
    let note = "[^n]: The note.\n";
    let came = commit(&mut session, &profile, &[Edit::insert(source.len(), note)]);
    assert_eq!(came.tiles[0].new, Some(Bounds::new(0, 23)), "{came:?}");
    assert!(came.tiles[0].causes.has(Cause::Structure), "{came:?}");
    let went = commit(
        &mut session,
        &profile,
        &[Edit::delete(source.len(), source.len() + note.len())],
    );
    assert_eq!(went.tiles[0].new, Some(Bounds::new(0, 23)), "{went:?}");

    // The fence is open to the end, and the definition is its text.
    let fence = "```\ncode\n";
    let tail = "\n[name]: /target\n";
    let end = source.len() + fence.len();
    commit(
        &mut session,
        &profile,
        &[Edit::insert(source.len(), format!("{fence}{tail}"))],
    );
    assert_eq!(leads(&session.snapshot(), "name"), None);
    // The fence closes before it: the definition is one, and the host's
    // link leads to it.
    let closed = commit(&mut session, &profile, &[Edit::insert(end, "```\n")]);
    assert!(leads(&session.snapshot(), "name").is_some());
    assert_eq!(closed.tiles[0].new, Some(Bounds::new(0, 23)), "{closed:?}");
    assert!(closed.tiles[0].causes.has(Cause::Reference), "{closed:?}");
    let opened = commit(&mut session, &profile, &[Edit::delete(end, end + 4)]);
    assert_eq!(leads(&session.snapshot(), "name"), None);
    assert!(opened.tiles[0].causes.has(Cause::Reference), "{opened:?}");
}

/// The offset in UTF-16 code units of byte `at` of `text`, counted here.
fn wide(text: &str, at: usize) -> usize {
    text[..at].encode_utf16().count()
}

/// A7.2: in a session whose unit is UTF-16, each offset of the diff
/// message is the count of UTF-16 code units before that byte: of the old
/// text for what was, and of the new text for what is.
#[test]
fn diff_offsets_in_wide_units() {
    let source = "# 🦀 猫 Head\n\nSee 𝒳 [ref] é.\n\n- 🦀 one\n- 猫 two\n\n[ref]: /v1\n";
    let mut session = Session::open_with_unit(source, DialectProfile::core(), Unit::Utf16)
        .expect("expected a session");
    let mut text = source.to_string();
    for (find, with) in [
        ("猫 Head", "🦀🦀 Head"),
        ("/v1", "/𝒳2"),
        ("- 猫 two\n", "- 猫 two\n\n- 🦀\n"),
        ("𝒳 [ref]", "[ref]"),
        ("# ", ""),
    ] {
        let at = text.find(find).expect("expected the words");
        let edit = Edit::replace(at, at + find.len(), with);
        let before = session.snapshot();
        let (after, diff) = session
            .submit_edits_in_unit(before.revision(), Unit::Utf8, std::slice::from_ref(&edit))
            .expect("expected a valid edit");
        let next = after.text();
        let sent = markdown_core::wire::encode_diff(
            &diff,
            before.source_text(),
            after.source_text(),
            Unit::Utf16,
        );
        // The fields of the message, read here: `u32` counts and offsets.
        let mut cursor = 9 + 16;
        let mut read = |size: usize| {
            let mut value = 0u64;
            for (shift, byte) in sent[cursor..cursor + size].iter().enumerate() {
                value |= u64::from(*byte) << (8 * shift);
            }
            cursor += size;
            usize::try_from(value).expect("expected a small number")
        };
        let want = |text: &str, bounds: Bounds| (wide(text, bounds.start), wide(text, bounds.end));
        assert_eq!(read(4), diff.text_edits.len());
        for each in &diff.text_edits {
            assert_eq!((read(4), read(4)), want(&text, each.old_range), "{find:?}");
            assert_eq!((read(4), read(4)), want(&next, each.new_range), "{find:?}");
        }
        assert_eq!(read(4), diff.tiles.len());
        assert!(!diff.tiles.is_empty());
        for tile in &diff.tiles {
            assert_eq!(
                read(8),
                usize::try_from(tile.owner.0).expect("expected an owner")
            );
            assert_eq!(read(1), usize::from(tile.old.is_some()));
            if let Some(old) = tile.old {
                assert_eq!((read(4), read(4)), want(&text, old), "{find:?}");
            }
            assert_eq!(read(1), usize::from(tile.new.is_some()));
            if let Some(new) = tile.new {
                assert_eq!((read(4), read(4)), want(&next, new), "{find:?}");
            }
            assert_eq!(read(1), usize::from(tile.causes.bits()));
        }
        assert_eq!(cursor, sent.len());
        text = next;
    }
}
