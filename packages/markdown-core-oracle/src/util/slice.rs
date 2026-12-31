//! Deal with bytes.

use crate::event::{Event, Kind, Name, Point};
use crate::tokenizer::continues;
use crate::util::classes::normalize_label;
use crate::util::constant::TAB_SIZE;
use core::str;
use std::borrow::Cow;

/// The label the events `from..to` hold, as written: the bytes from the
/// first to the last, less the prefixes of the containers on its lines after
/// the first, which are not the label's (`CommonMark` 4.7: the lines of a
/// paragraph, a label's among them, are its own once the prefixes are taken
/// off).
///
/// While tokenizing, those prefixes are the gaps after line endings; once the
/// document is whole, they are its prefix events.
pub fn label(bytes: &[u8], events: &[Event], from: usize, to: usize) -> String {
    String::from_utf8_lossy(&label_within(bytes, events, from, to, usize::MAX).0).into_owned()
}

/// The key of the label that the events `from..to` hold ([`label`]): its
/// normal form, but where it is the label of a `[^` that starts no
/// footnote call, whose `^` the parser puts first in it as an event of its
/// own, and which is looked up as `^` and the rest with no whitespace
/// before it, as `label_end::reference` asks for it.
pub fn caret_label(bytes: &[u8], events: &[Event], from: usize, to: usize) -> String {
    let raw = label(bytes, events, from, to);
    let caret = events.get(from + 1).is_some_and(|event| {
        event.kind == Kind::Enter
            && event.name != Name::Data
            && bytes.get(event.point.index) == Some(&b'^')
            && events
                .get(from + 2)
                .is_some_and(|exit| exit.point.index == event.point.index + 1)
    });
    match raw.strip_prefix('^').filter(|_| caret) {
        Some(rest) => format!("^{}", normalize_label(rest)),
        None => normalize_label(&raw),
    }
}

/// The bytes of the label the events `from..to` hold, as [`label`] writes
/// them, no more than `most` of them, and whether that is all: a label end
/// checks the length of what it closes, so each `]` of nested brackets
/// costs at most `most` bytes, and nothing past the bytes of the source when
/// the label is on one line, as it then is.
pub fn label_within<'a>(
    bytes: &'a [u8],
    events: &[Event],
    from: usize,
    to: usize,
    most: usize,
) -> (Cow<'a, [u8]>, bool) {
    let (start, end) = (&events[from].point, &events[to].point);
    if start.line == end.line {
        let stop = start.index + (end.index - start.index).min(most);
        return (Cow::Borrowed(&bytes[start.index..stop]), stop == end.index);
    }
    let mut written = vec![];
    let mut depth = 0usize;
    for index in from..to {
        let event = &events[index];
        if matches!(event.name, Name::BlockQuotePrefix | Name::ContainerIndent) {
            if event.kind == Kind::Enter {
                depth += 1;
            } else {
                depth -= 1;
            }
        }
        let hole = event.kind == Kind::Exit
            && matches!(event.name, Name::LineEnding | Name::BlankLineEnding);
        let next = events[index + 1].point.index;
        if depth == 0 && !hole && next > event.point.index {
            written.extend_from_slice(&bytes[event.point.index..next]);
            if written.len() > most {
                written.truncate(most);
                return (Cow::Owned(written), false);
            }
        }
    }
    (Cow::Owned(written), true)
}

/// The index of the enter of the exit at `index`.
pub fn enter_of(events: &[Event], index: usize) -> usize {
    let name = events[index].name;
    let mut index = index - 1;
    while !(events[index].kind == Kind::Enter && events[index].name == name) {
        index -= 1;
    }
    index
}

/// The point `index` is at, from `point` before it on its line.
pub fn advance(bytes: &[u8], point: &Point, index: usize) -> Point {
    let mut column = point.column;
    let mut at = point.index;
    while at < index {
        column = if bytes[at] == b'\t' {
            ((column - 1) / TAB_SIZE + 1) * TAB_SIZE + 1
        } else if continues(bytes[at]) {
            column
        } else {
            column + 1
        };
        at += 1;
    }
    Point {
        line: point.line,
        column,
        index,
        vs: 0,
    }
}

/// A span between two points.
#[derive(Debug)]
pub struct Position<'a> {
    /// Start point.
    pub start: &'a Point,
    /// End point.
    pub end: &'a Point,
}

impl<'a> Position<'a> {
    /// Get a position from an exit event.
    ///
    /// Looks backwards for the corresponding `enter` event.
    /// This does not support nested events (such as lists in lists).
    ///
    /// ## Panics
    ///
    /// This function panics if an enter event is given.
    /// When `markdown-rs` is used, this function never panics.
    pub fn from_exit_event(events: &'a [Event], index: usize) -> Position<'a> {
        debug_assert_eq!(events[index].kind, Kind::Exit, "expected `exit` event");
        let end = &events[index].point;
        let name = &events[index].name;
        let mut index = index - 1;

        while !(events[index].kind == Kind::Enter && events[index].name == *name) {
            index -= 1;
        }

        let start = &events[index].point;

        Position { start, end }
    }
}

/// Bytes belonging to a span.
///
/// Includes info on virtual spaces before and after the bytes.
#[derive(Debug)]
pub struct Slice<'a> {
    /// Bytes.
    pub bytes: &'a [u8],
    /// Number of virtual spaces before the bytes.
    pub before: usize,
    /// Number of virtual spaces after the bytes.
    pub after: usize,
}

impl<'a> Slice<'a> {
    /// Get a slice for a position.
    pub fn from_position(bytes: &'a [u8], position: &Position) -> Slice<'a> {
        let mut before = position.start.vs;
        let mut after = position.end.vs;
        let mut start = position.start.index;
        let mut end = position.end.index;

        // If we have virtual spaces before, it means we are past the actual
        // character at that index, and those virtual spaces.
        if before > 0 {
            // The columns of the tab left, to its stop: a tab after the
            // start of a stop is narrower than one.
            let column = position.start.column - 1;
            before = (column / TAB_SIZE + 1) * TAB_SIZE - column;
            start += 1;
        }

        // If we have virtual spaces after, it means that character is included,
        // and one less virtual space.
        if after > 0 {
            after -= 1;
            end += 1;
        }

        Slice {
            bytes: &bytes[start..end],
            before,
            after,
        }
    }

    /// Get a slice for two indices.
    ///
    /// > 👉 **Note**: indices cannot represent virtual spaces.
    pub fn from_indices(bytes: &'a [u8], start: usize, end: usize) -> Slice<'a> {
        Slice {
            bytes: &bytes[start..end],
            before: 0,
            after: 0,
        }
    }

    /// Get the size of this slice, including virtual spaces.
    pub fn len(&self) -> usize {
        self.bytes.len() + self.before + self.after
    }

    /// Turn the slice into a `&str`.
    ///
    /// > 👉 **Note**: cannot represent virtual spaces.
    pub fn as_str(&self) -> &str {
        str::from_utf8(self.bytes).unwrap()
    }

    /// Turn the slice into a `String`.
    ///
    /// Supports virtual spaces.
    pub fn serialize(&self) -> String {
        let prefix = String::from_utf8(vec![b' '; self.before]).unwrap();
        let suffix = String::from_utf8(vec![b' '; self.after]).unwrap();
        format!("{}{}{}", prefix, self.as_str(), suffix)
    }
}
