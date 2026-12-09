//! LSP positions and UTF-8 bytes of a snapshot
//! (`docs/architecture/language-server.md` §5). Every conversion goes
//! through [`SourceText`], in `O(log n)`.

use markdown_core::ast::Bounds;
use markdown_core::session::{SourceText, Unit};

/// A zero-based line and a character offset in the negotiated encoding.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Position {
    pub line: usize,
    pub character: usize,
}

/// Where the break of 0-based `line` starts: the end of its text.
pub fn line_end(text: SourceText<'_>, line: usize) -> usize {
    if line + 1 >= text.line_count() {
        return text.len(Unit::Utf8);
    }
    let next = text.line_start(line + 1).expect("a line before the last");
    let last = |at: usize| {
        at.checked_sub(1)
            .and_then(|from| text.slice(Bounds::new(from, at)).ok())
    };
    // A break is `\n`, `\r\n` or `\r`: ASCII, so its bytes are characters.
    match last(next).as_deref() {
        Some("\n") if last(next - 1).as_deref() == Some("\r") => next - 2,
        _ => next - 1,
    }
}

/// The byte of `position`: a character past the end of its line is the
/// end of the line, and a line past the last is the end of the text.
pub fn to_byte(text: SourceText<'_>, position: Position, unit: Unit) -> usize {
    if position.line >= text.line_count() {
        return text.len(Unit::Utf8);
    }
    let start = text.line_start(position.line).expect("a line of the text");
    let end = line_end(text, position.line);
    let start_unit = text.to_unit(start, unit).expect("a line start");
    let end_unit = text.to_unit(end, unit).expect("a line end");
    let target = start_unit.saturating_add(position.character).min(end_unit);
    // An offset inside a character (a surrogate pair, or the bytes of a
    // UTF-8 sequence) is the start of the character: the line start is
    // one, so the walk ends.
    (start_unit..=target)
        .rev()
        .find_map(|at| text.to_byte(at, unit).ok())
        .expect("an offset of the line")
}

/// The position of `byte`.
pub fn to_position(text: SourceText<'_>, byte: usize, unit: Unit) -> Position {
    let line = text.line_at(byte).expect("a byte of the text");
    let start = text.line_start(line).expect("a line of the text");
    let character = text.to_unit(byte, unit).expect("a byte of the text")
        - text.to_unit(start, unit).expect("a line start");
    Position { line, character }
}

/// The positions of byte `bounds`.
pub fn to_range(text: SourceText<'_>, bounds: Bounds, unit: Unit) -> (Position, Position) {
    (
        to_position(text, bounds.start, unit),
        to_position(text, bounds.end, unit),
    )
}
