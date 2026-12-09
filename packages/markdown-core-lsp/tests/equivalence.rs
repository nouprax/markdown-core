//! S2: after every change sent as LSP edits, what the server keeps and
//! shows equals what it keeps and shows for the same text opened fresh
//! (`docs/architecture/language-server.md` §7).

mod common;

use common::{random_edit, shapes, Client, Encoding, Seeded, URI};
use markdown_core::session::driver::FaultSwitch;
use markdown_core::session::{Base, DialectProfile, ProfileChoice, Session, Snapshot, Unit};
use markdown_core_lsp::document::Document;
use markdown_core_lsp::features;
use markdown_core_lsp::ledger::{All, Part};
use serde_json::json;

fn parts(document: &Document) -> Vec<Vec<(usize, Part)>> {
    let snapshot: &Snapshot = document.snapshot();
    (0..snapshot.tile_count())
        .map(|tile| {
            let owner = snapshot.tile_owner_at(tile).expect("an owner");
            document
                .ledger
                .parts(owner, &All)
                .into_iter()
                .map(|(start, part)| (start, part.clone()))
                .collect()
        })
        .collect()
}

fn check(client: &Client, unit: Unit, context: &str) {
    check_in(client, unit, DialectProfile::core(), context);
}

fn check_in(client: &Client, unit: Unit, profile: DialectProfile, context: &str) {
    let kept = client.server.document(URI).expect("the document is open");
    assert_eq!(kept.snapshot().text(), client.text, "{context}: text");
    let fresh = Document::open(&client.text, profile, 0).expect("opens");
    assert_eq!(
        kept.ledger.len(),
        fresh.ledger.len(),
        "{context}: tile count"
    );
    assert_eq!(parts(kept), parts(&fresh), "{context}: parts");
    assert_eq!(
        features::semantic_tokens(kept, unit, None),
        features::semantic_tokens(&fresh, unit, None),
        "{context}: semantic tokens"
    );
    assert_eq!(
        client.diagnostics(),
        json!(features::diagnostics(&fresh, unit)),
        "{context}: diagnostics"
    );
    assert_eq!(
        features::symbols(kept, unit),
        features::symbols(&fresh, unit),
        "{context}: symbols"
    );
    assert_eq!(
        features::folding(kept),
        features::folding(&fresh),
        "{context}: folding"
    );
    assert_eq!(
        features::links(kept, URI, unit),
        features::links(&fresh, URI, unit),
        "{context}: links"
    );
}

fn run(encoding: Encoding, seeds: u64, steps: usize) {
    let unit = match encoding {
        Encoding::Utf8 => Unit::Utf8,
        Encoding::Utf16 => Unit::Utf16,
    };
    for (name, text) in shapes(12) {
        for seed in 1..=seeds {
            let mut client = Client::new(encoding, json!({}));
            client.open(&text);
            check(&client, unit, &format!("{name} open"));
            let mut seeded = Seeded(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            for step in 0..steps {
                random_edit(&mut client, &mut seeded);
                check(&client, unit, &format!("{name} seed {seed} step {step}"));
            }
        }
    }
}

#[test]
fn random_edits_in_utf8_equal_a_fresh_open() {
    run(Encoding::Utf8, 4, 40);
}

#[test]
fn random_edits_in_utf16_equal_a_fresh_open() {
    run(Encoding::Utf16, 4, 40);
}

#[test]
fn a_full_text_change_is_one_narrowed_edit() {
    let mut client = Client::new(Encoding::Utf16, json!({}));
    client.open("# A\n\nsome *text*\n");
    client.text = "# A\n\nsome **text** more\n".to_owned();
    client.version += 1;
    let text = client.text.clone();
    client.notify(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": URI, "version": client.version },
            "contentChanges": [{ "text": text }],
        }),
    );
    check(&client, Unit::Utf16, "full change");
}

#[test]
fn a_profile_switch_equals_a_fresh_open_with_that_profile() {
    let commonmark =
        || DialectProfile::from_choice(&ProfileChoice::of(Base::CommonMark)).expect("a profile");
    for (name, text) in shapes(12) {
        let mut client = Client::new(Encoding::Utf16, json!({}));
        client.open(&text);
        let mut seeded = Seeded(7);
        for _ in 0..10 {
            random_edit(&mut client, &mut seeded);
        }
        client.notify(
            "workspace/didChangeConfiguration",
            json!({ "settings": { "markdownCore": { "profile": { "base": "commonmark" } } } }),
        );
        check_in(
            &client,
            Unit::Utf16,
            commonmark(),
            &format!("{name} switched"),
        );
        for step in 0..10 {
            random_edit(&mut client, &mut seeded);
            check_in(
                &client,
                Unit::Utf16,
                commonmark(),
                &format!("{name} switched, step {step}"),
            );
        }
    }
}

