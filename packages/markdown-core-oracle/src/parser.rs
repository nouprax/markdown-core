//! Turn bytes of markdown into events.

use crate::construct::{document, heading};
use crate::event::{Event, Point};
use crate::session::profile::Feature;
use crate::state::{Name as StateName, State};
use crate::subtokenize::subtokenize;
use crate::tokenizer::{Ask, Definitions, Tokenizer};
use crate::util::constant::TAB_SIZE;
use crate::util::line::{Line, LineScan};
use crate::util::row::RowScan;
use std::borrow::Cow;

/// Info needed, in all content types, when parsing markdown.
#[derive(Debug)]
pub struct ParseState<'a> {
    /// List of chars.
    pub bytes: &'a [u8],
    /// Identifiers defined in the whole document.
    pub definitions: Definitions,
    /// Cached lookahead answers (always empty in whole-document oracle mode).
    pub known: &'a [Ask],
}

impl ParseState<'_> {
    pub fn has_feature(&self, _feature: Feature) -> bool {
        true
    }

    /// Where the text ends, from where the bytes start.
    pub fn end(&self) -> usize {
        self.bytes.len()
    }

    /// The byte at `index`.
    pub fn at(&self, index: usize) -> Option<u8> {
        self.bytes.get(index).copied()
    }

    /// The bytes from `from` to `to`.
    pub fn bytes_on(&self, from: usize, to: usize) -> impl Iterator<Item = u8> + '_ {
        let size = self.bytes.len();
        let near = &self.bytes[from.min(size)..to.min(size).max(from.min(size))];
        near.iter().copied()
    }

    /// Where the line that holds the byte at `index` ends, before its line ending.
    pub fn line_end(&self, index: usize) -> usize {
        self.bytes[index.min(self.bytes.len())..]
            .iter()
            .position(|byte| matches!(byte, b'\n' | b'\r'))
            .map_or(self.bytes.len(), |more| index + more)
    }

    /// The bytes from `from` to `to`.
    pub fn far(&self, from: usize, to: usize) -> Cow<'_, [u8]> {
        Cow::Borrowed(&self.bytes[from.min(to)..to.min(self.bytes.len())])
    }

    /// What the bytes from `from` to `to`, which no line ends in, are to a table.
    pub fn row(&self, from: usize, to: usize) -> RowScan {
        RowScan::of(&self.bytes[from.min(to)..to.min(self.bytes.len())])
    }

    /// What the bytes from `from` to `to`, which no line ends in, are to line scans.
    pub fn scan(&self, from: usize, to: usize) -> LineScan {
        LineScan::of(&self.bytes[from.min(to)..to.min(self.bytes.len())])
    }

    /// Where the first line at or after `from`, where a line starts, is `line`.
    pub fn line_from(&self, from: usize, line: Line) -> Option<usize> {
        let mut at = from;
        while at < self.bytes.len() {
            let end = self.line_end(at);
            if LineScan::of(&self.bytes[at..end]).is(line) {
                return Some(at);
            }
            at = self.line_after(end);
        }
        None
    }

    /// Where the line starts that holds the byte at `index`.
    pub fn line_back(&self, index: usize) -> usize {
        self.bytes[..index.min(self.bytes.len())]
            .iter()
            .rposition(|byte| matches!(byte, b'\n' | b'\r'))
            .map_or(0, |at| at + 1)
    }

    /// Where the line starts after the one that ends at `end`, before its line ending.
    pub fn line_after(&self, end: usize) -> usize {
        end + 1 + usize::from(self.at(end) == Some(b'\r') && self.at(end + 1) == Some(b'\n'))
    }

    /// Where the spaces and tabs from `point` end, before `end`, and how much columns they take.
    pub fn indent(&self, point: &Point, end: usize) -> (usize, usize) {
        let mut index = point.index;
        let mut column = point.column;
        for byte in self.bytes_on(point.index, end) {
            match byte {
                b' ' => column += 1,
                b'\t' => column = ((column - 1) / TAB_SIZE + 1) * TAB_SIZE + 1,
                _ => break,
            }
            index += 1;
        }
        (index, column - point.column)
    }

    pub fn check_link(&self, normalized: &str) -> bool {
        self.definitions.links.iter().any(|s| s == normalized)
    }

    pub fn check_note(&self, normalized: &str) -> bool {
        self.definitions.notes.iter().any(|s| s == normalized)
    }
}

/// Turn a string of markdown into events.
///
/// Passes the bytes back so the compiler can read the source.
pub fn parse(value: &str) -> (Vec<Event>, &[u8]) {
    let bytes = value.as_bytes();

    let mut parse_state = ParseState {
        bytes,
        definitions: Definitions::default(),
        known: &[],
    };

    let start = Point {
        line: 1,
        column: 1,
        index: 0,
        vs: 0,
    };
    let mut tokenizer = Tokenizer::new(start, &parse_state);

    let state = tokenizer.push(
        (0, 0),
        (parse_state.bytes.len(), 0),
        State::Next(StateName::Document(document::Step::Start)),
    );
    let mut result = tokenizer.flush(state, true);
    let mut events = tokenizer.events;
    heading::settle(&mut events, &parse_state);

    loop {
        parse_state.definitions.append(&mut result.definitions);

        if result.done {
            return (events, parse_state.bytes);
        }

        result = subtokenize(&mut events, &parse_state, None);
    }
}
