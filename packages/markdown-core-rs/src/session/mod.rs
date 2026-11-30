//! Editing sessions: a document that takes edits and answers each with a new
//! immutable snapshot, equal to a fresh parse of the new text, and a change
//! set (`docs/architecture/incremental-parsing.md`).
//!
//! A snapshot is its text (a rope), its segments (a persistent tree, each
//! segment's parse shared by every revision it survives into) and the
//! definition dependency index (label → defining and asking segments, by
//! order key). A batch of edits runs as one transaction:
//!
//! 1. validate and map the edits;
//! 2. replay the block phase of the segments whose read bytes changed, from
//!    the first of them to the first old boundary that is reached again
//!    with an untouched segment after it, and splice;
//! 3. diff the definitions the replaced and the new segments hold;
//! 4. inline the new segments, each host from the memo of the replaced
//!    ones when its key and answers hold;
//! 5. re-inline the retained segments that asked a label whose membership
//!    flipped (remote owners), and report the owners whose winning
//!    definition changed;
//! 6. compile the new bodies and commit.

pub mod index;
pub mod inline;
pub mod phase;
pub mod text;
pub mod tree;

pub use crate::profile::{Feature, Profile};

/// Faults a test can inject into the transactions of its own thread, to
/// show that the equivalence checks catch each kind of mistake (gate G).
/// Production code never sets one.
#[doc(hidden)]
pub mod fault {
    use core::cell::Cell;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Fault {
        None,
        /// A segment counts as touched only by edits inside its own bytes,
        /// as if it read nothing past its end.
        ShortReach,
        /// A memoized host is taken without checking its recorded answers.
        StaleAnswers,
        /// Remote owners of a flipped label are not inlined again.
        NoRemoteOwners,
        /// An old body is reused when its block events match, whatever its
        /// bytes.
        ReuseOnEvents,
    }

    std::thread_local! {
        static FAULT: Cell<Fault> = const { Cell::new(Fault::None) };
    }

    pub fn set(fault: Fault) {
        FAULT.with(|cell| cell.set(fault));
    }

    pub fn get() -> Fault {
        FAULT.with(Cell::get)
    }
}

use fault::Fault;

use crate::ast::{Bounds, Destination, Kind as NodeKind, Node};
use crate::event::Event;
use crate::parser::{Known, LabelKind};
use crate::util::classes::normalize_label;
use core::ops::Range;
use index::{Key, Multi};
use inline::{Host, Memo};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use text::Text;
use tree::{Item, Measure, Tree};

/// One version of a session's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Revision(pub u64);

/// A replacement of the bytes `range` of the base revision with `text`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub text: String,
}

impl Edit {
    pub fn new(range: Range<usize>, text: impl Into<String>) -> Edit {
        Edit {
            range,
            text: text.into(),
        }
    }
}

/// Why a batch of edits was refused. Nothing changes when a batch fails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditError {
    StaleRevision {
        base: Revision,
        current: Revision,
    },
    OutOfBounds {
        edit: usize,
        range: Range<usize>,
        len: usize,
    },
    InsideChar {
        edit: usize,
        offset: usize,
    },
    Overlap {
        first: usize,
        second: usize,
    },
    Unimplemented,
}

impl EditError {
    pub fn code(&self) -> &'static str {
        match self {
            EditError::StaleRevision { .. } => "StaleRevision",
            EditError::OutOfBounds { .. } => "OutOfBounds",
            EditError::InsideChar { .. } => "NotCharBoundary",
            EditError::Overlap { .. } => "Overlap",
            EditError::Unimplemented => "Unimplemented",
        }
    }
}

/// A link definition a segment holds.
#[derive(Clone, Debug, PartialEq)]
struct Def {
    label: String,
    dest: String,
    title: Option<String>,
    /// Relative to the segment start.
    span: Range<usize>,
}

/// The parse of one segment: everything relative to its start, events in
/// window coordinates (the window starts `prefix` bytes before it).
#[derive(Debug)]
struct Body {
    prefix: usize,
    len: usize,
    lines: usize,
    /// The events of the block phase.
    block: Vec<Event>,
    /// The events after the inline phase.
    events: Vec<Event>,
    hosts: Vec<Host>,
    links: Vec<String>,
    notes: Vec<String>,
    /// The labels its hosts asked, once each.
    asked: Vec<(LabelKind, Arc<str>)>,
    defs: Vec<Def>,
    nodes: Vec<Node>,
    metadata: Option<Node>,
}

impl Body {
    fn holds(&self, definitions: Known<'_>) -> bool {
        self.hosts.iter().all(|host| host.holds(definitions))
    }
}

#[derive(Clone, Debug)]
struct Piece {
    key: Key,
    /// One past the furthest byte it read, from its start: its own, as a
    /// body is shared by segments whose look-ahead read different bytes.
    reach: usize,
    body: Arc<Body>,
}

#[derive(Clone, Debug, Default)]
struct PieceMeasure {
    bytes: usize,
    count: usize,
    /// The furthest any segment read, as one past a byte offset.
    reach_end: usize,
    last: Option<Key>,
}

impl Measure for PieceMeasure {
    fn combine(&self, right: &PieceMeasure) -> PieceMeasure {
        PieceMeasure {
            bytes: self.bytes + right.bytes,
            count: self.count + right.count,
            reach_end: if right.count == 0 {
                self.reach_end
            } else {
                self.reach_end.max(self.bytes + right.reach_end)
            },
            last: right.last.clone().or_else(|| self.last.clone()),
        }
    }
}

