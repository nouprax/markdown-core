//! The tile reading of a snapshot (`docs/architecture/editor-integration.md`
//! A0.5, A1.1a, A2.2b, A3.2a, A3.3, A6.1).

use markdown_core::ast::{Bounds, Kind};
use markdown_core::session::{
    Base, Class, DialectProfile, Edit, Feature, MarkRole, MarkState, ProfileChoice, Session,
    Snapshot, TokenOwner,
};
use std::{env, fs, path::Path, thread};

mod checks;

fn open(source: &str) -> Session {
    Session::open(source, DialectProfile::core()).expect("expected a session")
}

/// One character for each byte of the text of `snapshot`: the class of the
/// token it is in, and for a delimiter its state.
fn states(snapshot: &Snapshot) -> String {
    let mut out = String::new();
    for tile in 0..snapshot.tile_count() {
        for token in snapshot.tile_tokens(tile).expect("expected a tile") {
            let mark = match token.class {
                Class::Content => '.',
                Class::Space => '_',
                Class::Prefix => '>',
                Class::Literal => 'L',
                Class::Delimiter(mark) => match mark.state {
                    MarkState::Paired => 'P',
                    MarkState::Unclosed => 'U',
                    MarkState::Unmatched => 'M',
                    MarkState::Unresolved => 'R',
                },
            };
            for _ in token.bounds.start..token.bounds.end {
                out.push(mark);
            }
        }
    }
    out
}

/// A2.2b: a `$$` or `\\[` block is a tile a line, as a fenced code block is,
/// and its pieces are its literal.
#[test]
fn formula_blocks_are_a_tile_a_line() {
    for source in [
        "$$\na\n  b\n$$\n",
        "\\\\[\na\n\nb\n\\\\]\nc\n",
        "> $$\n> a\n> b\n",
        "- $$\n  a\n  $$\n- b\n",
        "```formula\na\nb\n```\n",
    ] {
        let session = open(source);
        let snapshot = session.snapshot();
        checks::check_nodes(source, &snapshot);
        checks::check_tokens(source, &snapshot);
        let lines = source.lines().count();
        assert!(
            snapshot.tile_count() >= lines.min(4),
            "expected a tile a line in {source:?}"
        );
        let mut literal = String::new();
        let mut pieces = 0;
        for tile in 0..snapshot.tile_count() {
            let nodes = snapshot.tile_nodes(tile).expect("expected a tile");
            if let Some(piece) = nodes.piece {
                literal.push_str(&piece.literal);
                pieces += 1;
            }
        }
        assert!(pieces >= 2, "expected pieces in {source:?}");
        let tree = snapshot.materialize_ast();
        let mut found = None;
        let mut stack = vec![&tree];
        while let Some(node) = stack.pop() {
            if let Kind::FormulaBlock { literal } = &node.kind {
                found = Some(literal.clone());
            }
            stack.extend(node.owned());
        }
        assert_eq!(
            found.as_deref(),
            Some(literal.trim_matches([' ', '\t', '\n', '\r'])),
            "pieces of {source:?}"
        );
    }
}

/// A2.2b: an edit in a line of a formula block reparses that line alone.
#[test]
fn formula_block_edits_are_local() {
    let mut source = String::from("$$\n");
    for index in 0..2000 {
        source.push_str(&format!("x_{index} + 1\n"));
    }
    source.push_str("$$\n");
    let mut session = open(&source);
    let at = source.len() / 2;
    let at = source[..at].rfind('\n').expect("expected a line") + 1;
    let (snapshot, _) = session
        .submit_edits(session.revision(), &[Edit::insert(at, "z")])
        .expect("expected an edit");
    assert!(
        snapshot.counters().scanned_bytes < 200,
        "scanned {} bytes",
        snapshot.counters().scanned_bytes
    );
    source.insert(at, 'z');
    let fresh = open(&source).snapshot();
    checks::check_same(&source, &snapshot, &fresh);
}

