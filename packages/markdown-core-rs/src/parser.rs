//! Turn bytes of markdown into events.

use crate::construct::{document, heading};
use crate::event::{Event, Point};
use crate::session::index::{DefLookup, RelationIndex};
use crate::session::profile::{DialectProfile, Feature, RuleId};
use crate::session::text::TextStore;
use crate::session::tree::Prior;
use crate::state::{Name as StateName, State};
use crate::subtokenize::subtokenize;
use crate::tokenizer::{Ask, Definitions, Tokenizer};
use crate::util::constant::TAB_SIZE;
use crate::util::line::{Line, LineScan};
use crate::util::row::RowScan;
use std::borrow::Cow;

/// Info needed, in all content types, when parsing markdown.
///
/// Importantly, this contains a set of known definitions.
/// It also references the input value as bytes (`u8`).
#[derive(Debug)]
pub struct ParseState<'a> {
    /// List of chars.
    pub bytes: &'a [u8],
    /// Identifiers defined in the whole document.
    pub definitions: Definitions,
    /// Optional compiled dialect profile (`None` means canonical core profile).
    pub profile: Option<&'a DialectProfile>,
    /// Optional indexed definition lookup (`None` falls back to `definitions`).
    pub lookup: Option<&'a RelationIndex>,
    /// The text that the bytes are a window of, and where in it they
    /// start: `None` when the bytes are all of the text. What a line is
    /// past the window is asked of it, so that a long line is told what
    /// it is from its first bytes.
    pub store: Option<(&'a TextStore, usize)>,
    /// What the text told before of lines past the window, and tells
    /// still: an answer that took the lines up to a far one to tell is
    /// not asked again.
    pub known: &'a [Ask],
    /// The tiles of a parse before, which tell of lines past the window
    /// still: the lines that go on in their containers are passed by
    /// what the tiles sum up of them.
    pub prior: Option<Prior<'a>>,
}

impl ParseState<'_> {
    pub fn has_feature(&self, feature: Feature) -> bool {
        self.profile.is_none_or(|p| p.has(feature))
    }

    /// Where the text ends, from where the bytes start.
    pub fn end(&self) -> usize {
        self.store
            .map_or(self.bytes.len(), |(store, base)| store.len_bytes() - base)
    }

    /// The byte at `index`, in the window or past it.
    pub fn at(&self, index: usize) -> Option<u8> {
        match (self.bytes.get(index), self.store) {
            (Some(byte), _) => Some(*byte),
            (None, Some((store, base))) => store.byte_at(base + index),
            (None, None) => None,
        }
    }

    /// The bytes from `from` to `to`, of the window and on past it: what
    /// reads bytes one after another past the window reads them so, at
    /// the cost of a byte in the window each, where [`at`][Self::at] seeks
    /// the text for each.
    pub fn bytes_on(&self, from: usize, to: usize) -> impl Iterator<Item = u8> + '_ {
        let size = self.bytes.len();
        let near = &self.bytes[from.min(size)..to.min(size).max(from.min(size))];
        let past = self
            .store
            .filter(|_| to > size)
            .map(|(store, base)| store.bytes_on(base + from.max(size), base + to));
        near.iter().copied().chain(past.into_iter().flatten())
    }

    /// Where the line that holds the byte at `index` ends, before its
    /// line ending: in the window when the line ends there.
    pub fn line_end(&self, index: usize) -> usize {
        let found = self.bytes[index.min(self.bytes.len())..]
            .iter()
            .position(|byte| matches!(byte, b'\n' | b'\r'));
        match (found, self.store) {
            (Some(more), _) => index + more,
            (None, Some((store, base))) => store.line_end_from(base + index) - base,
            (None, None) => self.bytes.len(),
        }
    }

    /// The bytes from `from` to `to`, of the window or read past it.
    pub fn far(&self, from: usize, to: usize) -> Cow<'_, [u8]> {
        match self.store {
            Some((store, base)) if to > self.bytes.len() => {
                let mut out = Vec::new();
                store.read_into(crate::ast::Bounds::new(base + from, base + to), &mut out);
                Cow::Owned(out)
            }
            _ => Cow::Borrowed(&self.bytes[from.min(to)..to.min(self.bytes.len())]),
        }
    }

    /// What the bytes from `from` to `to`, which no line ends in, are to
    /// a table: summed up from the text when the window does not hold
    /// them, so that a long line is not read for it.
    pub fn row(&self, from: usize, to: usize) -> RowScan {
        match self.store {
            Some((store, base)) if to > self.bytes.len() => {
                store.row(crate::ast::Bounds::new(base + from, base + to))
            }
            _ => RowScan::of(&self.bytes[from.min(to)..to.min(self.bytes.len())]),
        }
    }

    /// What the bytes from `from` to `to`, which no line ends in, are to
    /// the lines that the text tells of, summed up as [`row`][Self::row]
    /// is.
    pub fn scan(&self, from: usize, to: usize) -> LineScan {
        match self.store {
            Some((store, base)) if to > self.bytes.len() => {
                store.scan(crate::ast::Bounds::new(base + from, base + to))
            }
            _ => LineScan::of(&self.bytes[from.min(to)..to.min(self.bytes.len())]),
        }
    }

    /// Where the first line at or after `from`, where a line starts, is
    /// `line`: the text tells so past each line that is none, and where
    /// the bytes are all of the text each line is read.
    pub fn line_from(&self, from: usize, line: Line) -> Option<usize> {
        if let Some((store, base)) = self.store {
            return store.line_from(base + from, line).map(|at| at - base);
        }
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
        match self.store {
            Some((store, base)) => store.line_start_from(base + index).saturating_sub(base),
            None => self.bytes[..index.min(self.bytes.len())]
                .iter()
                .rposition(|byte| matches!(byte, b'\n' | b'\r'))
                .map_or(0, |at| at + 1),
        }
    }

    /// Where the line starts after the one that ends at `end`, before its
    /// line ending.
    pub fn line_after(&self, end: usize) -> usize {
        end + 1 + usize::from(self.at(end) == Some(b'\r') && self.at(end + 1) == Some(b'\n'))
    }

    /// Where the spaces and tabs from `point` end, before `end`, and how
    /// much columns they take.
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

    pub fn has_rule(&self, id: RuleId) -> bool {
        self.profile.is_none_or(|p| p.has_rule(id))
    }

    pub fn check_link(&self, normalized: &str) -> bool {
        if let Some(lookup) = self.lookup {
            lookup.has_link(normalized)
        } else {
            self.definitions.links.iter().any(|s| s == normalized)
        }
    }

    pub fn check_note(&self, normalized: &str) -> bool {
        if let Some(lookup) = self.lookup {
            lookup.has_note(normalized)
        } else {
            self.definitions.notes.iter().any(|s| s == normalized)
        }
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
        profile: None,
        lookup: None,
        store: None,
        known: &[],
        prior: None,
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
