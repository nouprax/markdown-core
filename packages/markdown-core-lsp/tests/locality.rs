//! S3: typing one character reads a bounded number of bytes through the
//! tile readers, the same at `N` and `4N`, in every shape
//! (`docs/architecture/language-server.md` §7).

mod common;

use common::{shapes, Client, Encoding, URI};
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