impl Item for Piece {
    type Measure = PieceMeasure;
    fn measure(&self) -> PieceMeasure {
        PieceMeasure {
            bytes: self.body.len,
            count: 1,
            reach_end: self.reach,
            last: Some(self.key.clone()),
        }
    }
}

type Label = Arc<str>;

#[derive(Debug)]
struct State {
    revision: Revision,
    profile: Profile,
    text: Text,
    pieces: Tree<Piece>,
    links: Multi<Label>,
    notes: Multi<Label>,
    asks: Multi<(LabelKind, Label)>,
    document: OnceLock<Node>,
}

impl State {
    fn labels(&self) -> Known<'_> {
        Known::Index(&self.links, &self.notes)
    }

    /// The segment holding `offset` (the last one at the end): its index,
    /// start and itself.
    fn piece_at(&self, offset: usize) -> Option<(usize, usize, &Piece)> {
        self.pieces
            .seek(|sum| sum.bytes > offset)
            .map(|(index, piece, before)| (index, before.bytes, piece))
            .or_else(|| {
                let last = self.pieces.len().checked_sub(1)?;
                let (piece, before) = self.pieces.get(last)?;
                Some((last, before.bytes, piece))
            })
    }

    /// The segment with `key`: its index, start and itself.
    fn piece_of(&self, key: &Key) -> Option<(usize, usize, &Piece)> {
        let (index, piece, before) = self
            .pieces
            .seek(|sum| sum.last.as_ref().is_some_and(|last| last >= key))?;
        (piece.key == *key).then_some((index, before.bytes, piece))
    }

    /// The definition that wins for the normalized link label `label`.
    fn winner(&self, label: &str) -> Option<(usize, &Def)> {
        let set = self.links.get(&Label::from(label))?;
        let (key, ()) = set.first()?;
        let (_, start, piece) = self.piece_of(key)?;
        let def = piece.body.defs.iter().find(|def| def.label == label)?;
        Some((start, def))
    }
}

/// An open document.
#[derive(Debug)]
pub struct Session {
    current: Snapshot,
}

/// One immutable revision of a session.
#[derive(Clone, Debug)]
pub struct Snapshot {
    state: Arc<State>,
}

/// A top-level block of a snapshot.
#[derive(Clone, Debug)]
pub struct Block {
    body: Arc<Body>,
    index: usize,
    start: usize,
}

impl Block {
    pub fn kind(&self) -> &'static str {
        crate::dump::name(&self.body.nodes[self.index].kind)
    }
    pub fn span(&self) -> Range<usize> {
        let span = self.body.nodes[self.index].span;
        self.start + span.start..self.start + span.end
    }
    /// Whether `other` holds this very subtree, shared, not a copy.
    pub fn shares(&self, other: &Block) -> bool {
        Arc::ptr_eq(&self.body, &other.body) && self.index == other.index
    }
}

/// Where a reference label leads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolution {
    pub dest: String,
    pub span: Range<usize>,
}

/// A text edit, in old and new coordinates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextDelta {
    pub old: Range<usize>,
    pub new: Range<usize>,
}

/// Syntax replaced: the old range's blocks are gone, the new range's are new.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockDelta {
    pub old: Range<usize>,
    pub new: Range<usize>,
}

/// A retained owner whose meaning changed because of a definition elsewhere.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemanticDelta {
    pub old: Range<usize>,
    pub new: Range<usize>,
    pub labels: Vec<String>,
}

/// What an accepted batch changed.
#[derive(Clone, Debug, Default)]
pub struct Delta {
    pub text: Vec<TextDelta>,
    pub blocks: Vec<BlockDelta>,
    pub semantic: Vec<SemanticDelta>,
}

impl Delta {
    pub fn is_empty(&self) -> bool {
        self.text.is_empty() && self.blocks.is_empty() && self.semantic.is_empty()
    }
}

/// Work counters of one transaction.
#[derive(Clone, Debug, Default)]
pub struct Work {
    pub full_parses: usize,
    /// Why a full parse ran, one reason each.
    pub fallbacks: Vec<String>,
    pub block_lines: usize,
    pub inline_hosts: usize,
    /// The inline regions parsed, in new coordinates.
    pub reinlined: Vec<Range<usize>>,
}

impl Work {
    pub fn is_zero(&self) -> bool {
        self.full_parses == 0
            && self.fallbacks.is_empty()
            && self.block_lines == 0
            && self.inline_hosts == 0
    }
}

/// The result of an accepted batch.
#[derive(Debug)]
pub struct Applied {
    pub snapshot: Snapshot,
    pub delta: Delta,
    pub work: Work,
}

/// The first window a segment is parsed in, in bytes past its start; it
/// doubles while the segment reads to its end.
const WINDOW: usize = 1024;

/// The bytes from `from` to the end of the line at or after `to`, and
/// whether they reach the end of the text.
fn window(text: &Text, from: usize, to: usize) -> (Vec<u8>, bool) {
    let len = text.len();
    let mut end = to.min(len);
    let mut bytes = text.bytes(from, end);
    while end < len {
        let next = (end + 256).min(len);
        let more = text.bytes(end, next);
        if let Some(at) = more.iter().position(|byte| matches!(byte, b'\n' | b'\r')) {
            let mut stop = at + 1;
            if more[at] == b'\r' && more.get(at + 1) == Some(&b'\n') {
                stop += 1;
            } else if more[at] == b'\r' && at + 1 == more.len() && next < len {
                // A CR at the end of the piece: take its LF too.
                if text.byte(next) == Some(b'\n') {
                    bytes.extend_from_slice(&more[..stop]);
                    bytes.push(b'\n');
                    end = next + 1;
                    return (bytes, end == len);
                }
            }
            bytes.extend_from_slice(&more[..stop]);
            end += stop;
            return (bytes, end == len);
        }
        bytes.extend_from_slice(&more);
        end = next;
    }
    (bytes, true)
}

