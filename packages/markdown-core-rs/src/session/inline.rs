//! The inline phase of a segment, one *host* at a time, with a memo.
//!
//! A host is a chain of linked chunks the block phase left (a paragraph's
//! text, a heading's, a definition's destination, a table cell): the
//! inline phase tokenizes each host on its own. Its result depends on:
//!
//! * the bytes of the lines it spans, from the start of its first line to
//!   the end of its last (inline constructs look at the bytes next to a
//!   chunk, never past a line ending; a line ending and the end of the
//!   input are alike to them);
//! * the bytes after those lines that the parse examined, and whether it
//!   examined the end of the input: only the scan for a link label after
//!   a shortcut reference reads past the host's lines, at most one label
//!   long and never past a blank line;
//! * where its chunks are, relative to its first chunk, and their columns;
//! * the answers to the label questions it asked.
//!
//! So a host whose key is unchanged, whose following bytes match those it
//! examined, and whose recorded answers still hold takes its old result,
//! moved to its new place, and is not parsed.
//!
//! The bytes of a key are [`Shared`]: the hosts on the same lines (the
//! cells of a table row, say) hold one copy, scanned and hashed once, and
//! one taken from the memo is the old copy itself, so all keys together
//! hold about as many bytes as the text and compare in time to match.

use crate::event::{Content, Event, Kind, Link, Point};
use crate::parser::{self, Asked, Known, LabelKind};
use crate::profile::Profile;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hash, Hasher};
use std::sync::Arc;

/// Bytes held once and shared, hashed once.
#[derive(Clone, Debug)]
pub struct Shared {
    bytes: Arc<[u8]>,
    hash: u64,
}

impl Shared {
    fn new(bytes: &[u8]) -> Shared {
        // A fixed hasher: equal bytes hash alike in every revision.
        let hash =
            std::hash::BuildHasherDefault::<std::collections::hash_map::DefaultHasher>::default()
                .hash_one(bytes);
        Shared {
            bytes: Arc::from(bytes),
            hash,
        }
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Where its bytes are: one place for every holder of a copy.
    pub fn place(&self) -> *const u8 {
        self.bytes.as_ptr()
    }
}

impl PartialEq for Shared {
    fn eq(&self, other: &Shared) -> bool {
        Arc::ptr_eq(&self.bytes, &other.bytes)
            || (self.hash == other.hash && self.bytes == other.bytes)
    }
}

impl Eq for Shared {}

impl Hash for Shared {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.hash);
    }
}

/// What a host's result depends on, positions relative to its first chunk.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HostKey {
    content: Content,
    /// Each chunk's enter and exit: index and line from the first chunk's
    /// enter, column, virtual spaces.
    points: Vec<[usize; 4]>,
    /// The bytes from the start of the first line to the end of the last,
    /// line endings around them excluded.
    bytes: Shared,
    /// Bytes on the first line before the first chunk.
    lead: usize,
}

/// One host's result.
#[derive(Clone, Debug)]
pub struct Host {
    pub key: HostKey,
    /// The events that replace each chunk, in window coordinates.
    pub slots: Arc<Vec<Vec<Event>>>,
    /// The questions it asked.
    pub asked: Arc<Vec<Asked>>,
    /// Its first chunk's enter: index, line.
    pub base: (usize, usize),
    /// Its chunks, line endings excluded, in window coordinates.
    pub parts: Vec<(usize, usize)>,
    /// The bytes after its lines that its parse examined.
    pub tail: Shared,
    /// Whether its parse examined the end of the input, right after `tail`.
    pub ends: bool,
}

impl Host {
    /// Whether the answers it was given still hold.
    pub fn holds(&self, definitions: Known<'_>) -> bool {
        self.asked.iter().all(|asked| {
            let answer = match asked.kind {
                LabelKind::Link => definitions.link(&asked.id),
                LabelKind::Note => definitions.note(&asked.id),
            };
            answer == asked.answer
        })
    }

    /// Whether the bytes after its lines, from `from` in `window`, are those
    /// its parse examined.
    fn follows(&self, window: &[u8], from: usize) -> bool {
        let end = from + self.tail.len();
        window.get(from..end) == Some(&self.tail.bytes[..]) && (!self.ends || end == window.len())
    }

    /// The shared bytes its key and tail hold.
    pub fn held(&self) -> [&Shared; 2] {
        [&self.key.bytes, &self.tail]
    }

