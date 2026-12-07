//! S2: after every change sent as LSP edits, what the server keeps and
//! shows equals what it keeps and shows for the same text opened fresh
//! (`docs/architecture/language-server.md` §7).

mod common;

use common::{random_edit, shapes, Client, Encoding, Seeded, URI};
use markdown_core::session::{Base, DialectProfile, ProfileChoice, Snapshot, Unit};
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