/// A segment's block phase, and the window it ran in.
struct Parsed {
    part: phase::BlockPart,
    window: Vec<u8>,
}

/// Run the block phase of the segment at `start` of `text`, in windows
/// that grow until it is known. Counts the lines parsed.
fn parse_at(text: &Text, start: usize, profile: Profile, lines: &mut usize) -> Parsed {
    let prefix = usize::from(start > 0);
    let mut want = WINDOW;
    loop {
        let (window, at_end) = window(text, start - prefix, start + want);
        let part = phase::parse_block(&window, prefix, profile);
        *lines += part.lines;
        if at_end || !phase::needs_more(&part, window.len()) {
            return Parsed { part, window };
        }
        want *= 2;
    }
}

/// The link definitions among `nodes`, outside inline content.
fn definitions(nodes: &[Node]) -> Vec<Def> {
    let mut out = vec![];
    let mut stack: Vec<&Node> = nodes.iter().rev().collect();
    while let Some(node) = stack.pop() {
        match &node.kind {
            NodeKind::Reference { label, dest, title } => out.push(Def {
                label: normalize_label(label),
                dest: match dest {
                    Destination::Url(url) => url.clone(),
                    Destination::Cross { path, anchor } => match anchor {
                        Some(anchor) => format!("{path}#{anchor}"),
                        None => path.clone(),
                    },
                    Destination::Reference(label) => label.clone(),
                },
                title: title.clone(),
                span: node.span.start..node.span.end,
            }),
            NodeKind::Paragraph { .. } | NodeKind::Heading { .. } => {}
            _ => stack.extend(node.owned().into_iter().rev()),
        }
    }
    out
}

fn unique(list: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    list.iter()
        .filter(|label| seen.insert(label.as_str()))
        .cloned()
        .collect()
}

/// Build a segment's body from its block phase: inline (each host from
/// `memo` when it holds) and compile. Returns the window ranges parsed.
fn build(
    part: phase::BlockPart,
    window: &[u8],
    labels: Known<'_>,
    profile: Profile,
    memo: &Memo<'_>,
) -> (Body, Vec<(usize, usize)>) {
    let inlined = inline::run(&part.events, window, labels, profile, memo);
    let (nodes, metadata) = phase::compile(&inlined.events, window, part.prefix);
    let mut asked = vec![];
    let mut seen = HashSet::new();
    for host in &inlined.hosts {
        for question in host.asked.iter() {
            if seen.insert((question.kind, question.id.as_str())) {
                asked.push((question.kind, Label::from(question.id.as_str())));
            }
        }
    }
    let body = Body {
        prefix: part.prefix,
        len: part.len,
        lines: part.lines,
        block: part.events,
        events: inlined.events,
        hosts: inlined.hosts,
        links: unique(&part.links),
        notes: unique(&part.notes),
        asked,
        defs: definitions(&nodes),
        nodes,
        metadata,
    };
    (body, inlined.parsed)
}

/// Inline a retained body again with new answers; its own hosts are the
/// memo.
fn reinline(
    body: &Body,
    reach: usize,
    window: &[u8],
    labels: Known<'_>,
    profile: Profile,
) -> (Body, Vec<(usize, usize)>) {
    let mut memo: Memo<'_> = HashMap::new();
    for host in &body.hosts {
        memo.entry(&host.key).or_default().push(host);
    }
    let part = phase::BlockPart {
        len: body.len,
        prefix: body.prefix,
        reach,
        cut: true,
        events: body.block.clone(),
        links: body.links.clone(),
        notes: body.notes.clone(),
        lines: body.lines,
    };
    build(part, window, labels, profile, &memo)
}

/// Add (or remove) the labels a body defines and asks to the index.
fn index_body(
    links: &mut Multi<Label>,
    notes: &mut Multi<Label>,
    asks: &mut Multi<(LabelKind, Label)>,
    body: &Body,
    key: &Key,
    add: bool,
    touched: &mut HashSet<(LabelKind, Label)>,
) {
    for label in &body.links {
        let label = Label::from(label.as_str());
        touched.insert((LabelKind::Link, label.clone()));
        *links = if add {
            links.add(label, key.clone())
        } else {
            links.remove(&label, key)
        };
    }
    for label in &body.notes {
        let label = Label::from(label.as_str());
        touched.insert((LabelKind::Note, label.clone()));
        *notes = if add {
            notes.add(label, key.clone())
        } else {
            notes.remove(&label, key)
        };
    }
    index_asks(asks, body, key, add);
}

fn index_asks(asks: &mut Multi<(LabelKind, Label)>, body: &Body, key: &Key, add: bool) {
    for question in &body.asked {
        *asks = if add {
            asks.add(question.clone(), key.clone())
        } else {
            asks.remove(question, key)
        };
    }
}

