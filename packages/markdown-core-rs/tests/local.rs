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

use markdown_core::ast::{Attributes, Bounds, Kind, Node};
use markdown_core::session::{
    Base, Cause, Class, DialectProfile, Edit, EditDiff, Partner, ProfileChoice, Session, Snapshot,
    TokenOwner, Unit,
};

/// The size of each shape here: the shapes are the same at each size.
const SIZE: usize = 24;

/// Both predefined profiles (A8.5).
fn profiles() -> [DialectProfile; 2] {
    [Base::Core, Base::CommonMark]
        .map(|base| DialectProfile::from_choice(&ProfileChoice::of(base)).expect("expected a base"))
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
                        diff.containers.is_empty(),
                        "{name} at {place}: {:?}",
                        diff.containers
                    );
                }
            }
        }
    }
}

/// The inline scripts of A3.1, each with its marker bytes (`m`) in the core
/// dialect, and with those that are left with no feature on, where the
/// rest is content (`.`) and a `?` is not asked of: the dashes that close
/// an HTML comment are its text until its `>` is written, and no construct
/// starts at them. What opens and closes an HTML comment marks in each
/// dialect: with no feature on the node is HTML that holds them.
const INLINE: &[(&str, &str, &str)] = &[
    ("*x*", "m.m", "m.m"),
    ("**x**", "mm.mm", "mm.mm"),
    ("_x_", "m.m", "m.m"),
    ("__x__", "mm.mm", "mm.mm"),
    ("~~x~~", "mm.mm", "....."),
    ("~x~", "m.m", "..."),
    ("^x^", "m.m", "..."),
    ("==x==", "mm.mm", "....."),
    ("++x++", "mm.mm", "....."),
    ("`x`", "m.m", "m.m"),
    ("``x``", "mm.mm", "mm.mm"),
    ("[x](u \"t\")", "m.mm..m.mm", "m.mm..m.mm"),
    ("![x](u)", "mm.mm.m", "mm.mm.m"),
    ("[x][r]", "m.mm.m", "m.mm.m"),
    ("[^n]", "mm.m", "m..m"),
    ("^[n]", "mm.m", ".m.m"),
    ("[[x]]", "mm.mm", "mm.mm"),
    ("$x$", "m.m", "..."),
    ("$$x$$", "mm.mm", "....."),
    ("<https://x>", "m.........m", "m.........m"),
    ("%%x%%", "mm.mm", "....."),
    ("<!--x-->", "mmmm...m", "mmmm.??m"),
    ("[x]{.c}", "m.mm..m", "m.m...."),
];

/// The block openers of A3.1.
const OPENERS: &[&str] = &["```\n", "~~~\n", "$$\n", ":::\n", "> [!note]\n", "---\n"];

/// Shapes whose numbers are in the lines of a leaf that is kept as
/// written: what is written there is the leaf's text, and marks nothing.
const VERBATIM: &[&str] = &[
    "fenced-code",
    "list-fenced-code",
    "formula-block",
    "html-block",
    "indented-code",
    "comment-block",
    "quoted-comment",
    "quoted-comment-open",
    "quoted-comment-line",
    "metadata",
    "long-solid-code",
    "long-dest-line",
    "long-attr-line",
    "long-wide-backtick-code",
    "quoted-inline-paragraph",
];

/// Shapes whose numbers are in inline text only where a feature is on:
/// with none on, a footnote definition is a link definition, and its
/// number is in a destination.
const FEATURED: &[&str] = &["footnote-blocks", "definition-blocks"];

