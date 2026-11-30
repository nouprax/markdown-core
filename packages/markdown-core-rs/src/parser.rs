//! Turn bytes of markdown into events.
//!
//! A parse runs in two phases. The block phase tokenizes the document's
//! containers and flow, its content (paragraphs and the link definitions in
//! them) and settles heading tails; it needs nothing from elsewhere in the
//! document. The inline phase tokenizes text and strings; it asks whether
//! labels are defined, anywhere in the document.
//!
//! The block phase can run as *segments* ([`block`]): a tokenizer that
//! starts at a line start and stops at the first clean boundary after it
//! (`construct::document`), where its state equals that of a fresh
//! tokenizer. Every byte a segment's steps examine, the end of the input
//! included, is recorded ([`ParseState::reach`]), so the segment's result
//! is known to depend on those bytes alone.

use crate::construct::{document, heading};
use crate::event::{Event, Point};
use crate::profile::Profile;
use crate::session::index::Multi;
use crate::state::{Name as StateName, State};
use crate::subtokenize::subtokenize;
use crate::tokenizer::{Definitions, Tokenizer};
use core::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::sync::Arc;

/// The labels of one document, as sets.
#[derive(Default)]
pub struct LabelSet {
    pub links: HashSet<String>,
    pub notes: HashSet<String>,
}

/// Which labels are defined: what the inline phase asks the document.
#[derive(Clone, Copy)]
pub enum Known<'a> {
    /// None: the block phase, which asks nothing.
    Absent,
    /// The labels of one document, as sets.
    Sets(&'a LabelSet),
    /// The labels of a session's index: links, notes.
    Index(&'a Multi<Arc<str>>, &'a Multi<Arc<str>>),
}

impl Known<'_> {
    /// Whether the normalized link label `id` has a definition.
    pub fn link(self, id: &str) -> bool {
        match self {
            Known::Absent => false,
            Known::Sets(sets) => sets.links.contains(id),
            Known::Index(links, _) => links.has(&Arc::from(id)),
        }
    }

    /// Whether the normalized footnote label `id` has a definition.
    pub fn note(self, id: &str) -> bool {
        match self {
            Known::Absent => false,
            Known::Sets(sets) => sets.notes.contains(id),
            Known::Index(_, notes) => notes.has(&Arc::from(id)),
        }
    }
}

/// The kind of a label.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LabelKind {
    Link,
    Note,
}

/// One question the inline phase asked, with its answer.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Asked {
    pub kind: LabelKind,
    pub id: String,
    pub answer: bool,
}

/// Info needed, in all content types, when parsing markdown.
pub struct ParseState<'a> {
    /// The bytes of the window being parsed.
    pub bytes: &'a [u8],
    /// Which labels are defined.
    definitions: Known<'a>,
    /// Whether the document tokenizer stops at the first clean boundary.
    pub cuts: bool,
    /// The grammar features on.
    pub profile: Profile,
    /// One past the furthest byte examined; the end of the input counts as
    /// the byte at `bytes.len()`.
    reach: Cell<usize>,
    /// Whether examined bytes are not recorded: while a segment is closed
    /// at a boundary as if the input ended there.
    quiet: Cell<bool>,
    /// The questions asked, in order.
    asked: RefCell<Vec<Asked>>,
}

impl core::fmt::Debug for ParseState<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "ParseState {{ len: {}, reach: {} }}",
            self.bytes.len(),
            self.reach.get()
        )
    }
}