/// Parse all of `source` into a state.
fn open_state(source: &str, profile: Profile, revision: Revision) -> State {
    let bytes = source.as_bytes();
    let mut parts = vec![];
    let mut start = 0;
    while start < bytes.len() {
        let prefix = usize::from(start > 0);
        let part = phase::parse_block(&bytes[start - prefix..], prefix, profile);
        let len = part.len;
        debug_assert!(len > 0, "expected a segment to hold bytes");
        parts.push((start, part));
        start += len;
    }
    let order = Key::spread(None, None, parts.len());
    let (mut links, mut notes) = (Multi::default(), Multi::default());
    let mut touched = HashSet::new();
    for ((_, part), key) in parts.iter().zip(&order) {
        for label in unique(&part.links) {
            touched.insert((LabelKind::Link, Label::from(label.as_str())));
            links = links.add(Label::from(label.as_str()), key.clone());
        }
        for label in unique(&part.notes) {
            notes = notes.add(Label::from(label.as_str()), key.clone());
        }
    }
    let mut asks = Multi::default();
    let memo = HashMap::new();
    let mut pieces = Vec::with_capacity(parts.len());
    for ((start, part), key) in parts.into_iter().zip(order) {
        let window = &bytes[start - part.prefix..];
        let labels = Known::Index(&links, &notes);
        let reach = part.reach;
        let (body, _) = build(part, window, labels, profile, &memo);
        index_asks(&mut asks, &body, &key, true);
        pieces.push(Piece {
            key,
            reach,
            body: Arc::new(body),
        });
    }
    State {
        revision,
        profile,
        text: Text::new(source),
        pieces: Tree::from_vec(pieces),
        links,
        notes,
        asks,
        document: OnceLock::new(),
    }
}

/// Parse `source` once: the segments of a session's open, with nothing
/// kept for later edits (no index, no shared bodies), their nodes moved
/// into the document.
pub fn parse(source: &str, profile: &Profile) -> Node {
    let bytes = source.as_bytes();
    let mut parts = vec![];
    let mut start = 0;
    let mut labels = crate::parser::LabelSet::default();
    while start < bytes.len() {
        let prefix = usize::from(start > 0);
        let part = phase::parse_block(&bytes[start - prefix..], prefix, *profile);
        labels.links.extend(part.links.iter().cloned());
        labels.notes.extend(part.notes.iter().cloned());
        let len = part.len;
        parts.push((start, part));
        start += len;
    }
    let mut content = vec![];
    let mut metadata = None;
    for (start, part) in parts {
        let window = &bytes[start - part.prefix..];
        let mut events = part.events;
        crate::parser::inline(&mut events, window, Known::Sets(&labels), *profile);
        let (nodes, meta) = phase::compile(&events, window, part.prefix);
        for mut node in nodes {
            crate::to_ast::shift(&mut node, start, true);
            content.push(node);
        }
        if let Some(mut node) = meta {
            crate::to_ast::shift(&mut node, start, true);
            metadata = Some(Box::new(node));
        }
    }
    Node::new(
        NodeKind::Document { metadata, content },
        Bounds::new(0, crate::to_ast::line_start_before_end(bytes)),
    )
}

/// One edit, sorted, in old coordinates, and where it lands.
#[derive(Clone, Copy, Debug)]
struct Mapped {
    from: usize,
    to: usize,
    new_start: usize,
    new_end: usize,
}

/// The old offset of `at`, an offset of the new text outside every edit.
fn mapped_back(mapped: &[Mapped], at: usize) -> usize {
    let mut old = at;
    for edit in mapped.iter().take_while(|edit| edit.new_end <= at) {
        old = old + (edit.to - edit.from) - (edit.new_end - edit.new_start);
    }
    old
}

/// A run of old segments replaced by new ones.
struct Replacement {
    /// Old segment indices.
    from: usize,
    to: usize,
    /// Old start of the first replaced segment, new start of the first new.
    old_start: usize,
    new_start: usize,
    parsed: Vec<Parsed>,
    /// An old body each new segment takes, when it is the same parse.
    reused: Vec<Option<Arc<Body>>>,
}