/// Shapes whose text after a number refuses attributes that start before
/// it: an equals sign right after a class is of no attributes, so the
/// brace before is content, as a fresh parse reads it.
const REFUSED: &[&str] = &["long-solid-pairs"];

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
/// lists the host's tile, and with it the lines of its paragraph that a
/// loose end makes it take in or let go.
#[test]
fn inline_scripts_in_each_shape() {
    let mut dice = Dice(0x5eed);
    for profile in profiles() {
        for (name, _, build) in local_shapes() {
            let (source, _) = build(SIZE);
            let places = numbers(&source);
            for (script, marks, plain) in INLINE {
                let at = places[dice.roll(places.len())];
                let mut session =
                    Session::open(&source, profile.clone()).expect("expected a session");
                for count in 0..script.len() {
                    let was_snap = session.snapshot();
                    let was_host = was_snap
                        .tile_at_byte(at + count)
                        .and_then(|tile| was_snap.tile_bounds_at(tile));
                    let diff = commit(
                        &mut session,
                        &profile,
                        &[Edit::insert(at + count, &script[count..=count])],
                    );
                    let snapshot = session.snapshot();
                    let host = snapshot.tile_at_byte(at).expect("expected a tile");
                    let host = snapshot.tile_bounds_at(host);
                    let floor = match (was_host, host) {
                        (Some(was_b), Some(now_b)) => Some(was_b.start.min(now_b.start)),
                        (_, now_opt) => now_opt.map(|b| b.start),
                    };
                    let host_item = diff.tiles.iter().find(|tile| tile.after == host);
                    let host_split = host_item.is_some_and(|tile| tile.before.is_none());
                    // Lines of a paragraph that a loose end ties are
                    // one tile: the host's tile takes those lines in, or
                    // lets them go, and no other tile is listed.
                    let lines = diff
                        .tiles
                        .iter()
                        .filter(|tile| tile.after != host)
                        .all(|tile| {
                            let split_head = host_split && tile.before == was_host;
                            (split_head || (tile.before.is_none() != tile.after.is_none()))
                                && tile.before.or(tile.after).is_some_and(|bounds| {
                                    floor.is_some_and(|lo| bounds.start >= lo)
                                })
                        });
                    assert!(
                        diff.tiles.iter().filter(|tile| tile.after == host).count() == 1 && lines,
                        "{name}: {:?} of {script:?} lists {:?}",
                        &script[..=count],
                        diff.tiles
                    );
                    let core = profile.id() == DialectProfile::core().id();
                    if VERBATIM.contains(name)
                        || REFUSED.contains(name)
                        || (!core && FEATURED.contains(name))
                    {
                        continue;
                    }
                    // What marks in the core dialect, and what is left of
                    // that with no feature on: a marker of a feature that
                    // is off is content (A8.2).
                    let marks = if core { marks } else { plain };
                    for (index, mark) in marks.bytes().take(count + 1).enumerate() {
                        let class = class_at(&snapshot, at + index);
                        let marker = matches!(class, Class::Delimiter(_) | Class::Literal);
                        assert!(
                            match (core, mark) {
                                (true, b'm') => marker,
                                (false, b'm') => marker,
                                (false, b'.') => !marker,
                                _ => true,
                            },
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
        assert_eq!(diff.tiles[0].before, Some(tile));
        diffs::check_diff(line, &before, &after, &diff);
        assert!(after.counters().fallback_reasons.is_empty());
    }
}

/// The container bounds reported in `diff.containers`.
fn contained(diff: &EditDiff) -> Vec<Bounds> {
    diff.containers.iter().map(|item| item.bounds).collect()
}

/// A2.2a: an identifier line that comes after a list, a callout and a
/// table, and goes, and the attributes of an opener that become others:
/// `diff.containers` reports the surviving multi-tile container in `O(1)`
/// without flooding untouched interior tiles in `diff.tiles`, and the path
/// of each tile reads as a fresh parse's (`commit` checks both).
#[test]
fn container_fields_reach_each_tile() {
    use markdown_core::session::ShellField;
    let profile = DialectProfile::core();
    for (name, body) in [
        ("list", "- one\n- two\n- three\n"),
        ("callout", "> [!note] Title\n> one\n>\n> two\n"),
        ("table", "| a | b |\n| - | - |\n| 1 | 2 |\n| 3 | 4 |\n"),
    ] {
        let source = format!("Lead.\n\n{body}\nTail.\n");
        let mut session = Session::open(&source, profile.clone()).expect("expected a session");
        let at = 7 + body.len();
        let line = "\n#name#\n";
        let came = commit(&mut session, &profile, &[Edit::insert(at, line)]);
        assert_eq!(
            contained(&came),
            vec![Bounds::new(7, at + 7)],
            "{name}: an identifier came: {:?}",
            came.containers
        );
        assert!(
            came.containers[0].altered_fields.has(ShellField::Anchor),
            "{name}: {:?}",
            came.containers
        );
        assert!(came.tiles.len() <= 3, "{name}: {:?}", came.tiles);
        let went = commit(&mut session, &profile, &[Edit::delete(at, at + line.len())]);
        let want_bounds = session
            .snapshot()
            .container_bounds(1, 0)
            .expect("expected container");
        assert_eq!(
            contained(&went),
            vec![want_bounds],
            "{name}: an identifier went: {:?}",
            went.containers
        );
        assert!(
            went.containers[0].altered_fields.has(ShellField::Anchor),
            "{name}: {:?}",
            went.containers
        );
        assert!(went.tiles.len() <= 3, "{name}: {:?}", went.tiles);
    }

    let source = ":::box{.one}\nfirst\n\nsecond\n\nthird\n:::\n\nTail.\n";
    let mut session = Session::open(source, profile.clone()).expect("expected a session");
    let at = source.find("one").expect("expected the class");
    let diff = commit(&mut session, &profile, &[Edit::replace(at, at + 3, "two")]);
    assert_eq!(
        diff.containers.len(),
        1,
        "attributes: {:?}",
        diff.containers
    );
    assert!(
        diff.containers[0]
            .altered_fields
            .has(ShellField::Attributes),
        "attributes: {:?}",
        diff.containers
    );
    assert_eq!(diff.tiles.len(), 1, "attributes: {:?}", diff.tiles);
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

/// A label that a host asks for and makes no link of is in no node of the
/// host: a definition of it that comes, is another, or goes lists the tile
/// of the definition and no tile of a host (`commit` holds each diff
/// against a fresh parse, and the tiles that it names for the reference).
#[test]
fn a_label_that_makes_no_link_lists_no_host() {
    let profile = DialectProfile::core();
    for (host, define, other) in [
        (
            "See [^n](https://example.com) here.\n\n",
            "[^n]: note\n",
            "[^n]: other\n",
        ),
        ("See [a][b] here.\n\n", "[a]: /one\n", "[a]: /two\n"),
    ] {
        let source = format!("{host}Tail.\n\n");
        let mut session = Session::open(&source, profile.clone()).expect("expected a session");
        let at = source.len();
        let came = commit(&mut session, &profile, &[Edit::insert(at, define)]);
        assert_eq!(referred(&came), 0, "{host:?}: {:?}", came.tiles);
        let turned = commit(
            &mut session,
            &profile,
            &[Edit::replace(at, at + define.len(), other)],
        );
        assert_eq!(referred(&turned), 0, "{host:?}: {:?}", turned.tiles);
        let went = commit(
            &mut session,
            &profile,
            &[Edit::delete(at, at + other.len())],
        );
        assert_eq!(referred(&went), 0, "{host:?}: {:?}", went.tiles);
        assert_eq!(session.snapshot().text(), source, "{host:?}");
    }
    // A citation with a label after it is a link of that label where it
    // is defined: the host is listed for what it reads then.
    let source = "See @a [foo] here.\n\nTail.\n\n";
    let mut session = Session::open(source, profile.clone()).expect("expected a session");
    for edit in [
        Edit::insert(source.len(), "[foo]: /one\n"),
        Edit::delete(source.len(), source.len() + 12),
    ] {
        commit(&mut session, &profile, &[edit]);
    }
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
    assert_eq!(came.tiles[0].after, Some(Bounds::new(0, 23)), "{came:?}");
    assert!(came.tiles[0].causes.has(Cause::Structure), "{came:?}");
    let went = commit(
        &mut session,
        &profile,
        &[Edit::delete(source.len(), source.len() + note.len())],
    );
    assert_eq!(went.tiles[0].after, Some(Bounds::new(0, 23)), "{went:?}");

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
    assert_eq!(
        closed.tiles[0].after,
        Some(Bounds::new(0, 23)),
        "{closed:?}"
    );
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
        ("- 🦀 one\n", "- 🦀 one\n\n"),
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
            assert_eq!(read(1), usize::from(tile.before.is_some()));
            if let Some(old) = tile.before {
                assert_eq!((read(4), read(4)), want(&text, old), "{find:?}");
            }
            assert_eq!(read(1), usize::from(tile.after.is_some()));
            if let Some(new) = tile.after {
                assert_eq!((read(4), read(4)), want(&next, new), "{find:?}");
                assert_eq!(read(4), tile.touched_parts.len(), "{find:?}");
                for &part in &tile.touched_parts {
                    assert_eq!((read(4), read(4)), want(&next, part), "{find:?}");
                }
            }
            assert_eq!(read(1), usize::from(tile.causes.bits()));
        }
        assert_eq!(read(4), diff.containers.len(), "{find:?}");
        for item in &diff.containers {
            assert_eq!(
                read(8),
                usize::try_from(item.opener_owner.0).expect("expected an owner")
            );
            assert_eq!((read(4), read(4)), want(&next, item.bounds), "{find:?}");
            assert_eq!(read(2), usize::from(item.depth), "{find:?}");
            assert_eq!(read(1), usize::from(item.altered_fields.bits()), "{find:?}");
        }
        assert_eq!(cursor, sent.len());
        text = next;
    }
}

/// The fields of a message, read in order.
struct Fields<'a> {
    sent: &'a [u8],
    cursor: usize,
}

impl Fields<'_> {
    fn number(&mut self, size: usize) -> usize {
        let mut value = 0u64;
        for (shift, one) in self.sent[self.cursor..self.cursor + size]
            .iter()
            .enumerate()
        {
            value |= u64::from(*one) << (8 * shift);
        }
        self.cursor += size;
        usize::try_from(value).expect("expected a small number")
    }

    fn bounds(&mut self) -> (usize, usize) {
        (self.number(4), self.number(4))
    }

    fn flag(&mut self) -> bool {
        self.number(1) == 1
    }

    fn text(&mut self) {
        let size = self.number(4);
        self.cursor += size;
    }
}

/// A7.2: in a session whose unit is UTF-16, each offset of the tile token
/// message and of the tile node message is the count of UTF-16 code units
/// before that byte, as `encode_utf16` counts them.
#[test]
fn token_and_node_offsets_in_wide_units() {
    let source = concat!(
        "# 🦀 猫 *Head* 𝒳\n\n",
        "> [!note] 🦀 Title\n> See 𝒳 [ref] é and **猫**.\n>\n> ```rs\n> let 🦀 = 1;\n>\n> more 𝒳\n> ```\n\n",
        "- 🦀 one\n  - 猫 `two` 𝒳\n\n    text 🦀\n- [x] three\n\n",
        "| 🦀 | b |\n| - | - |\n| 猫 | 𝒳 |\n\n",
        "Term 🦀\n: Body 猫\n\n$$\n𝒳 + 1\n\nmore\n$$\n\n[ref]: /𝒳\n",
    );
    for profile in profiles() {
        let session =
            Session::open_with_unit(source, profile, Unit::Utf16).expect("expected a session");
        let snapshot = session.snapshot();
        let text = snapshot.source_text();
        let want = |bounds: Bounds| (wide(source, bounds.start), wide(source, bounds.end));
        let (mut heads, mut pieces, mut marks) = (0, 0, 0);
        for tile in 0..snapshot.tile_count() {
            let place = snapshot.tile_bounds_at(tile).expect("expected a tile");
            let tokens = snapshot.tile_tokens(tile).expect("expected a tile");
            let sent = markdown_core::wire::encode_tile_tokens(place, &tokens, text, Unit::Utf16);
            assert_eq!(sent[8], 4);
            let mut fields = Fields {
                sent: &sent,
                cursor: 9,
            };
            assert_eq!(fields.bounds(), want(place));
            assert_eq!(fields.number(4), tokens.len());
            for token in &tokens {
                assert_eq!(fields.bounds(), want(token.bounds));
                let class = fields.number(1);
                if let Class::Delimiter(mark) = token.class {
                    marks += 1;
                    assert_eq!(class, 1);
                    fields.cursor += 2;
                    let partner = match mark.partner {
                        None => (0, None),
                        Some(Partner::Local(index)) => (1, Some(index as usize)),
                        Some(Partner::Container(depth)) => (2, Some(usize::from(depth))),
                        Some(Partner::Apart) => (3, None),
                    };
                    assert_eq!(fields.number(1), partner.0);
                    if let Some(index) = partner.1 {
                        assert_eq!(fields.number(4), index);
                    }
                } else {
                    assert_ne!(class, 1);
                }
                let owner = match token.owner {
                    TokenOwner::Node(ordinal) => (0, Some(ordinal as usize)),
                    TokenOwner::Container(depth) => (1, Some(usize::from(depth))),
                    TokenOwner::Tile => (2, None),
                };
                assert_eq!(fields.number(1), owner.0);
                if let Some(index) = owner.1 {
                    assert_eq!(fields.number(4), index);
                }
            }
            assert_eq!(fields.cursor, sent.len());

            let nodes = snapshot.tile_nodes(tile).expect("expected a tile");
            let sent = markdown_core::wire::encode_tile_nodes(nodes.clone(), text, Unit::Utf16);
            assert_eq!(sent[8], 5);
            let mut fields = Fields {
                sent: &sent,
                cursor: 9,
            };
            assert_eq!(fields.bounds(), want(nodes.bounds));
            assert_eq!(fields.number(4), nodes.path.len());
            for head in &nodes.path {
                heads += 1;
                assert_eq!(fields.number(4), head.slot as usize);
                assert_eq!(fields.flag(), head.closed);
                assert_eq!(fields.flag(), head.opener.is_some());
                if let Some(opener) = head.opener {
                    assert_eq!(fields.bounds(), want(opener.bounds));
                    assert_eq!(fields.number(4), opener.head_nodes as usize);
                }
            }
            assert_eq!(fields.flag(), nodes.piece.is_some());
            if let Some(piece) = &nodes.piece {
                pieces += 1;
                assert_eq!(fields.bounds(), want(piece.bounds));
                fields.text();
            }
            // The nodes of the tile and then the nodes of the heads are the
            // records of a document whose content they are. The span of a
            // node is a range of the UTF-8 text in each unit, as it is in
            // a document.
            let mut content = nodes.nodes;
            content.extend(nodes.path.into_iter().map(|head| head.shell));
            let document = Node {
                span: nodes.bounds,
                anchor: None,
                attributes: Attributes::default(),
                kind: Kind::Document {
                    metadata: None,
                    content,
                },
            };
            let whole = markdown_core::wire::encode(&document).expect("expected a message");
            assert_eq!(&sent[fields.cursor..], &whole[9..], "tile {tile}");
        }
        assert!(heads > 0 && pieces > 0 && marks > 0);
    }
}

/// The message at `sent`, copied, and freed.
fn taken(sent: *mut u8) -> Vec<u8> {
    assert!(!sent.is_null());
    // SAFETY: a message starts with its mark and its size, and is that long.
    let copied = unsafe {
        let size = core::slice::from_raw_parts(sent.add(4), 4);
        let size = u32::from_le_bytes([size[0], size[1], size[2], size[3]]) as usize;
        core::slice::from_raw_parts(sent, size).to_vec()
    };
    // SAFETY: the message came from the parser and is freed once.
    unsafe { markdown_core::ffi::markdown_core_wire_free(sent) };
    copied
}

/// A snapshot held across the C ABI reads as the Rust snapshot of that
/// revision does, in the session's unit, and stays as it was while the
/// session is edited and after the session is closed.
#[test]
fn held_snapshots_across_the_abi() {
    use markdown_core::ffi;
    let source = "# 🦀 Head\n\n> [!note] 猫\n> ```rs\n> one 𝒳\n>\n> two\n> ```\n\n- *a* 🦀\n- b\n";
    let narrow = |tile: usize| u32::try_from(tile).expect("expected a small index");
    // SAFETY: the source is that long, and each handle is closed once below.
    unsafe {
        let session = ffi::markdown_core_session_open(source.as_ptr(), source.len(), 1);
        let held = ffi::markdown_core_session_snapshot(session);
        let first = session.as_ref().expect("expected a session").snapshot();
        let text = first.source_text();
        assert_eq!(ffi::markdown_core_snapshot_revision(held), 1);
        assert_eq!(
            ffi::markdown_core_snapshot_tile_count(held) as usize,
            first.tile_count()
        );
        let read = |held| {
            let mut list = vec![
                taken(ffi::markdown_core_snapshot_text(held)),
                taken(ffi::markdown_core_snapshot_document(held)),
            ];
            for tile in 0..ffi::markdown_core_snapshot_tile_count(held) {
                list.push(taken(ffi::markdown_core_snapshot_tile_tokens(held, tile)));
                list.push(taken(ffi::markdown_core_snapshot_tile_nodes(held, tile)));
            }
            list
        };
        let was = read(held);
        let mut pairs = 0;
        for tile in 0..first.tile_count() {
            let place = first.tile_bounds_at(tile).expect("expected a tile");
            let tokens = first.tile_tokens(tile).expect("expected a tile");
            let nodes = first.tile_nodes(tile).expect("expected a tile");
            assert_eq!(
                was[2 + 2 * tile],
                markdown_core::wire::encode_tile_tokens(place, &tokens, text, Unit::Utf16)
            );
            assert_eq!(
                was[3 + 2 * tile],
                markdown_core::wire::encode_tile_nodes(nodes.clone(), text, Unit::Utf16)
            );
            let owner = first.tile_owner_at(tile).expect("expected an owner");
            assert_eq!(
                ffi::markdown_core_snapshot_tile_of(held, owner.0),
                narrow(tile)
            );
            // A part of the tile is read from offsets in it, in the unit of
            // the session, and the whole of it from its bounds.
            let (start, end) = (
                narrow(wide(source, place.start)),
                narrow(wide(source, place.end)),
            );
            assert_eq!(
                taken(ffi::markdown_core_snapshot_tile_tokens_in(
                    held,
                    narrow(tile),
                    start,
                    end
                )),
                was[2 + 2 * tile]
            );
            assert_eq!(
                taken(ffi::markdown_core_snapshot_tile_nodes_in(
                    held,
                    narrow(tile),
                    start,
                    end
                )),
                was[3 + 2 * tile]
            );
            let at = Bounds::new(place.start, place.start);
            let part = first.tile_nodes_in(tile, at).expect("expected a part");
            assert_eq!(
                taken(ffi::markdown_core_snapshot_tile_tokens_in(
                    held,
                    narrow(tile),
                    start,
                    start
                )),
                markdown_core::wire::encode_tile_tokens(
                    part.bounds,
                    &first.tile_tokens_in(tile, at).expect("expected a part"),
                    text,
                    Unit::Utf16
                )
            );
            assert_eq!(
                taken(ffi::markdown_core_snapshot_tile_nodes_in(
                    held,
                    narrow(tile),
                    start,
                    start
                )),
                markdown_core::wire::encode_tile_nodes(part, text, Unit::Utf16)
            );
            // Offsets that are not in the tile read none of it.
            assert_eq!(
                taken(ffi::markdown_core_snapshot_tile_tokens_in(
                    held,
                    narrow(tile),
                    start,
                    end + 1
                ))[8],
                1
            );
            assert_eq!(
                taken(ffi::markdown_core_snapshot_tile_nodes_in(
                    held,
                    narrow(tile),
                    end,
                    start
                ))[8],
                1
            );
            for at in [place.start, place.end - 1] {
                let offset = narrow(wide(source, at));
                if source.get(..at).is_some() {
                    assert_eq!(
                        ffi::markdown_core_snapshot_tile_at(held, offset),
                        narrow(tile)
                    );
                }
            }
            for index in 0..tokens.len() {
                let token = narrow(index);
                let found = ffi::markdown_core_snapshot_partner_of(held, narrow(tile), token);
                let expected = first
                    .partner_of(tile, token)
                    .map_or(u64::MAX, |(tile, token)| {
                        (u64::from(narrow(tile)) << 32) | u64::from(token)
                    });
                assert_eq!(found, expected);
                pairs += usize::from(found != u64::MAX);
            }
            for depth in 0..=nodes.path.len() {
                let depth = u16::try_from(depth).expect("expected a small depth");
                let found = ffi::markdown_core_snapshot_container_bounds(held, narrow(tile), depth);
                let expected = first
                    .container_bounds(tile, depth)
                    .map_or(u64::MAX, |bounds| {
                        ((wide(source, bounds.start) as u64) << 32)
                            | wide(source, bounds.end) as u64
                    });
                assert_eq!(found, expected);
            }
        }
        assert!(pairs > 0);
        let count = ffi::markdown_core_snapshot_tile_count(held);
        assert_eq!(
            ffi::markdown_core_snapshot_tile_at(held, u32::MAX),
            u32::MAX
        );
        // A byte of the text, which is where the span of a node starts or
        // ends, in the unit: none inside a character or past the text.
        for at in 0..=source.len() + 1 {
            let expected = if source.is_char_boundary(at) && at <= source.len() {
                narrow(wide(source, at))
            } else {
                u32::MAX
            };
            assert_eq!(
                ffi::markdown_core_snapshot_unit_at(held, narrow(at)),
                expected
            );
        }
        assert_eq!(
            ffi::markdown_core_snapshot_unit_at(core::ptr::null(), 0),
            u32::MAX
        );
        assert_eq!(
            ffi::markdown_core_snapshot_tile_of(held, u64::MAX),
            u32::MAX
        );
        assert_eq!(
            taken(ffi::markdown_core_snapshot_tile_tokens(held, count))[8],
            1
        );
        assert_eq!(
            taken(ffi::markdown_core_snapshot_tile_nodes(held, count))[8],
            1
        );
        assert_eq!(
            ffi::markdown_core_snapshot_tile_at(held, narrow(wide(source, source.len()))),
            count - 1
        );

        session
            .as_mut()
            .expect("expected a session")
            .submit_edits_in_unit(
                first.revision(),
                Unit::Utf8,
                &[Edit::insert(0, "猫 new\n\n")],
            )
            .expect("expected a valid edit");
        assert_eq!(ffi::markdown_core_snapshot_revision(held), 1);
        assert_eq!(read(held), was);
        let next = ffi::markdown_core_session_snapshot(session);
        assert_eq!(ffi::markdown_core_snapshot_revision(next), 2);
        assert_ne!(read(next), was);
        ffi::markdown_core_session_close(session);
        assert_eq!(read(held), was);
        ffi::markdown_core_snapshot_close(held);
        ffi::markdown_core_snapshot_close(next);
        ffi::markdown_core_snapshot_close(core::ptr::null_mut());
        assert!(ffi::markdown_core_session_snapshot(core::ptr::null()).is_null());
        assert_eq!(ffi::markdown_core_snapshot_tile_count(core::ptr::null()), 0);
    }
}

/// A block whose lines come to start elsewhere is read again: what a line
/// of it holds before its text is of where the block is now.
#[test]
fn a_block_whose_lines_start_elsewhere_is_read_anew() {
    let source = "[^x]: body\n    x\n";
    for profile in profiles() {
        let mut session = Session::open(source, profile.clone()).expect("expected a session");
        commit(&mut session, &profile, &[Edit::replace(0, 6, "abc\n: ")]);
        commit(&mut session, &profile, &[Edit::replace(0, 6, "[^x]: ")]);
        assert_eq!(session.snapshot().text(), source);
    }
}

/// Fast deterministic `N` vs `4N` work-counter gate: local edits across single-line,
/// multi-line, multi-piece formula/link/citation, nested cross-bracket, deferred-closer,
/// and email-seam shapes must touch `O(1)` pieces and `O(log N)` tree steps.
#[test]
fn local_edit_work_counters_are_bounded() {
    let profile = DialectProfile::core();
    let mut base_counters: std::collections::BTreeMap<String, markdown_core::session::Counters> =
        std::collections::BTreeMap::new();
    let mut check_bounded = |case_id: String, size: usize, snap: &Snapshot| {
        let label = format!("{case_id}({size})");
        let c = snap.counters();
        assert_eq!(
            c.full_fallbacks, 0,
            "{label}: fallback {:?}",
            c.fallback_reasons
        );
        assert!(
            c.created_blocks <= 8,
            "{label}: created_blocks={} exceeded O(1) bound ({c:?})",
            c.created_blocks
        );
        assert!(
            c.created_inlines <= 128,
            "{label}: created_inlines={} exceeded O(1) bound ({c:?})",
            c.created_inlines
        );
        assert!(
            c.scanned_bytes <= 16_384,
            "{label}: scanned_bytes={} exceeded O(1) bound ({c:?})",
            c.scanned_bytes
        );
        assert!(
            c.materialized_nodes <= 16,
            "{label}: materialized_nodes={} exceeded O(1) bound ({c:?})",
            c.materialized_nodes
        );
        assert!(
            c.tree_steps <= 512,
            "{label}: tree_steps={} exceeded O(log N) bound ({c:?})",
            c.tree_steps
        );
        if size == 400 {
            base_counters.insert(case_id, c.clone());
        } else if let Some(base) = base_counters.get(&case_id) {
            assert!(
                c.created_blocks <= base.created_blocks + 2,
                "{label}: created_blocks grew linearly from {} at 400 to {} at {size} ({c:?})",
                base.created_blocks,
                c.created_blocks
            );
            assert!(
                c.created_inlines <= base.created_inlines.max(4) * 2 + 8,
                "{label}: created_inlines grew linearly from {} at 400 to {} at {size} ({c:?})",
                base.created_inlines,
                c.created_inlines
            );
            assert!(
                c.scanned_bytes <= base.scanned_bytes.max(1_024) * 2,
                "{label}: scanned_bytes grew linearly from {} at 400 to {} at {size} ({c:?})",
                base.scanned_bytes,
                c.scanned_bytes
            );
            assert!(
                c.materialized_nodes <= base.materialized_nodes + 6,
                "{label}: materialized_nodes grew linearly from {} at 400 to {} at {size} ({c:?})",
                base.materialized_nodes,
                c.materialized_nodes
            );
            assert!(
                c.tree_steps <= base.tree_steps.max(16) * 2 + 16,
                "{label}: tree_steps grew faster than O(log N) from {} at 400 to {} at {size} ({c:?})",
                base.tree_steps,
                c.tree_steps
            );
        }
    };

    for size in [400usize, 1_600] {
        for shape_name in [
            "long-paragraph",
            "quoted-comment",
            "quoted-comment-line",
            "wide-table",
            "wide-table-head",
            "wide-table-pipe",
            "wide-table-body-pipe",
            "long-line-anchor",
            "long-line-pipes",
            "long-line-cell",
            "long-link-open",
            "long-link-close",
            "long-cite-open",
            "long-cite-close",
            "long-formula-open",
            "long-formula-close",
            "long-dest-line",
            "long-attr-line",
            "long-wide-backtick-code",
            "nested-cross-pairs",
        ] {
            let (_, _, build) = shapes::CASES
                .iter()
                .find(|(each, _, _)| *each == shape_name)
                .expect("expected shape");
            let (source, base_edit) = build(size);
            let places: &[&str] = if shapes::FIXED.contains(&shape_name) {
                &["middle"]
            } else {
                &["start", "middle", "end"]
            };
            for &place in places {
                let step = shapes::edit_at(&source, base_edit.clone(), place);
                let mut session =
                    Session::open(&source, profile.clone()).expect("expected session");
                let rev = session.snapshot().revision();
                let (after, _) = session
                    .submit_edits(rev, std::slice::from_ref(&step))
                    .expect("expected valid edit");
                check_bounded(format!("{shape_name}@{place}"), size, &after);
            }
        }

        // BOF `*` and `[` marker insert/delete on `nested-cross-pairs` and `deferred-closers-*`.
        for shape_name in [
            "nested-cross-pairs",
            "deferred-closers-single",
            "deferred-closers-nested",
        ] {
            let (_, _, build) = shapes::CASES
                .iter()
                .find(|(each, _, _)| *each == shape_name)
                .expect("expected shape");
            let (source, _) = build(size);
            let mut session = Session::open(&source, profile.clone()).expect("expected session");
            for (step_ord, step) in [
                Edit::insert(0, "*"),
                Edit::delete(0, 1),
                Edit::insert(0, "["),
                Edit::delete(0, 1),
            ]
            .into_iter()
            .enumerate()
            {
                let rev = session.snapshot().revision();
                let (after, _) = session
                    .submit_edits(rev, &[step])
                    .expect("expected valid edit");
                check_bounded(format!("bof:{shape_name}#{step_ord}"), size, &after);
            }
        }

        // Spread edits on `deferred-closers-single` and `deferred-closers-nested`.
        for shape_name in ["deferred-closers-single", "deferred-closers-nested"] {
            let (_, _, build) = shapes::CASES
                .iter()
                .find(|(each, _, _)| *each == shape_name)
                .expect("expected shape");
            let (source, _) = build(size);
            let mut session = Session::open(&source, profile.clone()).expect("expected session");
            for (step_ord, step) in shapes::spread(&source).into_iter().enumerate() {
                let rev = session.snapshot().revision();
                let (after, _) = session
                    .submit_edits(rev, &[step])
                    .expect("expected valid edit");
                check_bounded(format!("spread:{shape_name}#{step_ord}"), size, &after);
            }
        }

        // Email seam insert/delete on `long-paragraph-with-email`.
        {
            let (_, _, build) = shapes::CASES
                .iter()
                .find(|(each, _, _)| *each == "long-paragraph-with-email")
                .expect("expected email shape");
            let (source, _) = build(size);
            let at_pos = source.find("@example.com").expect("expected email");
            let mut session = Session::open(&source, profile.clone()).expect("expected session");
            for (step_ord, step) in [Edit::insert(at_pos, " "), Edit::delete(at_pos, at_pos + 1)]
                .into_iter()
                .enumerate()
            {
                let rev = session.snapshot().revision();
                let (after, _) = session
                    .submit_edits(rev, &[step])
                    .expect("expected valid edit");
                check_bounded(
                    format!("seam:long-paragraph-with-email#{step_ord}"),
                    size,
                    &after,
                );
            }
        }

        // Adversarial multi-piece inline formulas containing periods, colons, operators, and URL
        // trigger letters whose interior prose remains plain content (`|Δpieces| = O(1)` on veil/unveil),
        // plus interior edits inside multi-piece formulas containing `+`, `=`, `*` delimiter characters.
        for (kind_label, chunk) in [
            ("period-words", "with 0.5 "),
            ("plain-ops", "f(x, 0.5) / 2 "),
        ] {
            let mut doc = String::with_capacity(size * chunk.len() + 16);
            doc.push_str("$$");
            for _ in 0..size {
                doc.push_str(chunk);
            }
            doc.push_str("end$$\n");
            let mut session = Session::open(&doc, profile.clone()).expect("expected session");
            let close_pos = doc.len() - 2;
            for (step_ord, step) in [
                Edit::replace(0, 1, "x"),
                Edit::replace(0, 1, "$"),
                Edit::replace(close_pos, close_pos + 1, "x"),
                Edit::replace(close_pos, close_pos + 1, "$"),
            ]
            .into_iter()
            .enumerate()
            {
                let rev = session.snapshot().revision();
                let (after, _) = session
                    .submit_edits(rev, &[step])
                    .expect("expected valid edit");
                check_bounded(
                    format!("adversarial-formula:{kind_label}#{step_ord}"),
                    size,
                    &after,
                );
                let text = after.text();
                let fresh = Session::open(&text, profile.clone()).expect("expected fresh session");
                checks::check_same(&text, &after, &fresh.snapshot());
            }
        }

        {
            let chunk = "a + b = c * d ";
            let mut doc = String::with_capacity(size * chunk.len() + 16);
            doc.push_str("$$");
            for _ in 0..size {
                doc.push_str(chunk);
            }
            doc.push_str("end$$\n");
            let mid_pos = 2 + (size / 2) * chunk.len();
            let close_inner = doc.len() - 6;
            let mut session = Session::open(&doc, profile.clone()).expect("expected session");
            for (step_ord, step) in [
                Edit::insert(2, "x "),
                Edit::delete(2, 4),
                Edit::insert(mid_pos, "x "),
                Edit::delete(mid_pos, mid_pos + 2),
                Edit::insert(close_inner, "x "),
                Edit::delete(close_inner, close_inner + 2),
            ]
            .into_iter()
            .enumerate()
            {
                let rev = session.snapshot().revision();
                let (after, _) = session
                    .submit_edits(rev, &[step])
                    .expect("expected valid edit");
                check_bounded(
                    format!("adversarial-formula:rich-ops-inner#{step_ord}"),
                    size,
                    &after,
                );
                let text = after.text();
                let fresh = Session::open(&text, profile.clone()).expect("expected fresh session");
                checks::check_same(&text, &after, &fresh.snapshot());
            }
        }

        // `DELIM_WORD_INNER` (`Subscripts`) across an untouched multi-piece formula containing
        // spaces (`is_word_break == false`): edits on an earlier piece before the formula must
        // touch `O(1)` pieces while pairing `~...~` identically to a fresh full parse.
        {
            let mut doc = String::with_capacity(size * 10 + 1_400);
            for _ in 0..70 {
                doc.push_str("leadword ");
            }
            let mark_at = doc.len();
            doc.push('x');
            for _ in 0..600 {
                doc.push('a');
            }
            doc.push_str("$$");
            for _ in 0..size {
                doc.push_str("with 0.5 ");
            }
            doc.push_str("end$$b~\n");
            let mut session = Session::open(&doc, profile.clone()).expect("expected session");
            for (step_ord, step) in [
                Edit::replace(mark_at, mark_at + 1, "~"),
                Edit::replace(mark_at, mark_at + 1, "x"),
            ]
            .into_iter()
            .enumerate()
            {
                let rev = session.snapshot().revision();
                let (after, _) = session
                    .submit_edits(rev, &[step])
                    .expect("expected valid edit");
                check_bounded(format!("subscript-across-formula#{step_ord}"), size, &after);
                let text = after.text();
                let fresh = Session::open(&text, profile.clone()).expect("expected fresh session");
                checks::check_same(&text, &after, &fresh.snapshot());
            }
        }

        // `flip:*` multi-piece inline veil/unveil toggles (`**x** [x](u "t") `x`` typed back-to-front)
        // plus an edit inside the folded veiled interior (`O(1)` `PieceRecord` updates & `O(log N)` `tree_steps`).
        const FLIP_SCRIPT: &str = "**x** [x](u \"t\") `x`";
        for shape_name in [
            "long-line-runs",
            "long-line-unresolved",
            "long-links-unresolved",
            "long-solid",
            "long-solid-pairs",
            "long-dest-line",
            "long-attr-line",
            "long-wide-backtick-code",
        ] {
            let (_, _, build) = shapes::CASES
                .iter()
                .find(|(each, _, _)| *each == shape_name)
                .expect("expected flip shape");
            let (source, _) = build(size);
            let all = shapes::spread(&source);
            let places: Vec<usize> = (0..4)
                .rev()
                .map(|step| all[(all.len() - 1) * step / 3].range.start)
                .collect();
            let mut session = Session::open(&source, profile.clone()).expect("expected session");
            let mut prev_at: Option<usize> = None;
            for (p_ord, at) in places.into_iter().enumerate() {
                for count in 0..FLIP_SCRIPT.len() {
                    let step_edit = Edit::insert(at + count, &FLIP_SCRIPT[count..=count]);
                    let rev = session.snapshot().revision();
                    let (after, _) = session
                        .submit_edits(rev, std::slice::from_ref(&step_edit))
                        .expect("expected valid flip edit");
                    check_bounded(format!("flip:{shape_name}@p{p_ord}c{count}"), size, &after);

                    if count == 17 && p_ord == 1 {
                        let text_veiled = after.text();
                        let fresh_v = Session::open(&text_veiled, profile.clone())
                            .expect("expected fresh veiled session");
                        checks::check_same(&text_veiled, &after, &fresh_v.snapshot());

                        if let Some(far_at) = prev_at {
                            if far_at > at + 64 {
                                let mut mid_veil = at + (far_at - at) / 2;
                                while mid_veil < far_at
                                    && (!text_veiled.is_char_boundary(mid_veil)
                                        || text_veiled.as_bytes().get(mid_veil) == Some(&b'`'))
                                {
                                    mid_veil += 1;
                                }
                                if mid_veil < far_at {
                                    let rev_m1 = session.snapshot().revision();
                                    let (after_m1, _) = session
                                        .submit_edits(rev_m1, &[Edit::insert(mid_veil, "z")])
                                        .expect("expected mid-veil insert");
                                    check_bounded(
                                        format!("flip-mid-ins:{shape_name}"),
                                        size,
                                        &after_m1,
                                    );
                                    let text_m1 = after_m1.text();
                                    let fresh_m1 = Session::open(&text_m1, profile.clone())
                                        .expect("expected fresh mid-veil session");
                                    checks::check_same(&text_m1, &after_m1, &fresh_m1.snapshot());

                                    let rev_m2 = session.snapshot().revision();
                                    let (after_m2, _) = session
                                        .submit_edits(
                                            rev_m2,
                                            &[Edit::delete(mid_veil, mid_veil + 1)],
                                        )
                                        .expect("expected mid-veil delete");
                                    check_bounded(
                                        format!("flip-mid-del:{shape_name}"),
                                        size,
                                        &after_m2,
                                    );
                                }
                            }
                        }
                    }
                }
                if p_ord == 1 {
                    let snap = session.snapshot();
                    let text_done = snap.text();
                    let fresh_done = Session::open(&text_done, profile.clone())
                        .expect("expected fresh unveiled session");
                    checks::check_same(&text_done, &snap, &fresh_done.snapshot());
                }
                prev_at = Some(at);
            }
        }
    }

    // Full benchmark scale (`4_000 -> 16_000`) gate for `wide-table-body-pipe`.
    let mut wide_base: std::collections::BTreeMap<String, markdown_core::session::Counters> =
        std::collections::BTreeMap::new();
    for size in [4_000usize, 16_000] {
        let (_, _, build) = shapes::CASES
            .iter()
            .find(|(each, _, _)| *each == "wide-table-body-pipe")
            .expect("expected wide-table-body-pipe");
        let (source, base_edit) = build(size);
        for place in ["start", "middle", "end"] {
            let step = shapes::edit_at(&source, base_edit.clone(), place);
            let mut session = Session::open(&source, profile.clone()).expect("expected session");
            let rev = session.snapshot().revision();
            let (after, _) = session
                .submit_edits(rev, std::slice::from_ref(&step))
                .expect("expected valid edit");
            let c = after.counters();
            let key = format!("wide-table-body-pipe@{place}");
            if place != "end" {
                assert!(!c.ran_to_eof, "{key}@{size}: ran_to_eof ({c:?})");
            }
            assert!(
                c.tree_steps <= 512,
                "{key}@{size}: tree_steps={} ({c:?})",
                c.tree_steps
            );
            if size == 4_000 {
                wide_base.insert(key, c.clone());
            } else if let Some(base) = wide_base.get(&key) {
                assert!(
                    c.created_blocks <= base.created_blocks + 2
                        && c.created_inlines <= base.created_inlines.max(4) * 2 + 8
                        && c.tree_steps <= base.tree_steps.max(16) * 2 + 16,
                    "{key}: 4000->16000 counters grew ({base:?} -> {c:?})"
                );
            }
        }
    }
}

#[test]
fn directive_opener_on_comment_block_unveils_lines() {
    let profile = DialectProfile::core();
    let (source, _) = shapes::CASES
        .iter()
        .find(|(each, _, _)| *each == "comment-block")
        .expect("expected comment-block")
        .2(SIZE);
    let opener = ":::\n";
    let mut session = Session::open(&source, profile.clone()).expect("expected session");
    let first = session.snapshot();
    for count in 0..opener.len() {
        commit(
            &mut session,
            &profile,
            &[Edit::insert(count, &opener[count..=count])],
        );
    }
    for count in (0..opener.len()).rev() {
        commit(&mut session, &profile, &[Edit::delete(count, count + 1)]);
    }
    let last = session.snapshot();
    assert_eq!(last.text(), source);
    checks::check_same(&source, &last, &first);
}

#[test]
fn quoted_comment_container_breaks_unveil() {
    let profile = DialectProfile::core();
    let span_lines = 400usize;
    let (source, _) = shapes::CASES
        .iter()
        .find(|(each, _, _)| *each == "quoted-comment")
        .expect("expected quoted-comment")
        .2(span_lines);
    let mid_line = source
        .find("> comment line 00200\n")
        .expect("expected mid line");
    let mut session = Session::open(&source, profile.clone()).expect("expected session");
    let first = session.snapshot();
    // Break the enclosing blockquote at line 200 without touching `%`, then restore `>`.
    commit(
        &mut session,
        &profile,
        &[Edit::delete(mid_line, mid_line + 2)],
    );
    commit(&mut session, &profile, &[Edit::insert(mid_line, "> ")]);
    let last = session.snapshot();
    assert_eq!(last.text(), source);
    checks::check_same(&source, &last, &first);

    // Same invariant inside a `:::box` directive container when `:::\n` closes the box mid-comment.
    let mut boxed = String::from(":::box\n%%\n");
    for idx in 0..span_lines {
        boxed.push_str(&format!("comment line {idx:05}\n"));
    }
    boxed.push_str("%%\n:::\n");
    let box_mid = boxed
        .find("comment line 00200\n")
        .expect("expected mid line");
    let mut box_session = Session::open(&boxed, profile.clone()).expect("expected session");
    let box_first = box_session.snapshot();
    commit(
        &mut box_session,
        &profile,
        &[Edit::insert(box_mid, ":::\n")],
    );
    commit(
        &mut box_session,
        &profile,
        &[Edit::delete(box_mid, box_mid + 4)],
    );
    let box_last = box_session.snapshot();
    assert_eq!(box_last.text(), boxed);
    checks::check_same(&boxed, &box_last, &box_first);
}

#[test]
fn escaped_close_multiline_titles_and_unclosed_resources() {
    use markdown_core::session::MarkState;
    use markdown_core_oracle::baseline_parse;

    let profile = DialectProfile::core();
    let wide_tail = "x".repeat(1300);
    let cases = [
        String::from("[a]: /u \"say \\\"hi\nthere\"\n\n[a]\n"),
        String::from("[a]: /u 'say \\'hi\nthere'\n\n[a]\n"),
        String::from("[a]: /u (say \\)hi\nthere)\n\n[a]\n"),
        format!("[a]: /u \"say \\\"hi\n{wide_tail}\"\n\n[a]\n"),
    ];
    for source in &cases {
        let oracle = baseline_parse(source);
        assert_eq!(markdown_core::parse(source), oracle, "parse: {source:?}");
        let mut session = Session::open(source, profile.clone()).expect("expected session");
        let snap = session.snapshot();
        assert_eq!(snap.materialize_ast(), oracle, "session: {source:?}");
        let close_at = source.find("\n\n[a]\n").expect("expected close") - 1;
        let close_ch = &source[close_at..=close_at];
        commit(
            &mut session,
            &profile,
            &[Edit::delete(close_at, close_at + 1)],
        );
        commit(&mut session, &profile, &[Edit::insert(close_at, close_ch)]);
        assert_eq!(session.snapshot().materialize_ast(), oracle);
    }

    let unclosed = "[a](/u \"say \\\"hi";
    let mut session = Session::open(unclosed, profile.clone()).expect("expected session");
    let snap = session.snapshot();
    let toks = snap.tile_tokens(0).expect("expected tokens");
    let has_unclosed = toks.iter().any(|tok| {
        tok.bounds == Bounds::new(2, 4)
            && matches!(tok.class, Class::Delimiter(mark) if mark.state == MarkState::Unclosed)
    });
    assert!(has_unclosed, "expected unclosed '](' token in {toks:?}");
    commit(
        &mut session,
        &profile,
        &[Edit::insert(unclosed.len(), "\")")],
    );
    assert_eq!(
        session.snapshot().materialize_ast(),
        baseline_parse("[a](/u \"say \\\"hi\")")
    );
}

#[test]
fn bare_list_marker_table_interruption_across_seams() {
    use markdown_core_oracle::baseline_parse;

    let profile = DialectProfile::core();
    let wide_para = "p".repeat(1300);
    for prefix in ["Text", wide_para.as_str()] {
        for marker in ["*", "+", "1."] {
            let source = format!("{prefix}\n{marker}\n|---|\n| x |\n");
            let oracle = baseline_parse(&source);
            assert_eq!(markdown_core::parse(&source), oracle, "marker={marker}");
            let mut session = Session::open(&source, profile.clone()).expect("expected session");
            assert_eq!(session.snapshot().materialize_ast(), oracle);
            let bar_at = source.find("|---|\n").expect("expected delimiter row");
            commit(&mut session, &profile, &[Edit::delete(bar_at, bar_at + 6)]);
            commit(&mut session, &profile, &[Edit::insert(bar_at, "|---|\n")]);
            assert_eq!(session.snapshot().materialize_ast(), oracle);
        }
    }
}

#[test]
fn content_def_past_piece_cut_after_closed_leaves() {
    use markdown_core_oracle::baseline_parse;

    let profile = DialectProfile::core();
    let url = "x".repeat(1300);
    let openers = [">```\n", "- ```\n", "    code\n", "| h |\n| - |\n"];
    for lead in openers {
        let source = format!("{lead}[d]: /{url}\n\n[d]\n");
        let oracle = baseline_parse(&source);
        assert_eq!(markdown_core::parse(&source), oracle, "lead={lead:?}");
        let mut session = Session::open(&source, profile.clone()).expect("expected session");
        assert_eq!(session.snapshot().materialize_ast(), oracle);
        let def_at = source.find("[d]: /").expect("expected def");
        commit(&mut session, &profile, &[Edit::delete(def_at, def_at + 1)]);
        commit(&mut session, &profile, &[Edit::insert(def_at, "[")]);
        assert_eq!(session.snapshot().materialize_ast(), oracle);
    }
}

#[test]
fn quoted_nested_cross_pairs_incremental() {
    use markdown_core_oracle::baseline_parse;

    let profile = DialectProfile::core();
    let lines = 64usize;
    let mut source = String::new();
    for idx in 0..lines {
        source.push_str(&format!("> **a {idx:05} [open\n"));
    }
    for idx in 0..lines {
        source.push_str(&format!("> close] b {idx:05}**\n"));
    }
    let oracle = baseline_parse(&source);
    assert_eq!(markdown_core::parse(&source), oracle);
    let mut session = Session::open(&source, profile.clone()).expect("expected session");
    assert_eq!(session.snapshot().materialize_ast(), oracle);
    for at in [2usize, source.len() / 2, source.len() - 4] {
        commit(&mut session, &profile, &[Edit::insert(at, "z")]);
        commit(&mut session, &profile, &[Edit::delete(at, at + 1)]);
    }
    assert_eq!(session.snapshot().materialize_ast(), oracle);
}

#[test]
fn table_column_readers_and_ffi() {
    use markdown_core::ast::Flow;
    use markdown_core::{ffi, text::TextStore, wire};

    let mut row_text = String::from("lead\n");
    let mut pipes = Vec::new();
    for idx in 0..300usize {
        if idx % 5 == 2 {
            row_text.push_str("cell\\|kept");
        } else {
            row_text.push_str("cell-item");
        }
        pipes.push(row_text.len());
        row_text.push('|');
    }
    row_text.push_str("tail\nnext\n");
    let store = TextStore::from_text(&row_text);
    let bounds = Bounds::new(5, row_text.len() - 6);
    for (ord, &found) in pipes.iter().enumerate() {
        assert_eq!(store.nth_row_pipe(bounds, ord), Some(found), "pipe {ord}");
    }
    assert_eq!(store.nth_row_pipe(bounds, pipes.len()), None);

    let mut source = String::from("# Head\n\n|");
    let mut expected_full = Vec::new();
    for idx in 0..120usize {
        source.push_str(&format!(" 🦀{idx} |"));
    }
    source.push_str("\n|");
    for idx in 0..120usize {
        let (cell, flow) = match idx % 4 {
            0 => (" --- |", Flow::None),
            1 => (" :--- |", Flow::Left),
            2 => (" :---: |", Flow::Center),
            _ => (" ---: |", Flow::Right),
        };
        source.push_str(cell);
        expected_full.push(flow);
    }
    source.push_str("\n|");
    for idx in 0..120usize {
        source.push_str(&format!(" v{idx} |"));
    }
    source.push('\n');

    let narrow = |val: usize| u32::try_from(val).expect("expected u32");
    unsafe {
        let null_held: *const ffi::Held = core::ptr::null();
        assert_eq!(
            ffi::markdown_core_snapshot_cell_column_at(null_held, 0, 0),
            u32::MAX
        );
        assert_eq!(
            taken(ffi::markdown_core_snapshot_table_columns(null_held, 0))[8],
            1
        );
        assert_eq!(
            taken(ffi::markdown_core_snapshot_part_table_columns(
                null_held, 0, 0, 0
            ))[8],
            1
        );

        let c_sess = ffi::markdown_core_session_open(source.as_ptr(), source.len(), 1);
        let held = ffi::markdown_core_session_snapshot(c_sess);
        let first = c_sess.as_ref().expect("expected session").snapshot();

        let non_table = 0usize;
        assert_eq!(first.table_columns(non_table), None);
        assert_eq!(first.part_table_columns(non_table, Bounds::new(0, 1)), None);
        let none_wire = taken(ffi::markdown_core_snapshot_table_columns(
            held,
            narrow(non_table),
        ));
        assert_eq!(none_wire, wire::encode_table_columns(None));

        for t_idx in 0..first.tile_count() {
            let place = first.tile_bounds_at(t_idx).expect("expected tile");
            if let Some(cols) = first.table_columns(t_idx) {
                assert_eq!(cols, expected_full);
                assert_eq!(
                    taken(ffi::markdown_core_snapshot_table_columns(
                        held,
                        narrow(t_idx)
                    )),
                    wire::encode_table_columns(Some((0, &expected_full)))
                );
                let mut at_b = place.start;
                while at_b < place.end {
                    let part = first
                        .tile_part_bounds(t_idx, Bounds::new(at_b, at_b))
                        .expect("expected part");
                    let (start_col, sub_cols) = first
                        .part_table_columns(t_idx, part)
                        .expect("expected table columns");
                    let lo = start_col as usize;
                    assert_eq!(sub_cols.as_slice(), &expected_full[lo..lo + sub_cols.len()]);
                    let u16_s = narrow(wide(&source, part.start));
                    let u16_e = narrow(wide(&source, part.end));
                    assert_eq!(
                        taken(ffi::markdown_core_snapshot_part_table_columns(
                            held,
                            narrow(t_idx),
                            u16_s,
                            u16_e
                        )),
                        wire::encode_table_columns(Some((start_col, &sub_cols)))
                    );
                    if source.is_char_boundary(at_b) {
                        let u16_at = narrow(wide(&source, at_b));
                        let expected_col = first.cell_column_at(t_idx, at_b).unwrap_or(u32::MAX);
                        assert_eq!(
                            ffi::markdown_core_snapshot_cell_column_at(held, narrow(t_idx), u16_at),
                            expected_col
                        );
                    }
                    at_b = part.end.max(at_b + 1);
                }
            }
        }

        let bad_tile = narrow(first.tile_count());
        assert_eq!(
            taken(ffi::markdown_core_snapshot_table_columns(held, bad_tile))[8],
            1
        );
        assert_eq!(
            taken(ffi::markdown_core_snapshot_part_table_columns(
                held, 0, 5, 2
            ))[8],
            1
        );

        ffi::markdown_core_snapshot_close(held);
        ffi::markdown_core_session_close(c_sess);
    }
}

#[test]
fn veiled_reference_probes_rebind_on_def_flips_before_unveil() {
    let profile = DialectProfile::core();
    let mut doc = String::new();
    for idx in 0..400usize {
        if idx > 0 {
            doc.push(' ');
        }
        doc.push_str("[w][undef]");
    }
    doc.push_str(" `end`\n\nafter\n");

    let mut session = Session::open(&doc, profile.clone()).expect("session");
    // 1. Insert opening backtick at BOF, lazily veiling 400 `[w][undef]` references across ~10 pieces.
    // 2. While lazily veiled, append `\n[undef]: /resolved "title"\n` at EOF.
    // 3. Delete opening backtick at BOF, unveiling all 400 `[w][undef]` references (must resolve!).
    // 4. Re-veil at BOF, delete `[undef]: ...` at EOF while veiled, and unveil again (must revert to unresolved!).
    let steps = [
        Edit::insert(0, "`"),
        Edit::insert(doc.len() + 1, "\n[undef]: /resolved \"title\"\n"),
        Edit::delete(0, 1),
        Edit::insert(0, "`"),
        Edit::delete(
            doc.len() + 1,
            doc.len() + 1 + "\n[undef]: /resolved \"title\"\n".len(),
        ),
        Edit::delete(0, 1),
    ];
    for step in steps {
        let rev = session.snapshot().revision();
        let (after, _) = session.submit_edits(rev, &[step]).expect("valid edit");
        let cur_text = after.text();
        let fresh = Session::open(&cur_text, profile.clone()).expect("fresh session");
        checks::check_same(&cur_text, &after, &fresh.snapshot());
    }
}
