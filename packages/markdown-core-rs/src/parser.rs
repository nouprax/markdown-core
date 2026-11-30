//! Turn bytes of markdown into events.

use crate::construct::{document, heading};
use crate::event::{Event, Point};
use crate::session::index::{DefLookup, RelationIndex};
use crate::session::profile::{DialectProfile, Feature, RuleId};
use crate::state::{Name as StateName, State};
use crate::subtokenize::subtokenize;
use crate::tokenizer::{Definitions, Tokenizer};
use std::cell::Cell;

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
    /// Furthest lookahead byte offset inspected across multi-line probes.
    pub max_seen: Cell<usize>,
    /// Count of definition lookup probes executed.
    pub lookup_calls: Cell<usize>,
}

impl ParseState<'_> {
    pub fn has_feature(&self, feature: Feature) -> bool {
        self.profile.is_none_or(|p| p.has(feature))
    }

    pub fn has_rule(&self, id: RuleId) -> bool {
        self.profile.is_none_or(|p| p.has_rule(id))
    }

    pub fn note_seen(&self, end_offset: usize) {
        if end_offset > self.max_seen.get() {
            self.max_seen.set(end_offset);
        }
    }

    pub fn check_link(&self, normalized: &str) -> bool {
        self.lookup_calls.set(self.lookup_calls.get() + 1);
        if let Some(lookup) = self.lookup {
            lookup.has_link(normalized)
        } else {
            self.definitions.links.iter().any(|s| s == normalized)
        }
    }

    pub fn check_note(&self, normalized: &str) -> bool {
        self.lookup_calls.set(self.lookup_calls.get() + 1);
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
        max_seen: Cell::new(0),
        lookup_calls: Cell::new(0),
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