impl Session {
    pub fn open(text: &str, profile: &Profile) -> Session {
        Session {
            current: Snapshot {
                state: Arc::new(open_state(text, *profile, Revision(0))),
            },
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.current.clone()
    }

    /// Apply `edits`, ranges of revision `base`, as one transaction.
    ///
    /// # Errors
    ///
    /// The batch is refused, and nothing changes, when `base` is not the
    /// current revision, an edit is out of bounds or splits a character, or
    /// two edits overlap (two at one point included).
    pub fn edit(&mut self, base: Revision, edits: &[Edit]) -> Result<Applied, EditError> {
        let old = self.current.state.clone();
        if base != old.revision {
            return Err(EditError::StaleRevision {
                base,
                current: old.revision,
            });
        }
        let len = old.text.len();
        for (number, edit) in edits.iter().enumerate() {
            if edit.range.start > edit.range.end || edit.range.end > len {
                return Err(EditError::OutOfBounds {
                    edit: number,
                    range: edit.range.clone(),
                    len,
                });
            }
            for offset in [edit.range.start, edit.range.end] {
                if !old.text.on_char(offset) {
                    return Err(EditError::InsideChar {
                        edit: number,
                        offset,
                    });
                }
            }
        }
        let mut order: Vec<usize> = (0..edits.len()).collect();
        order.sort_by_key(|&number| (edits[number].range.start, edits[number].range.end));
        for pair in order.windows(2) {
            let (a, b) = (&edits[pair[0]].range, &edits[pair[1]].range);
            if b.start < a.end || (b.start == a.end && (a.is_empty() || b.is_empty())) {
                return Err(EditError::Overlap {
                    first: pair[0].min(pair[1]),
                    second: pair[0].max(pair[1]),
                });
            }
        }
        // Replacements that change nothing are dropped.
        let order: Vec<usize> = order
            .into_iter()
            .filter(|&number| {
                let edit = &edits[number];
                edit.range.len() != edit.text.len()
                    || old.text.slice(edit.range.start, edit.range.end) != edit.text
            })
            .collect();
        if order.is_empty() {
            return Ok(Applied {
                snapshot: self.current.clone(),
                delta: Delta::default(),
                work: Work::default(),
            });
        }
        let applied = transact(&old, edits, &order);
        self.current = applied.snapshot.clone();
        Ok(applied)
    }

    /// Parse the text again with `profile`: a counted full parse.
    pub fn reprofile(&mut self, profile: &Profile) -> Applied {
        let old = self.current.state.clone();
        let source = old.text.string();
        let state = open_state(&source, *profile, Revision(old.revision.0 + 1));
        let mut work = Work {
            full_parses: 1,
            fallbacks: vec!["ProfileChanged".to_string()],
            ..Work::default()
        };
        for piece in state.pieces.iter() {
            work.block_lines += piece.body.lines;
            work.inline_hosts += piece.body.hosts.len();
        }
        self.current = Snapshot {
            state: Arc::new(state),
        };
        Applied {
            snapshot: self.current.clone(),
            delta: Delta {
                text: vec![],
                blocks: vec![BlockDelta {
                    old: 0..len_of(&old),
                    new: 0..source.len(),
                }],
                semantic: vec![],
            },
            work,
        }
    }
}

fn len_of(state: &State) -> usize {
    state.text.len()
}

/// An offset as a signed number.
fn wide(offset: usize) -> isize {
    isize::try_from(offset).expect("an offset fits in isize")
}

/// `offset` moved by `by`.
pub(crate) fn shifted(offset: usize, delta: isize) -> usize {
    let size = usize::try_from(delta.abs()).expect("a size fits in usize");
    if delta < 0 {
        offset - size
    } else {
        offset + size
    }
}

/// Whether the old segment at `start` reads bytes an edit changes: its
/// read range is the line ending before it to its reach.
fn touched(edits: &[Mapped], start: usize, reach: usize) -> bool {
    let reach = if fault::get() == Fault::ShortReach {
        0
    } else {
        reach
    };
    let low = wide(start) - 1;
    let top = start + reach;
    let at = edits.partition_point(|edit| wide(edit.to) <= low);
    edits
        .get(at)
        .is_some_and(|edit| edit.from < top && wide(edit.to) > low)
}

/// Run an accepted, sorted batch.
fn transact(old: &State, edits: &[Edit], order: &[usize]) -> Applied {
    let profile = old.profile;
    let mut mapped = Vec::with_capacity(order.len());
    let mut delta: isize = 0;
    let mut deltas = vec![0isize];
    let mut batch = Vec::with_capacity(order.len());
    for &number in order {
        let edit = &edits[number];
        let new_start = shifted(edit.range.start, delta);
        mapped.push(Mapped {
            from: edit.range.start,
            to: edit.range.end,
            new_start,
            new_end: new_start + edit.text.len(),
        });
        batch.push((edit.range.start, edit.range.end, edit.text.as_str()));
        delta += wide(edit.text.len()) - wide(edit.range.len());
        deltas.push(delta);
    }
    let text = old.text.edit(&batch);
    let new_len = text.len();
    let mut work = Work::default();

    // 2. Block replay.
    let count = old.pieces.len();
    let mut replacements: Vec<Replacement> = vec![];
    let mut next = 0;
    let mut floor = 0;
    while next < mapped.len() {
        let from = mapped[next].from;
        let first = old
            .pieces
            .seek(|sum| sum.reach_end > from)
            .map_or(count, |(index, _, _)| index)
            .max(floor);
        let old_start = if first < count {
            old.pieces.get(first).expect("a segment").1.bytes
        } else {
            len_of(old)
        };
        let new_start = shifted(old_start, deltas[next]);
        let mut at = new_start;
        let mut behind = next;
        let mut parsed = vec![];
        let mut reused = vec![];
        let mut to = count;
        while at < new_len {
            // The old position of `at`, when it is outside inserted text.
            let old_p = (behind >= mapped.len() || mapped[behind].new_start >= at)
                .then(|| shifted(at, -deltas[behind]));
            let item = parse_at(&text, at, profile, &mut work.block_lines);
            // The same parse as the old segment at the same place?
            let same = old_p.and_then(|old_p| {
                let (_, start, piece) = old.piece_at(old_p)?;
                let body = &piece.body;
                (start == old_p
                    && body.len == item.part.len
                    && body.prefix == item.part.prefix
                    && body.block == item.part.events
                    && (fault::get() == Fault::ReuseOnEvents
                        || old.text.bytes(old_p - body.prefix, old_p + body.len)[..]
                            == item.window[..body.prefix + body.len]))
                    .then(|| body.clone())
            });
            at += item.part.len;
            parsed.push(item);
            reused.push(same);
            while behind < mapped.len() && mapped[behind].new_end <= at {
                behind += 1;
            }
            if behind < mapped.len() && mapped[behind].new_start < at {
                continue;
            }
            let old_p = shifted(at, -deltas[behind]);
            if let Some((index, start, piece)) = old.piece_at(old_p) {
                if start == old_p
                    && index >= first
                    && old_p < len_of(old)
                    && !touched(&mapped, start, piece.reach)
                {
                    to = index;
                    break;
                }
            }
        }
        replacements.push(Replacement {
            from: first,
            to,
            old_start,
            new_start,
            parsed,
            reused,
        });
        floor = to;
        next = behind;
        if to == count {
            break;
        }
    }

    // 3. Definitions: out with the replaced, in with the new.
    let (mut links, mut notes, mut asks) = (old.links.clone(), old.notes.clone(), old.asks.clone());
    let mut touched_labels = HashSet::new();
    let mut minted: Vec<Vec<Key>> = vec![];
    for replacement in &replacements {
        for (piece, _) in old
            .pieces
            .iter_from(replacement.from)
            .zip(replacement.from..replacement.to)
        {
            index_body(
                &mut links,
                &mut notes,
                &mut asks,
                &piece.body,
                &piece.key,
                false,
                &mut touched_labels,
            );
        }
        let low = replacement
            .from
            .checked_sub(1)
            .map(|index| old.pieces.get(index).expect("a segment").0.key.clone());
        let top = (replacement.to < count).then(|| {
            old.pieces
                .get(replacement.to)
                .expect("a segment")
                .0
                .key
                .clone()
        });
        let list = Key::spread(low.as_ref(), top.as_ref(), replacement.parsed.len());
        for (item, key) in replacement.parsed.iter().zip(&list) {
            for label in unique(&item.part.links) {
                let label = Label::from(label.as_str());
                touched_labels.insert((LabelKind::Link, label.clone()));
                links = links.add(label, key.clone());
            }
            for label in unique(&item.part.notes) {
                let label = Label::from(label.as_str());
                touched_labels.insert((LabelKind::Note, label.clone()));
                notes = notes.add(label, key.clone());
            }
        }
        minted.push(list);
    }

    // 4. Inline the new segments.
    let mut fresh: HashSet<*const Body> = HashSet::new();
    let mut new_pieces: Vec<Vec<Piece>> = vec![];
    {
        let labels = Known::Index(&links, &notes);
        for (replacement, list) in replacements.iter_mut().zip(&minted) {
            let mut memo: Memo<'_> = HashMap::new();
            for piece in old
                .pieces
                .iter_from(replacement.from)
                .take(replacement.to - replacement.from)
            {
                for host in &piece.body.hosts {
                    memo.entry(&host.key).or_default().push(host);
                }
            }
            let mut pieces = vec![];
            let mut start = replacement.new_start;
            for ((item, reused), key) in replacement
                .parsed
                .drain(..)
                .zip(replacement.reused.iter())
                .zip(list)
            {
                let (len, reach) = (item.part.len, item.part.reach);
                let body = if let Some(body) = reused {
                    body.clone()
                } else {
                    let (body, spans) = build(item.part, &item.window, labels, profile, &memo);
                    let base = start - body.prefix;
                    work.inline_hosts += spans.len();
                    work.reinlined
                        .extend(spans.into_iter().map(|(a, b)| base + a..base + b));
                    let body = Arc::new(body);
                    fresh.insert(Arc::as_ptr(&body));
                    body
                };
                pieces.push(Piece {
                    key: key.clone(),
                    reach,
                    body,
                });
                start += len;
            }
            for piece in &pieces {
                index_asks(&mut asks, &piece.body, &piece.key, true);
            }
            new_pieces.push(pieces);
        }
    }

    // Splice, right to left so that old indices hold.
    let mut tree = old.pieces.clone();
    for (replacement, pieces) in replacements.iter().zip(new_pieces.iter()).rev() {
        tree = tree.replace(
            replacement.from,
            replacement.to,
            Tree::from_vec(pieces.clone()),
        );
    }

    // Syntax changes, the reused ends left out.
    let mut blocks = vec![];
    for (replacement, pieces) in replacements.iter().zip(&new_pieces) {
        let olds: Vec<&Piece> = old
            .pieces
            .iter_from(replacement.from)
            .take(replacement.to - replacement.from)
            .collect();
        let mut head = 0;
        while head < olds.len()
            && head < pieces.len()
            && Arc::ptr_eq(&olds[head].body, &pieces[head].body)
        {
            head += 1;
        }
        let mut tail = 0;
        while tail < olds.len() - head
            && tail < pieces.len() - head
            && Arc::ptr_eq(
                &olds[olds.len() - 1 - tail].body,
                &pieces[pieces.len() - 1 - tail].body,
            )
        {
            tail += 1;
        }
        let lens = |list: &[&Arc<Body>]| list.iter().map(|body| body.len).sum::<usize>();
        let old_bodies: Vec<&Arc<Body>> = olds.iter().map(|piece| &piece.body).collect();
        let new_bodies: Vec<&Arc<Body>> = pieces.iter().map(|piece| &piece.body).collect();
        let old_from = replacement.old_start + lens(&old_bodies[..head]);
        let old_to = old_from + lens(&old_bodies[head..olds.len() - tail]);
        let new_from = replacement.new_start + lens(&new_bodies[..head]);
        let new_to = new_from + lens(&new_bodies[head..pieces.len() - tail]);
        if old_from != old_to || new_from != new_to {
            blocks.push(BlockDelta {
                old: old_from..old_to,
                new: new_from..new_to,
            });
        }
    }

    // 5. Remote owners.
    let mut semantic: HashMap<Key, Vec<String>> = HashMap::new();
    let mut flipped = vec![];
    let mut moved = vec![];
    for (kind, label) in &touched_labels {
        let (before, after) = match kind {
            LabelKind::Link => (old.links.has(label), links.has(label)),
            LabelKind::Note => (old.notes.has(label), notes.has(label)),
        };
        if before != after {
            flipped.push((*kind, label.clone()));
        } else if before && *kind == LabelKind::Link {
            moved.push(label.clone());
        }
    }
    let mut state = State {
        revision: Revision(old.revision.0 + 1),
        profile,
        text,
        pieces: tree,
        links,
        notes,
        asks,
        document: OnceLock::new(),
    };
    for (kind, label) in &flipped {
        let owners: Vec<Key> = state
            .asks
            .get(&(*kind, label.clone()))
            .map(|set| set.members().cloned().collect())
            .unwrap_or_default();
        for key in owners {
            let Some((index, start, piece)) = state.piece_of(&key) else {
                continue;
            };
            if fresh.contains(&Arc::as_ptr(&piece.body)) {
                continue;
            }
            semantic
                .entry(key.clone())
                .or_default()
                .push(label.to_string());
            if fault::get() == Fault::NoRemoteOwners || piece.body.holds(state.labels()) {
                continue;
            }
            let body = piece.body.clone();
            let reach = piece.reach;
            let (window, _) = window(&state.text, start - body.prefix, start + reach);
            let (new_body, spans) = reinline(&body, reach, &window, state.labels(), profile);
            let base = start - body.prefix;
            work.inline_hosts += spans.len();
            work.reinlined
                .extend(spans.into_iter().map(|(a, b)| base + a..base + b));
            let mut asks = state.asks.clone();
            index_asks(&mut asks, &body, &key, false);
            index_asks(&mut asks, &new_body, &key, true);
            state.asks = asks;
            let piece = Piece {
                key: key.clone(),
                reach,
                body: Arc::new(new_body),
            };
            state.pieces = state
                .pieces
                .replace(index, index + 1, Tree::from_vec(vec![piece]));
        }
    }
    for label in &moved {
        let before = old
            .winner(label)
            .map(|(_, def)| (def.dest.clone(), def.title.clone()));
        let after = state
            .winner(label)
            .map(|(_, def)| (def.dest.clone(), def.title.clone()));
        if before == after {
            continue;
        }
        let owners: Vec<Key> = state
            .asks
            .get(&(LabelKind::Link, label.clone()))
            .map(|set| set.members().cloned().collect())
            .unwrap_or_default();
        for key in owners {
            if let Some((_, _, piece)) = state.piece_of(&key) {
                if !fresh.contains(&Arc::as_ptr(&piece.body)) {
                    semantic.entry(key).or_default().push(label.to_string());
                }
            }
        }
    }
    let mut semantic: Vec<SemanticDelta> = semantic
        .into_iter()
        .filter_map(|(key, mut labels)| {
            let (_, new_start, piece) = state.piece_of(&key)?;
            let len = piece.body.len;
            // A reused body may have a new key (its neighbours changed); it
            // lies outside every edit, so its old place maps back.
            let old_start = old
                .piece_of(&key)
                .map_or_else(|| mapped_back(&mapped, new_start), |(_, start, _)| start);
            labels.sort();
            labels.dedup();
            Some(SemanticDelta {
                old: old_start..old_start + len,
                new: new_start..new_start + len,
                labels,
            })
        })
        .collect();
    semantic.sort_by_key(|item| item.new.start);

    let text_deltas = mapped
        .iter()
        .map(|edit| TextDelta {
            old: edit.from..edit.to,
            new: edit.new_start..edit.new_end,
        })
        .collect();
    state.document = OnceLock::new();
    Applied {
        snapshot: Snapshot {
            state: Arc::new(state),
        },
        delta: Delta {
            text: text_deltas,
            blocks,
            semantic,
        },
        work,
    }
}

/// The document of a state: every piece's nodes, moved to their place.
fn assemble(state: &State) -> Node {
    let mut content = vec![];
    let mut metadata = None;
    let mut start = 0;
    for piece in state.pieces.iter() {
        for node in &piece.body.nodes {
            let mut node = node.clone();
            crate::to_ast::shift(&mut node, start, true);
            content.push(node);
        }
        if let Some(node) = &piece.body.metadata {
            let mut node = node.clone();
            crate::to_ast::shift(&mut node, start, true);
            metadata = Some(Box::new(node));
        }
        start += piece.body.len;
    }
    let len = state.text.len();
    let tail: Vec<u8> = (len.saturating_sub(2)..len)
        .filter_map(|at| state.text.byte(at))
        .collect();
    let end = len - tail.len() + crate::to_ast::line_start_before_end(&tail);
    Node::new(
        NodeKind::Document { metadata, content },
        Bounds::new(0, end),
    )
}

impl Snapshot {
    pub fn revision(&self) -> Revision {
        self.state.revision
    }