/// What the server shows of a document does not depend on where its tiles
/// are cut: a document read in short parts (a line of a paragraph looked
/// at a few bytes around a delimiter, rows of a table a few cells a tile,
/// small first windows) shows the same semantic tokens, folding ranges,
/// symbols, links and diagnostics, and the same hover, definition,
/// references, highlights and linked editing ranges at each position, as
/// the document read in parts of its usual size.
#[test]
fn what_is_shown_does_not_depend_on_where_parts_are_cut() {
    let pad = "word ".repeat(300);
    let mut texts: Vec<(String, String)> = shapes(12)
        .into_iter()
        .map(|(name, text)| (name.to_owned(), text))
        .collect();
    for (name, text) in [
        (
            "long-link",
            format!("a [{pad}](https://example.com \"T\") b\n"),
        ),
        (
            "long-reference",
            format!("[x {pad}\nsecond][d] and [d] and [u][undef]\n\n[d]: /target \"T\"\n"),
        ),
        (
            "nested",
            format!("[![{pad}][same]][same] [![a {pad}\nb][d]][undef]\n\n[same]: /a\n[d]: /d\n"),
        ),
        (
            "long-heading",
            format!("> # pre ` {pad}` and $$ {pad}$$ [h]({pad})\n\n\nNext\n\n[h]: /h\n"),
        ),
        (
            "unclosed",
            format!("*a {pad} **b {pad}\n\n```rust\n{pad}\n"),
        ),
        ("trailing-spaces", "# word1 word2 word3   \n".to_owned()),
        ("blank-heading", "#   \n\n\n".to_owned()),
        ("setext-spaces", "One\n===   \n".to_owned()),
        (
            "raw-shares",
            format!("# `{pad} end1` middle `start2 {pad}`\n"),
        ),
        (
            "pairs",
            format!("**{pad}** and ~~{pad}~~ and `{pad}`\n\n```\n{pad}\n```\n"),
        ),
    ] {
        texts.push((name.to_owned(), text));
    }
    let unit = Unit::Utf16;
    for (name, text) in texts {
        let usual = Document::open(&text, DialectProfile::core(), 0).expect("opens");
        let switches = FaultSwitch {
            row_tile: Some((2, 16)),
            prose_span: Some(4),
            window: Some(24),
            ..FaultSwitch::default()
        };
        let session =
            Session::open_with_switches(&text, DialectProfile::core(), Unit::Utf8, switches)
                .expect("opens");
        let short = Document::of(session, 0);
        let more = |document: &Document| {
            (0..document.snapshot().tile_count())
                .map(|tile| {
                    let owner = document.snapshot().tile_owner_at(tile).expect("an owner");
                    document.ledger.parts(owner, &All).len()
                })
                .sum::<usize>()
        };
        assert!(more(&short) >= more(&usual), "{name}: parts");
        assert_eq!(
            features::semantic_tokens(&short, unit, None),
            features::semantic_tokens(&usual, unit, None),
            "{name}: semantic tokens"
        );
        assert_eq!(
            features::folding(&short),
            features::folding(&usual),
            "{name}: folding"
        );
        assert_eq!(
            features::symbols(&short, unit),
            features::symbols(&usual, unit),
            "{name}: symbols"
        );
        assert_eq!(
            features::links(&short, URI, unit),
            features::links(&usual, URI, unit),
            "{name}: links"
        );
        assert_eq!(
            features::diagnostics(&short, unit),
            features::diagnostics(&usual, unit),
            "{name}: diagnostics"
        );
        for byte in (0..=text.len())
            .step_by(7)
            .filter(|&at| text.is_char_boundary(at))
        {
            assert_eq!(
                features::hover(&short, byte, unit),
                features::hover(&usual, byte, unit),
                "{name}: hover at {byte}"
            );
            assert_eq!(
                features::definition(&short, URI, byte, unit),
                features::definition(&usual, URI, byte, unit),
                "{name}: definition at {byte}"
            );
            assert_eq!(
                features::references(&short, URI, byte, true, unit),
                features::references(&usual, URI, byte, true, unit),
                "{name}: references at {byte}"
            );
            assert_eq!(
                features::highlights(&short, byte, unit),
                features::highlights(&usual, byte, unit),
                "{name}: highlights at {byte}"
            );
            assert_eq!(
                features::linked_editing(&short, byte, unit),
                features::linked_editing(&usual, byte, unit),
                "{name}: linked editing at {byte}"
            );
        }
    }
}