    /// The window range from its first chunk to its last.
    pub fn range(&self) -> (usize, usize) {
        (
            self.parts.first().map_or(0, |f| f.0),
            self.parts.last().map_or(0, |f| f.1),
        )
    }
}

/// The hosts of a run of block events: for each, the indices of its chunk
/// enters.
fn hosts(events: &[Event]) -> Vec<Vec<usize>> {
    let mut out = vec![];
    for (index, event) in events.iter().enumerate() {
        if let Some(link) = &event.link {
            if event.kind == Kind::Enter && link.previous.is_none() {
                let mut chain = vec![index];
                let mut next = link.next;
                while let Some(at) = next {
                    chain.push(at);
                    next = events[at].link.as_ref().and_then(|link| link.next);
                }
                out.push(chain);
            }
        }
    }
    out
}

fn line_end(byte: u8) -> bool {
    matches!(byte, b'\n' | b'\r')
}

/// The lines of a window and the shared bytes made of them, for the hosts
/// of one segment, which come in order: a line is scanned once for all the
/// hosts on it, and a run of bytes is copied once.
struct Spans<'a> {
    window: &'a [u8],
    /// The last line found: its start and end, line ending excluded.
    last: Option<(usize, usize)>,
    made: HashMap<(usize, usize), Shared>,
    /// The bytes of the memo's keys and tails, to share again.
    old: HashSet<&'a Shared>,
}

impl<'a> Spans<'a> {
    fn new(window: &'a [u8], memo: &Memo<'a>) -> Spans<'a> {
        let old = memo
            .values()
            .flatten()
            .flat_map(|host| host.held())
            .collect();
        Spans {
            window,
            last: None,
            made: HashMap::new(),
            old,
        }
    }

    /// The line that holds `index` (or ends at it).
    fn line(&mut self, index: usize) -> (usize, usize) {
        if let Some((start, end)) = self.last {
            if start <= index && index <= end {
                return (start, end);
            }
        }
        let window = self.window;
        let mut start = index.min(window.len());
        while start > 0 && !line_end(window[start - 1]) {
            start -= 1;
        }
        let mut end = index;
        while end < window.len() && !line_end(window[end]) {
            end += 1;
        }
        self.last = Some((start, end));
        (start, end)
    }

    /// The bytes `start..end`, shared.
    fn shared(&mut self, start: usize, end: usize) -> Shared {
        if let Some(found) = self.made.get(&(start, end)) {
            return found.clone();
        }
        let fresh = Shared::new(&self.window[start..end]);
        let out = self.old.get(&fresh).map_or(fresh, |old| (*old).clone());
        self.made.insert((start, end), out.clone());
        out
    }
}

fn key(events: &[Event], chain: &[usize], spans: &mut Spans<'_>) -> HostKey {
    let base = &events[chain[0]].point;
    let mut points = Vec::with_capacity(chain.len() * 2);
    for &at in chain {
        for point in [&events[at].point, &events[at + 1].point] {
            points.push([
                point.index - base.index,
                point.line - base.line,
                point.column,
                point.vs,
            ]);
        }
    }
    let start = spans.line(base.index).0;
    let end = spans.line(events[chain[chain.len() - 1] + 1].point.index).1;
    HostKey {
        content: events[chain[0]].link.as_ref().expect("a link").content,
        points,
        bytes: spans.shared(start, end),
        lead: base.index - start,
    }
}

/// Parse one host alone: its chunks, linked again next to each other,
/// through every round of the inline phase; then split the result into one
/// slot per chunk, as the first round divides it (an event past a chunk's
/// end goes to the next chunk).
fn parse(
    events: &[Event],
    chain: &[usize],
    window: &[u8],
    definitions: Known<'_>,
    profile: Profile,
) -> (Vec<Vec<Event>>, Vec<Asked>, usize) {
    let content = events[chain[0]].link.as_ref().expect("a link").content;
    let mut alone = Vec::with_capacity(chain.len() * 2);
    for (number, &at) in chain.iter().enumerate() {
        let here = alone.len();
        let mut enter = events[at].clone();
        enter.link = Some(Link {
            previous: (number > 0).then(|| here - 2),
            next: (number + 1 < chain.len()).then(|| here + 2),
            content,
        });
        alone.push(enter);
        alone.push(events[at + 1].clone());
    }
    let (asked, reach) = parser::inline_read(&mut alone, window, definitions, profile);
    let ends: Vec<&Point> = chain.iter().map(|&at| &events[at + 1].point).collect();
    let mut slots = vec![vec![]; chain.len()];
    let mut slot = 0;
    for event in alone {
        while slot + 1 < ends.len() && past(&event.point, ends[slot]) {
            slot += 1;
        }
        slots[slot].push(event);
    }
    (slots, asked, reach)
}