    pub fn profile(&self) -> Profile {
        self.state.profile
    }

    pub fn text(&self) -> String {
        self.state.text.string()
    }

    pub fn len(&self) -> usize {
        self.state.text.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The whole document, built once per snapshot.
    pub fn document(&self) -> Node {
        if let Some(node) = self.state.document.get() {
            return node.clone();
        }
        let node = assemble(&self.state);
        // Another thread may have set it first: the same document.
        let _ = self.state.document.set(node.clone());
        node
    }

    pub fn blocks(&self) -> Vec<Block> {
        let mut out = vec![];
        let mut start = 0;
        for piece in self.state.pieces.iter() {
            for index in 0..piece.body.nodes.len() {
                out.push(Block {
                    body: piece.body.clone(),
                    index,
                    start,
                });
            }
            start += piece.body.len;
        }
        out
    }

    /// Each segment: start, length, reach.
    #[doc(hidden)]
    pub fn pieces(&self) -> Vec<(usize, usize, usize)> {
        let mut start = 0;
        self.state
            .pieces
            .iter()
            .map(|piece| {
                let row = (start, piece.body.len, piece.reach);
                start += piece.body.len;
                row
            })
            .collect()
    }

    /// How many bytes the inline memo keys of this snapshot hold, examined
    /// tails included: about the text's length, never its square.
    #[doc(hidden)]
    pub fn host_key_bytes(&self) -> usize {
        let mut seen = HashSet::new();
        self.state
            .pieces
            .iter()
            .flat_map(|piece| piece.body.hosts.iter())
            .flat_map(Host::held)
            .filter(|shared| seen.insert(shared.place()))
            .map(inline::Shared::len)
            .sum()
    }

    /// How many nodes of this snapshot's segment tree and text rope are not
    /// shared with `older`: the copying a transaction did.
    #[doc(hidden)]
    pub fn unshared_nodes(&self, older: &Snapshot) -> (usize, usize) {
        fn count<T: Item>(new: &Tree<T>, old: &Tree<T>) -> usize {
            let mut seen = HashSet::new();
            old.visit_nodes(&mut |at| seen.insert(at));
            let mut fresh = 0;
            new.visit_nodes(&mut |at| {
                if seen.contains(&at) {
                    false
                } else {
                    fresh += 1;
                    true
                }
            });
            fresh
        }
        (
            count(&self.state.pieces, &older.state.pieces),
            self.state.text.unshared_nodes(&older.state.text),
        )
    }

    /// The number of segments.
    pub fn piece_count(&self) -> usize {
        self.state.pieces.len()
    }

    /// The kind and span of the deepest node over `offset`.
    pub fn node_at(&self, offset: usize) -> Option<(&'static str, Range<usize>)> {
        let (_, start, piece) = self.state.piece_at(offset)?;
        let relative = offset - start;
        // Frontmatter is kept apart from the other nodes: search it too.
        let mut list: Vec<&Node> = piece
            .body
            .metadata
            .iter()
            .chain(piece.body.nodes.iter())
            .collect();
        let mut found = None;
        while let Some(node) = list
            .iter()
            .find(|node| node.span.start <= relative && relative < node.span.end)
            .copied()
        {
            found = Some(node);
            list = node.owned();
        }
        found.map(|node| {
            (
                crate::dump::name(&node.kind),
                start + node.span.start..start + node.span.end,
            )
        })
    }

    /// The physical fragments of the inline host over `offset`.
    pub fn host_parts(&self, offset: usize) -> Vec<Range<usize>> {
        let Some((_, start, piece)) = self.state.piece_at(offset) else {
            return vec![];
        };
        let body = &piece.body;
        let at = offset - start + body.prefix;
        let base = start - body.prefix;
        body.hosts
            .iter()
            .find(|host| {
                host.parts
                    .iter()
                    .any(|&(a, b)| a <= at && at < b.max(a + 1))
            })
            .map(|host| {
                host.parts
                    .iter()
                    .map(|&(a, b)| base + a..base + b)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn resolve(&self, label: &str) -> Option<Resolution> {
        let label = normalize_label(label);
        let (start, def) = self.state.winner(&label)?;
        Some(Resolution {
            dest: def.dest.clone(),
            span: start + def.span.start..start + def.span.end,
        })
    }

    /// Whether the structure of this snapshot equals that of `other`:
    /// segmentation, events and nodes, positions relative.
    ///
    /// # Errors
    ///
    /// The first difference, described.
    pub fn same_structure(&self, other: &Snapshot) -> Result<(), String> {
        let (a, b) = (&self.state, &other.state);
        if a.pieces.len() != b.pieces.len() {
            return Err(format!(
                "{} segments, not {}",
                a.pieces.len(),
                b.pieces.len()
            ));
        }
        let mut start = 0;
        for (number, (mine, other)) in a.pieces.iter().zip(b.pieces.iter()).enumerate() {
            let at = format!("segment {number} at {start}");
            if (mine.body.len, mine.body.prefix, mine.reach)
                != (other.body.len, other.body.prefix, other.reach)
            {
                return Err(format!(
                    "{at}: len/prefix/reach {:?} != {:?}",
                    (mine.body.len, mine.body.prefix, mine.reach),
                    (other.body.len, other.body.prefix, other.reach)
                ));
            }
            let (mine, other) = (&mine.body, &other.body);
            if mine.block != other.block {
                return Err(format!("{at}: block events differ"));
            }
            if mine.events != other.events {
                return Err(format!("{at}: events differ"));
            }
            // Nodes compare by their dump, which walks a tree without
            // recursion; derived equality recurses as deep as the tree.
            let dumped = |nodes: &[Node]| {
                nodes
                    .iter()
                    .map(|node| crate::dump::dump(node, ""))
                    .collect::<Vec<_>>()
            };
            if dumped(&mine.nodes) != dumped(&other.nodes)
                || dumped(mine.metadata.as_slice()) != dumped(other.metadata.as_slice())
            {
                return Err(format!("{at}: nodes differ"));
            }
            if mine.links != other.links || mine.notes != other.notes || mine.defs != other.defs {
                return Err(format!("{at}: definitions differ"));
            }
            start += mine.len;
        }
        let index = |state: &State| {
            let links: Vec<_> = state
                .links
                .iter()
                .map(|(label, set)| (label.clone(), set.len()))
                .collect();
            let notes: Vec<_> = state
                .notes
                .iter()
                .map(|(label, set)| (label.clone(), set.len()))
                .collect();
            let asks: Vec<_> = state
                .asks
                .iter()
                .map(|(label, set)| (label.clone(), set.len()))
                .collect();
            (links, notes, asks)
        };
        if index(a) != index(b) {
            return Err("dependency index differs".to_string());
        }
        Ok(())
    }
}
