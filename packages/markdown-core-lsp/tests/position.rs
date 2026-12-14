//! S5: LSP positions and the bytes of a snapshot
//! (`docs/architecture/language-server.md` §5).

use markdown_core::session::{DialectProfile, Session, Unit};
use markdown_core_lsp::position::{line_end, to_byte, to_position, Position};

fn at(line: usize, character: usize) -> Position {
    Position { line, character }
}

#[test]
fn positions_round_trip_in_both_units() {
    let text = "a😀b\r\ncé\rd\n\nlast";
    let session = Session::open(text, DialectProfile::core()).expect("opens");
    let snapshot = session.snapshot();
    let source = snapshot.source_text();
    assert_eq!(source.line_count(), 5);
    assert_eq!(line_end(source, 0), 6);
    assert_eq!(line_end(source, 1), 11);
    assert_eq!(line_end(source, 2), 13);
    assert_eq!(line_end(source, 3), 14);
    assert_eq!(line_end(source, 4), text.len());
    for unit in [Unit::Utf8, Unit::Utf16, Unit::Utf32] {
        for (byte, _) in text.char_indices().chain([(text.len(), ' ')]) {
            // A byte inside a break is no position of its own.
            if text[..byte].ends_with('\r') && text[byte..].starts_with('\n') {
                continue;
            }
            let position = to_position(source, byte, unit);
            assert_eq!(to_byte(source, position, unit), byte, "{byte} in {unit:?}");
        }
    }
    // The emoji is one UTF-32 scalar, two UTF-16 units, and four UTF-8 bytes.
    assert_eq!(to_position(source, 5, Unit::Utf32), at(0, 2));
    assert_eq!(to_position(source, 5, Unit::Utf16), at(0, 3));
    assert_eq!(to_position(source, 5, Unit::Utf8), at(0, 5));
}

#[test]
fn positions_past_an_end_are_clamped() {
    let text = "a😀b\r\nc";
    let session = Session::open(text, DialectProfile::core()).expect("opens");
    let snapshot = session.snapshot();
    let source = snapshot.source_text();
    // Past the end of a line: the end of the line, before its break.
    assert_eq!(to_byte(source, at(0, 99), Unit::Utf16), 6);
    assert_eq!(to_byte(source, at(0, 99), Unit::Utf32), 6);
    // Inside the surrogate pair: the start of the pair.
    assert_eq!(to_byte(source, at(0, 2), Unit::Utf16), 1);
    // Past the last line: the end of the text.
    assert_eq!(to_byte(source, at(9, 0), Unit::Utf8), text.len());
}

/// A character past any end is the end of its line, not an overflow.
#[test]
fn a_far_character_is_the_end_of_its_line() {
    let text = "first\nsecond\nthird";
    let session = Session::open(text, DialectProfile::core()).expect("opens");
    let snapshot = session.snapshot();
    let source = snapshot.source_text();
    for unit in [Unit::Utf8, Unit::Utf16, Unit::Utf32] {
        assert_eq!(to_byte(source, at(1, usize::MAX), unit), 12, "{unit:?}");
        assert_eq!(to_byte(source, at(2, usize::MAX), unit), text.len());
    }
}

/// A UTF-8 offset inside a character is the start of the character.
#[test]
fn an_offset_inside_a_character_is_its_start() {
    let text = "😀\nab";
    let session = Session::open(text, DialectProfile::core()).expect("opens");
    let snapshot = session.snapshot();
    let source = snapshot.source_text();
    for character in 0..4 {
        assert_eq!(
            to_byte(source, at(0, character), Unit::Utf8),
            0,
            "{character}"
        );
    }
    assert_eq!(to_byte(source, at(0, 1), Unit::Utf16), 0);
    assert_eq!(to_byte(source, at(0, 1), Unit::Utf32), 4);

    let mut server = markdown_core_lsp::Server::default();
    let out = server.handle(&serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "capabilities": { "general": { "positionEncodings": ["utf-32", "utf-16"] } },
            "initializationOptions": { "profile": { "base": "core", "enable": ["Tables"] } }
        }
    }));
    assert_eq!(
        out[0]["result"]["capabilities"]["positionEncoding"],
        "utf-32"
    );
}