/// Whether `point` is past `end`.
fn past(point: &Point, end: &Point) -> bool {
    point.index > end.index || (point.index == end.index && point.vs > end.vs)
}

/// Move the events of a slot by `index` bytes and `line` lines.
fn moved(events: &[Event], index: isize, line: isize) -> Vec<Event> {
    events
        .iter()
        .map(|event| {
            let mut event = event.clone();
            event.point.index = super::shifted(event.point.index, index);
            event.point.line = super::shifted(event.point.line, line);
            event
        })
        .collect()
}

/// The result of the inline phase of one segment.
pub struct Inlined {
    pub events: Vec<Event>,
    pub hosts: Vec<Host>,
    /// The hosts parsed (not taken from the memo), as window ranges.
    pub parsed: Vec<(usize, usize)>,
}

/// Old host results by key.
pub type Memo<'a> = HashMap<&'a HostKey, Vec<&'a Host>>;

/// Run the inline phase over the block events of a segment, taking each
/// host from `memo` when it holds.
pub fn run(
    block: &[Event],
    window: &[u8],
    definitions: Known<'_>,
    profile: Profile,
    memo: &Memo<'_>,
) -> Inlined {
    let chains = hosts(block);
    let mut spans = Spans::new(window, memo);
    let mut owner = vec![None; block.len()];
    let mut out_hosts = Vec::with_capacity(chains.len());
    let mut parsed = vec![];
    for (number, chain) in chains.iter().enumerate() {
        for (slot, &at) in chain.iter().enumerate() {
            owner[at] = Some((number, slot));
        }
        let key = key(block, chain, &mut spans);
        let base = (block[chain[0]].point.index, block[chain[0]].point.line);
        let parts = chain
            .iter()
            .map(|&at| {
                let (start, mut end) = (block[at].point.index, block[at + 1].point.index);
                while end > start && line_end(window[end - 1]) {
                    end -= 1;
                }
                (start, end)
            })
            .collect::<Vec<_>>();
        let after = spans.line(block[chain[chain.len() - 1] + 1].point.index).1;
        let hit = memo.get(&key).and_then(|list| {
            list.iter().find(|host| {
                host.follows(window, after)
                    && (super::fault::get() == super::fault::Fault::StaleAnswers
                        || host.holds(definitions))
            })
        });
        let host = if let Some(old) = hit {
            let wide = |value: usize| isize::try_from(value).expect("an offset fits in isize");
            let index = wide(base.0) - wide(old.base.0);
            let line = wide(base.1) - wide(old.base.1);
            let slots = if index == 0 && line == 0 {
                old.slots.clone()
            } else {
                Arc::new(
                    old.slots
                        .iter()
                        .map(|slot| moved(slot, index, line))
                        .collect(),
                )
            };
            Host {
                key,
                slots,
                asked: old.asked.clone(),
                base,
                parts,
                tail: old.tail.clone(),
                ends: old.ends,
            }
        } else {
            let (slots, asked, reach) = parse(block, chain, window, definitions, profile);
            let host = Host {
                key,
                slots: Arc::new(slots),
                asked: Arc::new(asked),
                base,
                parts,
                // The line ending (or end) right after its lines is alike
                // either way; only reads past it are dependencies.
                tail: if reach > after + 1 {
                    spans.shared(after, reach.min(window.len()))
                } else {
                    spans.shared(after, after)
                },
                ends: reach > after + 1 && reach > window.len(),
            };
            parsed.push(host.range());
            host
        };
        out_hosts.push(host);
    }
    let mut events = Vec::with_capacity(block.len() * 2);
    let mut index = 0;
    while index < block.len() {
        if let Some((number, slot)) = owner[index] {
            events.extend(out_hosts[number].slots[slot].iter().cloned());
            index += 2;
        } else {
            events.push(block[index].clone());
            index += 1;
        }
    }
    Inlined {
        events,
        hosts: out_hosts,
        parsed,
    }
}