/// A1.1a: blank text is space of its tile, and an identifier line that is
/// attached to a container is of that container.
#[test]
fn blank_text_and_attached_identifiers() {
    for source in ["", " ", "\n", "  \n\t\n", "\n\na\n\n\n", "\r\n \r\n"] {
        let snapshot = open(source).snapshot();
        checks::check_nodes(source, &snapshot);
        checks::check_tokens(source, &snapshot);
        let mut covered = 0;
        for tile in 0..snapshot.tile_count() {
            for token in snapshot.tile_tokens(tile).expect("expected a tile") {
                assert_eq!(token.bounds.start, covered, "in {source:?}");
                covered = token.bounds.end;
                let blank = snapshot
                    .slice(token.bounds)
                    .bytes()
                    .all(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r'));
                if blank && !source.contains('a') {
                    assert_eq!(token.class, Class::Space, "in {source:?}");
                    assert_eq!(token.owner, TokenOwner::Tile, "in {source:?}");
                }
            }
        }
        assert_eq!(covered, source.len(), "in {source:?}");
    }
    let source = "\n\na\n\n\n";
    let snapshot = open(source).snapshot();
    let first = snapshot.tile_tokens(0).expect("expected a tile");
    assert_eq!(first[0].class, Class::Space);
    assert_eq!(first[0].owner, TokenOwner::Tile);

    for source in [
        "- a\n- b\n\n#list#\n",
        "| a |\n| - |\n| b |\n\n#table#\n",
        "> [!note]\n> a\n\n#note#\n",
    ] {
        let snapshot = open(source).snapshot();
        checks::check_nodes(source, &snapshot);
        checks::check_tokens(source, &snapshot);
        let at = source.rfind('#').expect("expected a marker");
        let tile = snapshot.tile_at_byte(at).expect("expected a tile");
        let nodes = snapshot.tile_nodes(tile).expect("expected a tile");
        let tokens = snapshot.tile_tokens(tile).expect("expected a tile");
        let token = tokens
            .iter()
            .find(|token| token.bounds.start <= at && at < token.bounds.end)
            .expect("expected a token");
        assert!(matches!(token.class, Class::Delimiter(_)), "in {source:?}");
        let TokenOwner::Container(head) = token.owner else {
            panic!("expected a container to own the marker in {source:?}");
        };
        let head = &nodes.path[usize::from(head)];
        assert!(head.shell.anchor.is_some(), "in {source:?}");
    }
}

/// A1.1a: the fences of a directive pair when each closed one inside it
/// has its own closing fence, and not when a fence inside it was left open.
#[test]
fn directive_fences_pair_with_their_own() {
    let source = ":::a\nx\n:::b\n:::\n";
    let snapshot = open(source).snapshot();
    checks::check_nodes(source, &snapshot);
    checks::check_tokens(source, &snapshot);
    assert!(states(&snapshot).starts_with('U'), "in {source:?}");
    assert_eq!(snapshot.partner_of(0, 0), None, "in {source:?}");

    let source = ":::a\nx\n:::b\n:::\n:::\n";
    let snapshot = open(source).snapshot();
    checks::check_nodes(source, &snapshot);
    checks::check_tokens(source, &snapshot);
    assert!(states(&snapshot).starts_with('P'), "in {source:?}");
    let last = snapshot.tile_count() - 1;
    let (far, _) = snapshot.partner_of(0, 0).expect("expected a partner");
    assert_eq!(far, last, "in {source:?}");
}

/// A1.1a: each of two tables that share a tile has its own bounds, and an
/// edit in the later one is read as one in a fresh session is.
#[test]
fn two_tables_in_one_tile() {
    for source in [
        "| a |\n| - |\n|\n| b |\n| - |\n| c |",
        "| a |\n| - |\n| x |\n|\n| b |\n| - |\n| c |\n| d |\n",
        "> | a |\n> | - |\n> |\n> | b |\n> | - |\n> | c |\n",
    ] {
        let mut session = open(source);
        let snapshot = session.snapshot();
        checks::check_nodes(source, &snapshot);
        checks::check_tokens(source, &snapshot);
        let at = source.find('b').expect("expected the later table");
        session
            .submit_edits(snapshot.revision(), &[Edit::insert(at, "x")])
            .expect("expected the edit");
        let mut edited = source.to_owned();
        edited.insert(at, 'x');
        let snapshot = session.snapshot();
        checks::check_nodes(&edited, &snapshot);
        checks::check_tokens(&edited, &snapshot);
        checks::check_same(&edited, &snapshot, &open(&edited).snapshot());
    }
}

/// A1.1a: an identifier line that attaches to nothing is the text of its
/// paragraph, as the tree has it: its markers are refused.
#[test]
fn lone_identifier_lines_are_text() {
    for source in ["#id#\n", "a\n\n#id#\n", "> #id#\n"] {
        let snapshot = open(source).snapshot();
        checks::check_nodes(source, &snapshot);
        checks::check_tokens(source, &snapshot);
        let at = source.find('#').expect("expected a marker");
        let tile = snapshot.tile_at_byte(at).expect("expected a tile");
        let tokens = snapshot.tile_tokens(tile).expect("expected a tile");
        // The markers formed nothing, and the value between them is text.
        let found: Vec<_> = tokens
            .iter()
            .filter(|token| at <= token.bounds.start && token.bounds.end <= at + 4)
            .collect();
        let classes: Vec<_> = found.iter().map(|token| token.class).collect();
        assert_eq!(
            classes,
            [Class::Literal, Class::Content, Class::Literal],
            "in {source:?}"
        );
        for token in found {
            assert!(matches!(token.owner, TokenOwner::Node(_)), "in {source:?}");
        }
    }
}

/// §4.2: a tile holds one chain of containers, so the tile ends before the
/// item that would leave it, and the tree is the one the whole text reads as.
#[test]
fn tiles_end_before_what_leaves_their_chain() {
    let cases: [(&str, &[&str]); 8] = [
        ("a\n```\nx\n", &["a\n", "```\n", "x\n"]),
        ("x\n    o|p\n-|-\n", &["x\n", "    o|p\n-|-\n"]),
        ("t\n: a\n: b\n", &["t\n", ": a\n", ": b\n"]),
        (
            "a\n| h |\n| - |\n| 1 |\nb\n",
            &["a\n", "| h |\n| - |\n", "| 1 |\n", "b\n"],
        ),
        ("- a\n\n  b\n# h\n", &["- a\n\n", "  b\n", "# h\n"]),
        ("a\n$$\nx\n$$\n", &["a\n", "$$\n", "x\n", "$$\n"]),
        ("a\n# b\n", &["a\n", "# b\n"]),
        ("- a\n\n#id#\n\nb\n", &["- a\n\n", "#id#\n\n", "b\n"]),
    ];
    for (source, tiles) in cases {
        let snapshot = open(source).snapshot();
        checks::check_nodes(source, &snapshot);
        checks::check_tokens(source, &snapshot);
        assert_eq!(
            snapshot.materialize_ast(),
            markdown_core_oracle::baseline_parse(source),
            "in {source:?}"
        );
        let found: Vec<&str> = (0..snapshot.tile_count())
            .map(|tile| {
                let bounds = snapshot.tile_bounds_at(tile).expect("expected a tile");
                &source[bounds.start..bounds.end]
            })
            .collect();
        assert_eq!(found, tiles, "in {source:?}");
    }
}

/// A1.1a: an identifier that names a block is two markers that pair around
/// its value.
#[test]
fn identifiers_are_markers_around_a_value() {
    for source in ["a #id#\n", "- a\n\n#id#\n", "- #id#\n"] {
        let snapshot = open(source).snapshot();
        checks::check_nodes(source, &snapshot);
        checks::check_tokens(source, &snapshot);
        let at = source.find('#').expect("expected a marker");
        let tile = snapshot.tile_at_byte(at).expect("expected a tile");
        let tokens = snapshot.tile_tokens(tile).expect("expected a tile");
        let first = tokens
            .iter()
            .position(|token| token.bounds.start == at)
            .expect("expected a token");
        let marks: Vec<_> = tokens[first..first + 3]
            .iter()
            .map(|token| match token.class {
                Class::Delimiter(mark) => Some((mark.role, mark.state, mark.partner.is_some())),
                _ => None,
            })
            .collect();
        assert_eq!(
            marks,
            [
                Some((MarkRole::Open, MarkState::Paired, true)),
                None,
                Some((MarkRole::Close, MarkState::Paired, true)),
            ],
            "in {source:?}"
        );
        assert_eq!(tokens[first + 1].class, Class::Content, "in {source:?}");
    }
}

/// A1.1a: each tile of a definition list of more tiles than the tree holds
/// in a node has the list, the definition and the index of the body that
/// the tree has.
#[test]
fn definitions_over_a_thousand_tiles() {
    let terms = "term\n: a\n: b\n\n".repeat(700);
    let lone = format!("term\n{}", ": body\n".repeat(1_500));
    let loose = "term\n\n: a\n\n  b\n\n".repeat(500);
    let quoted = "> term\n> : a\n> : b\n>\n".repeat(600);
    let held = format!("- item\n\n{}", "  term\n  : a\n\n".repeat(600));
    let between = format!("before\n\n{terms}after\n\n{lone}\nlast\n");
    for source in [terms, lone, loose, quoted, held, between] {
        let snapshot = open(&source).snapshot();
        assert!(snapshot.tile_count() >= 600, "expected tiles");
        checks::check_nodes(&source, &snapshot);
        checks::check_tokens(&source, &snapshot);
    }
}

/// A0.5: the readers parse nothing: the counters of a snapshot are what the
/// edit that made it left.
#[test]
fn readers_leave_the_counters() {
    let source = "# a\n\n- b *c*\n- d\n\n```\ne\n```\n\n| f |\n| - |\n| g |\n";
    let mut session = open(source);
    let _ = session
        .submit_edits(session.revision(), &[Edit::insert(2, "x")])
        .expect("expected an edit");
    let snapshot = session.snapshot();
    let before = format!("{:?}", snapshot.counters());
    for tile in 0..snapshot.tile_count() {
        let _ = snapshot.tile_nodes(tile);
        let tokens = snapshot.tile_tokens(tile).expect("expected a tile");
        for index in 0..tokens.len() {
            let _ = snapshot.partner_of(tile, u32::try_from(index).expect("expected a token"));
        }
        for depth in 0..4 {
            let _ = snapshot.container_bounds(tile, depth);
        }
    }
    let text = snapshot.source_text();
    let _ = text.len(markdown_core::session::Unit::Utf16);
    let _ = text.slice(Bounds::new(0, 3));
    let _ = text.line_count();
    let _ = snapshot.tile_at_byte(3);
    assert_eq!(before, format!("{:?}", snapshot.counters()));
    assert_eq!(
        before,
        format!("{:?}", session.snapshot().counters()),
        "the session's counters"
    );
}

/// A6.1: readers on held snapshots while the writer commits.
#[test]
fn readers_of_held_snapshots_beside_a_writer() {
    let edits: usize = env::var("STRESS_EDITS")
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or(10_000);
    let mut source = String::new();
    for index in 0..40 {
        source.push_str(&format!(
            "# h{index}\n\n- a *b* `c`\n- [d](e) f\n\n> q{index}\n> r\n\n```\ncode {index}\n```\n\n| t |\n| - |\n| {index} |\n\n$$\nx\n$$\n\n"
        ));
    }
    let mut session = open(&source);
    let (sender, receiver) = std::sync::mpsc::channel::<Snapshot>();
    let receiver = std::sync::Arc::new(std::sync::Mutex::new(receiver));
    let mut readers = vec![];
    for _ in 0..8 {
        let receiver = std::sync::Arc::clone(&receiver);
        readers.push(thread::spawn(move || {
            let mut read = 0usize;
            loop {
                let next = receiver.lock().expect("expected a channel").recv();
                let Ok(snapshot) = next else {
                    break;
                };
                let text = snapshot.text();
                let fresh = open(&text).snapshot();
                checks::check_same(&text, &snapshot, &fresh);
                read += 1;
            }
            read
        }));
    }
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut step = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    const PIECES: &[&str] = &[
        "*", "`", "x", " ", "\n", "> ", "- ", "[", "]", "$$", "```", "|", "#", "\n\n", "_", "(",
    ];
    let mut sent = 0usize;
    for index in 0..edits {
        let snapshot = session.snapshot();
        // The text is ASCII: each offset is at a character.
        let size = snapshot.len_bytes();
        let at = usize::try_from(step() % (size as u64 + 1)).expect("expected an offset");
        let edit = if step() % 3 == 0 && at < size {
            let end = (at + 1 + usize::try_from(step() % 3).expect("expected a size")).min(size);
            Edit::delete(at, end)
        } else {
            let piece = PIECES[usize::try_from(step() % PIECES.len() as u64).expect("a piece")];
            Edit::insert(at, piece)
        };
        let _ = session
            .submit_edits(session.revision(), &[edit])
            .expect("expected an edit");
        // Each reader checks a snapshot against a fresh parse, which is the
        // cost of a whole parse: one in 50 is held and read.
        if index % 50 == 0 {
            sender.send(session.snapshot()).expect("expected readers");
            sent += 1;
        }
    }
    drop(sender);
    let read: usize = readers
        .into_iter()
        .map(|reader| reader.join().expect("expected a reader"))
        .sum();
    assert_eq!(read, sent);
}

/// The quotes of the text of a table of scripts, in order.
fn quotes(text: &str) -> Vec<String> {
    let mut out = vec![];
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '"' {
            continue;
        }
        let mut word = String::new();
        while let Some(c) = chars.next() {
            match c {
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

fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// A3.3, A3.2a: the state of each byte at each prefix of each script, prefix
/// a character a transaction, is the reviewed one of
/// `specs/editor/mark-states.json`; at each prefix the session's reading is
/// that of a fresh parse.
#[test]
fn mark_states_of_each_prefix() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../specs/editor/mark-states.json");
    let text = fs::read_to_string(&path).expect("expected the table of mark states");
    let words = quotes(&text);
    let mut scripts: Vec<(String, Vec<(String, String)>)> = vec![];
    let mut index = 0;
    while index < words.len() {
        match words[index].as_str() {
            "script" => {
                scripts.push((words[index + 1].clone(), vec![]));
                index += 2;
            }
            "prefixes" => index += 1,
            _ => {
                let last = scripts.last_mut().expect("expected a script");
                last.1
                    .push((words[index].clone(), words[index + 1].clone()));
                index += 2;
            }
        }
    }
    let renew = env::var("RENEW_MARK_STATES").is_ok();
    let mut out = String::from("[\n");
    let mut bad = vec![];
    let count = scripts.len();
    for (order, (script, expected)) in scripts.iter().enumerate() {
        let mut session = open("");
        let mut prefix = String::new();
        out.push_str(&format!(
            "    {{\n        \"script\": {},\n        \"prefixes\": [\n",
            quoted(script)
        ));
        let total = script.chars().count();
        for (step, c) in script.chars().enumerate() {
            let _ = session
                .submit_edits(
                    session.revision(),
                    &[Edit::insert(prefix.len(), c.to_string())],
                )
                .expect("expected an edit");
            prefix.push(c);
            let snapshot = session.snapshot();
            let fresh = open(&prefix).snapshot();
            checks::check_tokens(&prefix, &snapshot);
            checks::check_same(&prefix, &snapshot, &fresh);
            let found = states(&snapshot);
            match expected.get(step) {
                Some((known, state)) if *known == prefix && *state == found => {}
                other => bad.push(format!("{prefix:?}: {found}, expected {other:?}")),
            }
            out.push_str(&format!(
                "            [{}, {}]{}\n",
                quoted(&prefix),
                quoted(&found),
                if step + 1 == total { "" } else { "," }
            ));
        }
        out.push_str(&format!(
            "        ]\n    }}{}\n",
            if order + 1 == count { "" } else { "," }
        ));
    }
    out.push_str("]\n");
    if renew {
        fs::write(&path, out).expect("expected to write the table");
    } else {
        assert!(bad.is_empty(), "mark states:\n{}", bad.join("\n"));
    }
    assert!(count >= 29, "expected each script of A3.1");
}

/// Frontmatter is what the text opens and closes: a first `---` line that
/// no later one closes is a rule and a tile of its own, a line that closes
/// it far below makes each line down to it a piece of the frontmatter,
/// and frontmatter longer than a window is whole under each profile.
#[test]
fn frontmatter_is_closed_or_is_none() {
    for (source, edit) in [
        ("---\na: b\n\npara\n\nmore\n", Edit::insert(15, "---\n")),
        ("---\na: b\n\npara\n---\n\nmore\n", Edit::delete(15, 19)),
        (
            "---\na: b\n\npara\n---\n\nmore\n---\nx\n",
            Edit::delete(15, 16),
        ),
        ("---\na: b\n\npara\n----\n\nmore\n", Edit::delete(15, 16)),
        (
            "---\r\na: b\r\n\r\npara\r\n\r\nmore",
            Edit::insert(25, "\r\n---"),
        ),
        ("--\na: b\n\npara\n---\n\nmore\n", Edit::insert(0, "-")),
    ] {
        let mut session = open(source);
        let old = session.snapshot();
        checks::check_nodes(source, &old);
        let (new, _) = session
            .submit_edits(old.revision(), &[edit])
            .expect("expected an edit");
        let text = new.text();
        let fresh = open(&text).snapshot();
        assert_eq!(new.materialize_ast(), fresh.materialize_ast(), "{text:?}");
        assert_eq!(new.tile_count(), fresh.tile_count(), "{text:?}");
        checks::check_nodes(&text, &new);
        checks::check_tokens(&text, &new);
    }

    let body = "para\n\n".repeat(2_000);
    let mut session = open(&body);
    let (opened, diff) = session
        .submit_edits(session.revision(), &[Edit::insert(0, "---\n")])
        .expect("expected an edit");
    assert_eq!(opened.tile_count(), 2_001);
    assert_eq!(opened.tile_bounds_at(0), Some(Bounds::new(0, 4)));
    assert!(diff.tiles.len() <= 2, "{:?}", diff.tiles.len());
    assert!(opened.counters().scanned_bytes < 64);
    let (closed, _) = session
        .submit_edits(opened.revision(), &[Edit::insert(6_004, "---\n")])
        .expect("expected an edit");
    let fresh = open(&closed.text()).snapshot();
    assert_eq!(closed.materialize_ast(), fresh.materialize_ast());
    assert_eq!(closed.tile_count(), fresh.tile_count());
    assert_eq!(closed.tile_bounds_at(0), fresh.tile_bounds_at(0));
    assert_eq!(closed.materialize_ast().owned().len(), 1_001);

    let mut wide = String::from("---\n");
    for index in 0..200 {
        wide.push_str(&format!("name{index}: value\n"));
    }
    wide.push_str("---\n\nbody\n");
    for feature in Feature::ALL {
        let mut choice = ProfileChoice::of(Base::Core);
        choice.disable.insert(feature);
        let Ok(profile) = DialectProfile::from_choice(&choice) else {
            continue;
        };
        let whole = profile.has(Feature::Properties);
        let session = Session::open(&wide, profile).expect("expected a session");
        let root = session.snapshot().materialize_ast();
        let first = root.owned()[0];
        assert_eq!(
            matches!(first.kind, Kind::Metadata { .. }) && first.span.end >= wide.len() - 7,
            whole,
            "without {feature:?}"
        );
    }
}

/// A content turns on a definition only where it read the answer: a link
/// with a resource, or with a full reference that is defined, is as it is
/// whatever its own label names, and is not listed when that changes.
#[test]
fn a_label_that_is_not_read_is_not_asked_for() {
    use markdown_core::session::Cause;
    let source = "[foo](https://a)\n\n[foo][bar]\n\n[foo](not a resource\n\n[foo][none]\n\n[bar]: /b\n\n[foo]: /one\n";
    let mut session = open(source);
    let old = session.snapshot();
    let at = source.find("/one").expect("expected the definition");
    let (new, diff) = session
        .submit_edits(old.revision(), &[Edit::replace(at, at + 4, "/two")])
        .expect("expected an edit");
    let listed: Vec<(usize, bool)> = diff
        .tiles
        .iter()
        .filter_map(|tile| {
            let bounds = tile.after?;
            Some((
                new.tile_at_byte(bounds.start)?,
                tile.causes.has(Cause::Reference),
            ))
        })
        .collect();
    // The third links to `foo` where nothing else matched, and the fourth
    // is text whatever `foo` is; the last is the definition.
    assert_eq!(listed, [(2, true), (5, false)], "{diff:?}");
}

/// A border can fuse when some border on its other side fuses with it: the
/// walk asks the tiles about a run only then.
#[test]
fn a_border_can_fuse_when_a_peer_fuses_with_it() {
    use markdown_core::session::scope::{peer_fuses, LeftBorder, RightBorder};
    let ends = [
        RightBorder::Vacant,
        RightBorder::Plain {
            accepts_anchor: false,
        },
        RightBorder::Plain {
            accepts_anchor: true,
        },
        RightBorder::List { marker: b'-' },
        RightBorder::Defs,
        RightBorder::Table,
        RightBorder::Leaf,
    ];
    let starts = [
        LeftBorder::Vacant,
        LeftBorder::Plain,
        LeftBorder::List { marker: b'-' },
        LeftBorder::DefTerm,
        LeftBorder::DefBody,
        LeftBorder::TableRow,
        LeftBorder::LeafLines,
        LeftBorder::Anchor {
            quotes: 0,
            blank: Some(true),
        },
    ];
    for end in ends {
        let fuses = starts.iter().any(|start| peer_fuses(end, *start));
        assert_eq!(end.can_fuse(), fuses, "{end:?}");
    }
    for start in starts {
        let fuses = ends.iter().any(|end| peer_fuses(*end, start));
        assert_eq!(start.can_fuse(), fuses, "{start:?}");
    }
}

/// The tiles of `source`, as text.
fn tiles_of<'a>(source: &'a str, snapshot: &Snapshot) -> Vec<&'a str> {
    (0..snapshot.tile_count())
        .map(|tile| {
            let bounds = snapshot.tile_bounds_at(tile).expect("expected a tile");
            &source[bounds.start..bounds.end]
        })
        .collect()
}

/// A2.2c: the lines of a paragraph, and of the text of a setext heading,
/// are tiles of their own, and the lines that an inline construct could
/// span are one tile. The tiles read as the whole document does.
#[test]
fn lines_of_a_paragraph_are_tiles() {
    let cases: &[(&str, &[&str])] = &[
        ("a\nb\nc\n", &["a\n", "b\n", "c\n"]),
        ("a\nb\n\nc\n", &["a\n", "b\n\n", "c\n"]),
        // The last line of a heading is read with what underlines it.
        ("a\nb\n===\nc\n", &["a\n", "b\n===\n", "c\n"]),
        ("a\nb {#c}\n---\n", &["a\n", "b {#c}\n---\n"]),
        // Attributes on a line of their own change how the line before
        // them ends.
        ("a\nb\n{#c}\n===\n", &["a\n", "b\n{#c}\n===\n"]),
        ("a\nb\\\n{#c}\n===\n", &["a\n", "b\\\n{#c}\n===\n"]),
        // Lines in containers, lax ones too.
        ("> a\nb\n> c\n", &["> a\n", "b\n", "> c\n"]),
        ("- a\n  b\nc\n- d\n", &["- a\n", "  b\n", "c\n", "- d\n"]),
        // The definitions that content starts with are a tile, and what is
        // shaped as an underline after them is text.
        ("[r]: x\na\nb\n", &["[r]: x\n", "a\n", "b\n"]),
        ("[r]: x\n---\n[s]: y", &["[r]: x\n", "---\n", "[s]: y"]),
        (
            "[r]: x\n'a\nb'\nc\nd\ne\nf\n",
            &["[r]: x\n'a\nb'\n", "c\n", "d\n", "e\n", "f\n"],
        ),
        // A line shaped as a definition, in a paragraph, is underlined.
        ("a\n[r]: x\n===\nb\n", &["a\n", "[r]: x\n===\n", "b\n"]),
        // What a line leaves open ties it to the line that could close it.
        ("a *b\nc* d\ne\n", &["a *b\nc* d\n", "e\n"]),
        ("a *b\nc\nd* e\nf\n", &["a *b\nc\nd* e\n", "f\n"]),
        // What lines read as one leave open ties them too.
        ("a `b\n`{.c\nd} e\nf\n", &["a `b\n`{.c\nd} e\n", "f\n"]),
        // A run that opens in its line and could close is one such line.
        ("==t\no==d==\ne\n", &["==t\no==d==\n", "e\n"]),
        ("a `b\nc\nd` e\nf\n", &["a `b\nc\nd` e\n", "f\n"]),
        ("a `b\nc\nd`` e\n", &["a `b\n", "c\n", "d`` e\n"]),
        ("a [b\nc](d)\ne\n", &["a [b\nc](d)\n", "e\n"]),
        ("a <b\nc>\nd\n", &["a <b\nc>\n", "d\n"]),
        ("a [x](u\n\"t\")\nb\n", &["a [x](u\n\"t\")\n", "b\n"]),
        ("a $x\ny$\nb\n", &["a $x\ny$\n", "b\n"]),
        ("@a\n[b] c\nd\n", &["@a\n[b] c\n", "d\n"]),
        // Nothing after the line could close what it leaves open.
        ("a *b\nc\nd\n", &["a *b\n", "c\n", "d\n"]),
        ("a [x](u \"\nb\nc\n", &["a [x](u \"\n", "b\n", "c\n"]),
        ("a <b\nc\nd\n", &["a <b\n", "c\n", "d\n"]),
        // A carriage return ends a line as a line feed does.
        (
            "a ``b\r\nc\r\n`` d\r\ne\r\n",
            &["a ``b\r\nc\r\n`` d\r\n", "e\r\n"],
        ),
    ];
    for (source, tiles) in cases {
        let snapshot = open(source).snapshot();
        checks::check_nodes(source, &snapshot);
        checks::check_tokens(source, &snapshot);
        assert_eq!(
            snapshot.materialize_ast(),
            markdown_core_oracle::baseline_parse(source),
            "in {source:?}"
        );
        assert_eq!(&tiles_of(source, &snapshot), tiles, "in {source:?}");
    }
}

/// A2.2c: an edit in a line of a long paragraph reads that line and the
/// lines whose cut it could move, whatever the paragraph holds.
#[test]
fn paragraph_line_edits_are_local() {
    let mut source = String::new();
    for index in 0..2000 {
        source.push_str(&format!("line {index} of one *long* paragraph\n"));
    }
    let mut session = open(&source);
    assert_eq!(session.snapshot().tile_count(), 2000);
    let at = source.len() / 2;
    let at = source[..at].rfind('\n').expect("expected a line") + 1;
    let (snapshot, diff) = session
        .submit_edits(session.revision(), &[Edit::insert(at, "z")])
        .expect("expected an edit");
    assert_eq!(diff.tiles.len(), 1, "{:?}", diff.tiles);
    assert!(
        snapshot.counters().scanned_bytes < 400,
        "scanned {} bytes",
        snapshot.counters().scanned_bytes
    );
    source.insert(at, 'z');
    let fresh = open(&source).snapshot();
    checks::check_same(&source, &snapshot, &fresh);
}

/// A2.2c: a marker that a line leaves open takes in the lines up to the one
/// that could close it, and lets them go when it is closed in its line or
/// is gone. Each state reads as a fresh parse does, tile for tile.
#[test]
fn loose_ends_take_lines_in_and_free_them() {
    let mut source = String::new();
    for index in 0..40 {
        source.push_str(&format!("line {index}\n"));
    }
    let mut session = open(&source);
    let check = |session: &mut Session, source: &mut String, at: usize, old: &str, new: &str| {
        let (snapshot, diff) = session
            .submit_edits(
                session.revision(),
                &[Edit::replace(at, at + old.len(), new)],
            )
            .expect("expected an edit");
        source.replace_range(at..at + old.len(), new);
        let fresh = open(source).snapshot();
        checks::check_same(source, &snapshot, &fresh);
        checks::check_nodes(source, &snapshot);
        checks::check_tokens(source, &snapshot);
        assert_eq!(
            snapshot.materialize_ast(),
            markdown_core_oracle::baseline_parse(source),
            "in {source:?}"
        );
        (snapshot.tile_count(), diff.tiles.len())
    };
    let open_at = source.find("line 10").expect("expected a line");
    let close_at = source.find("line 20").expect("expected a line");
    // An opener alone ties nothing.
    assert_eq!(check(&mut session, &mut source, open_at, "", "*"), (40, 1));
    // Its closer ten lines on: eleven lines are one tile.
    assert_eq!(
        check(&mut session, &mut source, close_at + 1 + 7, "", "*"),
        (30, 11)
    );
    // A keystroke in a line between them reads that tile alone.
    let inner = source.find("line 15").expect("expected a line");
    assert_eq!(check(&mut session, &mut source, inner, "", "x"), (30, 1));
    // The closer is gone: the lines are tiles again.
    assert_eq!(
        check(&mut session, &mut source, close_at + 2 + 7, "*", ""),
        (40, 11)
    );
    // A construct that waits for a byte that no line after it holds takes
    // none of them in.
    assert_eq!(
        check(&mut session, &mut source, open_at, "*", "[x](u \""),
        (40, 1)
    );
    // The byte it waits for, far on.
    let far = source.find("line 30").expect("expected a line");
    let (tiles, _) = check(&mut session, &mut source, far, "", "t\")");
    assert_eq!(tiles, 20);

    // Two paragraphs: an opener in the one and its closer in the other
    // tie nothing. The blank line between them is gone, and the lines from
    // the one to the other are one tile, though none of those two is read.
    let mut source = String::from("a *b\nc\n\nd\ne* f\ng\n");
    let mut session = open(&source);
    assert_eq!(session.snapshot().tile_count(), 5);
    let (tiles, _) = check(&mut session, &mut source, 7, "\n", "");
    assert_eq!(tiles, 2);
    // Lines that no construct spans are each a tile, whatever the two
    // would leave open read as one. A definition that goes changes what
    // a line leaves open: a run of markers that no line after it closes
    // takes none of them in.
    let mut source = String::from("$a\n[^n] $ b\nc ^\n^d\n\n[^n]: e\n");
    let mut session = open(&source);
    assert_eq!(session.snapshot().tile_count(), 5);
    let at = source.find("[^n]:").expect("expected a definition");
    let (tiles, _) = check(&mut session, &mut source, at, "[^n]: ", "");
    assert_eq!(tiles, 5);
    // A run of markers that nothing closes ties no line to the block that
    // their paragraph is a part of, past its last line: a note that comes
    // and takes a marker of the paragraph leaves the lines as they are.
    let mut source = String::from("a [^n]\nb\nc^d\n::---\n\nf\n");
    let mut session = open(&source);
    let lone = session.snapshot().tile_count();
    let at = source.find("f\n").expect("expected a line");
    let (tiles, _) = check(&mut session, &mut source, at, "", "[^n]: ");
    assert_eq!(tiles, lone, "in {source:?}");
    // A line is a line of the paragraph by the line after it, which could
    // have made it the head of a table: the line two before that one is
    // read again when it does.
    let mut source = String::from("a\nb\nc\n:::::d\ne\n:::\n");
    let mut session = open(&source);
    let at = source.find(":::::d").expect("expected a directive") + 1;
    check(&mut session, &mut source, at, "::::d", "---");
}

/// A list is as loose in each of its tiles, wherever the tiles are among
/// the others: what the tiles of an item tell of it sums up the same in
/// each order (a blank line after an item whose last lines are a tile of
/// their own, before the next item).
#[test]
fn a_list_is_as_loose_in_each_tile() {
    let lists = [
        ("- a\n  b\n  c\n\n- d\n", false),
        ("- a\n  b\n  c\n- d\n", true),
        ("- ```\n  a\n  ```\n\n- d\n", false),
        ("- a\n  b\n\n  c\n  d\n- e\n", false),
        ("- a\n  b\n- c\n  d\n\n", true),
    ];
    for (list, tight) in lists {
        for before in 0..48 {
            let mut source = "p\n\n".repeat(before);
            let start = source.len();
            source.push_str(list);
            source.push_str("\nq\n\nr\n");
            let snapshot = open(&source).snapshot();
            let mut seen = 0;
            for tile in 0..snapshot.tile_count() {
                let nodes = snapshot.tile_nodes(tile).expect("expected a tile");
                if nodes.bounds.start < start {
                    continue;
                }
                for head in &nodes.path {
                    if let Kind::List { tight: found, .. } = head.shell.kind {
                        assert_eq!(found, tight, "tile {tile} of {source:?}");
                        seen += 1;
                    }
                }
            }
            assert!(seen > 1, "tiles of the list in {source:?}");
        }
    }
}

#[test]
fn nested_list_tail_blank_makes_outer_list_loose() {
    use markdown_core::session::driver::FaultSwitch;
    use markdown_core::session::Unit;
    for source in [
        "   > >* 1.  one\n>>\n>>     two\n",
        "- text #item#\n  | h |\n  | - |\n",
        "> [!note] T\n> # heading\n>\n> - item\n>\n> <!--body-->\n>\n> :::box\n> body\n> :::\n",
        "> - [[中文#标题\\|别名]]\n>   ![[image.png|32]] #话题/子项 [^中文] <https://example.com/中文> https://example.com/路径\n",
        "> ![é\n> **字**|200x300](/i \"t\") after\n\n- ![é&amp;|100][r]\n\n| image | next |\n| -- | -- |\n| ![é\\|100](/i) | ![200x300][r] |\n\n[r]: /i\n",
        "- | image | next |\n  | -- | -- |\n  | alpha | beta |\n",
        "[^^]{} [^^](u) ![^^](i) :d[^^] ^[^^]\n",
    ] {
        for short in [false, true] {
            let switches = FaultSwitch {
                row_tile: short.then_some((2, 16)),
                prose_span: short.then_some(4),
                window: short.then_some(24),
                ..FaultSwitch::default()
            };
            let session =
                Session::open_with_switches(source, DialectProfile::core(), Unit::Utf8, switches)
                    .expect("open");
            let snapshot = session.snapshot();
            checks::check_nodes(source, &snapshot);
            checks::check_tokens(source, &snapshot);
        }
    }
}

#[test]
fn perturbed_inline_attributes_unveil_inner_constructs() {
    use markdown_core::session::driver::FaultSwitch;
    use markdown_core::session::{parse_oneshot, Unit};
    for (source, split) in [
        (
            "[text](https://example.com){target=\"_blank\"}\n\n![image](foo.jpg){#hero .wide width=50%}\n\n<https://example.com>{.external}\n",
            61usize,
        ),
        (
            "%%~~s~~ https://x.y/z www.x.y a@b.cd $f$ $$g$$ \\(h\\) [[w]] ![[e]] ==m== :d[l]{.c} [^n] ^[i] ++x++%%\n",
            26usize,
        ),
        ("Term\n:\n    body\n", 8usize),
    ] {
        for short in [false, true] {
            let switches = FaultSwitch {
                row_tile: short.then_some((2, 16)),
                prose_span: short.then_some(4),
                window: short.then_some(24),
                ..FaultSwitch::default()
            };
            let mut session = Session::open_with_switches(
                &source[..split],
                DialectProfile::core(),
                Unit::Utf8,
                switches,
            )
            .expect("open");
            let mut rev = session.snapshot().revision();
            let (s1, _) = session
                .submit_edits(rev, &[Edit::insert(split, &source[split..])])
                .expect("append");
            rev = s1.revision();
            let (s_mut, _) = session
                .submit_edits(rev, &[Edit::insert(split, "\n\nprobe\n\n")])
                .expect("perturb");
            let mut_text = s_mut.text();
            assert_eq!(s_mut.materialize_ast(), parse_oneshot(&mut_text));
            checks::check_nodes(&mut_text, &s_mut);
            checks::check_tokens(&mut_text, &s_mut);
        }
    }
}

#[test]
fn unclosed_span_suffix_wakes_on_tail_edits() {
    use markdown_core::session::driver::FaultSwitch;
    use markdown_core::session::Unit;
    for (source, split) in [
        ("[text]{.c [text] {.c} [text]{.}\n", 16usize),
        ("[shortcut]: /u1\n[other]: /u2\n\n[shortcut][othe]\n", 45usize),
        ("@a[x] [@a[x]] [@a[x]][r]\n\n[x]: /x\n[r]: /r\n", 21usize),
        (
            "x ++a ++foo+++++++++++bar++ b++\n\nx ++a ++foo++++++++++++bar++ b++\n",
            32usize,
        ),
        ("x **a **foo***********bar** b**\n", 16usize),
        (
            "^a`x y`b^ ~a<i title=\"x y\">b~ ^a%%x y%%b^ ~a$x y$b~ ^a[[x y]]b^\n",
            31usize,
        ),
        (
            "~~**_`this`_**~~  \n~~***`this`***~~  \n~~___`this`___~~\n\n**_`this`_**  \n***`this`***  \n___`this`___\n\n~~**_this_**~~  \n~~***this***~~  \n~~___this___~~\n\n**_this_**  \n***this***  \n___this___\n",
            93usize,
        ),
        ("x \\_@b.c a&#64;b.c\n", 9usize),
        ("a&#64;b.c\n", 6usize),
        (
            "[x](/url){.own} ![image](/img){.wide width=50% height=2in}\n\n<\tmailto:a@b.com>{.email <https://example.com>{.external}\n\n[x](/url){\"broken} ![image](/img){#unclosed\n",
            81usize,
        ),
        ("[foo]: /url '\ntitle\nline1\nline2\n'\n\n[foo]\n", 20usize),
        (
            "Term 1\n\n:   Definition 1\n\nTerm 2 with *inline markup*\n\n:   Definition 2\n\n        { some code, part of Definition 2 }\n\n    Third paragraph of definition 2.\n",
            77usize,
        ),
        (
            "Term 1\n\n:   Definition 2\n\n        { some code at tail }\n\n",
            30usize,
        ),
    ] {
        let expected_ast = markdown_core_oracle::baseline_parse(source);
        for short in [false, true] {
            let switches = FaultSwitch {
                row_tile: short.then_some((2, 16)),
                prose_span: short.then_some(4),
                window: short.then_some(24),
                ..FaultSwitch::default()
            };
            let fresh =
                Session::open_with_switches(source, DialectProfile::core(), Unit::Utf8, switches)
                    .expect("open fresh")
                    .snapshot();
            assert_eq!(
                fresh.materialize_ast(),
                expected_ast,
                "fresh mismatch source={source:?} short={short}"
            );
            checks::check_nodes(source, &fresh);
            checks::check_tokens(source, &fresh);
            let mut session = Session::open_with_switches(
                &source[..split],
                DialectProfile::core(),
                Unit::Utf8,
                switches,
            )
            .expect("open prefix");
            let rev = session.snapshot().revision();
            let (inc_snap, _) = session
                .submit_edits(rev, &[Edit::insert(split, &source[split..])])
                .expect("append suffix");
            assert_eq!(
                inc_snap.materialize_ast(),
                expected_ast,
                "inc mismatch source={source:?} short={short}"
            );
            checks::check_same(source, &inc_snap, &fresh);
        }
    }
}

#[test]
fn wide_table_head_and_delimiter_share_one_tile() {
    let make_row = |cell: &str| format!("{}{}", cell.repeat(700), "|\n");
    let source = format!("{}{}{}", make_row("|h"), make_row("|-"), make_row("|c"));
    let session = open(&source);
    let held = session.snapshot();
    assert_eq!(held.tile_count(), 2);
    checks::check_nodes(&source, &held);
    checks::check_tokens(&source, &held);
}

#[test]
fn wide_reference_definition_forms_one_reference_node() {
    let count = 1024usize;
    let destination = format!("/{}", "u".repeat(count));
    let classes = vec![".c"; count].join(" ");
    let source = format!(
        "[a]: {destination} {{#{anchor} {classes} k={destination}}}\n\n[a]\n",
        anchor = "a".repeat(count),
    );
    let expected = markdown_core_oracle::baseline_parse(&source);
    let first_is_ref = match &expected.kind {
        Kind::Document { content, .. } => {
            matches!(
                content.first().map(|n| &n.kind),
                Some(Kind::Reference { .. })
            )
        }
        _ => false,
    };
    assert!(first_is_ref);
    let mut session = open(&source);
    let snap = session.snapshot();
    assert_eq!(snap.materialize_ast(), expected);
    checks::check_nodes(&source, &snap);
    checks::check_tokens(&source, &snap);

    let rev = snap.revision();
    let (after_edit, _) = session
        .submit_edits(rev, &[Edit::insert(source.len(), "\n[a]\n")])
        .expect("append link");
    let after_text = after_edit.text();
    assert_eq!(
        after_edit.materialize_ast(),
        markdown_core_oracle::baseline_parse(&after_text)
    );
    checks::check_nodes(&after_text, &after_edit);
    checks::check_tokens(&after_text, &after_edit);
}