impl<'a> ParseState<'a> {
    pub fn new(
        bytes: &'a [u8],
        definitions: Known<'a>,
        cuts: bool,
        profile: Profile,
    ) -> ParseState<'a> {
        ParseState {
            bytes,
            definitions,
            cuts,
            profile,
            reach: Cell::new(0),
            quiet: Cell::new(false),
            asked: RefCell::new(vec![]),
        }
    }

    /// Record that the byte at `index` (or the end, at `bytes.len()`) was
    /// examined.
    #[inline]
    pub fn read(&self, index: usize) {
        if !self.quiet.get() && index >= self.reach.get() {
            self.reach.set(index + 1);
        }
    }

    /// One past the furthest examined byte.
    pub fn reach(&self) -> usize {
        self.reach.get()
    }

    /// Stop or resume recording examined bytes.
    pub fn quiet(&self, quiet: bool) {
        self.quiet.set(quiet);
    }

    /// Whether the link label `id` is defined; the question is recorded.
    pub fn link_defined(&self, id: &str) -> bool {
        let answer = self.definitions.link(id);
        self.asked.borrow_mut().push(Asked {
            kind: LabelKind::Link,
            id: id.to_string(),
            answer,
        });
        answer
    }

    /// Whether the footnote label `id` is defined; the question is
    /// recorded.
    pub fn note_defined(&self, id: &str) -> bool {
        let answer = self.definitions.note(id);
        self.asked.borrow_mut().push(Asked {
            kind: LabelKind::Note,
            id: id.to_string(),
            answer,
        });
        answer
    }

    /// The questions asked since the last call.
    pub fn take_asked(&self) -> Vec<Asked> {
        core::mem::take(&mut *self.asked.borrow_mut())
    }
}

/// The block phase of a segment: what [`block`] returns.
#[derive(Debug)]
pub struct Blocks {
    /// The events, with content tokenized and heading tails settled; text
    /// and strings are linked chunks still.
    pub events: Vec<Event>,
    /// Where the segment ends: at its clean boundary, or the end of the
    /// bytes.
    pub end: usize,
    /// Whether it ends at a clean boundary.
    pub cut: bool,
    /// One past the furthest byte examined.
    pub reach: usize,
    /// The labels it defines.
    pub definitions: Definitions,
}

/// Run the block phase from the line start `start` of `bytes`: to the first
/// clean boundary when `cuts`, or else to the end.
///
/// `start` is the start of the document, or a clean boundary; one byte
/// before it is the line ending before it.
pub fn block(bytes: &[u8], start: usize, cuts: bool, profile: Profile) -> Blocks {
    let parse_state = ParseState::new(bytes, Known::Absent, cuts, profile);
    let point = Point {
        line: 1,
        column: 1,
        index: start,
        vs: 0,
    };
    let mut tokenizer = Tokenizer::new(point, &parse_state);
    let state = tokenizer.push(
        (start, 0),
        (bytes.len(), 0),
        State::Next(StateName::Document(document::Step::Start)),
    );
    let result = tokenizer.flush(state, true);
    let end = tokenizer.document.cut.unwrap_or(bytes.len());
    let cut = tokenizer.document.cut.is_some();
    let mut events = tokenizer.events;
    let mut definitions = result.definitions;
    heading::settle(&mut events, &parse_state);
    drop(tokenizer.document.child.take());
    let reach = parse_state.reach();
    let mut definitions_all = Definitions::default();
    definitions_all.append(&mut definitions);
    Blocks {
        events,
        end,
        cut,
        reach,
        definitions: definitions_all,
    }
}

/// Run the inline phase on the events of a block phase: tokenize every text
/// and string they link, asking `definitions`. Returns the questions asked.
pub fn inline(
    events: &mut Vec<Event>,
    bytes: &[u8],
    definitions: Known<'_>,
    profile: Profile,
) -> Vec<Asked> {
    inline_read(events, bytes, definitions, profile).0
}

/// [`inline`], also returning one past the furthest byte examined (the end
/// of the input counts as the byte at `bytes.len()`).
pub fn inline_read(
    events: &mut Vec<Event>,
    bytes: &[u8],
    definitions: Known<'_>,
    profile: Profile,
) -> (Vec<Asked>, usize) {
    let parse_state = ParseState::new(bytes, definitions, false, profile);
    loop {
        let result = subtokenize(events, &parse_state, None);
        if result.done {
            return (parse_state.take_asked(), parse_state.reach());
        }
    }
}

/// Turn a string of markdown into events, in one tokenizer that never
/// stops at a boundary: the continuous parse of revision `120ddeb`, kept as
/// the oracle the segmented parse is checked against.
pub fn parse(value: &str) -> (Vec<Event>, &[u8]) {
    let bytes = value.as_bytes();
    let blocks = block(bytes, 0, false, Profile::dialect());
    let mut events = blocks.events;
    let mut set = LabelSet::default();
    set.links.extend(blocks.definitions.links);
    set.notes.extend(blocks.definitions.notes);
    inline(&mut events, bytes, Known::Sets(&set), Profile::dialect());
    (events, bytes)
}
