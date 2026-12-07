//! S3: typing one character reads a bounded number of bytes through the
//! tile readers, the same at `N` and `4N`, in every shape
//! (`docs/architecture/language-server.md` §7).

mod common;

use common::{shapes, Client, Encoding, URI};
use markdown_core_lsp::ledger::All;
use serde_json::json;

/// The most bytes one typed character may make the server read: a few
/// parts of a tile (a part is about a kilobyte).
const MOST: usize = 4 * 1024;

/// Shapes whose first place (`fraction` 0) is in a gap of the core's diff
/// (`docs/architecture/language-server.md` §6): typing there lists more
/// than a part, so the server reads more.
const GAPS: &[(&str, &str)] = &[
    // G7: the head row of a table is the opener of the table: an edit in it
    // lists the whole row.
    ("wide-table", "G7"),
    // G8: the info string is a field of the code block that every line of
    // it shows: an edit in it lists each line.
    ("fenced-code", "G8"),
];

/// A byte between two letters at or after `fraction` of `text` (the first
/// such byte when none is after it).
fn inside_word(text: &str, fraction: f64) -> usize {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    let from = ((text.len() as f64) * fraction) as usize;
    let places: Vec<usize> = text
        .char_indices()
        .zip(text.chars().skip(1))
        .filter(|((_, one), two)| one.is_alphanumeric() && two.is_alphanumeric())
        .map(|((at, one), _)| at + one.len_utf8())
        .collect();
    places
        .iter()
        .copied()
        .find(|at| *at >= from)
        .or_else(|| places.first().copied())
        .expect("a word")
}

/// Bytes read for typing `x` at each place, and the text length.
fn typed(text: &str) -> Vec<usize> {
    [0.0, 0.5, 0.97]
        .into_iter()
        .map(|fraction| {
            let mut client = Client::new(Encoding::Utf16, json!({}));
            client.open(text);
            let at = inside_word(text, fraction);
            let read =
                |client: &Client| client.server.document(URI).expect("open").ledger.read_bytes;
            let before = read(&client);
            client.change(at, at, "x");
            read(&client) - before
        })
        .collect()
}

#[test]
fn typing_reads_a_bounded_number_of_bytes_in_every_shape() {
    let small = shapes(200);
    let large = shapes(800);
    let mut report = String::new();
    for ((name, text), (_, wide)) in small.iter().zip(&large) {
        let mut at_n = typed(text);
        let mut at_4n = typed(wide);
        report.push_str(&format!("{name}: N {at_n:?} 4N {at_4n:?}\n"));
        if let Some((_, gap)) = GAPS.iter().find(|(shape, _)| shape == name) {
            // The first place is in what the gap names: the server reads
            // as much as the core lists, which grows with the document.
            let (one, four) = (at_n.remove(0), at_4n.remove(0));
            assert!(
                3 * one < four,
                "{name}: {gap} is closed, tighten the gate\n{report}"
            );
        }
        // A part is cut where the text lets it be, so its size varies
        // with the place; what does not grow with the document is the
        // most of them.
        let (one, four) = (at_n.iter().max(), at_4n.iter().max());
        let (one, four) = (*one.expect("places"), *four.expect("places"));
        assert!(four <= MOST, "{name}: {four} bytes at 4N\n{report}");
        assert!(
            4 * four <= 6 * one + 1024,
            "{name}: {one} at N, {four} at 4N\n{report}"
        );
    }
    println!("{report}");
}

/// Nodes of the tree of parts that typing `x` in the middle of `text`
/// visits, and the count of parts of the largest tile.
fn steps(text: &str) -> (usize, usize) {
    let mut client = Client::new(Encoding::Utf16, json!({}));
    client.open(text);
    let ledger = |client: &Client| {
        let document = client.server.document(URI).expect("open");
        let snapshot = document.snapshot();
        let most = (0..snapshot.tile_count())
            .map(|tile| {
                let owner = snapshot.tile_owner_at(tile).expect("an owner");
                document.ledger.parts(owner, &All).len()
            })
            .max()
            .unwrap_or(0);
        (document.ledger.steps, most)
    };
    let (before, _) = ledger(&client);
    let at = inside_word(text, 0.5);
    client.change(at, at, "x");
    let (after, most) = ledger(&client);
    (after - before, most)
}

/// The parts of a tile are a tree: typing in a tile of `P` parts visits
/// `O(log P)` of them, not each one (a part stores its length, not its
/// start, so the parts after the edit move without a visit).
#[test]
fn typing_in_a_tile_of_many_parts_visits_a_logarithmic_number_of_them() {
    let mut report = String::new();
    for name in ["long-line", "wide-table"] {
        let text = |n: usize| {
            shapes(n)
                .into_iter()
                .find(|(shape, _)| *shape == name)
                .expect("a shape")
                .1
        };
        let (one, parts) = steps(&text(1000));
        let (sixteen, more) = steps(&text(16000));
        report.push_str(&format!(
            "{name}: {one} steps for {parts} parts, {sixteen} for {more}\n"
        ));
        assert!(more >= 8 * parts, "{name}: the tile grows\n{report}");
        assert!(
            sixteen <= 2 * one + 64 && 8 * sixteen < more,
            "{name}: typing visits parts linearly\n{report}"
        );
    }
    println!("{report}");
}

/// Reading a part is linear in it: a paragraph of many short inline nodes
/// reads in time that grows with it, not with its square.
#[test]
fn a_part_of_many_inline_nodes_reads_in_linear_time() {
    let time = |n: usize| {
        let text = "*x* [y](/z) ".repeat(n);
        let started = std::time::Instant::now();
        let mut client = Client::new(Encoding::Utf16, json!({}));
        client.open(&text);
        started.elapsed()
    };
    time(1000);
    let (one, eight) = (time(2000), time(16000));
    // Linear is 8x; quadratic is 64x. Allow noise up to 24x.
    assert!(
        eight < one * 24,
        "{one:?} at N, {eight:?} at 8N: reading is not linear"
    );
}

/// Pairing the brackets of a tile reads each candidate label only up to what
/// rules it out: nested pairs offer many long candidates. A definition
/// request pairs the brackets of the tile it is in.
#[test]
fn nested_brackets_pair_in_linear_time() {
    let time = |n: usize| {
        let text = format!("{}z{}\n", "[a][".repeat(n), "]".repeat(n));
        let mut client = Client::new(Encoding::Utf16, json!({}));
        client.open(&text);
        let started = std::time::Instant::now();
        client.result(
            "textDocument/definition",
            json!({ "textDocument": client.doc(), "position": client.position(1) }),
        );
        started.elapsed()
    };
    time(1000);
    let (one, eight) = (time(4000), time(32000));
    // Linear is 8x; quadratic is 64x. Allow noise up to 24x.
    assert!(
        eight < one * 24,
        "{one:?} at N, {eight:?} at 8N: pairing is not linear"
    );
}
