//! Incremental transaction driver (`ParseDriver`), windowed `BlockLevel` scanner,
//! `InlineLevel` segmented host runner, and `TileTree` / `RelationIndex` coordinator.

use crate::ast::{Bounds, Destination, Kind, Node};
use crate::construct::attention::{self, Lot, Pair};
use crate::construct::citation::CiteScan;
use crate::construct::parts::attributes;
use crate::construct::raw_lines::{self, LineSort};
use crate::construct::{
    callout, content, definition_term, document, heading, heading_atx, string, table, text,
};
use crate::event::{Content, Event, Kind as EventKind, Name, Point, Role, Sort};
use crate::parser::ParseState;
use crate::session::drive::{Around, Head, Reader};
use crate::session::index::{DefKey, DefLookup, DefRecord, OrderKey, RelationIndex};
use crate::session::profile::{DialectProfile, Feature};
use crate::session::scope::{Balance, Bytes, Loose, Seals, SpanRun, Spans, TileStats, Width};
use crate::session::tree::{
    chain_break, hosted, Asked, BareBracket, BareRole, BlockPiece, CheckpointState, ContainerFrame,
    InlineData, InlineHostSlot, LeafLines, OpenHead, Prior, Run, Spot, TileItem, TileNode,
    TileRecord, TileTree,
};
use crate::session::{
    Cause, Causes, CommittedEdit, Counters, FallbackReason, HostId, OwnerId, Side, TileDelta,
};
use crate::state::{Name as StateName, State};
use crate::subtokenize::{divide_events, feed, subtokenize};
use crate::text::{PositionMap, TextStore};
use crate::to_ast::{compile_tile, compile_tile_items, line_start_before_end, TileCompileInput};
use crate::tokenizer::{
    Ask, Author, Container, ContainerState, Definitions, Fallback, Far, Fate, Floor, FlowState,
    LabelKind, LabelStart, LexMode, LineLeaf, LinePos, Outer, Resume, RowSort, SpanEnds, Tokenizer,
};
use crate::util::classes::normalize_label;
use crate::util::constant::LINK_REFERENCE_SIZE_MAX;
use crate::util::constant::TAB_SIZE;
use crate::util::edit_map::EditMap;
use crate::util::skip;
use crate::util::slice::{caret_label, label};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::Range;
use std::sync::Arc;

const INIT_WIN_BYTES: usize = 1024;

/// A row of a table is cut after a pipe where the number for the bytes
/// right after it is a multiple of this ([`cell_key`]), where the piece is
/// half of `ROW_BYTES` by then: one pipe in this much is such a place, so
/// that a piece is little more than half of `ROW_BYTES`. Where the row is
/// cut turns on its bytes around each pipe, so that bytes written in a
/// cell, or a cell more or less, move no cut but the next.
const ROW_CELLS: usize = 8;

/// A row of a table is cut after the first pipe that is this far in a
/// piece of it: no piece of a row is much larger, but for a cell that is,
/// and none that the row goes on after is less than half of it.
const ROW_BYTES: usize = 1024;

/// How far around a delimiter of a long line of a paragraph the line is
/// looked at for a better one to cut it at: a tile of such a line has
/// more than this much bytes, and about twice as much.
const PROSE_SPAN: usize = 512;
/// How much halves of `PROSE_SPAN` a piece of a line of a paragraph is
/// at most, but for a word that is longer: the pieces of a long line are
/// of a size, so that what reads one again costs about the same wherever
/// it is. A line whose delimiters tell no best one is cut a span and a
/// word on, and a piece of it can end at each place that it was cut
/// before: more than a span and a word is between the least and the most.
const PIECE_HALVES: usize = 5;

/// How much bytes a piece of a line of a paragraph is at most, of the
/// `span` that its cuts are looked for in ([`PIECE_HALVES`]).
const fn most_piece(span: usize) -> usize {
    span * PIECE_HALVES / 2
}
/// How much of a line is read to tell what it starts with.
const PROBE_BYTES: usize = 256;

/// Hidden test-only fault switches used to prove tests catch broken invariants (Spec §7.2.G).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FaultSwitch {
    /// Disable block suffix reuse so incremental edits scan to EOF.
    pub no_reuse: bool,
    /// Drop unresolved miss reverse edges when recording inline host probes.
    pub drop_miss_deps: bool,
    /// Ignore open fenced-code state at blank-line tile checkpoints.
    pub weak_fence_check: bool,
    /// How much cells and how much bytes a tile of a row of a table has,
    /// when not `ROW_CELLS` and `ROW_BYTES`: no fault, but what a wide
    /// row does is then done by a narrow one.
    pub row_tile: Option<(usize, usize)>,
    /// How far around a delimiter a line of a paragraph is looked at,
    /// when not `PROSE_SPAN`: no fault, but what a long line does is then
    /// done by a short one.
    pub prose_span: Option<usize>,
    /// How much of the text a tile is first read in, and how much more at
    /// the least when that was short, when not `INIT_WIN_BYTES`: no
    /// fault, but what a tile wider than its window does is then done by
    /// a small one.
    pub window: Option<usize>,
}

/// Complete immutable state held inside a published [`crate::session::Snapshot`].
///
/// Only this module can build one: `_sealed` is private to it, so no other
/// layer can assemble text, tree and index that no transaction produced.
#[derive(Clone, Debug)]
pub(crate) struct DriverState {
    pub(crate) text: TextStore,
    pub(crate) tree: TileTree,
    pub(crate) relations: RelationIndex,
    pub(crate) doc_span_end: usize,
    _sealed: (),
}

/// Monotonic ID allocator owned by [`crate::session::Session`].
#[derive(Clone, Debug)]
pub(crate) struct IdSource {
    next_owner: u64,
    next_host: u64,
}

impl Default for IdSource {
    fn default() -> Self {
        Self {
            next_owner: 1,
            next_host: 1,
        }
    }
}

impl IdSource {
    fn alloc_owner(&mut self) -> OwnerId {
        let id = OwnerId(self.next_owner);
        self.next_owner += 1;
        id
    }

    fn alloc_host(&mut self) -> HostId {
        let id = HostId(self.next_host);
        self.next_host += 1;
        id
    }
}

struct RawHost {
    head_event_idx: usize,
    in_table_cell: bool,
    rel_pieces: Vec<Bounds>,
}

struct RawTile {
    tile_bytes: usize,
    read_ahead_bytes: usize,
    /// As much of that as each byte was read of, and what was asked of
    /// the text past it.
    firm_ahead_bytes: usize,
    asks: Vec<Ask>,
    entry_state: CheckpointState,
    exit_state: CheckpointState,
    pre_cut_containers: Arc<[ContainerFrame]>,
    kept_depth: usize,
    /// How many of the containers open where the tile starts each line
    /// that starts in it goes on in, with what each puts before a line.
    held_depth: usize,
    ended_with_blank: bool,
    tail_blank_quotes: Option<u16>,
    built_at_eof: bool,
    block_events: Arc<Vec<Event>>,
    raw_hosts: Vec<RawHost>,
    defs: Vec<DefRecord>,
    /// Whether content in the tile could be read otherwise with more
    /// lines of it: no paragraph of it is cut then.
    unsettled: bool,
    /// How much cells of a row that it is cut in end in it.
    row_cells: usize,
}

/// Where a scan is told to end its tile.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Limit {
    /// The line start, from the start of the tile.
    at: usize,
    /// Whether the line there goes on with the paragraph before it, which
    /// kept open; else what is there starts another chain of containers.
    prose: bool,
    /// Whether a paragraph or a table starts there: where content is open
    /// before it, the line is one of that content, or interrupts it from
    /// where it is.
    starts: bool,
    /// Whether the line there was read as a lax one: in each container
    /// that was open before it.
    lax: bool,
}

/// What one scan from the start of a tile comes to.
enum Scan {
    /// A tile, and the bytes it was read from.
    Tile(Box<RawTile>, Vec<u8>),
    /// The line at `at` goes on with the paragraph before it, and the scan
    /// read as far as `seen`: the tile ends there. `asked` is as much of
    /// that as each byte was read of, and what was asked of the text.
    Prose {
        at: usize,
        seen: usize,
        asked: (usize, Vec<Ask>),
    },
}

/// Open a fresh session state from `source` and `profile` without whole-document flattening.
pub(crate) fn open_initial(
    source: &str,
    profile: &DialectProfile,
    ids: &mut IdSource,
    switches: FaultSwitch,
) -> (DriverState, Counters) {
    let text = TextStore::from_text(source);
    let mut relations = RelationIndex::default();
    let doc_span_end = compute_doc_span_end(&text);
    rebuild_all_on_text(text, doc_span_end, profile, &mut relations, ids, switches)
}

type ReusableMap<'a> =
    BTreeMap<(usize, usize, usize, bool), (HostId, Arc<InlineData>, &'a [Bounds], (bool, bool))>;

/// Inputs to [`commit_transaction`].
pub(crate) struct CommitInput<'a> {
    pub prior: &'a DriverState,
    pub new_text: TextStore,
    pub pos_map: PositionMap,
    pub old_profile: &'a DialectProfile,
    pub new_profile: &'a DialectProfile,
}

/// A stretch of a window between tiles that stay as they were.
struct Stretch {
    /// The tiles that were there, of those of the window.
    olds: core::ops::Range<usize>,
    /// The tiles that are read there: where each starts, and what was
    /// scanned.
    news: Vec<(usize, RawTile)>,
    /// The tile after them, which kept.
    kept: Option<Arc<TileRecord>>,
}

struct RescanWindow {
    start_tile: usize,
    stop_tile: usize,
    req_new_end: usize,
}

struct HeldTile {
    owner_id: OwnerId,
    order_key: OrderKey,
    new_start: usize,
    raw: RawTile,
    slots: Vec<HeldSlot>,
}

/// Tiles to read as one.
#[derive(Clone, Copy, Debug)]
struct Hull {
    /// The first and the last of the tiles.
    first: usize,
    last: usize,
    /// Where they start and end.
    bounds: Bounds,
    /// Whether the paragraph has lines after them.
    open: bool,
}

/// What a pass over windows of tiles made.
struct Pass {
    state: DriverState,
    effects: Effects,
    /// Where each tile that was read starts.
    read: Vec<usize>,
    /// Where each tile starts that reads lines as one and has a host that
    /// a definition elsewhere reached: what ties its lines may be other.
    stale: BTreeSet<usize>,
    /// Where each stretch of tiles that was read starts: a scan before it
    /// that the text after it settled could be settled otherwise.
    fronts: Vec<usize>,
    /// Where each stretch of tiles that were kept starts, after tiles
    /// that were read, and which piece the first of them was: raw text
    /// that is open there, or is so no more, holds lines of them or lets
    /// them go.
    backs: Vec<(usize, usize)>,
}

enum HeldSlot {
    Reused(InlineHostSlot),
    Stale {
        host_id: HostId,
        head_event_idx: usize,
        in_table_cell: bool,
        rel_pieces: Vec<Bounds>,
    },
}

/// The tiles a transaction read again, removed or made, and those whose
/// hosts a definition elsewhere reached.
#[derive(Debug, Default)]
struct Effects {
    text_edits: Vec<CommittedEdit>,
    /// Tiles that are no more, with where each was.
    removed: Vec<(OwnerId, Bounds)>,
    /// New tiles, with where each is.
    inserted: Vec<(OwnerId, Bounds)>,
    /// Tiles read again in place, with where each was and is.
    replaced: Vec<(OwnerId, Bounds, Bounds)>,
    /// Tiles whose bytes are as they were, with a host that probed a
    /// definition which changed.
    remote: Vec<(OwnerId, Bounds)>,
}

/// What a transaction changed: what an
/// [`EditDiff`][crate::session::EditDiff] lists.
#[derive(Debug, Default)]
pub(crate) struct Outcome {
    pub text_edits: Vec<CommittedEdit>,
    /// The tiles that read otherwise, in the order of where each is, then
    /// was.
    pub tiles: Vec<TileDelta>,
}

/// Execute the fixed 8-step incremental edit transaction, and tell what it
/// changed.
pub(crate) fn commit_transaction(
    input: CommitInput<'_>,
    ids: &mut IdSource,
    switches: FaultSwitch,
) -> (DriverState, Outcome, Counters) {
    let prior = input.prior;
    // A whole new document has no tile that is as it was.
    let kept = input.old_profile.id() == input.new_profile.id();
    let (state, effects, counters) = transact(input, ids, switches);
    let tiles = altered_tiles(prior, &state, &effects, kept);
    let outcome = Outcome {
        text_edits: effects.text_edits,
        tiles,
    };
    (state, outcome, counters)
}

/// One side of a transaction: the document before it, or after it.
struct Half<'a> {
    state: &'a DriverState,
    reader: Reader<'a>,
}

impl<'a> Half<'a> {
    fn new(state: &'a DriverState) -> Self {
        Self {
            state,
            reader: Reader::new(&state.tree, &state.text, state.doc_span_end),
        }
    }

    /// The piece of `owner`, and where it is.
    fn piece(&self, owner: OwnerId) -> Option<(usize, Bounds)> {
        let order = self.state.relations.owner_order(owner)?;
        let (piece, start, rec) = self.state.tree.tile_at_order_key(order)?;
        (rec.owner_id == owner).then(|| (piece, Bounds::new(start, start + rec.tile_bytes)))
    }

    fn piece_of(&self, owner: OwnerId) -> Option<Bounds> {
        self.piece(owner).map(|(_, bounds)| bounds)
    }

    /// The tile that the piece of `owner` is of.
    fn tile_with(&self, owner: OwnerId) -> Option<usize> {
        let (piece, _) = self.piece(owner)?;
        self.state.tree.tile_of(piece)
    }

    /// The tile of `owner`: the one whose first piece is of it.
    fn index_of(&self, owner: OwnerId) -> Option<usize> {
        let tile = self.tile_with(owner)?;
        let (_, part) = self.record(tile)?;
        (part.owner() == owner).then_some(tile)
    }

    /// Where the tile `tile` is, and its pieces.
    fn record(&self, tile: usize) -> Option<(Bounds, Part<'a>)> {
        let tree = &self.state.tree;
        let pieces = tree.tile_pieces(tile)?;
        let (start, first) = tree.tile_at(pieces.start)?;
        let (from, last) = tree.tile_at(pieces.end - 1)?;
        let part = Part {
            tree,
            pieces,
            ends: [first, last],
        };
        Some((Bounds::new(start, from + last.tile_bytes), part))
    }

    /// The tile that holds the byte at `offset`.
    fn tile_at(&self, offset: usize) -> Option<usize> {
        let tree = &self.state.tree;
        let last = tree.tile_count().checked_sub(1)?;
        let (piece, _, _) = tree.tile_at_byte(offset)?;
        Some(tree.tile_of(piece).map_or(last, |tile| tile.min(last)))
    }

    /// Whether the tile has an identifier line, which gives its identifier
    /// to what is before it: such a line is a piece of its own, the first
    /// of its tile or the last.
    fn names(&self, tile: usize) -> bool {
        self.record(tile).is_some_and(|(_, part)| {
            part.ends.iter().any(|rec| {
                rec.rel_items
                    .iter()
                    .any(|item| matches!(item, TileItem::Node(TileNode::AnchorLine { .. })))
            })
        })
    }

    /// Whether the piece at `piece` has a host with a link or an image
    /// of a definition that `moved` tells is another: a node that holds
    /// the label of it. What a host asked for and made no such node of
    /// has the host read again, and tells nothing of it. Lines that raw
    /// text holds as they are written have no such node, and no more has
    /// a cell that its table has no column for.
    fn refers(&self, piece: usize, moved: impl Fn(&DefKey) -> bool) -> bool {
        if veiled(&self.state.tree, piece) {
            return false;
        }
        let room = self.state.tree.room(piece);
        self.state.tree.tile_at(piece).is_some_and(|(_, rec)| {
            rec.hosts
                .iter()
                .filter(|host| host.data.named.iter().any(&moved))
                .any(|host| rec.lands(host, room))
        })
    }
}

/// The pieces of one tile, in order: where they are in the tree, and the
/// first and the last of them. What tells two tiles apart is asked of the
/// summaries of the tree, so a tile of much pieces is not walked.
struct Part<'a> {
    tree: &'a TileTree,
    pieces: Range<usize>,
    ends: [&'a Arc<TileRecord>; 2],
}

impl Part<'_> {
    /// Whose the tile is: its first piece tells.
    fn owner(&self) -> OwnerId {
        self.ends[0].owner_id
    }

    /// Whether the tile is cut as `other` is, and whether each piece then
    /// reads by its own as the one of `other` does.
    fn same(&self, other: &Self) -> (bool, bool) {
        let seal = |part: &Self| part.tree.sum_as::<Seals>(part.pieces.clone()).0;
        seal(self).same(seal(other))
    }

    /// How much of the first pieces of the tile, and then of its last, are
    /// as those of `old` are.
    fn kept(&self, old: &Self) -> (usize, usize) {
        let least = self.pieces.len().min(old.pieces.len());
        let run = |most: usize, back: bool| {
            self.tree
                .same_run(&self.pieces, (old.tree, &old.pieces), (most, back))
        };
        let lead = run(least, false);
        (lead, run(least - lead, true))
    }

    /// The pieces of the tile and those of `old` that are not as the
    /// other has them: those between the first and the last that are.
    fn middle(&self, old: &Self) -> (Range<usize>, Range<usize>) {
        let (lead, tail) = self.kept(old);
        let of = |part: &Self| part.pieces.start + lead..part.pieces.end - tail;
        (of(self), of(old))
    }

    /// Where the pieces `pieces` of the tile are.
    fn span(&self, pieces: Range<usize>) -> Option<Bounds> {
        let last = pieces
            .end
            .checked_sub(1)
            .filter(|last| pieces.start <= *last)?;
        let (start, _) = self.tree.tile_at(pieces.start)?;
        let (from, rec) = self.tree.tile_at(last)?;
        Some(Bounds::new(start, from + rec.tile_bytes))
    }

    /// The pieces of the tile that are not as those of `old` are: from
    /// the first to the last. Where a piece went and each other is as it
    /// was, those are the pieces it was between.
    fn differs(&self, old: &Self) -> Option<Bounds> {
        let (lead, tail) = self.kept(old);
        let count = self.pieces.len();
        if lead + tail == count && count == old.pieces.len() {
            return None;
        }
        let (start, end) = if lead + tail == count {
            (lead.saturating_sub(1), (lead + 1).min(count))
        } else {
            (lead, count - tail)
        };
        self.span(self.pieces.start + start..self.pieces.start + end)
    }

    /// The pieces of the tile that hold bytes of `bounds`, which are in
    /// it: from the first to the last.
    fn snapped(&self, bounds: Bounds) -> Option<Bounds> {
        let last = self.pieces.end.checked_sub(1)?;
        let at = |offset: usize| {
            let (piece, _, _) = self.tree.tile_at_byte(offset)?;
            Some(piece.clamp(self.pieces.start, last))
        };
        let first = at(bounds.start)?;
        let last = at(bounds.end.max(bounds.start + 1) - 1)?;
        self.span(first..last + 1)
    }

    /// The pieces of the tile, which is at `to`, that `bounds` meet or end
    /// at: from the first to the last.
    fn around(&self, bounds: Bounds, to: Bounds) -> Option<Bounds> {
        if !meets_or_abuts(bounds, to) {
            return None;
        }
        if to.end == to.start {
            return Some(to);
        }
        let last = self.pieces.end - 1;
        let at = |offset: usize| {
            let (piece, _, _) = self.tree.tile_at_byte(offset)?;
            Some(piece.clamp(self.pieces.start, last))
        };
        // The piece that ends at the bounds or past where they start, and
        // the one that starts where they end or before.
        let first = at(bounds.start.max(to.start + 1) - 1)?;
        let last = at(bounds.end.min(to.end - 1))?;
        self.span(first..last + 1)
    }
}

/// The least bounds that hold both.
fn hull(one: Option<Bounds>, other: Option<Bounds>) -> Option<Bounds> {
    match (one, other) {
        (Some(one), Some(other)) => Some(Bounds::new(
            one.start.min(other.start),
            one.end.max(other.end),
        )),
        (one, other) => one.or(other),
    }
}

/// The part of a tile that reads otherwise, from `part`, where it is at
/// `to` and was at `from`, with each block cut in pieces (`after`, and
/// `before` as it was) that holds a piece outside `part` and is not as it
/// was. The bytes before `part` are as they were, from the start of the
/// tile, and those after it from its end. A piece outside `part` reads
/// the fields of the blocks that hold it and where those that start or
/// end in it do: so a block that holds such a piece reads as it did where
/// the block on the other side has its fields and has each end that is
/// outside `part` where it was. An end that is in `part` is in no piece
/// outside it, so where it is tells none of them.
fn shelled(
    mut part: Bounds,
    (from, before): (Bounds, &[(Bounds, Node)]),
    (to, after): (Bounds, &[(Bounds, Node)]),
) -> Bounds {
    let old = Bounds::new(
        from.start + (part.start - to.start),
        from.end - (to.end - part.end),
    );
    let new = part;
    // Where a byte of one side is on the other, or none in its part.
    let across = |pos: usize, (here, edited, there): (Bounds, Bounds, Bounds)| -> Option<usize> {
        if pos < edited.start {
            Some(there.start + (pos - here.start))
        } else if pos >= edited.end {
            Some(there.end - (here.end - pos))
        } else {
            None
        }
    };
    let ends = |span: Bounds, side| (across(span.start, side), across(span.end, side));
    let widen = |list: &[(Bounds, Node)], others: &[(Bounds, Node)], sides, back| {
        let mut out = vec![];
        for (span, shell) in list {
            let (start, end) = ends(*span, sides);
            let kept = (start.is_none() && end.is_none())
                || others.iter().any(|(other, node)| {
                    // The other block, where it would be on this side.
                    let (one, two) = ends(*other, back);
                    node == shell
                        && one.is_some() == start.is_some()
                        && two.is_some() == end.is_some()
                        && start.is_none_or(|start| start == other.start)
                        && end.is_none_or(|end| end == other.end)
                });
            if !kept {
                // Where the block is, on the side of `to`.
                out.push(if sides.0 == to {
                    *span
                } else {
                    Bounds::new(start.unwrap_or(new.start), end.unwrap_or(new.end))
                });
            }
        }
        out
    };
    let forth = (to, new, from);
    let back = (from, old, to);
    for span in widen(after, before, forth, back)
        .into_iter()
        .chain(widen(before, after, back, forth))
    {
        part = Bounds::new(part.start.min(span.start), part.end.max(span.end));
    }
    part
}

fn meets_or_abuts(one: Bounds, other: Bounds) -> bool {
    one.start <= other.end && other.start <= one.end
}

fn meets(one: Bounds, other: Bounds) -> bool {
    one.start < other.end && other.start < one.end
}

/// Whether an edit changed bytes of a tile that was at `old` and is at `new`.
fn touched(edits: &[CommittedEdit], old: Option<Bounds>, new: Option<Bounds>) -> bool {
    edits.iter().any(|edit| {
        old.is_some_and(|bounds| meets(edit.old_range, bounds))
            || new.is_some_and(|bounds| meets(edit.new_range, bounds))
    })
}

/// Where the old offset `at`, which is at the start of a tile, is now.
fn mapped(edits: &[CommittedEdit], at: usize) -> usize {
    let mut out = at;
    for edit in edits {
        if edit.old_range.end <= at {
            out = edit.new_range.end + (at - edit.old_range.end);
        } else if edit.old_range.start < at {
            out = edit.new_range.end;
        }
    }
    out
}

/// Where the new offset `at`, which is at the start of a tile, was.
fn unmapped(edits: &[CommittedEdit], at: usize) -> usize {
    let mut out = at;
    for edit in edits {
        if edit.new_range.end <= at {
            out = edit.old_range.end + (at - edit.new_range.end);
        } else if edit.new_range.start < at {
            out = edit.old_range.end;
        }
    }
    out
}

/// A block cut in pieces of a tile, where it is from `base`, and what it
/// is: where no piece of the tile is another, each such block is where it
/// was, with the fields it had. Else the blocks that the pieces which are
/// another meet are told by where the tile reads otherwise
/// ([`Finder::pair`]).
fn placed((bounds, shell): &(Bounds, Node), base: usize) -> (usize, usize, &Node) {
    (
        bounds.start.saturating_sub(base),
        bounds.end.saturating_sub(base),
        shell,
    )
}

/// The causes that tell the tile at `was` of `old` from the tile at `now`
/// of `new`, but for the text and for references, and whether the whole
/// tile reads otherwise by them: not its pieces that are not as they were
/// alone.
///
/// A tile reads as its own record says ([`TileRecord::mark`]) in the
/// containers around it ([`Reader::around`]): no node and no token is made
/// to tell two tiles apart.
fn told(
    old: &Half<'_>,
    was: usize,
    new: &Half<'_>,
    now: usize,
    (before, after): (&Around, &Around),
) -> Apart {
    let mut causes = Causes::default();
    let (Some((from, left)), Some((to, other))) = (old.record(was), new.record(now)) else {
        return Apart::default();
    };
    // Two tiles that are cut otherwise are told apart by what they read
    // as: the pieces are not of what a tile is. Those of them that are as
    // they were read as they did, so the rest tell.
    let (cut, own) = other.same(&left);
    let own = cut && own
        || !cut && {
            let (here, there) = other.middle(&left);
            old.reader.reads_as(there, &new.reader, here)
        };
    let pairs = || before.heads.iter().zip(&after.heads);
    // A head is another where its opener is another in the tile, wherever
    // the tile is cut: the causes of a tile are of the tile alone.
    let opener = |head: &Head, base: usize| {
        head.shown.opener.map(|found| {
            (
                found.bounds.start.saturating_sub(base),
                found.bounds.end.saturating_sub(base),
                found.head_nodes,
            )
        })
    };
    let shape = before.heads.len() == after.heads.len()
        && pairs().all(|(one, two)| opener(one, from.start) == opener(two, to.start));
    // Which pieces read otherwise is of the pieces. The opener of a table
    // whose head row is cut in pieces goes to the end of the row, and that
    // of a callout whose title line is, to the end of its title; but no
    // piece of it after the first reads where it ends, nor how much nodes
    // the title has, and the first is told by its own record.
    let cut_rows = left.pieces.len() > 1 && other.pieces.len() > 1;
    let part = |head: &Head, base: usize| {
        head.shown.opener.map(|found| {
            let row = matches!(head.shown.shell.kind, Kind::Table { .. }) && found.head_nodes == 1;
            // The tile of the opener of a callout is its title line.
            let title = matches!(head.shown.shell.kind, Kind::Callout { .. });
            let alone = cut_rows && (row || title);
            (
                found.bounds.start.saturating_sub(base),
                (!alone).then(|| found.bounds.end.saturating_sub(base)),
                (!(cut_rows && title)).then_some(found.head_nodes),
            )
        })
    };
    let part_shape = before.heads.len() == after.heads.len()
        && pairs().all(|(one, two)| part(one, from.start) == part(two, to.start));
    // What is of a container in the tile is as much of the tile, from where
    // to where: how many containers end in it is of this, and not of its
    // record.
    let held = |head: &Head, base: usize| {
        (
            head.extent.start.saturating_sub(base),
            head.extent.end.saturating_sub(base),
        )
    };
    let extents = pairs().all(|(one, two)| held(one, from.start) == held(two, to.start));
    // The tile that opens a fenced container has its one fence: closed or
    // not by a fence in another tile. That of HTML has the sequence of a
    // comment where what closes one, in another tile, makes it one.
    let paired =
        |head: &Head| head.shown.closed && !matches!(head.shown.shell.kind, Kind::HtmlBlock { .. });
    let fences = pairs().any(|(one, two)| one.shown.opener.is_some() && paired(one) != paired(two));
    let named = |around: &Around, base: usize| -> Vec<(String, usize, usize)> {
        around
            .names
            .iter()
            .map(|(id, bounds)| {
                (
                    id.clone(),
                    bounds.start.saturating_sub(base),
                    bounds.end.saturating_sub(base),
                )
            })
            .collect()
    };
    // An identifier line is a node of its tile where no block takes its
    // identifier, and the lines of a paragraph are one where it has no
    // line in another tile: which nodes the tile has is of the tiles
    // around it too. The nodes are those of its first piece and of its
    // last ([`Reader::around`]): they tell two tiles apart that are cut
    // the same.
    let nodes = |around: &Around, base: usize| -> Vec<(usize, bool)> {
        around
            .nodes
            .iter()
            .map(|(start, cut)| (start.saturating_sub(base), *cut))
            .collect()
    };
    // A block that is cut in pieces has its fields in none of them: the
    // attributes that end a heading are of the node that the tile has.
    // Which blocks are cut in pieces is of how the tile is cut: where it
    // is cut otherwise, the pieces that are another read as they did.
    let shelled = cut
        && own
        && !before
            .shells
            .iter()
            .map(|each| placed(each, from.start))
            .eq(after.shells.iter().map(|each| placed(each, to.start)));
    if !own
        || !shape
        || !extents
        || fences
        || shelled
        || named(before, from.start) != named(after, to.start)
        || (cut && nodes(before, from.start) != nodes(after, to.start))
    {
        causes = causes.with(Cause::Structure);
    }
    let fielded = pairs().any(|(one, two)| {
        // The fields of a head hold no node: each is told at once.
        one.shown.shell.kind != two.shown.shell.kind
            || one.shown.shell.anchor != two.shown.shell.anchor
            || one.shown.shell.attributes != two.shown.shell.attributes
            || one.shown.slot != two.shown.slot
            || one.shown.offset != two.shown.offset
            || one.shown.closed != two.shown.closed
    });
    // The fields of a head that is another are of the structure that it
    // is, but each piece that shows them reads otherwise.
    let fields = shape && fielded;
    if fields {
        causes = causes.with(Cause::Container);
    }
    // What a piece of the tile is not told to read otherwise by: a
    // container that is another, or that holds another share of the tile
    // than the bytes that came or went make it, a node that an identifier
    // line names, and the nodes of pieces that are as they were.
    let rest = |head: &Head, bounds: Bounds| {
        (
            head.extent.start.saturating_sub(bounds.start),
            bounds.end.saturating_sub(head.extent.end),
        )
    };
    let shares = pairs().all(|(one, two)| rest(one, from) == rest(two, to));
    let ends = |around: &Around, bounds: Bounds| -> Vec<(String, usize, usize)> {
        around
            .names
            .iter()
            .map(|(id, node)| {
                (
                    id.clone(),
                    node.start.saturating_sub(bounds.start),
                    bounds.end.saturating_sub(node.end),
                )
            })
            .collect()
    };
    let wide = fielded
        || !part_shape
        || !shares
        || fences
        || shelled
        || ends(before, from) != ends(after, to)
        || (cut && own && nodes(before, from.start) != nodes(after, to.start));
    let dup_shells = |list: &Shells| -> Shells {
        list.iter()
            .map(|(bounds, node)| (*bounds, crate::session::tree::clone_shifted(node, 0).0))
            .collect()
    };
    Apart {
        causes,
        wide,
        shells: (!own).then(|| (dup_shells(&before.shells), dup_shells(&after.shells))),
    }
}

/// What tells two tiles apart ([`told`]).
#[derive(Default)]
struct Apart {
    causes: Causes,
    /// Whether the whole tile reads otherwise.
    wide: bool,
    /// Where pieces of the tile are another: the blocks cut in pieces
    /// before and now, each with where it is.
    shells: Option<(Shells, Shells)>,
}

/// The blocks cut in pieces of one side, each with where it is.
type Shells = Vec<(Bounds, Node)>;

/// A tile that a sweep walked: where it is, whose it is, and the tile of
/// the other side that has its pieces, with where that is.
#[derive(Clone, Copy)]
struct Swept {
    bounds: Bounds,
    owner: OwnerId,
    same: Option<(usize, Bounds)>,
}

/// The search for the tiles that a transaction changed.
///
/// The transaction tells which tiles it read again, removed or made, and
/// which have a host that a definition elsewhere reached. A tile whose
/// record is as it was can still read otherwise: through a container it is
/// in, whose fields the tile that opens or ends the container, or one in
/// it, decides, and through the identifier line after a block. Those are
/// found from the tiles that did change.
struct Finder<'a> {
    old: Half<'a>,
    new: Half<'a>,
    edits: &'a [CommittedEdit],
    /// The tiles that were looked at, by where they were and are.
    was: BTreeSet<usize>,
    now: BTreeSet<usize>,
    /// The tiles that the transaction told of, by where they were and are.
    told_was: BTreeSet<usize>,
    told_now: BTreeSet<usize>,
    /// The tiles on both sides that read otherwise, by where they are.
    other_now: BTreeSet<usize>,
    /// The containers whose tiles were each looked at.
    held: BTreeSet<(bool, usize, usize)>,
    /// The pieces that the transaction told of, by where they were and
    /// are: each piece that is not as it was, and each that probed a
    /// definition that is another.
    hit_was: BTreeSet<usize>,
    hit_now: BTreeSet<usize>,
    /// Per-transaction memoized [`Reader::around`] projections by `(fresh, tile)`.
    arounds: BTreeMap<(bool, usize), Option<Around>>,
    /// The tiles that are as they were in a container whose fields are
    /// another: where each is among the tiles, whose it is, where it was
    /// and where it is.
    swept: Vec<(usize, OwnerId, Bounds, Bounds)>,
    out: BTreeMap<(usize, bool, usize), TileDelta>,
}

impl Finder<'_> {
    fn around(&mut self, fresh: bool, tile: usize) -> Option<&Around> {
        let half = if fresh { &self.new } else { &self.old };
        self.arounds
            .entry((fresh, tile))
            .or_insert_with(|| {
                half.reader
                    .pieces(tile)
                    .map(|pieces| half.reader.around(pieces))
            })
            .as_ref()
    }

    /// Whether the tile at `tile` of side `fresh` is in the container at `bounds`.
    fn holds_at(&mut self, fresh: bool, tile: usize, bounds: Bounds) -> bool {
        self.around(fresh, tile)
            .is_some_and(|around| around.heads.iter().any(|head| head.bounds == bounds))
    }

    /// Whether the definition `each` is another.
    fn moved(&self, each: &DefKey) -> bool {
        self.old.state.relations.winner(each) != self.new.state.relations.winner(each)
    }

    /// Whether a definition that a link or an image of the tile names,
    /// before or now, is another: a piece with such a node asked for the
    /// definition, so it is one the transaction told of.
    fn referred(&self, was: &Part<'_>, now: &Part<'_>) -> bool {
        let moved = |each: &DefKey| self.moved(each);
        self.hit_was
            .range(was.pieces.clone())
            .any(|piece| self.old.refers(*piece, moved))
            || self
                .hit_now
                .range(now.pieces.clone())
                .any(|piece| self.new.refers(*piece, moved))
    }

    /// The pieces of the tile `now` with a link or an image of a
    /// definition that is another: from the first to the last. A piece
    /// that had one before and has no more reads otherwise.
    fn probed(&self, now: &Part<'_>) -> Option<Bounds> {
        self.hit_now
            .range(now.pieces.clone())
            .filter(|piece| self.new.refers(**piece, |each| self.moved(each)))
            .fold(None, |part, piece| hull(part, now.span(*piece..*piece + 1)))
    }

    fn list(&mut self, delta: TileDelta) {
        if delta.causes.is_vacant() {
            return;
        }
        let at = match (delta.after, delta.before) {
            (Some(new), _) => new.start,
            (None, Some(old)) => mapped(self.edits, old.start),
            (None, None) => return,
        };
        self.out.insert(
            (
                at,
                delta.after.is_some(),
                delta.before.map_or(0, |old| old.start),
            ),
            delta,
        );
    }

    /// A tile that is on one side alone.
    fn lone(&mut self, owner: OwnerId, old: Option<Bounds>, new: Option<Bounds>) {
        let was = old.and_then(|_| self.old.index_of(owner));
        let now = new.and_then(|_| self.new.index_of(owner));
        self.was.extend(was);
        self.now.extend(now);
        let mut causes = Causes::default().with(Cause::Structure);
        if touched(self.edits, old, new) {
            causes = causes.with(Cause::Text);
        }
        // No definition is another for a host that was not, or is no more.
        self.list(TileDelta {
            owner,
            before: old,
            after: new,
            touched: new,
            causes,
        });
    }

    /// A tile that is on both sides: at `was` before, and at `now`.
    fn pair(&mut self, was: usize, now: usize) {
        let fresh = self.now.insert(now);
        self.was.insert(was);
        if !fresh {
            return;
        }
        let _ = self.around(false, was);
        let _ = self.around(true, now);
        let (Some((from, left)), Some((to, rec))) = (self.old.record(was), self.new.record(now))
        else {
            return;
        };
        let Apart {
            mut causes,
            wide,
            shells,
        } = match (
            self.arounds.get(&(false, was)).and_then(Option::as_ref),
            self.arounds.get(&(true, now)).and_then(Option::as_ref),
        ) {
            (Some(before), Some(after)) => told(&self.old, was, &self.new, now, (before, after)),
            _ => Apart::default(),
        };
        if touched(self.edits, Some(from), Some(to)) {
            causes = causes.with(Cause::Text);
        }
        if self.referred(&left, &rec) {
            causes = causes.with(Cause::Reference);
        }
        if !causes.is_vacant() {
            self.other_now.insert(now);
        }
        // The part that reads otherwise: the whole tile where a container
        // around it or what it is to its neighbours is another, and else
        // its pieces that are not as they were, those an edit meets and
        // those that probed a definition that is another.
        let part = if wide {
            to
        } else {
            let mut part = rec.differs(&left);
            for edit in self.edits {
                if meets_or_abuts(edit.new_range, to) {
                    part = hull(part, rec.around(edit.new_range, to));
                }
            }
            let part = hull(part, self.probed(&rec)).unwrap_or(to);
            let part = match shells {
                // A block is where its node is, and the part is of pieces.
                Some((before, after)) => {
                    let part = shelled(part, (from, &before), (to, &after));
                    rec.snapped(part).unwrap_or(to)
                }
                None => part,
            };
            self.spread(&left, &rec, part).unwrap_or(to)
        };
        self.list(TileDelta {
            owner: rec.owner(),
            before: Some(from),
            after: Some(to),
            touched: Some(part),
            causes,
        });
    }

    /// The part of a tile (`now`, which was `was`) that reads otherwise,
    /// from `part`, with the pieces before and after it that read nodes
    /// of the text which are open across its ends, where what they read
    /// of those is another, and the pieces after it in raw text that it
    /// opens, where that is of another sort. A piece reads the fields of
    /// the nodes open where it starts of the pieces that opened them
    /// ([`Reader::heads`]), and those of the nodes open where it ends of
    /// the pieces that end them ([`Reader::tails`]): the summaries of the
    /// pieces find each (`O(log B)`), and no node is made of a piece that
    /// is not one of those that tell.
    fn spread(&self, was: &Part<'_>, now: &Part<'_>, part: Bounds) -> Option<Bounds> {
        let (old, new) = (&self.old.reader, &self.new.reader);
        let tree = &self.new.state.tree;
        let tile = now.pieces.clone();
        let (start, _) = tree.tile_at(tile.start)?;
        let (mut first, _, _) = tree.tile_at_byte(part.start.max(start))?;
        let (last, _, _) = tree.tile_at_byte(part.end.max(part.start + 1) - 1)?;
        let mut last = (last + 1).min(tile.end);
        first = first.clamp(tile.start, last - 1);
        let back = |piece: usize, end: bool| {
            if end {
                was.pieces.end - (tile.end - piece)
            } else {
                was.pieces.start + (piece - tile.start)
            }
        };
        // Which piece opens or ends a node that reads otherwise: the
        // stretch of a citation where the fields of the group are as they
        // were, and else the whole node, over the seams where pieces start
        // it again. Both are found by the levels of `Spans::spans`, which
        // `tails` and `heads` count by. A citation of an author in the
        // text is one key and its suffix: the whole of it reads otherwise.
        let stretch = |one: Option<&Node>, two: Option<&Node>| {
            matches!(
                (one.map(|node| &node.kind), two.map(|node| &node.kind)),
                (Some(Kind::Cite { .. }), Some(Kind::Cite { .. }))
            ) && one.map(|node| (&node.anchor, &node.attributes))
                == two.map(|node| (&node.anchor, &node.attributes))
                && !one.is_some_and(Node::of_author)
                && !two.is_some_and(Node::of_author)
        };
        while first > tile.start {
            let enter = tree
                .before::<Spans>(first)
                .map_or(0, |(sum, _, _)| sum.spans.opens) as usize;
            if enter == 0 {
                break;
            }
            let (ones, twos) = (
                old.tails(back(first, false), enter),
                new.tails(first, enter),
            );
            let mut to = first;
            for level in 0..enter {
                let (one, two) = (ones.get(level), twos.get(level));
                if one == two {
                    continue;
                }
                let found = if stretch(one, two) {
                    new.span_opener(first, level)
                } else {
                    new.whole_opener(first, level)
                };
                to = to.min(found.map_or(tile.start, |(piece, _)| piece.max(tile.start)));
            }
            if to == first {
                break;
            }
            first = to;
        }
        while last < tile.end {
            let Some((sum, raw, _)) = tree.before::<Spans>(last) else {
                break;
            };
            let exit = sum.spans.opens as usize;
            let mut to = last;
            if exit > 0 {
                let (ones, twos) = (old.heads(back(last, true), 0), new.heads(last, 0));
                for rank in 0..exit {
                    let (one, two) = (ones.get(rank), twos.get(rank));
                    if one == two {
                        continue;
                    }
                    let level = exit - 1 - rank;
                    let found = if stretch(one, two) {
                        new.span_closer(last - 1, level)
                    } else {
                        new.whole_closer(last - 1, level)
                    };
                    to = to.max(found.map_or(tile.end, |(piece, _)| (piece + 1).min(tile.end)));
                }
            }
            // A piece of a row reads its cells in the columns that the
            // cells before it tell ([`TileTree::cells_before`]): where
            // those are another, the rest of the row reads otherwise, up
            // to the end of its line.
            let row = tree
                .tile_at(last)
                .filter(|(_, rec)| rec.entry_state.mid_row());
            if let Some((start, _)) =
                row.filter(|_| tree.cells_before(last) != old.tree.cells_before(back(last, true)))
            {
                let end = new.text.next_line_end(start);
                let found = tree.tile_at_byte(end.max(start + 1) - 1);
                to = to.max(found.map_or(tile.end, |(piece, ..)| (piece + 1).min(tile.end)));
            }
            if raw {
                let sort = |reader: &Reader<'_>, piece: usize| {
                    let opener = reader.raw_opener(piece)?;
                    reader.tree.tile_at(opener)?.1.raw_sort()
                };
                if sort(old, back(last, true)) != sort(new, last) {
                    let found = new.raw_closer(last - 1);
                    to = to.max(found.map_or(tile.end, |piece| (piece + 1).min(tile.end)));
                }
            }
            if to == last {
                break;
            }
            last = to;
        }
        now.span(first..last)
    }

    /// The tiles of the other side that hold bytes of each of `tiles`,
    /// tiles of a side. A piece that the transaction tells of nothing is
    /// of another tile where a piece that it does tell of holds it, or
    /// lets it go: raw text that opens holds the lines up to its end as
    /// they were read.
    fn across(&self, fresh: bool, tiles: &BTreeSet<usize>) -> Vec<usize> {
        let (here, there) = (self.half(fresh), self.half(!fresh));
        let mut out = Vec::new();
        for tile in tiles {
            let Some((bounds, _)) = here.record(*tile) else {
                continue;
            };
            let (start, end) = if fresh {
                (
                    unmapped(self.edits, bounds.start),
                    unmapped(self.edits, bounds.end),
                )
            } else {
                (
                    mapped(self.edits, bounds.start),
                    mapped(self.edits, bounds.end),
                )
            };
            if let (Some(from), Some(to)) = (there.tile_at(start), there.tile_at(end.max(1) - 1)) {
                out.extend(from..=to);
            }
        }
        out
    }

    fn half(&self, fresh: bool) -> &Half<'_> {
        if fresh {
            &self.new
        } else {
            &self.old
        }
    }

    /// The tile at `tile` of a side on the other side, when it is on both.
    fn other(&self, fresh: bool, tile: usize) -> Option<(usize, usize)> {
        let (_, rec) = self.half(fresh).record(tile)?;
        let far = self.half(!fresh).index_of(rec.owner())?;
        Some(if fresh { (far, tile) } else { (tile, far) })
    }

    /// Whether the tile at `tile` of a side is in `first..=last`, was not
    /// told of, and reads otherwise on the other side.
    fn tells(&mut self, fresh: bool, tile: Option<usize>, first: usize, last: usize) -> bool {
        let Some(tile) = tile.filter(|tile| (first..=last).contains(tile)) else {
            return false;
        };
        let told = if fresh {
            &self.told_now
        } else {
            &self.told_was
        };
        if told.contains(&tile) {
            return false;
        }
        let Some((was, now)) = self.other(fresh, tile) else {
            return false;
        };
        self.pair(was, now);
        self.other_now.contains(&now)
    }

    /// Where the container at `bounds` of a side, which the tile at
    /// `tile` of that side is in, is on the other side, when it has other
    /// fields of its own there: the fields that each tile of the
    /// container shows. A container that an edit parts is two on the
    /// other side, and each tile is in one of them.
    fn recast(&mut self, fresh: bool, tile: usize, bounds: Bounds) -> Option<Bounds> {
        let (was, now) = self.other(fresh, tile)?;
        let _ = self.around(false, was);
        let _ = self.around(true, now);
        let (before, after) = (
            self.arounds.get(&(false, was)).and_then(Option::as_ref)?,
            self.arounds.get(&(true, now)).and_then(Option::as_ref)?,
        );
        let (here, there) = if fresh {
            (after, before)
        } else {
            (before, after)
        };
        let at = here.heads.iter().position(|head| head.bounds == bounds)?;
        let (one, two) = (&here.heads[at].shown, &there.heads.get(at)?.shown);
        (here.heads.len() == there.heads.len()
            && (one.shell != two.shell || one.closed != two.closed))
            .then(|| there.heads[at].bounds)
    }

    /// Look at the tiles `first..=last` of a side, which are in a
    /// container that has other fields where it is on the other side
    /// (`cast`). A tile that is as it was and in the container there,
    /// with the tile before it and the tile after it as they were, reads
    /// otherwise by those fields alone: it is listed so when nothing else
    /// lists it, with no look at what is around it. The tiles are walked
    /// once, with those of the other side beside them.
    fn sweep(&mut self, fresh: bool, (first, last): (usize, usize), cast: &[Bounds]) {
        let mut seen: Vec<Swept> = Vec::with_capacity(last + 1 - first);
        {
            let (here, there) = (self.half(fresh), self.half(!fresh));
            let told = if fresh {
                &self.told_now
            } else {
                &self.told_was
            };
            let Some((from, part)) = here.record(first) else {
                return;
            };
            let mut pieces = here.state.tree.records(part.pieces.start);
            let mut raw = here.state.tree.raw_at(part.pieces.start);
            // How much nodes of the text are open: none where a tile
            // starts.
            let mut open = 0;
            let mut at = from.start;
            // The walk of the other side: its pieces from a tile on,
            // that tile, and where it starts.
            let mut far = None;
            let mut own: Vec<&Arc<TileRecord>> = Vec::new();
            for tile in first..=last {
                own.clear();
                let mut size = 0;
                for piece in pieces.by_ref() {
                    size += piece.tile_bytes;
                    own.push(piece);
                    let (ends, left) = piece.ends_of(raw, open);
                    raw = piece.cached_stats.flows(raw);
                    open = left;
                    if ends {
                        break;
                    }
                }
                let Some(head) = own.first() else {
                    break;
                };
                let bounds = Bounds::new(at, at + size);
                at += size;
                if told.contains(&tile) {
                    far = None;
                    seen.push(Swept {
                        bounds,
                        owner: head.owner_id,
                        same: None,
                    });
                    continue;
                }
                if far.is_none() {
                    far = there.index_of(head.owner_id).and_then(|index| {
                        let (bounds, part) = there.record(index)?;
                        let others = there.state.tree.records(part.pieces.start);
                        Some((others, index, bounds.start))
                    });
                }
                let same = far.as_mut().and_then(|(others, index, start)| {
                    let same = own
                        .iter()
                        .all(|piece| others.next().is_some_and(|other| Arc::ptr_eq(other, piece)));
                    same.then(|| {
                        let found = (*index, Bounds::new(*start, *start + size));
                        *index += 1;
                        *start += size;
                        found
                    })
                });
                if same.is_none() {
                    far = None;
                }
                seen.push(Swept {
                    bounds,
                    owner: head.owner_id,
                    same,
                });
            }
        }
        let next = |one: usize, two: usize| {
            matches!(
                (seen[one].same, seen[two].same),
                (Some((was, _)), Some((now, _))) if was + 1 == now
            )
        };
        for (index, each) in seen.iter().enumerate() {
            let tile = first + index;
            let between = index > 0
                && index + 1 < seen.len()
                && next(index - 1, index)
                && next(index, index + 1);
            let held = |(_, other): &(usize, Bounds)| {
                cast.iter()
                    .any(|bounds| bounds.start <= other.start && other.end <= bounds.end)
            };
            match each.same.filter(|same| between && held(same)) {
                Some((far, other)) => {
                    let (now, before, after) = if fresh {
                        (tile, other, each.bounds)
                    } else {
                        (far, each.bounds, other)
                    };
                    self.swept.push((now, each.owner, before, after));
                }
                None => {
                    if let Some((was, now)) = self.other(fresh, tile) {
                        self.pair(was, now);
                    }
                }
            }
        }
    }

    /// The tiles that read otherwise through the tile at `tile`, which
    /// changed: those of each container it is in, when a tile next to it
    /// tells that the container is another, and an identifier line after
    /// it. What a tile reads of a container is of the whole container, of
    /// the share of it before the tile, or of the fence at its other end:
    /// so of a run of changed tiles the tile before it and the tile after
    /// it tell of each tile between the fences, and the tiles of the
    /// fences tell of each other.
    fn reach(&mut self, fresh: bool, tile: usize) {
        let heads: Vec<Bounds> = self
            .around(fresh, tile)
            .map(|around| around.heads.iter().map(|head| head.bounds).collect())
            .unwrap_or_default();
        for bounds in heads {
            if bounds.end <= bounds.start || self.held.contains(&(fresh, bounds.start, bounds.end))
            {
                continue;
            }
            let here = self.half(fresh);
            let (Some(first), Some(mut last)) =
                (here.tile_at(bounds.start), here.tile_at(bounds.end - 1))
            else {
                continue;
            };
            let close = last;
            // The blank lines after a container, and the identifier line
            // that names it, are in it too.
            while self.holds_at(fresh, last + 1, bounds) {
                last += 1;
            }
            let near = [
                tile.checked_sub(1),
                Some(tile + 1),
                Some(first),
                Some(close),
            ];
            if !near
                .into_iter()
                .any(|each| self.tells(fresh, each, first, last))
            {
                continue;
            }
            self.held.insert((fresh, bounds.start, bounds.end));
            let cast: Vec<Bounds> = [tile, first, close]
                .into_iter()
                .filter_map(|each| self.recast(fresh, each, bounds))
                .collect();
            if cast.is_empty() {
                for each in first..=last {
                    if let Some((was, now)) = self.other(fresh, each) {
                        self.pair(was, now);
                    }
                }
            } else {
                self.sweep(fresh, (first, last), &cast);
            }
        }
        if self.half(fresh).names(tile + 1) {
            if let Some((was, now)) = self.other(fresh, tile + 1) {
                self.pair(was, now);
            }
        }
    }
}

/// The changed tiles of the transaction from `old` to `new`, of which the
/// transaction tells `effects`: `kept` tells whether a tile can be as it
/// was.
fn altered_tiles(
    old: &DriverState,
    new: &DriverState,
    effects: &Effects,
    kept: bool,
) -> Vec<TileDelta> {
    let mut finder = Finder {
        old: Half::new(old),
        new: Half::new(new),
        edits: &effects.text_edits,
        was: BTreeSet::new(),
        now: BTreeSet::new(),
        told_was: BTreeSet::new(),
        told_now: BTreeSet::new(),
        other_now: BTreeSet::new(),
        held: BTreeSet::new(),
        hit_was: BTreeSet::new(),
        hit_now: BTreeSet::new(),
        arounds: BTreeMap::new(),
        swept: Vec::new(),
        out: BTreeMap::new(),
    };
    // The tiles that the pieces the transaction tells of are of.
    let both = effects
        .replaced
        .iter()
        .map(|(owner, _, _)| owner)
        .chain(effects.remote.iter().map(|(owner, _)| owner));
    let mut before: BTreeSet<usize> = BTreeSet::new();
    let mut after: BTreeSet<usize> = BTreeSet::new();
    let went = effects.removed.iter().map(|(owner, _)| owner);
    let came = effects.inserted.iter().map(|(owner, _)| owner);
    for owner in went.chain(both.clone()) {
        if let Some((piece, _)) = finder.old.piece(*owner) {
            finder.hit_was.insert(piece);
            before.extend(finder.old.state.tree.tile_of(piece));
        }
    }
    for owner in came.chain(both) {
        if let Some((piece, _)) = finder.new.piece(*owner) {
            finder.hit_now.insert(piece);
            after.extend(finder.new.state.tree.tile_of(piece));
        }
    }
    // The pieces of a tile that the transaction tells of can be of other
    // tiles on the other side: lines that a node of the text spans, or
    // that raw text holds, are one tile. Each tile there that holds bytes
    // of the tile is looked at.
    let (was, now) = (finder.across(false, &before), finder.across(true, &after));
    before.extend(now);
    after.extend(was);
    // A tile is on both sides when its first piece is whose it was.
    for (fresh, tiles) in [(false, before), (true, after)] {
        for tile in tiles {
            let Some((bounds, part)) = finder.half(fresh).record(tile) else {
                continue;
            };
            let owner = part.owner();
            match (finder.other(fresh, tile), fresh) {
                (Some((was, now)), _) => finder.pair(was, now),
                (None, true) => finder.lone(owner, None, Some(bounds)),
                (None, false) => finder.lone(owner, Some(bounds), None),
            }
        }
    }
    if kept {
        let was: Vec<usize> = finder.was.iter().copied().collect();
        let now: Vec<usize> = finder.now.iter().copied().collect();
        finder.told_was = was.iter().copied().collect();
        finder.told_now = now.iter().copied().collect();
        for tile in was {
            finder.reach(false, tile);
        }
        for tile in now {
            finder.reach(true, tile);
        }
    }
    // A tile that was swept and not looked at reads otherwise by the
    // fields of a container alone. The tiles are listed in their order,
    // as those that were looked at are.
    let Finder {
        now,
        mut swept,
        out,
        ..
    } = finder;
    swept.retain(|(tile, ..)| !now.contains(tile));
    // Each side swept its tiles in order: the two runs are merged.
    swept.sort_by_key(|(tile, ..)| *tile);
    swept.dedup_by_key(|(tile, ..)| *tile);
    let mut rest = swept.into_iter().peekable();
    let mut tiles = Vec::with_capacity(out.len() + rest.len());
    let whole = |(_, owner, before, after): (usize, OwnerId, Bounds, Bounds)| TileDelta {
        owner,
        before: Some(before),
        after: Some(after),
        touched: Some(after),
        causes: Causes::default().with(Cause::Container),
    };
    for ((at, here, _), delta) in out {
        while let Some(each) = rest.next_if(|(_, _, _, after)| (after.start, true) < (at, here)) {
            tiles.push(whole(each));
        }
        tiles.push(delta);
    }
    tiles.extend(rest.map(whole));
    tiles
}

/// The transaction itself: the new state, and what was read again.
#[allow(clippy::too_many_lines)]
fn transact(
    input: CommitInput<'_>,
    ids: &mut IdSource,
    switches: FaultSwitch,
) -> (DriverState, Effects, Counters) {
    let CommitInput {
        prior,
        new_text,
        pos_map,
        old_profile,
        new_profile,
    } = input;
    let mut counters = Counters::default();
    let new_len = new_text.len_bytes();
    let doc_span_end = compute_doc_span_end(&new_text);

    // Handle profile switch or empty old/new document cleanly.
    if old_profile.id() != new_profile.id() {
        counters.full_fallbacks += 1;
        counters
            .fallback_reasons
            .push(FallbackReason::ProfileSwitch);
        let mut relations = RelationIndex::default();
        let mut removed_owners = Vec::new();
        for (old_start, rec) in prior.tree.iter_tiles() {
            removed_owners.push((
                rec.owner_id,
                Bounds::new(old_start, old_start + rec.tile_bytes),
            ));
        }
        let (rebuilt, sub_counters) = rebuild_all_on_text(
            new_text,
            doc_span_end,
            new_profile,
            &mut relations,
            ids,
            switches,
        );
        add_sub_counters(&mut counters, &sub_counters);
        let mut inserted_owners = Vec::new();
        for (new_start, rec) in rebuilt.tree.iter_tiles() {
            inserted_owners.push((
                rec.owner_id,
                Bounds::new(new_start, new_start + rec.tile_bytes),
            ));
        }
        let diff = Effects {
            text_edits: pos_map.edits,
            removed: removed_owners,
            inserted: inserted_owners,
            ..Effects::default()
        };
        return (rebuilt, diff, counters);
    }

    if new_len == 0 {
        let mut removed_owners = Vec::new();
        for (old_start, rec) in prior.tree.iter_tiles() {
            removed_owners.push((
                rec.owner_id,
                Bounds::new(old_start, old_start + rec.tile_bytes),
            ));
        }
        counters.ran_to_eof = true;
        let state = DriverState {
            text: new_text,
            tree: TileTree::default(),
            relations: RelationIndex::default(),
            doc_span_end: 0,
            _sealed: (),
        };
        let diff = Effects {
            text_edits: pos_map.edits,
            removed: removed_owners,
            ..Effects::default()
        };
        return (state, diff, counters);
    }

    let old_tile_count = prior.tree.piece_count();
    if old_tile_count == 0 {
        let mut relations = RelationIndex::default();
        let (rebuilt, sub_counters) = rebuild_all_on_text(
            new_text,
            doc_span_end,
            new_profile,
            &mut relations,
            ids,
            switches,
        );
        add_sub_counters(&mut counters, &sub_counters);
        let mut inserted_owners = Vec::new();
        for (new_start, rec) in rebuilt.tree.iter_tiles() {
            inserted_owners.push((
                rec.owner_id,
                Bounds::new(new_start, new_start + rec.tile_bytes),
            ));
        }
        let diff = Effects {
            text_edits: pos_map.edits,
            inserted: inserted_owners,
            ..Effects::default()
        };
        return (rebuilt, diff, counters);
    }

    // Step 2: Map edits to initial rescan windows over `prior.tree`.
    let (windows, told, known) =
        build_rescan_windows(prior, &new_text, &pos_map, new_profile, &mut counters);
    let mut pass = replace_tiles(
        prior,
        (new_text, &pos_map, doc_span_end),
        new_profile,
        (&windows, &known),
        ids,
        switches,
        &mut counters,
    );
    // A tile that the text told what it told it before is kept as it
    // was read, with how far the text was asked now.
    for (start, asks) in told {
        let now = pos_map.old_to_new(start, Side::Right);
        let (Some((_, was)), Some((tile, at, rec))) = (
            prior
                .tree
                .tile_at_byte(start)
                .map(|(_, _, rec)| (start, rec)),
            pass.state.tree.tile_at_byte(now),
        ) else {
            continue;
        };
        if at != now || !Arc::ptr_eq(was, rec) {
            continue;
        }
        let mut next = (**rec).clone();
        let far = asks.iter().map(Ask::far).max().unwrap_or(0);
        next.read_ahead_bytes = next
            .firm_ahead_bytes
            .max(far.saturating_sub(next.tile_bytes));
        next.asks = asks;
        pass.state.tree = pass.state.tree.replace_tile(tile, &Arc::new(next.summed()));
    }
    let (state, mut effects) = unite(pass, Some(prior), new_profile, ids, switches, &mut counters);
    effects.text_edits = pos_map.edits;
    (state, effects, counters)
}

/// One pass of a transaction: the tiles of `windows` of `prior` are read
/// again on the new text.
#[allow(clippy::too_many_lines)]
fn replace_tiles(
    prior: &DriverState,
    (new_text, pos_map, doc_span_end): (TextStore, &PositionMap, usize),
    new_profile: &DialectProfile,
    (windows, known): (&[RescanWindow], &Answers),
    ids: &mut IdSource,
    switches: FaultSwitch,
    counters: &mut Counters,
) -> Pass {
    let new_len = new_text.len_bytes();
    let old_tile_count = prior.tree.piece_count();
    // The tiles after the last edit tell of their lines still, as the
    // same profile read them.
    let (now, then) = pos_map
        .edits
        .last()
        .map_or((0, 0), |edit| (edit.new_range.end, edit.old_range.end));
    let was = Prior::of(&prior.tree, new_profile.id(), (now, then));
    let mut read: Vec<usize> = Vec::new();
    let mut stale: BTreeSet<usize> = BTreeSet::new();
    let mut fronts: Vec<usize> = Vec::new();
    let mut backs: Vec<(usize, usize)> = Vec::new();

    let mut pieces: Vec<BlockPiece> = Vec::new();
    let mut cur_new_pos = 0usize;
    let mut old_idx = 0usize;
    let mut win_cursor = 0usize;

    let mut removed_owners: Vec<(OwnerId, Bounds)> = Vec::new();
    let mut inserted_owners: Vec<(OwnerId, Bounds)> = Vec::new();
    let mut replaced_owners: Vec<(OwnerId, Bounds, Bounds)> = Vec::new();
    let mut removed_def_owners: Vec<OwnerId> = Vec::new();
    let mut added_def_owners: Vec<(OwnerId, OrderKey, Vec<DefRecord>)> = Vec::new();
    let mut relations = prior.relations.clone();

    let mut held_batches: Vec<(usize, Vec<HeldTile>)> = Vec::new();

    while win_cursor < windows.len() {
        let mut win_start = windows[win_cursor].start_tile;
        let mut win_stop = windows[win_cursor].stop_tile;
        let mut req_new_end = windows[win_cursor].req_new_end;
        win_cursor += 1;

        if win_start < old_idx {
            win_start = old_idx;
        }
        if win_start > old_idx {
            let count = win_start - old_idx;
            let before_len = pieces.len();
            prior
                .tree
                .collect_tile_range(old_idx, win_start, &mut pieces);
            for piece in &pieces[before_len..] {
                cur_new_pos += piece_bytes(piece);
            }
            counters.reused_blocks += count;
            old_idx = win_start;
        }

        let mut cur_cp = if old_idx == 0 {
            CheckpointState::doc_start(new_profile.id())
        } else {
            let (_, prev_rec) = prior.tree.tile_at(old_idx - 1).expect("predecessor tile");
            let mut st = prev_rec.exit_state.clone();
            st.at_doc_start = cur_new_pos == 0;
            st
        };

        let mut old_removed_in_win: Vec<(usize, Arc<TileRecord>)> = Vec::new();
        let mut raw_scanned_in_win: Vec<(usize, RawTile)> = Vec::new();

        loop {
            // The tiles that were where the window read are of it, and a
            // window that starts in those is one with it: its tiles are of
            // it too.
            loop {
                while old_idx < old_tile_count {
                    let (o_start, o_rec) = prior.tree.tile_at(old_idx).expect("valid old tile");
                    let shifted_o_start = pos_map.old_to_new(o_start, Side::Right);
                    if old_idx < win_stop || shifted_o_start < cur_new_pos {
                        old_removed_in_win.push((o_start, Arc::clone(o_rec)));
                        old_idx += 1;
                    } else {
                        break;
                    }
                }
                let met = win_cursor;
                while win_cursor < windows.len() && windows[win_cursor].start_tile <= old_idx {
                    win_stop = win_stop.max(windows[win_cursor].stop_tile);
                    req_new_end = req_new_end.max(windows[win_cursor].req_new_end);
                    win_cursor += 1;
                }
                if win_cursor == met {
                    break;
                }
            }

            if cur_new_pos >= new_len {
                while old_idx < old_tile_count {
                    let (o_start, o_rec) = prior.tree.tile_at(old_idx).expect("valid old tile");
                    old_removed_in_win.push((o_start, Arc::clone(o_rec)));
                    old_idx += 1;
                }
                counters.ran_to_eof = true;
                break;
            }

            let can_splice =
                if switches.no_reuse || cur_new_pos < req_new_end || old_idx >= old_tile_count {
                    false
                } else {
                    let (o_start, o_rec) = prior.tree.tile_at(old_idx).expect("valid old tile");
                    let shifted_start = pos_map.old_to_new(o_start, Side::Right);
                    shifted_start == cur_new_pos
                        && o_rec.entry_state == cur_cp
                        && !(o_rec.built_at_eof && cur_new_pos + o_rec.tile_bytes < new_len)
                };

            if can_splice {
                backs.push((cur_new_pos, old_idx));
                break;
            }

            // Where the line here was cut before, as far on as a piece
            // of it can end.
            let span = switches.prose_span.unwrap_or(PROSE_SPAN);
            let kept: Vec<usize> = (old_idx..old_tile_count)
                .filter_map(|at| {
                    let (start, rec) = prior.tree.tile_at(at)?;
                    // A piece that starts in a line: in its text, or at a
                    // border of a row.
                    let cut = rec.entry_state.pos == LinePos::MidLine;
                    Some((pos_map.old_to_new(start, Side::Right), cut))
                })
                .skip_while(|(moved, _)| *moved <= cur_new_pos)
                .take_while(|(moved, cut)| *cut && *moved <= cur_new_pos + most_piece(span))
                .map(|(moved, _)| moved - cur_new_pos)
                .collect();
            let raw = scan_tile_at(
                &new_text,
                new_profile,
                (
                    cur_new_pos,
                    0,
                    &kept,
                    (known.get(&cur_new_pos).map_or(&[], Vec::as_slice), was),
                ),
                &cur_cp,
                switches,
                counters,
            );
            cur_cp = raw.exit_state.clone();
            cur_cp.at_doc_start = false;
            let start_at = cur_new_pos;
            cur_new_pos += raw.tile_bytes;
            read.push(start_at);
            raw_scanned_in_win.push((start_at, raw));
        }

        // A tile of the window that is read again as it was kept, the
        // record that it was, where it is among the others: what changed
        // is in the stretches between such tiles.
        let mut same: Vec<Option<usize>> = vec![None; raw_scanned_in_win.len()];
        if !switches.no_reuse {
            let mut old_at = 0;
            for (new_at, (t_start, raw)) in raw_scanned_in_win.iter().enumerate() {
                let moved = |at: usize| pos_map.old_to_new(old_removed_in_win[at].0, Side::Right);
                while old_at < old_removed_in_win.len() && moved(old_at) < *t_start {
                    old_at += 1;
                }
                let mut at = old_at;
                while at < old_removed_in_win.len() && moved(at) == *t_start {
                    let (o_start, ref o_rec) = old_removed_in_win[at];
                    if is_identical_reused_tile(pos_map, o_start, o_rec, *t_start, raw) {
                        same[new_at] = Some(at);
                        old_at = at + 1;
                        break;
                    }
                    at += 1;
                }
            }
        }

        let mut left_key = last_piece_order_key(&pieces).or_else(|| {
            if win_start > 0 {
                prior
                    .tree
                    .tile_at(win_start - 1)
                    .map(|(_, r)| r.order_key.clone())
            } else {
                None
            }
        });
        let after_key = if old_idx < old_tile_count {
            prior
                .tree
                .tile_at(old_idx)
                .map(|(_, r)| r.order_key.clone())
        } else {
            None
        };

        // The stretches: the tiles that were, the tiles that are, and the
        // tile that kept after them. Where one that has tiles starts is
        // told.
        let mut stretches: Vec<Stretch> = Vec::new();
        let mut olds = 0;
        let mut news = Vec::new();
        let first_old = old_idx - old_removed_in_win.len();
        for (item, same) in raw_scanned_in_win.into_iter().zip(same) {
            if news.is_empty() && same.is_none_or(|at| olds < at) {
                fronts.push(item.0);
            }
            match same {
                None => news.push(item),
                Some(at) => {
                    backs.push((item.0, first_old + at));
                    // The tile reads the same, and what it read to do so
                    // is what was read now.
                    let old = &old_removed_in_win[at].1;
                    let ahead = item.1.read_ahead_bytes;
                    let firm = item.1.firm_ahead_bytes;
                    let asks = item.1.asks;
                    let kept = if old.read_ahead_bytes == ahead
                        && old.firm_ahead_bytes == firm
                        && old.asks.is_empty()
                        && asks.is_empty()
                    {
                        Arc::clone(old)
                    } else {
                        let mut rec = (**old).clone();
                        rec.read_ahead_bytes = ahead;
                        rec.firm_ahead_bytes = firm;
                        rec.asks = asks;
                        Arc::new(rec.summed())
                    };
                    stretches.push(Stretch {
                        olds: olds..at,
                        news: core::mem::take(&mut news),
                        kept: Some(kept),
                    });
                    olds = at + 1;
                }
            }
        }
        if news.is_empty() && olds < old_removed_in_win.len() {
            fronts.push(cur_new_pos);
        }
        stretches.push(Stretch {
            olds: olds..old_removed_in_win.len(),
            news,
            kept: None,
        });

        for stretch in stretches {
            let went = &old_removed_in_win[stretch.olds];
            let right_key = stretch
                .kept
                .as_ref()
                .map(|rec| rec.order_key.clone())
                .or_else(|| after_key.clone());
            let new_ord_list =
                OrderKey::between(left_key.as_ref(), right_key.as_ref(), stretch.news.len());

            let mut reusable_old_hosts: ReusableMap = BTreeMap::new();
            let mut all_old_hosts: Vec<HostId> = Vec::new();
            for (o_start, o_rec) in went {
                removed_def_owners.push(o_rec.owner_id);
                for h in &o_rec.hosts {
                    all_old_hosts.push(h.host_id);
                    if let (Some(first_p), Some(last_p)) =
                        (h.rel_pieces.first(), h.rel_pieces.last())
                    {
                        let abs_old = Bounds::new(o_start + first_p.start, o_start + last_p.end);
                        if !old_bounds_touched(pos_map, abs_old) {
                            let abs_new_start = pos_map.old_to_new(abs_old.start, Side::Right);
                            let abs_new_end = abs_new_start + (abs_old.end - abs_old.start);
                            reusable_old_hosts.insert(
                                (abs_new_start, abs_new_end, first_p.start, h.in_table_cell),
                                (
                                    h.host_id,
                                    Arc::clone(&h.data),
                                    h.rel_pieces.as_slice(),
                                    host_seams(
                                        seams(&o_rec.entry_state, &o_rec.exit_state),
                                        &h.rel_pieces,
                                        o_rec.tile_bytes,
                                    ),
                                ),
                            );
                        }
                    }
                }
            }

            let pairs = pair_in_place(
                &went
                    .iter()
                    .map(|(start, rec)| {
                        Bounds::new(
                            pos_map.start_now(*start),
                            pos_map.old_to_new(start + rec.tile_bytes, Side::Left),
                        )
                    })
                    .collect::<Vec<_>>(),
                &stretch
                    .news
                    .iter()
                    .map(|(start, raw)| Bounds::new(*start, start + raw.tile_bytes))
                    .collect::<Vec<_>>(),
            );
            let mut paired = vec![false; went.len()];
            let mut kept_hosts = BTreeSet::new();
            let mut held_tiles = Vec::with_capacity(stretch.news.len());

            for (((t_start, raw), ord_key), pair) in
                stretch.news.into_iter().zip(new_ord_list).zip(pairs)
            {
                let owner_id = if let Some(at) = pair {
                    paired[at] = true;
                    let (o_start, ref o_rec) = went[at];
                    replaced_owners.push((
                        o_rec.owner_id,
                        Bounds::new(o_start, o_start + o_rec.tile_bytes),
                        Bounds::new(t_start, t_start + raw.tile_bytes),
                    ));
                    o_rec.owner_id
                } else {
                    let fresh = ids.alloc_owner();
                    inserted_owners.push((fresh, Bounds::new(t_start, t_start + raw.tile_bytes)));
                    fresh
                };

                if !raw.defs.is_empty() {
                    added_def_owners.push((owner_id, ord_key.clone(), raw.defs.clone()));
                }

                let mut slots = Vec::with_capacity(raw.raw_hosts.len());
                for rh in &raw.raw_hosts {
                    let reused = if let (Some(fp), Some(lp)) =
                        (rh.rel_pieces.first(), rh.rel_pieces.last())
                    {
                        // What was read of a host holds of it when each of
                        // its pieces is where it was in its tile, and the
                        // tile is cut in its lines as it was: a line of it
                        // that starts elsewhere is another text.
                        let cut = host_seams(
                            seams(&raw.entry_state, &raw.exit_state),
                            &rh.rel_pieces,
                            raw.tile_bytes,
                        );
                        reusable_old_hosts
                            .remove(&(
                                t_start + fp.start,
                                t_start + lp.end,
                                fp.start,
                                rh.in_table_cell,
                            ))
                            .filter(|(_, data, pieces, was)| {
                                *pieces == rh.rel_pieces.as_slice()
                                    && *was == cut
                                    && Told::around(data).is_none()
                            })
                            .map(|(hid, data, _, _)| (hid, data))
                    } else {
                        None
                    };

                    if let Some((hid, data)) = reused {
                        kept_hosts.insert(hid);
                        counters.reused_inlines += 1;
                        slots.push(HeldSlot::Reused(InlineHostSlot {
                            host_id: hid,
                            head_event_idx: rh.head_event_idx,
                            in_table_cell: rh.in_table_cell,
                            rel_pieces: rh.rel_pieces.clone(),
                            data,
                        }));
                    } else {
                        let hid = ids.alloc_host();
                        slots.push(HeldSlot::Stale {
                            host_id: hid,
                            head_event_idx: rh.head_event_idx,
                            in_table_cell: rh.in_table_cell,
                            rel_pieces: rh.rel_pieces.clone(),
                        });
                    }
                }

                relations.put_owner_order(owner_id, ord_key.clone());
                held_tiles.push(HeldTile {
                    owner_id,
                    order_key: ord_key,
                    new_start: t_start,
                    raw,
                    slots,
                });
            }

            for ((o_start, o_rec), _) in went.iter().zip(paired).filter(|(_, paired)| !paired) {
                relations.drop_owner_order(o_rec.owner_id);
                removed_owners.push((
                    o_rec.owner_id,
                    Bounds::new(*o_start, o_start + o_rec.tile_bytes),
                ));
            }

            for hid in all_old_hosts {
                if !kept_hosts.contains(&hid) {
                    relations.withdraw_host(hid);
                }
            }

            if !held_tiles.is_empty() {
                let slot_idx = pieces.len();
                pieces.push(BlockPiece::Records(Vec::new()));
                held_batches.push((slot_idx, held_tiles));
            }

            if let Some(rec) = stretch.kept {
                counters.reused_blocks += 1;
                left_key = Some(rec.order_key.clone());
                pieces.push(BlockPiece::Records(vec![rec]));
            }
        }
    }

    if old_idx < old_tile_count {
        let count = old_tile_count - old_idx;
        prior
            .tree
            .collect_tile_range(old_idx, old_tile_count, &mut pieces);
        counters.reused_blocks += count;
    }

    // Step 3 & 4: Update RelationIndex atomically across the whole batch.
    let outcome = if !removed_def_owners.is_empty() || !added_def_owners.is_empty() {
        relations.update_batch(&removed_def_owners, &added_def_owners)
    } else {
        crate::session::index::IndexOutcome::default()
    };
    counters.semantic_key_count += outcome.touched_key_count;
    counters.index_updates += outcome.mutation_count;

    // Step 5 & 6: Resolve direct stale hosts and remote presence-invalidated hosts inside held tiles.
    let mut handled_remote: BTreeSet<HostId> = BTreeSet::new();
    let mut tile_buf = Vec::new();

    for (piece_idx, batch) in held_batches {
        let mut built_recs = Vec::with_capacity(batch.len());
        for pt in batch {
            tile_buf.clear();
            new_text.read_into(
                Bounds::new(pt.new_start, pt.new_start + pt.raw.tile_bytes),
                &mut tile_buf,
            );
            let at_doc_end = pt.new_start + pt.raw.tile_bytes == new_len;
            let mut hosts = Vec::with_capacity(pt.slots.len());

            for slot in pt.slots {
                match slot {
                    HeldSlot::Reused(mut prior_slot) => {
                        if outcome.presence_hosts.contains(&prior_slot.host_id) {
                            handled_remote.insert(prior_slot.host_id);
                            counters.remote_hosts += 1;
                            counters.reused_inlines = counters.reused_inlines.saturating_sub(1);
                            let host_env = HostEnv {
                                tile_bytes: &tile_buf,
                                block_events: &pt.raw.block_events,
                                profile: new_profile,
                                relations: &relations,
                                seams: seams(&pt.raw.entry_state, &pt.raw.exit_state),
                            };
                            let data = run_inline_host(
                                &host_env,
                                prior_slot.head_event_idx,
                                prior_slot.in_table_cell,
                                (&prior_slot.rel_pieces, Told::default()),
                                counters,
                            );
                            let stored = filter_probes(&data.probed_defs, &relations, switches);
                            relations.record_host_probes(
                                prior_slot.host_id,
                                pt.order_key.clone(),
                                stored,
                            );
                            prior_slot.data = data;
                        } else if !prior_slot.data.probed_defs.is_empty() {
                            relations.update_host_order(prior_slot.host_id, &pt.order_key);
                        }
                        hosts.push(prior_slot);
                    }
                    HeldSlot::Stale {
                        host_id,
                        head_event_idx,
                        in_table_cell,
                        rel_pieces,
                    } => {
                        let host_env = HostEnv {
                            tile_bytes: &tile_buf,
                            block_events: &pt.raw.block_events,
                            profile: new_profile,
                            relations: &relations,
                            seams: seams(&pt.raw.entry_state, &pt.raw.exit_state),
                        };
                        let data = run_inline_host(
                            &host_env,
                            head_event_idx,
                            in_table_cell,
                            (&rel_pieces, Told::default()),
                            counters,
                        );
                        let stored = filter_probes(&data.probed_defs, &relations, switches);
                        relations.record_host_probes(host_id, pt.order_key.clone(), stored);
                        hosts.push(InlineHostSlot {
                            host_id,
                            head_event_idx,
                            in_table_cell,
                            rel_pieces,
                            data,
                        });
                    }
                }
            }

            let rel_items = compile_block_record(
                &pt.raw.block_events,
                (&hosts, None),
                &tile_buf,
                at_doc_end,
                new_profile,
                (&pt.raw.entry_state, pt.raw.kept_depth, &pt.raw.exit_state),
            );
            counters.created_blocks += 1;

            let rec = TileRecord {
                owner_id: pt.owner_id,
                order_key: pt.order_key,
                tile_bytes: pt.raw.tile_bytes,
                read_ahead_bytes: pt.raw.read_ahead_bytes,
                firm_ahead_bytes: pt.raw.firm_ahead_bytes,
                asks: pt.raw.asks,
                entry_state: pt.raw.entry_state,
                exit_state: pt.raw.exit_state,
                pre_cut_containers: pt.raw.pre_cut_containers,
                kept_depth: pt.raw.kept_depth,
                held_depth: pt.raw.held_depth,
                ended_with_blank: pt.raw.ended_with_blank,
                tail_blank_quotes: pt.raw.tail_blank_quotes,
                built_at_eof: pt.raw.built_at_eof,
                row_cells: pt.raw.row_cells,
                defs: pt.raw.defs,
                block_events: pt.raw.block_events,
                hosts,
                rel_items: Arc::new(rel_items),
                alone: None,
                cached_stats: TileStats::default(),
            };
            built_recs.push(Arc::new(rec.summed()));
        }
        pieces[piece_idx] = BlockPiece::Records(built_recs);
    }

    let mut tree = TileTree::assemble(pieces);

    // The hosts in the tiles that were kept which a definition reached
    // (`O(k log B)` by the order of each).
    let left_presence: BTreeSet<HostId> = outcome
        .presence_hosts
        .difference(&handled_remote)
        .copied()
        .collect();
    let reached = reach(
        (&mut tree, &mut relations, &new_text),
        (&left_presence, &outcome.value_hosts),
        new_profile,
        switches,
        counters,
    );
    read.extend(reached.read);
    stale.extend(reached.stale);
    let semantic_owners = reached.owners;

    Pass {
        state: DriverState {
            text: new_text,
            tree,
            relations,
            doc_span_end,
            _sealed: (),
        },
        effects: Effects {
            text_edits: Vec::new(),
            removed: removed_owners,
            inserted: inserted_owners,
            replaced: replaced_owners,
            remote: semantic_owners,
        },
        read,
        stale,
        fronts,
        backs,
    }
}

/// The lines of a paragraph in a tile, as the tile has them.
#[derive(Clone, Copy)]
struct ProseAt {
    /// Which item of the tile they are, and the depth of their scope.
    item: usize,
    depth: usize,
    resumed: bool,
    open: bool,
    ends: SpanEnds,
    /// What they show where raw text holds them as they are written.
    bare: u64,
}

/// The lines of a paragraph that `rec` holds, when it holds lines of one
/// that has lines in other tiles.
fn prose_of(rec: &TileRecord) -> Option<ProseAt> {
    let mut depth = rec.entry_state.depth();
    for (item, each) in rec.rel_items.iter().enumerate() {
        match each {
            TileItem::Open(_) => depth += 1,
            TileItem::Close(_) => depth = depth.saturating_sub(1),
            TileItem::Node(TileNode::Leaf {
                resumed,
                open,
                lines: LeafLines::Text { ends, bare, .. },
                ..
            }) => {
                return Some(ProseAt {
                    item,
                    depth,
                    resumed: *resumed,
                    open: *open,
                    ends: *ends,
                    bare: *bare,
                });
            }
            _ => {}
        }
    }
    None
}

/// Whether raw text that is open where the piece `tile` starts holds the
/// lines that the piece starts with as they are written: lines that were
/// read as text, and are kept so ([`TileRecord::veiled`]).
fn veiled(tree: &TileTree, tile: usize) -> bool {
    tree.tile_at(tile)
        .is_some_and(|(_, rec)| rec.veiled().is_some())
        && tree.raw_at(tile)
}

/// The lines of a paragraph that the piece `tile` holds, as they are where
/// the piece is: lines that raw text holds as written offer nothing, and
/// show what their bytes do.
fn prose_at(tree: &TileTree, tile: usize) -> Option<ProseAt> {
    let (_, rec) = tree.tile_at(tile)?;
    let mut prose = prose_of(rec)?;
    if veiled(tree, tile) {
        prose.ends = SpanEnds {
            offers: 0,
            shows: prose.bare,
        };
    }
    Some(prose)
}

/// The raw text of a paragraph that is open where the piece `tile`
/// starts: what it is, and what closes it. The last piece before that
/// leaves raw text open tells (`O(log B)`).
fn raw_in(tree: &TileTree, tile: usize) -> Option<(LexMode, u64)> {
    if !tree.raw_at(tile) {
        return None;
    }
    let from = Spot { tile, item: 0 };
    let opener = tree
        .run_back(from, |stats: &Spans| stats.shared.opens == 0)
        .stop?
        .0
        .tile;
    let (_, rec) = tree.tile_at(opener)?;
    let (_, host) = line_host(rec, prose_of(rec)?.item)?;
    Some((host.data.lex.1, host.data.opens?.1))
}

/// Whether the lines of a paragraph in `rec` hold no text of it: what
/// ends them is read with the line before them, as attributes on a line
/// of their own are.
fn leans(rec: &TileRecord) -> bool {
    rec.rel_items.iter().any(|item| match item {
        TileItem::Node(TileNode::Leaf {
            node,
            resumed,
            lines: LeafLines::Text { .. },
            ..
        }) => *resumed && !rec.hosts.iter().any(|host| hosted(node, host)),
        _ => false,
    })
}

/// A walk over the lines of one paragraph, whose scope is at `depth`.
#[derive(Clone, Copy)]
struct Lines<'a> {
    tree: &'a TileTree,
    depth: usize,
}

impl Lines<'_> {
    /// The stretch from `from` on of lines of the paragraph, and of what
    /// is in none of its scope's peers, as far as `fits` tells of the
    /// lines.
    fn ahead(&self, from: Spot, fits: impl Fn(&SpanRun) -> bool) -> Run<Loose> {
        self.ahead_in(from, |stats| fits(&stats.span))
    }

    /// The stretch from `from` on, likewise, as far as `fits` tells of
    /// what the lines sum up to.
    fn ahead_in(&self, from: Spot, fits: impl Fn(&Loose) -> bool) -> Run<Loose> {
        let entry = self.tree.depth_at(from);
        self.tree.run_ahead(from, |stats: &Loose| {
            let low = stats.balance.low_from(entry);
            stats.rests(low, self.depth) || (low == Some(self.depth) && fits(stats))
        })
    }

    /// The stretch before `before`, likewise.
    fn back(&self, before: Spot, fits: impl Fn(&SpanRun) -> bool) -> Run<Loose> {
        let exit = self.tree.depth_at(before);
        self.tree.run_back(before, |stats: &Loose| {
            let low = stats.balance.low_to(exit);
            stats.rests(low, self.depth) || (low == Some(self.depth) && fits(&stats.span))
        })
    }

    /// The first tile after `tile` whose lines of the paragraph show
    /// `sort`.
    fn shower(&self, tile: usize, sort: u64) -> Option<usize> {
        let from = Spot {
            tile: tile + 1,
            item: 0,
        };
        self.ahead(from, |span| span.lead_whole && span.lead & sort == 0)
            .stop
            .filter(|(_, stats)| stats.span.lead & sort != 0)
            .map(|(spot, _)| spot.tile)
    }

    /// The lines before `before` that show none of `sort`, and the item
    /// before them when that shows it. The first line of them is the one
    /// that shows it, or the first of the paragraph.
    fn since(&self, before: Spot, sort: u64) -> (Spot, Option<Spot>) {
        let run = self.back(before, |span| span.lead_whole && span.lead & sort == 0);
        match run.stop {
            Some((spot, stats)) if stats.span.lead & sort != 0 => (spot, Some(spot)),
            Some((spot, stats)) if stats.span.tail_whole => (spot, None),
            _ => (run.cut, None),
        }
    }

    /// Each tile from `from` to before the tile `end` whose lines of the
    /// paragraph offer `sort`, and whose host `fits`.
    fn offerers(
        &self,
        (from, end): (Spot, usize),
        sort: u64,
        fits: impl Fn(&InlineData) -> bool,
        out: &mut BTreeSet<usize>,
    ) {
        let mut from = from;
        loop {
            let run = self.ahead(from, |span| span.tail_whole && span.tail & sort == 0);
            let Some((spot, stats)) = run.stop else {
                return;
            };
            if spot.tile >= end || stats.span.tail & sort == 0 {
                return;
            }
            let host = self
                .tree
                .tile_at(spot.tile)
                .and_then(|(_, rec)| line_host(rec, spot.item));
            if host.is_some_and(|(_, host)| fits(&host.data)) {
                out.insert(spot.tile);
            }
            from = Spot {
                tile: spot.tile + 1,
                item: 0,
            };
        }
    }
}

/// The host of the lines of a paragraph in `rec`, which are its item
/// `item`, and which of its hosts that is.
fn line_host(rec: &TileRecord, item: usize) -> Option<(usize, &InlineHostSlot)> {
    let TileItem::Node(TileNode::Leaf {
        node,
        lines: LeafLines::Text { .. },
        ..
    }) = rec.rel_items.get(item)?
    else {
        return None;
    };
    rec.hosts
        .iter()
        .enumerate()
        .find(|(_, host)| hosted(node, host))
}

/// What the text after a tile makes of a construct that the end of the
/// tile stopped.
enum Verdict {
    /// The construct forms: the last tile that it is in, and how much
    /// tiles after the first that was read with the tile told so.
    Formed(usize, Asked),
    /// It forms, and the line of the tile that it ends in ends in
    /// attributes: what those are turns on what the text before them
    /// starts in, and is told by the lines read as one, whatever formed.
    Tailed(usize, Asked),
    /// The text refuses it: this much tiles after the first that was
    /// read with the tile told so.
    Refused(Asked),
    /// It is as the tile reads it alone, by as much tiles.
    Kept(Asked),
}

/// Add the text of the lines of a paragraph in the tile `tile`, lines
/// that go on from tiles before, to `scratch`, and where each piece of it
/// is there to `parts`: whether the paragraph has lines after them, and
/// how much bytes that end the last line are attributes of a heading or
/// of a title, or could be. Such attributes are no text of the tile
/// alone, and are text where a token of the text before ends in them
/// ([`heading::settle`](crate::construct::heading::settle)): they are
/// added after the text. Where the tile alone read them as text, a token
/// of its own text ends in them, which text before could turn.
fn append(
    state: &DriverState,
    tile: usize,
    scratch: &mut Vec<u8>,
    parts: &mut Vec<Bounds>,
) -> (bool, usize) {
    let Some((at, rec)) = state.tree.tile_at(tile) else {
        return (false, 0);
    };
    let Some(prose) = prose_of(rec).filter(|prose| prose.resumed) else {
        return (false, 0);
    };
    let mut tail = 0;
    let titled = rec.block_events.iter().any(|event| {
        matches!(
            event.name,
            Name::HeadingAtxText | Name::HeadingSetextText | Name::CalloutTitle
        )
    });
    // Where the attributes after the byte at `from` of the tile end.
    let attributes = |from: usize| {
        rec.block_events
            .iter()
            .find(|event| {
                event.kind == EventKind::Exit
                    && event.name == Name::Attributes
                    && event.point.index > from
            })
            .map(|event| at + event.point.index)
    };
    let Some((_, host)) = line_host(rec, prose.item) else {
        // A line with no text, which is attributes: they are after the
        // text of the tile before, past its line ending.
        let from = tile
            .checked_sub(1)
            .and_then(|before| state.tree.tile_at(before))
            .and_then(|(base, rec)| {
                let (_, host) = line_host(rec, prose_of(rec)?.item)?;
                Some(base + host.rel_pieces.last()?.end)
            });
        if let Some(end) = attributes(0) {
            let start = scratch.len();
            state
                .text
                .read_into(Bounds::new(from.unwrap_or(at), end), scratch);
            tail = scratch.len() - start;
            parts.push(Bounds::new(start, scratch.len()));
        }
        return (prose.open, tail);
    };
    for piece in &host.rel_pieces {
        let from = scratch.len();
        state
            .text
            .read_into(Bounds::new(at + piece.start, at + piece.end), scratch);
        parts.push(Bounds::new(from, scratch.len()));
    }
    let Some((last, part)) = host.rel_pieces.last().zip(parts.last_mut()) else {
        return (prose.open, tail);
    };
    if let Some(end) = attributes(last.end).filter(|_| titled) {
        let from = scratch.len();
        state
            .text
            .read_into(Bounds::new(at + last.end, end), scratch);
        tail = scratch.len() - from;
        part.end = scratch.len();
    } else if titled {
        let line = scratch[part.start..part.end].trim_ascii_end();
        let from = line
            .iter()
            .rposition(|byte| matches!(byte, b'\n' | b'\r'))
            .map_or(0, |end| end + 1);
        if let Some(brace) = line[from..].iter().position(|byte| *byte == b'{') {
            if line.ends_with(b"}") {
                tail = part.end - part.start - from - brace;
            }
        }
    }
    (prose.open, tail)
}

/// Where the construct of `events` that holds the byte at `start` and
/// goes on the most past `seam` ends, when one does.
fn crosses(events: &[Event], start: usize, seam: usize) -> Option<usize> {
    let mut open: Vec<usize> = Vec::new();
    let mut end = None;
    for event in events {
        if event.kind == EventKind::Enter {
            open.push(event.point.index);
        } else if let Some(from) = open.pop() {
            if event.name != Name::Data && from <= start && event.point.index > seam {
                end = end.max(Some(event.point.index));
            }
        }
    }
    end
}

/// Where the token of `events` that holds the byte at `start` and goes on
/// the most past `seam` ends, when one does: a construct that holds no
/// text of its own, or that is content, as a literal address is. One
/// that holds text is what its markers pair to, each in its own text.
fn spans(events: &[Event], start: usize, seam: usize) -> Option<usize> {
    // Each construct that is open: where it starts, and whether it holds
    // an inline.
    let mut open: Vec<(usize, bool)> = Vec::new();
    let mut end = None;
    for event in events {
        if event.kind == EventKind::Enter {
            open.push((event.point.index, false));
            continue;
        }
        let Some((from, holds)) = open.pop() else {
            continue;
        };
        let inline = matches!(event.name.role(), Role::Inline(_));
        if let Some((_, outer)) = open.last_mut() {
            *outer |= holds || inline;
        }
        // A literal address is content, whatever text it is made of.
        let whole = !holds || event.name.sort() == Sort::Content;
        if event.name != Name::Data && whole && from <= start && event.point.index > seam {
            end = end.max(Some(event.point.index));
        }
    }
    end
}

/// Where the outermost token of `events` that is no plain text, holds
/// bytes, and ends at `seam` starts, when one ends there.
fn ended(events: &[Event], seam: usize) -> Option<usize> {
    let mut open: Vec<usize> = Vec::new();
    let mut start = None;
    for event in events {
        if event.kind == EventKind::Enter {
            open.push(event.point.index);
            continue;
        }
        let Some(from) = open.pop() else {
            continue;
        };
        if event.name != Name::Data && from < seam && event.point.index == seam {
            start = Some(from);
        }
    }
    start
}

/// Ask the text after the tile `tile` for the construct that starts at
/// `start` of its lines and that the end of the tile stopped, where it
/// waits for `sort` and the host of the lines was read without what
/// starts at each of `bars`. A scan reads each byte but what it scans
/// for as it is, so the text of the tile is read with the first tile
/// after it that shows that, and with those after that one for as far as
/// what is tried goes on: the lines between are not read. What else
/// waits could turn on each byte, and is read with the tiles right after
/// it for as far as it goes on, where a tile after shows what could end
/// it.
fn ask(
    state: &DriverState,
    profile: &DialectProfile,
    tile: usize,
    (start, sort): (usize, u64),
    bars: &[(usize, u64)],
    counters: &mut Counters,
) -> Verdict {
    let tree = &state.tree;
    let Some((at, rec)) = tree.tile_at(tile) else {
        return Verdict::Kept(Asked::default());
    };
    let Some((prose, (_, host))) =
        prose_of(rec).and_then(|prose| Some((prose, line_host(rec, prose.item)?)))
    else {
        return Verdict::Kept(Asked::default());
    };
    let lines = Lines {
        tree,
        depth: prose.depth,
    };
    // What reads on is asked of the text right after it, whatever that
    // shows: each byte of it could turn what the tile ends in.
    let on = sort == SpanEnds::MORE;
    // What is asked at the cut is what holds the last byte of the tile.
    let cut = start == rec.tile_bytes;
    let near = sort & (SpanEnds::WAITS | SpanEnds::MORE) != 0;
    let raws = !near && sort & SpanEnds::RAWS != 0;
    let first = match lines.shower(tile, sort) {
        Some(shower) if !near => shower,
        None if !on => return Verdict::Kept(Asked::default()),
        _ => tile + 1,
    };
    let mut scratch = Vec::new();
    state
        .text
        .read_into(Bounds::new(at, at + rec.tile_bytes), &mut scratch);
    let seam = scratch.len();
    let mut parts: Vec<Bounds> = Vec::new();
    // Where the text of each tile that is read with this one ends.
    let mut read: Vec<usize> = Vec::new();
    // How much of that is attributes that end its last line.
    let mut tails: Vec<usize> = Vec::new();
    let (mut open, tail) = append(state, first, &mut scratch, &mut parts);
    read.push(scratch.len());
    tails.push(tail);
    loop {
        counters.inline_hosts += 1;
        counters.inline_bytes += scratch.len();
        let ps = ParseState {
            bytes: &scratch,
            definitions: Definitions::default(),
            profile: Some(profile),
            lookup: Some(&state.relations),
            store: None,
            known: &[],
            prior: None,
        };
        let mut tok = Tokenizer::new(rec.block_events[host.head_event_idx].point.clone(), &ps);
        let before = host_seams(
            seams(&rec.entry_state, &rec.exit_state),
            &host.rel_pieces,
            rec.tile_bytes,
        )
        .0;
        tok.seams = (before, open);
        tok.bars = bars.iter().map(|(start, _)| *start).collect();
        tok.lex.0 = host.data.lex.0;
        tok.seam = seam;
        // What the text waits for is in the brackets that it was read in.
        let told = &host.data.brackets;
        let around = (&told.far[..], &told.lead[..], told.tailed);
        bracket(&mut tok, around, &[], (None, false));
        let mut step = feed(
            &mut tok,
            &rec.block_events,
            host.head_event_idx,
            State::Next(StateName::Text(text::Step::Before)),
        );
        for part in parts.iter().filter(|part| part.start < part.end) {
            step = tok.push((part.start, 0), (part.end, 0), step);
        }
        // What is tried from in the tile goes on: the tiles after tell,
        // as much of them again as were read.
        let tried = tok.outer().is_some_and(|from| from < seam);
        let _ = tok.flush(step, true);
        let held = Some(tok.past).filter(|past| *past > seam);
        let crossed = if on || cut {
            spans(&tok.events, start.min(seam - 1), seam)
        } else {
            crosses(&tok.events, start, seam)
        }
        .max(held);
        // So does what reads on from the tile to the end of what was
        // read: it could go on in the text after that. What is asked at
        // the cut is that alone, whatever else the tile tries.
        // A construct that read to the end of what was read, and is cut
        // there, reads on still, formed or not.
        let reads = (on || cut)
            && (crossed == Some(scratch.len()) || tok.ends.offers & SpanEnds::MORE != 0);
        // Raw text that is open still reads on to the next line that shows
        // what could close it, past the lines that show none: where none
        // is after, it closes in none of them. What else reads on is read
        // with as much of the tiles after again as were read.
        let until = if raws {
            lines.shower(first + read.len() - 1, sort)
        } else {
            Some(first + 2 * read.len() - 1)
        };
        if let Some(until) = until.filter(|_| open && ((tried && !cut) || reads)) {
            while open && first + read.len() <= until {
                let tail;
                (open, tail) = append(state, first + read.len(), &mut scratch, &mut parts);
                read.push(scratch.len());
                tails.push(tail);
            }
            continue;
        }
        // What waits was read with each byte of the tiles after it.
        let past = first + read.len();
        let end = tree
            .tile_at(past)
            .map_or(state.text.len_bytes(), |(start, _)| start);
        let follows = Asked {
            tiles: read.len() - 1,
            bytes: if near { end - (at + rec.tile_bytes) } else { 0 },
        };
        // What was asked waits still where a scan from its start stops at
        // the end of the text. Raw text that waits there did not form,
        // whatever around its opener goes on past the seam; what waits
        // after it closed (the attributes of it) is no raw text that
        // waits, and the raw text formed.
        let stops = |raws: bool| {
            tok.stops
                .iter()
                .any(|(from, what)| *from == start && (!raws || what & SpanEnds::RAWS != 0))
        };
        let (waits, open) = (stops(false), stops(true));
        let raw = sort & SpanEnds::RAWS != 0;
        // A word that the cut ends turns what the text after it reads
        // where it starts on the ground that nothing is before it, and
        // that the two read as one do not: the two are read as one.
        let led = tree
            .tile_at(first)
            .and_then(|(_, rec)| line_host(rec, prose_of(rec)?.item))
            .is_some_and(|(_, host)| host.data.led);
        let splits = tok
            .events
            .iter()
            .any(|event| event.point.index == seam && event.name != Name::Data);
        if crossed.is_none() && sort == SpanEnds::NAME && led && !splits {
            return Verdict::Formed(first, follows);
        }
        // What the tile ends in where it was cut, and reads on, is none
        // with the text after it where no token ends there as it does:
        // that text refused it, and the two are read as one.
        let written = host.data.sub_events.len() - host.data.halves.1;
        let ends = ended(&host.data.sub_events[..written], seam);
        if on && crossed.is_none() && ends.is_some() && ends != ended(&tok.events, seam) {
            return Verdict::Formed(first + read.len() - 1, follows);
        }
        // So did a check that the text after settles: it tells what the
        // text before it is, and the two are read as one (`held`).
        return match crossed.filter(|_| !(raw && open)) {
            // The tile that it ends in is the last of it.
            Some(end) => {
                let last = read
                    .iter()
                    .position(|each| end <= *each)
                    .unwrap_or(read.len() - 1);
                if tails[last] > 0 {
                    Verdict::Tailed(first + last, follows)
                } else {
                    Verdict::Formed(first + last, follows)
                }
            }
            // What reads on and ends in the tile is as the tile reads it.
            None if waits || on || cut => Verdict::Kept(follows),
            None => Verdict::Refused(follows),
        };
    }
}

/// Read the host `slot` of the tile `tile` again, as the text around the
/// tile tells in `told`, which `follows` tiles told of.
fn rehost(
    state: &mut DriverState,
    (tile, slot): (usize, usize),
    (told, follows): (Told<'_>, Asked),
    profile: &DialectProfile,
    switches: FaultSwitch,
    counters: &mut Counters,
) {
    let Some((at, rec)) = state.tree.tile_at(tile) else {
        return;
    };
    let rec = Arc::clone(rec);
    let mut bytes = Vec::new();
    state
        .text
        .read_into(Bounds::new(at, at + rec.tile_bytes), &mut bytes);
    let at_doc_end = at + rec.tile_bytes == state.text.len_bytes();
    let host = &rec.hosts[slot];
    let env = HostEnv {
        tile_bytes: &bytes,
        block_events: &rec.block_events,
        profile,
        relations: &state.relations,
        seams: seams(&rec.entry_state, &rec.exit_state),
    };
    let mut data = run_inline_host(
        &env,
        host.head_event_idx,
        host.in_table_cell,
        (&host.rel_pieces, told),
        counters,
    );
    {
        // The host asks for what it asked for before too: what the lines
        // that it unites did.
        let data = Arc::make_mut(&mut data);
        data.follows = follows;
        for each in &host.data.probed_defs {
            if !data.probed_defs.contains(each) {
                data.probed_defs.push(each.clone());
            }
        }
    }
    let stored = filter_probes(&data.probed_defs, &state.relations, switches);
    state
        .relations
        .record_host_probes(host.host_id, rec.order_key.clone(), stored);
    let mut hosts = rec.hosts.clone();
    hosts[slot].data = data;
    let rel_items = compile_block_record(
        &rec.block_events,
        (&hosts, alone_ends(&rec)),
        &bytes,
        at_doc_end,
        profile,
        (&rec.entry_state, rec.kept_depth, &rec.exit_state),
    );
    let mut next = (*rec).clone();
    next.hosts = hosts;
    next.rel_items = Arc::new(rel_items);
    state.tree = state.tree.replace_tile(tile, &Arc::new(next.summed()));
}

/// What the text of the lines of a paragraph in the tile `tile` starts
/// in: what the lines before them end in, where the text goes on from
/// those. Lines with no text are passed.
///
/// Raw text that is open there holds the lines as they are written, and
/// they are kept as they read in text, where they show nothing that could
/// close it: what the raw text makes of them is told by their bytes, and
/// no line between the ends of raw text is read again when it opens or
/// closes. Lines that show what could close it are read in it.
fn enters(tree: &TileTree, tile: usize) -> LexMode {
    let Some((mode, sort)) = raw_in(tree, tile) else {
        return LexMode::Text;
    };
    let shows = tree
        .tile_at(tile)
        .and_then(|(_, rec)| prose_of(rec))
        .filter(|prose| prose.resumed)
        .map_or(0, |prose| prose.bare);
    if shows & sort == 0 {
        LexMode::Text
    } else {
        mode
    }
}

/// The first piece from the piece `from` on whose lines were read as
/// text that starts in other than what the lines before them end in
/// ([`misled`]), where the pieces before `from` are as they read: lines
/// that were read in raw text which is open no more, and, in raw text,
/// lines that show what could close it or that were read in other raw
/// text. The lines between are not walked (`O(log B)`).
fn amiss(tree: &TileTree, from: usize) -> Option<usize> {
    let spot = Spot {
        tile: from,
        item: 0,
    };
    let stop = match raw_in(tree, from) {
        None => tree
            .run_ahead(spot, |stats: &Spans| stats.lost == 0)
            .stop
            .map(|(spot, _)| spot),
        Some((_, sort)) => {
            let depth = prose_at(tree, from.checked_sub(1)?)?.depth;
            let lines = Lines { tree, depth };
            lines
                .ahead_in(spot, |stats| {
                    stats.leads == 0 && stats.span.lead_whole && stats.span.lead & sort == 0
                })
                .stop
                .map(|(spot, _)| spot)
        }
    };
    stop.map(|spot| spot.tile)
        .filter(|tile| misled(tree, *tile))
}

/// The pieces to settle and to pair anew where the raw text that is open
/// at the start of a piece is other than it was: `was` is the tree
/// before and the piece there, and `piece` the piece of `state`. Lines
/// that the raw text held, and holds no more, are text again: each that
/// offers a loose end is told, and settled as a tile that was read is.
/// Lines that it holds now were text: each line whose markers paired
/// with theirs is paired anew. The lines between are not walked. Tells
/// where each piece to settle starts, and adds where each to pair anew
/// does to `all`.
fn flip(
    (was, at): (&TileTree, usize),
    (state, piece): (&DriverState, usize),
    all: &mut BTreeSet<usize>,
) -> Vec<usize> {
    let tree = &state.tree;
    let (before, after) = (raw_in(was, at), raw_in(tree, piece));
    let mut woken = vec![];
    if before == after {
        return woken;
    }
    let start_of = |tree: &TileTree, tile: usize| tree.tile_at(tile).map(|(start, _)| start);
    // The pieces of the paragraph that pair with those of the `count`
    // pieces from `from` on, and, where the stretch is text (`live`),
    // each piece of it that pairs with another. A piece with nothing
    // that pairs is not walked: what a bracket around a line could hold
    // as its own tells of no pair.
    let pairs = |tree: &TileTree, (from, count): (usize, usize), depth: usize, live: bool| {
        let mut out = vec![];
        if count == 0 {
            return out;
        }
        let end = from + count - 1;
        let sum: Loose = tree.sum_as(from..end + 1);
        let ends = if sum.span.lead_whole && sum.span.tail_whole {
            SpanEnds {
                offers: sum.span.tail,
                shows: sum.span.lead,
            }
        } else {
            (from..=end)
                .filter_map(|tile| prose_at(tree, tile))
                .fold(SpanEnds::default(), |ends, prose| ends.with(prose.ends))
        };
        let tiles = |tree: &TileTree, (first, last): (usize, usize)| {
            loose(tree, (first, last), depth)
                .into_iter()
                .map(|each| each.0.tile)
        };
        // What is tied to the stretch from around it.
        let (first, last) = tied_to(tree, ((from, end), ends), depth, COUPLES);
        if first < from {
            out.extend(tiles(tree, (first, from - 1)));
        }
        if end < last {
            out.extend(tiles(tree, (end + 1, last)));
        }
        if !live {
            return out;
        }
        // A piece around it holds each piece of it: each is told.
        if (first, last) != (from, end) {
            out.extend(tiles(tree, (from, end)));
            return out;
        }
        let mut done: Option<usize> = None;
        // A piece of it that offers an end ties others to it. One that
        // shows an end alone is tied to no piece of it: where it was
        // told of the brackets around it when the stretch was text last,
        // those may be no text of its lines now, and it is told anew.
        for (spot, _, _) in loose_of(tree, (from, end), depth, (SpanEnds::TOLD, PAIRS)) {
            if done.is_some_and(|last| spot.tile <= last) {
                continue;
            }
            let (first, last) = tied(tree, (spot.tile, spot.tile), depth, COUPLES);
            done = Some(last);
            out.extend(tiles(tree, (first, last)));
        }
        out
    };
    let line = |tree: &TileTree, piece: usize| {
        piece
            .checked_sub(1)
            .and_then(|before| tree.tile_at(before))
            .and_then(|(_, rec)| prose_of(rec))
    };
    if let (Some(_), Some(prose)) = (before, line(was, at)) {
        let from = Spot { tile: at, item: 0 };
        let run = was.run_ahead(from, |stats: &Spans| stats.shared.closes == 0);
        let count = run.stop.map_or(run.cut.tile, |(spot, _)| spot.tile) - at;
        let lines = Lines {
            tree,
            depth: prose.depth,
        };
        let mut found = BTreeSet::new();
        let from = Spot {
            tile: piece,
            item: 0,
        };
        lines.offerers((from, piece + count), !0, |_| true, &mut found);
        woken.extend(found.into_iter().filter_map(|tile| start_of(tree, tile)));
        for tile in pairs(tree, (piece, count), prose.depth, true) {
            all.extend(start_of(tree, tile));
        }
    }
    if let (Some((_, sort)), Some(prose)) = (after, line(tree, piece)) {
        let lines = Lines {
            tree,
            depth: prose.depth,
        };
        let from = Spot {
            tile: piece,
            item: 0,
        };
        let run = lines.ahead(from, |span| span.lead_whole && span.lead & sort == 0);
        let count = run.stop.map_or(run.cut.tile, |(spot, _)| spot.tile) - piece;
        let now = Half::new(state);
        for tile in pairs(was, (at, count), prose.depth, false) {
            let owner = was.tile_at(tile).map(|(_, rec)| rec.owner_id);
            all.extend(
                owner
                    .and_then(|owner| now.piece(owner))
                    .map(|(_, bounds)| bounds.start),
            );
        }
    }
    woken
}

/// Whether the text of the lines of a paragraph in the tile `tile` was
/// read as text that starts in other than what the lines before end in.
fn misled(tree: &TileTree, tile: usize) -> bool {
    tree.tile_at(tile)
        .and_then(|(_, rec)| line_host(rec, prose_of(rec)?.item))
        .is_some_and(|(_, host)| host.data.lex.0 != enters(tree, tile))
}

/// Settle the text of the lines of a paragraph in the tile `tile` by the
/// text around the tile. It starts in what the lines before end in. Each
/// scan that the end of the tile stopped is asked of the text after the
/// tile, and what was settled before is asked again, in the order it was
/// settled in: the tile is read again from the first that the text
/// settles otherwise now, and is left as it is when there is none. Raw
/// text that the text after closes goes on there, and the tile is read
/// as ending in it. Tells the tiles of another construct that forms, the
/// first and the last, which are then read as one, and whether the tile
/// was read again.
fn settle(
    state: &mut DriverState,
    tile: usize,
    profile: &DialectProfile,
    switches: FaultSwitch,
    counters: &mut Counters,
) -> (Option<(usize, usize)>, bool) {
    let mut reread = false;
    let mut afresh = true;
    loop {
        let Some((_, rec)) = state.tree.tile_at(tile) else {
            return (None, reread);
        };
        let rec = Arc::clone(rec);
        let line = prose_of(&rec).and_then(|prose| Some((prose, line_host(&rec, prose.item)?)));
        // A host of no such lines reads text of its own, whatever the
        // text around it told when the lines it read were such.
        let own = rec.hosts.iter().enumerate().position(|(slot, host)| {
            line.is_none_or(|(_, (at, _))| at != slot)
                && (host.data.lex.0 != LexMode::Text || host.data.opens.is_some())
        });
        if let Some(slot) = own {
            let told = (Told::default(), Asked::default());
            rehost(state, (tile, slot), told, profile, switches, counters);
            reread = true;
            continue;
        }
        let Some((prose, (slot, host))) = line else {
            return (None, reread);
        };
        let data = &host.data;
        let enter = enters(&state.tree, tile);
        if data.lex.0 != enter {
            let told = Told {
                enter,
                ..Told::around(data)
            };
            let none = Asked::default();
            rehost(
                state,
                (tile, slot),
                (told, none),
                profile,
                switches,
                counters,
            );
            reread = true;
            afresh = true;
            continue;
        }
        // Lines that raw text holds as they are written wait for nothing.
        if veiled(&state.tree, tile) {
            return (None, reread);
        }
        let keep = |state: &mut DriverState, kept: &[usize], follows: Asked| {
            if data.kept != kept || data.follows != follows {
                let mut next = (*rec).clone();
                let data = Arc::make_mut(&mut next.hosts[slot].data);
                data.kept = kept.to_vec();
                data.follows = follows;
                state.tree = state.tree.replace_tile(tile, &Arc::new(next.summed()));
            }
        };
        let mut follows = data.follows;
        let mut kept = data.kept.clone();
        if afresh {
            afresh = false;
            follows = Asked::default();
            kept.clear();
            let mut held = 0;
            while let Some(Verdict::Refused(more)) = data
                .bars
                .get(held)
                .filter(|_| prose.open)
                .map(|bar| ask(state, profile, tile, *bar, &data.bars[..held], counters))
            {
                follows = follows.with(more);
                held += 1;
            }
            if held < data.bars.len() {
                let told = Told {
                    enter,
                    bars: &data.bars[..held],
                    ..Told::around(data)
                };
                rehost(
                    state,
                    (tile, slot),
                    (told, follows),
                    profile,
                    switches,
                    counters,
                );
                reread = true;
                continue;
            }
            match data
                .opens
                .map(|open| ask(state, profile, tile, open, &data.bars, counters))
            {
                Some(Verdict::Formed(_, more)) => follows = follows.with(more),
                Some(_) => {
                    let told = Told {
                        enter,
                        bars: &data.bars,
                        ..Told::around(data)
                    };
                    rehost(
                        state,
                        (tile, slot),
                        (told, follows),
                        profile,
                        switches,
                        counters,
                    );
                    reread = true;
                    continue;
                }
                None => {}
            }
        }
        let stop = data
            .stops
            .iter()
            .copied()
            .find(|stop| !kept.contains(&stop.0) && data.opens != Some(*stop))
            .filter(|_| prose.open);
        let Some(stop) = stop else {
            keep(state, &kept, follows);
            return (None, reread);
        };
        match ask(state, profile, tile, stop, &data.bars, counters) {
            // Raw text is no part of another construct: the text after
            // is told that it starts in it.
            Verdict::Formed(_, more) if stop.1 & SpanEnds::RAWS != 0 => {
                let told = Told {
                    enter,
                    bars: &data.bars,
                    opens: Some(stop),
                    ..Told::around(data)
                };
                rehost(
                    state,
                    (tile, slot),
                    (told, follows.with(more)),
                    profile,
                    switches,
                    counters,
                );
                reread = true;
            }
            Verdict::Formed(last, more) => {
                keep(state, &kept, follows.with(more));
                return (Some((tile, last)), reread);
            }
            // What attributes that end a heading are is told by the
            // text of the heading, all of it: its lines are read as one.
            Verdict::Tailed(last, more) => {
                let first = heads(&state.tree, tile, prose.depth);
                keep(state, &kept, follows.with(more));
                return (Some((first, last)), reread);
            }
            Verdict::Kept(more) => {
                kept.push(stop.0);
                keep(state, &kept, follows.with(more));
            }
            Verdict::Refused(more) => {
                let mut bars = data.bars.clone();
                bars.push(stop);
                let told = Told {
                    enter,
                    bars: &bars,
                    ..Told::around(data)
                };
                rehost(
                    state,
                    (tile, slot),
                    (told, follows.with(more)),
                    profile,
                    switches,
                    counters,
                );
                reread = true;
            }
        }
    }
}

/// The tiles with a scan that the text after them settled, and that the
/// tiles that were read could settle otherwise: `read` tells where each
/// starts, and `fronts` where each stretch of them does. A scan turns on
/// the first tile after it that shows what it scans for, and on as much
/// tiles after that one as were read. So it turns on a tile that shows it
/// with no such tile between, on a tile near after the first one that
/// shows it, and on a stretch with no such tile before it, where tiles
/// that showed it could have been, or lines after that are no more lines
/// of the paragraph, or are lines of it now.
fn dependents(tree: &TileTree, read: &[usize], fronts: &[usize]) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    let starts = read
        .iter()
        .map(|start| (*start, false))
        .chain(fronts.iter().map(|start| (*start, true)));
    for (start, spot) in starts {
        let (tile, here) = match tree.tile_at_byte(start) {
            Some((tile, at, rec)) if at == start => (tile, Some(rec)),
            Some(_) => continue,
            None => (tree.piece_count(), None),
        };
        // The tiles before it whose lines were asked of its bytes.
        out.extend(tree.reach_tiles(tile, start + 1).0);
        // The paragraph that has lines before the tile.
        let Some(depth) = tile
            .checked_sub(1)
            .and_then(|before| tree.tile_at(before))
            .and_then(|(_, before)| prose_of(before))
            .filter(|prose| prose.open)
            .map(|prose| prose.depth)
        else {
            continue;
        };
        let lines = Lines { tree, depth };
        let here = here
            .and_then(|_| prose_at(tree, tile))
            .filter(|prose| prose.resumed);
        let item = here.map_or(0, |prose| prose.item);
        let shows = if spot {
            SpanEnds::SCANS
        } else {
            here.map_or(0, |prose| prose.ends.shows)
        };
        let sorts = (0..u64::BITS)
            .map(|bit| 1u64 << bit)
            .filter(|sort| SpanEnds::SCANS & sort != 0);
        for sort in sorts {
            let (from, near) = lines.since(Spot { tile, item }, sort);
            if shows & sort != 0 {
                lines.offerers((from, tile), sort, |_| true, &mut out);
            }
            if let Some(near) = near {
                let (from, _) = lines.since(near, sort);
                let reach = tile - near.tile;
                lines.offerers(
                    (from, near.tile),
                    sort,
                    |data| data.follows.tiles >= reach,
                    &mut out,
                );
            }
        }
    }
    out
}

/// The tiles from `first` to `last` hold lines of one paragraph, whose
/// scope is at `depth`: those and each tile of the paragraph that a loose
/// end of the sorts `ties` ties them to. Lines are tied when what the one
/// before offers meets what the one after shows.
fn tied(tree: &TileTree, (first, last): (usize, usize), depth: usize, ties: u64) -> (usize, usize) {
    let ends = (first..=last)
        .filter_map(|tile| prose_at(tree, tile))
        .fold(SpanEnds::default(), |ends, prose| ends.with(prose.ends));
    tied_to(tree, ((first, last), ends), depth, ties)
}

/// The tiles from `first` to `last`, whose lines have the loose ends
/// `ends`, and each tile of the paragraph that they are tied to
/// ([`tied`]).
fn tied_to(
    tree: &TileTree,
    ((first, last), ends): ((usize, usize), SpanEnds),
    depth: usize,
    ties: u64,
) -> (usize, usize) {
    let lines = Lines { tree, depth };
    let ends_of =
        |tile: usize| prose_at(tree, tile).map_or(SpanEnds::default(), |prose| prose.ends);
    let (mut first, mut last) = (first, last);
    let mut ends = ends;
    loop {
        let mut more = false;
        // The lines of the paragraph after these, and those before them.
        let after = lines.ahead(
            Spot {
                tile: last + 1,
                item: 0,
            },
            |span| span.lead_whole,
        );
        let item = tree
            .tile_at(first)
            .and_then(|(_, rec)| prose_of(rec))
            .map_or(0, |prose| prose.item);
        let before = lines.back(Spot { tile: first, item }, |span| span.tail_whole);
        // What a line before these offers and a line after them shows
        // ties those two, and these are between them.
        let across = before.stats.span.tail & after.stats.span.lead;
        let (offers, shows) = ((ends.offers | across) & ties, (ends.shows | across) & ties);
        // The last tile after these that shows what is opener.
        let closer = lines.back(after.cut, |span| span.lead_whole && span.lead & offers == 0);
        if let Some(tile) = closer
            .stop
            .map(|(spot, _)| spot.tile)
            .filter(|tile| *tile > last)
        {
            for tile in last + 1..=tile {
                ends = ends.with(ends_of(tile));
            }
            last = tile;
            more = true;
        }
        // The first tile before these that offers what is closer.
        let opener = lines.ahead(before.cut, |span| span.tail_whole && span.tail & shows == 0);
        if let Some(tile) = opener
            .stop
            .map(|(spot, _)| spot.tile)
            .filter(|tile| *tile < first)
        {
            for tile in tile..first {
                ends = ends.with(ends_of(tile));
            }
            first = tile;
            more = true;
        }
        if !more {
            return (first, last);
        }
    }
}

/// The first tile with lines of the paragraph whose scope is at `depth`
/// and that the tile `tile` holds lines of.
fn heads(tree: &TileTree, tile: usize, depth: usize) -> usize {
    let lines = Lines { tree, depth };
    let item = tree
        .tile_at(tile)
        .and_then(|(_, rec)| prose_of(rec))
        .map_or(0, |prose| prose.item);
    let before = lines.back(Spot { tile, item }, |span| span.tail_whole);
    lines
        .ahead(before.cut, |_| false)
        .stop
        .map_or(tile, |(spot, _)| spot.tile.min(tile))
}

/// The loose ends that pair across lines, each line read alone: runs of
/// attention markers, brackets, and what a bracket around a line holds
/// as its own ([`couple`]).
const COUPLES: u64 = PAIRS | SpanEnds::SECTION;

/// Those of them that pair with one another: what a bracket holds as its
/// own pairs with a bracket.
const PAIRS: u64 = SpanEnds::RUNS | SpanEnds::LABEL | SpanEnds::KEY;

/// The tiles to read as one, of the tiles that start at `read`.
fn hulls(state: &DriverState, read: &[usize], formed: &[(usize, (usize, usize))]) -> Vec<Hull> {
    let tree = &state.tree;
    let mut out: Vec<Hull> = Vec::new();
    let mut starts: Vec<usize> = read.to_vec();
    starts.sort_unstable();
    starts.dedup();
    for start in starts {
        let Some((tile, at, rec)) = tree.tile_at_byte(start) else {
            continue;
        };
        if at != start || out.last().is_some_and(|hull| tile <= hull.last) {
            continue;
        }
        if prose_of(rec).is_none() {
            continue;
        }
        // Lines that raw text holds as written are read as they are.
        if veiled(tree, tile) {
            continue;
        }
        // A construct that the text after the tile forms goes on to its
        // last tile: those are the tiles that it asked of, and no other.
        let wide = formed.iter().find(|(from, _)| *from == tile);
        let (mut first, mut last) = wide.map_or((tile, tile), |(_, wide)| *wide);
        // Lines with no text are read with the line before them.
        let leans = |tile: usize| tree.tile_at(tile).is_some_and(|(_, rec)| leans(rec));
        while first > 0 && leans(first) {
            first -= 1;
        }
        if last == tile && leans(last + 1) {
            last += 1;
        }
        if first == last {
            continue;
        }
        // Tiles that a hull before these holds are of one hull with them.
        while out.last().is_some_and(|hull| hull.last >= first) {
            let hull = out.pop().expect("a hull");
            (first, last) = (first.min(hull.first), last.max(hull.last));
        }
        let (Some((from, _)), Some((to, end))) = (tree.tile_at(first), tree.tile_at(last)) else {
            continue;
        };
        out.push(Hull {
            first,
            last,
            bounds: Bounds::new(from, to + end.tile_bytes),
            open: prose_of(end).is_some_and(|prose| prose.open),
        });
    }
    out
}

/// What reading the hosts that definitions elsewhere reached made.
#[derive(Default)]
struct Reached {
    /// The tiles with such a host, and where each is.
    owners: Vec<(OwnerId, Bounds)>,
    /// Where each tile that was read again starts.
    read: Vec<usize>,
    /// Those of them that read lines as one.
    stale: Vec<usize>,
}

/// Read the hosts of the tiles of `tree` that a definition elsewhere
/// reached, on `text`: those of `presence` asked for one that came or
/// went and are read again, and those of `value` for one that is another
/// (`O(k log B)` by the order of each).
fn reach(
    (tree, relations, text): (&mut TileTree, &mut RelationIndex, &TextStore),
    (presence, value): (&BTreeSet<HostId>, &BTreeSet<HostId>),
    profile: &DialectProfile,
    switches: FaultSwitch,
    counters: &mut Counters,
) -> Reached {
    let mut read = Vec::new();
    let mut stale = Vec::new();
    let mut tile_buf = Vec::new();
    let all_remote_interest: BTreeSet<HostId> = presence.union(value).copied().collect();

    let mut semantic_owners = Vec::new();
    if !all_remote_interest.is_empty() {
        let mut aim_orders: BTreeSet<OrderKey> = BTreeSet::new();
        for &hid in &all_remote_interest {
            if let Some(ord_key) = relations.host_order_key(hid) {
                aim_orders.insert(ord_key.clone());
            }
        }
        let mut updates: Vec<(usize, Arc<TileRecord>)> = Vec::new();
        for ord_key in aim_orders {
            let Some((tile_idx, t_start, rec)) = tree.tile_at_order_key(&ord_key) else {
                continue;
            };
            let has_presence = rec.hosts.iter().any(|h| presence.contains(&h.host_id));
            let has_value = rec.hosts.iter().any(|h| value.contains(&h.host_id));
            if !has_presence && !has_value {
                continue;
            }
            semantic_owners.push((rec.owner_id, Bounds::new(t_start, t_start + rec.tile_bytes)));
            if !has_presence {
                continue;
            }

            tile_buf.clear();
            text.read_into(
                Bounds::new(t_start, t_start + rec.tile_bytes),
                &mut tile_buf,
            );
            let at_doc_end = t_start + rec.tile_bytes == text.len_bytes();
            let mut new_hosts = Vec::with_capacity(rec.hosts.len());
            for h in &rec.hosts {
                if presence.contains(&h.host_id) {
                    counters.remote_hosts += 1;
                    let host_env = HostEnv {
                        tile_bytes: &tile_buf,
                        block_events: &rec.block_events,
                        profile,
                        relations,
                        seams: seams(&rec.entry_state, &rec.exit_state),
                    };
                    let data = run_inline_host(
                        &host_env,
                        h.head_event_idx,
                        h.in_table_cell,
                        (&h.rel_pieces, Told::default()),
                        counters,
                    );
                    let stored = filter_probes(&data.probed_defs, relations, switches);
                    relations.record_host_probes(h.host_id, rec.order_key.clone(), stored);
                    new_hosts.push(InlineHostSlot {
                        host_id: h.host_id,
                        head_event_idx: h.head_event_idx,
                        in_table_cell: h.in_table_cell,
                        rel_pieces: h.rel_pieces.clone(),
                        data,
                    });
                } else {
                    counters.reused_inlines += 1;
                    new_hosts.push(h.clone());
                }
            }

            // What ties the lines of a tile that reads lines as one is
            // told by each line read alone: the tile is read line by line
            // again.
            let united = alone_ends(rec);
            if united.is_some() {
                stale.push(t_start);
            }
            read.push(t_start);
            let rel_items = compile_block_record(
                &rec.block_events,
                (&new_hosts, united),
                &tile_buf,
                at_doc_end,
                profile,
                (&rec.entry_state, rec.kept_depth, &rec.exit_state),
            );
            let mut fresh_rec = (**rec).clone();
            fresh_rec.hosts = new_hosts;
            fresh_rec.rel_items = Arc::new(rel_items);
            updates.push((tile_idx, Arc::new(fresh_rec.summed())));
        }

        for (tile_idx, next_rec) in updates {
            *tree = tree.replace_tile(tile_idx, &next_rec);
        }
    }
    Reached {
        owners: semantic_owners,
        read,
        stale,
    }
}

/// The loose ends of the lines that the tile `rec` reads as one, each
/// read alone: none for a tile that reads no lines so.
fn alone_ends(rec: &TileRecord) -> Option<SpanEnds> {
    let lines = rec.alone.as_ref()?;
    let ends = lines
        .iter()
        .filter_map(|line| prose_of(line))
        .fold(SpanEnds::default(), |ends, prose| ends.with(prose.ends));
    Some(ends)
}

/// The tile `rec`, which starts at `at`, as it reads alone: each host of
/// it that `fits` is told nothing of the text around the tile.
fn untold(
    state: &DriverState,
    (at, rec): (usize, &Arc<TileRecord>),
    fits: impl Fn(usize, &InlineHostSlot) -> bool,
    profile: &DialectProfile,
    counters: &mut Counters,
) -> Arc<TileRecord> {
    if !rec
        .hosts
        .iter()
        .enumerate()
        .any(|(slot, host)| fits(slot, host))
    {
        return Arc::clone(rec);
    }
    let mut bytes = Vec::new();
    state
        .text
        .read_into(Bounds::new(at, at + rec.tile_bytes), &mut bytes);
    let at_doc_end = at + rec.tile_bytes == state.text.len_bytes();
    let env = HostEnv {
        tile_bytes: &bytes,
        block_events: &rec.block_events,
        profile,
        relations: &state.relations,
        seams: seams(&rec.entry_state, &rec.exit_state),
    };
    let mut hosts = rec.hosts.clone();
    for (slot, host) in hosts.iter_mut().enumerate() {
        if fits(slot, host) {
            host.data = run_inline_host(
                &env,
                host.head_event_idx,
                host.in_table_cell,
                (&host.rel_pieces, Told::default()),
                counters,
            );
        }
    }
    let rel_items = compile_block_record(
        &rec.block_events,
        (&hosts, None),
        &bytes,
        at_doc_end,
        profile,
        (&rec.entry_state, rec.kept_depth, &rec.exit_state),
    );
    let mut next = (**rec).clone();
    next.hosts = hosts;
    next.rel_items = Arc::new(rel_items);
    Arc::new(next.summed())
}

/// What reading tiles as one, or a tile as its lines again, made.
struct Done {
    /// Where the tiles start, and where they end: a tile that was kept
    /// starts there, or the text ends.
    bounds: (usize, usize),
    /// Where the tile that reads lines as one ends, when one was made.
    tile: Option<usize>,
    /// How much tiles were read as one.
    count: usize,
    effects: Effects,
    /// Where each tile that is read so starts.
    read: Vec<usize>,
    reached: Reached,
}

/// What a round of those made, for the pass after it.
#[derive(Default)]
struct Round {
    read: Vec<usize>,
    stale: BTreeSet<usize>,
    fronts: Vec<usize>,
    backs: Vec<(usize, usize)>,
}

impl Round {
    /// Take what `done` made, where `before` is the tree before the
    /// round: the tiles are a stretch that was read, and the tile after
    /// them was kept. The last of a round is taken first.
    fn take(
        &mut self,
        done: Done,
        before: &TileTree,
        (effects, prior): (&mut Effects, Option<&DriverState>),
    ) {
        if let Some(prior) = prior {
            effects.then(done.effects, prior);
        }
        let (start, end) = done.bounds;
        self.fronts.push(start);
        if let Some((tile, at, _)) = before.tile_at_byte(end) {
            if at == end {
                self.backs.push((end, tile));
            }
        }
        self.read.extend(done.read);
        self.read.extend(done.reached.read);
        self.stale.extend(done.reached.stale);
    }
}

/// The tiles that are read after tiles which were laid where others
/// were, up to a tile that is kept.
struct Tail {
    /// Each tile that is read, and where it starts.
    raws: Vec<(usize, RawTile)>,
    /// Each tile that was where those and the laid ones are, and where it
    /// started.
    went: Vec<(usize, Arc<TileRecord>)>,
    /// The tile that is kept, which starts where the last that is read
    /// ends: none where the text ends there.
    slot: usize,
    /// Where that is.
    end: usize,
}

/// Read the tiles of `state` from `at` on, where tiles that are laid
/// anew end as `entry`, up to a tile that starts where one of them ends
/// as it was read to start: that tile and those after it are kept. The
/// tiles from `slot` on are after those that the laid ones are in place
/// of. No tile is read where the laid ones end as the tiles before them
/// did.
fn tail(
    state: &DriverState,
    (mut slot, mut at): (usize, usize),
    entry: &CheckpointState,
    profile: &DialectProfile,
    switches: FaultSwitch,
    counters: &mut Counters,
) -> Tail {
    let len = state.text.len_bytes();
    let ends = |state: &CheckpointState| {
        let mut state = state.clone();
        state.at_doc_start = false;
        state
    };
    let mut entry = ends(entry);
    let mut raws = Vec::new();
    let mut went = Vec::new();
    loop {
        // A tile that starts in what was laid or read is no more.
        let next = loop {
            match state.tree.tile_at(slot) {
                Some((from, rec)) if from < at || at >= len => {
                    went.push((from, Arc::clone(rec)));
                    slot += 1;
                }
                next => break next,
            }
        };
        let kept = next.is_some_and(|(from, rec)| {
            from == at
                && ends(&rec.entry_state) == entry
                && !(rec.built_at_eof && at + rec.tile_bytes < len)
        });
        if kept || at >= len {
            return Tail {
                raws,
                went,
                slot,
                end: at,
            };
        }
        let raw = scan_tile_at(
            &state.text,
            profile,
            (
                at,
                0,
                &[],
                (&[], Prior::of(&state.tree, profile.id(), (0, 0))),
            ),
            &entry,
            switches,
            counters,
        );
        entry = ends(&raw.exit_state);
        let from = at;
        at += raw.tile_bytes;
        raws.push((from, raw));
    }
}

/// The record of the tile `raw` at `at`, of an owner and its order, with
/// each host told nothing of the text around the tile. With `lines`, the
/// tile reads those as one: it holds each as it reads alone
/// ([`TileRecord::alone`]).
fn raise(
    state: &mut DriverState,
    (at, raw): (usize, RawTile),
    (owner, order): (OwnerId, OrderKey),
    lines: Option<Vec<Arc<TileRecord>>>,
    (ids, switches): (&mut IdSource, FaultSwitch),
    profile: &DialectProfile,
    counters: &mut Counters,
) -> TileRecord {
    let end = at + raw.tile_bytes;
    let lines = lines.unwrap_or_default();
    let united = (!lines.is_empty()).then(|| {
        lines
            .iter()
            .filter_map(|line| prose_of(line))
            .fold(SpanEnds::default(), |ends, prose| ends.with(prose.ends))
    });
    // The hosts of the tile ask for the definitions that the lines did:
    // one that comes or goes changes the loose ends of a line, whatever
    // the lines are read as together.
    let mut asked: BTreeSet<DefKey> = BTreeSet::new();
    for line in &lines {
        for host in &line.hosts {
            asked.extend(host.data.probed_defs.iter().cloned());
        }
    }
    // What a line reads to be cut where it is, the tile reads too.
    let reach = lines
        .iter()
        .scan(at, |at, line| {
            *at += line.tile_bytes;
            Some(*at + line.read_ahead_bytes)
        })
        .max()
        .map_or(0, |far| far.saturating_sub(end));
    let mut bytes = Vec::new();
    state.text.read_into(Bounds::new(at, end), &mut bytes);
    let at_doc_end = end == state.text.len_bytes();
    let mut hosts = Vec::with_capacity(raw.raw_hosts.len());
    for host in raw.raw_hosts {
        let host_id = ids.alloc_host();
        let env = HostEnv {
            tile_bytes: &bytes,
            block_events: &raw.block_events,
            profile,
            relations: &state.relations,
            seams: seams(&raw.entry_state, &raw.exit_state),
        };
        let mut data = run_inline_host(
            &env,
            host.head_event_idx,
            host.in_table_cell,
            (&host.rel_pieces, Told::default()),
            counters,
        );
        if !asked.is_empty() {
            let data = Arc::make_mut(&mut data);
            for each in &asked {
                if !data.probed_defs.contains(each) {
                    data.probed_defs.push(each.clone());
                }
            }
        }
        let stored = filter_probes(&data.probed_defs, &state.relations, switches);
        state
            .relations
            .record_host_probes(host_id, order.clone(), stored);
        hosts.push(InlineHostSlot {
            host_id,
            head_event_idx: host.head_event_idx,
            in_table_cell: host.in_table_cell,
            rel_pieces: host.rel_pieces,
            data,
        });
    }
    let rel_items = compile_block_record(
        &raw.block_events,
        (&hosts, united),
        &bytes,
        at_doc_end,
        profile,
        (&raw.entry_state, raw.kept_depth, &raw.exit_state),
    );
    counters.created_blocks += 1;
    let wide = reach > raw.read_ahead_bytes;
    let rec = TileRecord {
        owner_id: owner,
        order_key: order,
        tile_bytes: raw.tile_bytes,
        read_ahead_bytes: raw.read_ahead_bytes.max(reach),
        firm_ahead_bytes: if wide { reach } else { raw.firm_ahead_bytes },
        asks: raw.asks,
        entry_state: raw.entry_state,
        exit_state: raw.exit_state,
        pre_cut_containers: raw.pre_cut_containers,
        kept_depth: raw.kept_depth,
        held_depth: raw.held_depth,
        ended_with_blank: raw.ended_with_blank,
        tail_blank_quotes: raw.tail_blank_quotes,
        built_at_eof: raw.built_at_eof,
        row_cells: raw.row_cells,
        defs: raw.defs,
        block_events: raw.block_events,
        hosts,
        rel_items: Arc::new(rel_items),
        alone: united.map(|_| lines.into()),
        cached_stats: TileStats::default(),
    };
    rec.summed()
}

/// Which of the tiles `was` (where each is now that the edits moved it)
/// each of the tiles `now` read in their place is, in order: a tile that
/// is read where one was keeps its owner. One that starts where a tile
/// did is paired with it; between those, one that ends where a tile did
/// (a tile that the bytes before it were taken from, or given to); the
/// tiles between those are paired in order, and what is left over on one
/// side is removed or inserted.
fn pair_in_place(was: &[Bounds], now: &[Bounds]) -> Vec<Option<usize>> {
    // For each tile of `now`, the tile of `was` that the next one paired
    // is paired with: what is before it is all it may pair with.
    let bars = |pairs: &[Option<usize>]| {
        let mut bars = vec![was.len(); pairs.len()];
        let mut bar = was.len();
        for (at, pair) in pairs.iter().enumerate().rev() {
            bar = pair.unwrap_or(bar);
            bars[at] = bar;
        }
        bars
    };
    let mut pairs: Vec<Option<usize>> = vec![None; now.len()];
    // Pair each tile with the first of `was` whose `side` meets its own,
    // in order. Both are in order, so each walk is `O(was + now)`.
    let meet = |pairs: &mut Vec<Option<usize>>, side: fn(&Bounds) -> usize| {
        let bars = bars(pairs);
        let (mut old, mut look) = (0, 0);
        for (new, bounds) in now.iter().enumerate() {
            if let Some(at) = pairs[new] {
                old = at + 1;
                continue;
            }
            look = look.max(old);
            while look < bars[new] && side(&was[look]) < side(bounds) {
                look += 1;
            }
            if look < bars[new] && side(&was[look]) == side(bounds) {
                pairs[new] = Some(look);
                old = look + 1;
            }
        }
    };
    meet(&mut pairs, |bounds| bounds.start);
    meet(&mut pairs, |bounds| bounds.end);
    let bars = bars(&pairs);
    let mut old = 0;
    for new in 0..pairs.len() {
        if let Some(at) = pairs[new] {
            old = at + 1;
        } else if old < bars[new] {
            pairs[new] = Some(old);
            old += 1;
        }
    }
    pairs
}

/// Lay `laid` in `state` where the tiles from `first` to before those
/// that `rest` keeps were, with the tiles that `rest` read after them:
/// each of those is a tile of an owner of its own. The tiles `went` were
/// there before: a tile that is read keeps the owner of one of them, as
/// a laid tile keeps one that `effects` tells is replaced, and the owner
/// of each other is no more. The laid ones have the definitions `added`.
/// Each tile that is read is told in `effects` and `read`; tells what the
/// definitions reached.
fn mend(
    state: &mut DriverState,
    first: usize,
    (laid, mut added): (
        impl FnOnce(&mut DriverState, &mut IdSource, &mut Counters) -> Vec<Arc<TileRecord>>,
        Vec<(OwnerId, OrderKey, Vec<DefRecord>)>,
    ),
    (rest, orders): (Tail, Vec<OrderKey>),
    (effects, read): (&mut Effects, &mut Vec<usize>),
    (ids, switches, profile): (&mut IdSource, FaultSwitch, &DialectProfile),
    counters: &mut Counters,
) -> Reached {
    let mut removed = Vec::with_capacity(rest.went.len());
    let mut bare = true;
    // The tiles whose owners no laid tile keeps.
    let mut left: Vec<(usize, &Arc<TileRecord>)> = Vec::new();
    for (from, rec) in &rest.went {
        removed.push(rec.owner_id);
        bare &= rec.defs.is_empty();
        for host in &rec.hosts {
            state.relations.withdraw_host(host.host_id);
        }
        if !effects
            .replaced
            .iter()
            .any(|(owner, ..)| *owner == rec.owner_id)
        {
            left.push((*from, rec));
        }
    }
    let pairs = pair_in_place(
        &left
            .iter()
            .map(|(start, rec)| Bounds::new(*start, start + rec.tile_bytes))
            .collect::<Vec<_>>(),
        &rest
            .raws
            .iter()
            .map(|(start, raw)| Bounds::new(*start, start + raw.tile_bytes))
            .collect::<Vec<_>>(),
    );
    let mut owners: Vec<(OwnerId, OrderKey)> = Vec::with_capacity(pairs.len());
    for (((at, raw), order), pair) in rest.raws.iter().zip(orders).zip(&pairs) {
        let now = Bounds::new(*at, at + raw.tile_bytes);
        let owner = if let Some((from, rec)) = pair.map(|old| left[old]) {
            effects
                .replaced
                .push((rec.owner_id, Bounds::new(from, from + rec.tile_bytes), now));
            rec.owner_id
        } else {
            let owner = ids.alloc_owner();
            effects.inserted.push((owner, now));
            owner
        };
        if !raw.defs.is_empty() {
            added.push((owner, order.clone(), raw.defs.clone()));
        }
        owners.push((owner, order));
    }
    for (old, (from, rec)) in left.iter().enumerate() {
        if !pairs.contains(&Some(old)) {
            state.relations.drop_owner_order(rec.owner_id);
            effects
                .removed
                .push((rec.owner_id, Bounds::new(*from, from + rec.tile_bytes)));
        }
    }
    let outcome = if added.is_empty() && bare {
        crate::session::index::IndexOutcome::default()
    } else {
        state.relations.update_batch(&removed, &added)
    };
    counters.semantic_key_count += outcome.touched_key_count;
    counters.index_updates += outcome.mutation_count;
    let mut records = laid(state, ids, counters);
    for ((at, raw), (owner, order)) in rest.raws.into_iter().zip(owners) {
        state.relations.put_owner_order(owner, order.clone());
        read.push(at);
        let rec = raise(
            state,
            (at, raw),
            (owner, order),
            None,
            (ids, switches),
            profile,
            counters,
        );
        records.push(Arc::new(rec));
    }
    state.tree = state.tree.splice(first..rest.slot, &records);
    reach_of(state, &outcome, profile, switches, counters)
}

/// Read the lines of the tiles of `hull` as one: one tile in their place,
/// which holds each of them as it reads alone ([`TileRecord::alone`]). No
/// tile of them is read again for it, and each is a tile again where the
/// lines are read as one no more ([`part`]). The tile ends where it is
/// cut when read so: past the last of them where their paragraph is a
/// part of a block that goes on, and the tiles after it are read from
/// there, up to one that is kept ([`tail`]).
fn bond(
    state: &mut DriverState,
    hull: &Hull,
    profile: &DialectProfile,
    ids: &mut IdSource,
    switches: FaultSwitch,
    counters: &mut Counters,
) -> Option<Done> {
    let (start, head) = state.tree.tile_at(hull.first)?;
    let head = Arc::clone(head);
    let size = hull.bounds.end - hull.bounds.start;
    // The tile has no paragraph cut before where the lines end.
    let hold = if hull.open { size } else { usize::MAX };
    let raw = scan_tile_at(
        &state.text,
        profile,
        (
            start,
            hold,
            &[],
            (&[], Prior::of(&state.tree, profile.id(), (0, 0))),
        ),
        &head.entry_state,
        switches,
        counters,
    );
    let end = start + raw.tile_bytes;
    debug_assert!(end >= hull.bounds.end, "expected a tile of each line");
    // The lines, each as it reads alone.
    let mut lines: Vec<Arc<TileRecord>> = Vec::new();
    let mut went: Vec<(usize, Arc<TileRecord>)> = Vec::new();
    for tile in hull.first..=hull.last {
        let (from, rec) = state.tree.tile_at(tile)?;
        went.push((from, Arc::clone(rec)));
        if let Some(kept) = &rec.alone {
            lines.extend(kept.iter().cloned());
            continue;
        }
        let line = prose_of(rec).and_then(|prose| line_host(rec, prose.item));
        let slot = line.map(|(slot, _)| slot);
        lines.push(untold(
            state,
            (from, rec),
            |at, _| Some(at) == slot,
            profile,
            counters,
        ));
    }
    debug_assert!(
        lines.iter().all(|line| line.alone.is_none()),
        "expected lines that hold none"
    );
    let count = went.len();
    let mut rest = tail(
        state,
        (hull.last + 1, end),
        &raw.exit_state,
        profile,
        switches,
        counters,
    );
    went.append(&mut rest.went);
    rest.went = went;
    let after = state
        .tree
        .tile_at(rest.slot)
        .map(|(_, next)| next.order_key.clone());
    let orders = OrderKey::between(Some(&head.order_key), after.as_ref(), rest.raws.len());
    let (owner, order) = (head.owner_id, head.order_key.clone());
    let mut effects = Effects::default();
    effects.replaced.push((
        owner,
        Bounds::new(start, start + head.tile_bytes),
        Bounds::new(start, end),
    ));
    let added = if raw.defs.is_empty() {
        Vec::new()
    } else {
        vec![(owner, order.clone(), raw.defs.clone())]
    };
    let mut read = vec![start];
    let bounds = (start, rest.end);
    let laid = |state: &mut DriverState, ids: &mut IdSource, counters: &mut Counters| {
        let rec = raise(
            state,
            (start, raw),
            (owner, order),
            Some(lines),
            (ids, switches),
            profile,
            counters,
        );
        vec![Arc::new(rec)]
    };
    let reached = mend(
        state,
        hull.first,
        (laid, added),
        (rest, orders),
        (&mut effects, &mut read),
        (ids, switches, profile),
        counters,
    );
    Some(Done {
        bounds,
        tile: Some(end),
        count,
        effects,
        read,
        reached,
    })
}

/// Read the hosts of the tiles of `state` that the definitions of
/// `outcome` reached ([`reach`]).
fn reach_of(
    state: &mut DriverState,
    outcome: &crate::session::index::IndexOutcome,
    profile: &DialectProfile,
    switches: FaultSwitch,
    counters: &mut Counters,
) -> Reached {
    reach(
        (&mut state.tree, &mut state.relations, &state.text),
        (&outcome.presence_hosts, &outcome.value_hosts),
        profile,
        switches,
        counters,
    )
}

/// Read the lines that the tile `tile` reads as one each as a tile of its
/// own again: each as it reads alone, with no line read again but one
/// that asked for a definition, which could be another now. Where the
/// tile ends past its lines, the tiles after them are read from where
/// the lines end ([`tail`]).
fn part(
    state: &mut DriverState,
    tile: usize,
    profile: &DialectProfile,
    ids: &mut IdSource,
    switches: FaultSwitch,
    counters: &mut Counters,
) -> Option<Done> {
    let (start, rec) = state.tree.tile_at(tile)?;
    let rec = Arc::clone(rec);
    let end = start + rec.tile_bytes;
    // The lines that end in the tile: one that goes on past it is read
    // with the tiles after them.
    let mut lines: Vec<Arc<TileRecord>> = Vec::new();
    let mut from = start;
    for line in rec.alone.as_ref()?.iter() {
        if from + line.tile_bytes > end {
            break;
        }
        from += line.tile_bytes;
        lines.push(Arc::clone(line));
    }
    let entry = lines
        .last()
        .map_or(&rec.entry_state, |line| &line.exit_state);
    let mut rest = tail(state, (tile + 1, from), entry, profile, switches, counters);
    rest.went.insert(0, (start, Arc::clone(&rec)));
    let after = state
        .tree
        .tile_at(rest.slot)
        .map(|(_, next)| next.order_key.clone());
    let mut orders = OrderKey::between(
        Some(&rec.order_key),
        after.as_ref(),
        lines.len().saturating_sub(1) + rest.raws.len(),
    );
    let tails = orders.split_off(lines.len().saturating_sub(1));
    let mut effects = Effects::default();
    let mut added = Vec::new();
    let mut read = Vec::with_capacity(lines.len());
    let mut at = start;
    for (index, line) in lines.iter_mut().enumerate() {
        let bounds = Bounds::new(at, at + line.tile_bytes);
        // The first line is the tile that the tile was read from.
        if let Some(order) = index.checked_sub(1).map(|at| &orders[at]) {
            let mut next = (**line).clone();
            next.owner_id = ids.alloc_owner();
            next.order_key = order.clone();
            effects.inserted.push((next.owner_id, bounds));
            *line = Arc::new(next);
        } else {
            effects
                .replaced
                .push((line.owner_id, Bounds::new(start, end), bounds));
        }
        if !line.defs.is_empty() {
            added.push((line.owner_id, line.order_key.clone(), line.defs.clone()));
        }
        read.push(at);
        at = bounds.end;
    }
    let count = lines.len();
    let bounds = (start, rest.end);
    let starts = read.clone();
    let laid = |state: &mut DriverState, _: &mut IdSource, counters: &mut Counters| {
        for (line, from) in lines.iter_mut().zip(&starts) {
            state
                .relations
                .put_owner_order(line.owner_id, line.order_key.clone());
            *line = untold(
                state,
                (*from, line),
                |_, host| !host.data.probed_defs.is_empty(),
                profile,
                counters,
            );
            for host in &line.hosts {
                let stored = filter_probes(&host.data.probed_defs, &state.relations, switches);
                state
                    .relations
                    .record_host_probes(host.host_id, line.order_key.clone(), stored);
            }
        }
        lines
    };
    let reached = mend(
        state,
        tile,
        (laid, added),
        (rest, tails),
        (&mut effects, &mut read),
        (ids, switches, profile),
        counters,
    );
    Some(Done {
        bounds,
        tile: None,
        count,
        effects,
        read,
        reached,
    })
}

/// Unite the lines of paragraphs that loose ends tie, after the pass
/// `pass`: each line of a paragraph is a tile when it is read, and lines
/// that an inline construct could span are read as one. `prior` is the
/// state that the transaction started from, when it tells what changed.
fn unite(
    pass: Pass,
    prior: Option<&DriverState>,
    profile: &DialectProfile,
    ids: &mut IdSource,
    switches: FaultSwitch,
    counters: &mut Counters,
) -> (DriverState, Effects) {
    let Pass {
        mut state,
        mut effects,
        mut read,
        mut stale,
        mut fronts,
        mut backs,
    } = pass;
    // The tiles before the last pass: what raw text was open at the start
    // of each tile that it kept.
    let mut base: Option<TileTree> = prior.map(|prior| prior.tree.clone());
    // The tiles that a pass read, which the text after has not settled as
    // they are now: a tile is read as what it was, and could hold what was
    // settled then.
    let mut passed = read.clone();
    // Each tile that was read at all: where it starts.
    let mut all: BTreeSet<usize> = read.iter().copied().collect();
    // The tiles that this united: each is of lines that were read alone
    // in the text as it is, and is read with what ties to it as it is.
    // Of each, how much lines it united.
    let mut made: BTreeMap<usize, usize> = BTreeMap::new();
    // A tile whose scan the text after it settled, and the last tile of
    // what it scanned: the two are read as one.
    let mut formed: Vec<(usize, (usize, usize))> = Vec::new();
    loop {
        // What a scan waits for is asked of the text after its tile: of
        // each tile that a pass read, and of each before those that what
        // was read could settle otherwise.
        let mut asked: BTreeSet<usize> = BTreeSet::new();
        // Raw text that is open where tiles that were kept start, or is
        // so no more, holds lines of them, or lets them go.
        for (start, old) in core::mem::take(&mut backs) {
            let (Some(base), Some((tile, at, _))) = (&base, state.tree.tile_at_byte(start)) else {
                continue;
            };
            if at != start {
                continue;
            }
            for woken in flip((base, old), (&state, tile), &mut all) {
                read.push(woken);
                all.insert(woken);
                passed.push(woken);
            }
            asked.extend(amiss(&state.tree, tile));
        }
        if prior.is_some() {
            for tile in dependents(&state.tree, &read, &fronts) {
                // A tile that united lines before this, of which one was
                // asked of the text after the tile, is read line by line:
                // that line is asked again, and each line after an opener
                // of raw text reads as what the text after the tile tells.
                let raw = state.tree.tile_at(tile).filter(|(at, rec)| {
                    !made.contains_key(at)
                        && alone_ends(rec).is_some_and(|lines| lines.offers & SpanEnds::SCANS != 0)
                });
                match raw {
                    Some((at, _)) => drop(stale.insert(at)),
                    None => drop(asked.insert(tile)),
                }
            }
        }
        for start in &passed {
            if let Some((tile, at, _)) = state.tree.tile_at_byte(*start) {
                if at == *start {
                    asked.insert(tile);
                }
            }
        }
        // So is a tile whose lines go on from lines that end in other than
        // what it was read as starting in: one where a stretch starts, and
        // the tile after one that was settled.
        for start in &fronts {
            if let Some((tile, _, _)) = state.tree.tile_at_byte(*start) {
                if misled(&state.tree, tile) {
                    asked.insert(tile);
                }
            }
        }
        // The tiles to ask again after tiles are read as one, or line by
        // line: those that were told how their markers pair, and read
        // again, and those with a scan that waits for that.
        let mut retold: Vec<usize> = Vec::new();
        while let Some(tile) = asked.pop_first() {
            // What ties the lines that a tile unites is told by each line
            // read alone, as text that starts in what it does: a tile that
            // united lines before this, and starts in other than it was
            // read as, is read line by line.
            let united = state
                .tree
                .tile_at(tile)
                .filter(|(at, rec)| rec.alone.is_some() && !made.contains_key(at))
                .map(|(at, _)| at);
            if let Some(at) = united.filter(|_| misled(&state.tree, tile)) {
                stale.insert(at);
                continue;
            }
            let before = state.tree.clone();
            let (wide, reread) = settle(&mut state, tile, profile, switches, counters);
            // What the text of the tile ends in tells what the lines
            // after it are: raw text holds them, or lets them go, and the
            // first of them that was read as other than it is now is
            // settled.
            if reread {
                for woken in flip((&before, tile + 1), (&state, tile + 1), &mut all) {
                    read.push(woken);
                    all.insert(woken);
                    asked.extend(state.tree.tile_at_byte(woken).map(|(tile, _, _)| tile));
                }
            }
            asked.extend(amiss(&state.tree, tile + 1));
            let Some((at, rec)) = state.tree.tile_at(tile) else {
                continue;
            };
            if reread || wide.is_some() {
                read.push(at);
            }
            if reread {
                all.insert(at);
            }
            if let (true, Some(prior)) = (reread, prior) {
                let bounds = Bounds::new(at, at + rec.tile_bytes);
                let next = Effects {
                    replaced: vec![(rec.owner_id, bounds, bounds)],
                    ..Effects::default()
                };
                effects.then(next, prior);
            }
            if let Some(wide) = wide {
                formed.push((tile, wide));
            }
        }
        // What pairs across the lines is paired once each line is as the
        // text around it leaves it, and before what a line scans for
        // ties it to others: a line is told as the text is now, and what
        // it was told before could hold no more. A line that is told how
        // reads as other text then: what it scans for and what ties it
        // are asked anew.
        let told = recouple(
            (&mut state, &mut effects),
            prior,
            (&mut all, &made, &mut stale),
            profile,
            switches,
            counters,
        );
        if !told.is_empty() {
            read.extend(told.iter().copied());
            let mut sorted = told.clone();
            sorted.sort_unstable();
            passed = told;
            // What a scan read ahead before a line was told is of the
            // line as it was, where it read a line that was told: each
            // such tile is asked anew, and reads as one with what ties to
            // it as the lines are told now. What read none of them stays.
            let tree = &state.tree;
            let reads_told = |(first, last): (usize, usize)| {
                let from = tree.tile_at(first).map_or(0, |(at, _)| at);
                let to = tree
                    .tile_at(last)
                    .map_or(usize::MAX, |(at, rec)| at + rec.tile_bytes);
                let place = sorted.partition_point(|at| *at < from);
                sorted.get(place).is_some_and(|at| *at < to)
            };
            let (asked, kept): (Vec<_>, Vec<_>) = core::mem::take(&mut formed)
                .into_iter()
                .partition(|(_, wide)| reads_told(*wide));
            formed = kept;
            passed.extend(
                asked
                    .into_iter()
                    .filter_map(|(tile, _)| state.tree.tile_at(tile))
                    .map(|(at, _)| at),
            );
            // A tile that read lines as one, and is stale now, is read line
            // by line first: what is settled on it before that is not kept,
            // and what was told is asked after that.
            if stale.is_empty() {
                continue;
            }
            retold.append(&mut passed);
        }
        // A tile to read line by line again is read so first: what ties
        // its lines, and ties lines to them, is told by each line alone.
        let list = if stale.is_empty() {
            let list = hulls(&state, &read, &formed);
            // So is a tile that read lines as one before this, and that
            // other lines are tied to now: with those, what tied its
            // lines could be no more, and its lines alone tell.
            for hull in &list {
                for tile in hull.first..=hull.last {
                    if let Some((at, _)) = state
                        .tree
                        .tile_at(tile)
                        .filter(|(at, rec)| rec.alone.is_some() && !made.contains_key(at))
                    {
                        stale.insert(at);
                    }
                }
            }
            list
        } else {
            Vec::new()
        };
        // A tile whose scan the text after it settles, while tiles are
        // read line by line again, is asked anew after that: it is read
        // as one with the tiles that settle it then.
        if !stale.is_empty() {
            retold.extend(
                formed
                    .iter()
                    .filter_map(|(tile, _)| state.tree.tile_at(*tile))
                    .map(|(at, _)| at),
            );
        }
        if stale.is_empty() && list.is_empty() {
            return (state, effects);
        }
        formed.clear();
        let before = state.tree.clone();
        let apart = !stale.is_empty();
        let mut next = Round::default();
        // The last first: a tile before it is where it was then.
        if apart {
            for at in core::mem::take(&mut stale).into_iter().rev() {
                let Some((tile, start, _)) = state.tree.tile_at_byte(at) else {
                    continue;
                };
                if start != at {
                    continue;
                }
                let Some(done) = part(&mut state, tile, profile, ids, switches, counters) else {
                    continue;
                };
                // The lines are each a tile from here on, and no tile
                // that was read after them is what it was.
                let (at, end) = done.bounds;
                let starts: Vec<usize> =
                    made.range(at..end.max(at + 1)).map(|(at, _)| *at).collect();
                for start in starts {
                    made.remove(&start);
                }
                next.take(done, &before, (&mut effects, prior));
            }
        } else {
            for hull in list.iter().rev() {
                let Some(done) = bond(&mut state, hull, profile, ids, switches, counters) else {
                    continue;
                };
                // The tiles of the hull are one tile from here on, and
                // no tile that was read after it is what it was.
                let (at, end) = done.bounds;
                let tile = done.tile.unwrap_or(end);
                let starts: Vec<usize> = made
                    .range(at..tile.max(at + 1))
                    .map(|(at, _)| *at)
                    .collect();
                let held: usize = starts.iter().filter_map(|at| made.remove(at)).sum();
                made.insert(at, done.count + held - starts.len());
                let after: Vec<usize> = made
                    .range(tile.max(at + 1)..end)
                    .map(|(at, _)| *at)
                    .collect();
                for start in after {
                    made.remove(&start);
                }
                next.take(done, &before, (&mut effects, prior));
            }
        }
        next.fronts.reverse();
        next.backs.reverse();
        base = Some(before);
        backs = next.backs;
        if !apart {
            read.clear();
        }
        passed.clone_from(&next.read);
        passed.extend(retold.iter().copied());
        all.extend(next.read.iter().copied());
        read.extend(next.read);
        read.extend(retold);
        stale = next.stale;
        fronts = next.fronts;
    }
}

/// Pair the markers of the lines that pair across tiles, of the tiles
/// `all` that were read and those tied to them ([`couple`]), and tell
/// where each tile starts that was told so and read again: those are
/// read then, and are of `all`. A tile of them that united lines before
/// this, and is none of `made`, could hold what united them no more:
/// it is of `apart` then, and its lines alone tell.
fn recouple(
    (state, effects): (&mut DriverState, &mut Effects),
    prior: Option<&DriverState>,
    (all, made, apart): (
        &mut BTreeSet<usize>,
        &BTreeMap<usize, usize>,
        &mut BTreeSet<usize>,
    ),
    profile: &DialectProfile,
    switches: FaultSwitch,
    counters: &mut Counters,
) -> Vec<usize> {
    let seeds = coupled(state, prior, effects, all);
    let mut read = vec![];
    for tile in couple(state, &seeds, profile, switches, counters) {
        let Some((at, rec)) = state.tree.tile_at(tile) else {
            continue;
        };
        if rec.alone.is_some() && !made.contains_key(&at) {
            apart.insert(at);
        }
        read.push(at);
        all.insert(at);
        if let Some(prior) = prior {
            let bounds = Bounds::new(at, at + rec.tile_bytes);
            let next = Effects {
                replaced: vec![(rec.owner_id, bounds, bounds)],
                ..Effects::default()
            };
            effects.then(next, prior);
        }
    }
    read
}

/// The tiles from `first` to `last`, which hold lines of the paragraph
/// whose scope is at `depth`, whose lines have loose ends that pair with
/// those of other lines: the item of each that is its lines, and how much
/// the text of the paragraph holds from `first` to before them. The lines
/// between that have none are not walked.
fn loose(
    tree: &TileTree,
    (first, last): (usize, usize),
    depth: usize,
) -> Vec<(Spot, Width, CiteScan)> {
    let sorts = pairs_in(tree, (first, last), depth);
    loose_of(tree, (first, last), depth, (sorts, sorts))
}

/// The sorts of loose ends that pair among the lines of a paragraph in
/// the tiles from `first` to `last`: what a bracket around a line holds
/// as its own pairs where a line of them leaves a bracket open, and with
/// nothing else.
fn pairs_in(tree: &TileTree, (first, last): (usize, usize), depth: usize) -> u64 {
    let lines = Lines { tree, depth };
    let item_of = |tile: usize| prose_at(tree, tile).map(|prose| (prose.item, prose.ends));
    let from = Spot {
        tile: first,
        item: item_of(first).map_or(0, |(item, _)| item),
    };
    // The first lines of the paragraph that offer a bracket, when one
    // does: the last lines of it are no whole lines.
    let label = |span: &SpanRun| span.tail & SpanEnds::LABEL;
    let stop = lines
        .ahead(from, |span| span.tail_whole && label(span) == 0)
        .stop
        .filter(|(spot, _)| spot.tile < last);
    let offers = stop.map_or(0, |(_, stats)| label(&stats.span))
        | item_of(last).map_or(0, |(_, ends)| ends.offers);
    if offers & SpanEnds::LABEL == 0 {
        PAIRS
    } else {
        COUPLES
    }
}

/// The tiles from `first` to `last`, likewise, whose lines show a loose
/// end of the sorts `shows` or offer one of the sorts `offers`
/// ([`loose`]).
fn loose_of(
    tree: &TileTree,
    (first, last): (usize, usize),
    depth: usize,
    (shows, offers): (u64, u64),
) -> Vec<(Spot, Width, CiteScan)> {
    let lines = Lines { tree, depth };
    let item_of = |tile: usize| prose_at(tree, tile).map(|prose| (prose.item, prose.ends));
    let mut out = Vec::new();
    let mut seen = Width::default();
    // What the lines hold since the last lines with such ends.
    let mut since = CiteScan::default();
    let mut from = Spot {
        tile: first,
        item: item_of(first).map_or(0, |(item, _)| item),
    };
    loop {
        let run = lines.ahead(from, |span| {
            span.lead_whole && span.tail_whole && span.lead & shows == 0 && span.tail & offers == 0
        });
        seen = seen.with(run.stats.width);
        since = since.combine(run.stats.width.cite);
        let Some((spot, stats)) = run.stop.filter(|(spot, _)| spot.tile <= last) else {
            return out;
        };
        // The first lines of the paragraph and its last are no stretch of
        // whole lines of it, whatever they have.
        let ends = item_of(spot.tile)
            .filter(|(item, _)| *item == spot.item)
            .is_some_and(|(_, ends)| ends.offers & offers != 0 || ends.shows & shows != 0);
        if ends {
            out.push((spot, seen, since));
            since = CiteScan::default();
        } else {
            since = since.combine(stats.width.cite);
        }
        seen = seen.with(stats.width);
        from = Spot {
            tile: spot.tile,
            item: spot.item + 1,
        };
    }
}

/// A host of lines whose markers pair with those of other lines: the
/// tile it is of and which host of it, how much the text of the
/// paragraph holds before its text, and what it holds since the host
/// before this one.
struct Coupled {
    tile: usize,
    slot: usize,
    before: Width,
    since: CiteScan,
}

/// The hosts of the lines of the paragraph whose scope is at `depth`, in
/// the tiles from `first` to `last`, whose lines have loose ends that
/// pair with those of other lines, in the order of the text.
fn couples(tree: &TileTree, tiles: (usize, usize), depth: usize) -> Vec<Coupled> {
    let mut hosts: Vec<Coupled> = Vec::new();
    for (spot, seen, mut since) in loose(tree, tiles, depth) {
        let Some((_, rec)) = tree.tile_at(spot.tile) else {
            continue;
        };
        let Some(TileItem::Node(TileNode::Leaf {
            node,
            resumed,
            seam,
            lines: LeafLines::Text { .. },
            ..
        })) = rec.rel_items.get(spot.item)
        else {
            continue;
        };
        let mut before = seen;
        for (slot, host) in rec.hosts.iter().enumerate() {
            if !hosted(node, host) {
                continue;
            }
            // The line ending before a line that goes on.
            if hosts.last().is_none_or(|last| last.tile != spot.tile) {
                before.spaces +=
                    usize::from(*resumed && !*seam && host.data.lex.0 == LexMode::Text);
            }
            hosts.push(Coupled {
                tile: spot.tile,
                slot,
                before,
                since: core::mem::take(&mut since),
            });
            before = before.with(host.data.width);
        }
    }
    hosts
}

/// What the host `slot` of the tile `tile` read.
fn read_of(state: &DriverState, tile: usize, slot: usize) -> Option<Arc<InlineData>> {
    state
        .tree
        .tile_at(tile)
        .and_then(|(_, rec)| rec.hosts.get(slot))
        .map(|host| Arc::clone(&host.data))
}

/// More bytes than a label holds: 999 characters (`CommonMark` 6.3), which
/// are at most four bytes each.
const LABEL_PAST: usize = LINK_REFERENCE_SIZE_MAX * 4 + 1;

/// The last `count` bytes of the text of the lines of a paragraph before
/// the host `slot` of `tile`, as a label holds them: the bytes of the
/// lines, with none of the prefixes of the containers around them.
fn text_before(state: &DriverState, (tile, slot): (usize, usize), count: usize) -> Vec<u8> {
    let mut parts: Vec<Vec<u8>> = vec![];
    let mut left = count;
    let (mut tile, mut below) = (tile, Some(slot));
    while left > 0 {
        let Some((base, rec)) = state.tree.tile_at(tile) else {
            break;
        };
        let Some(TileItem::Node(TileNode::Leaf { node, .. })) =
            prose_of(rec).and_then(|prose| rec.rel_items.get(prose.item))
        else {
            break;
        };
        let hosts = &rec.hosts[..below.unwrap_or(rec.hosts.len()).min(rec.hosts.len())];
        let lines = hosts.iter().rev().filter(|host| hosted(node, host));
        for piece in lines.flat_map(|host| host.rel_pieces.iter().rev()) {
            if left > 0 {
                let from = piece.start.max(piece.end.saturating_sub(left));
                let mut part = vec![];
                state
                    .text
                    .read_into(Bounds::new(base + from, base + piece.end), &mut part);
                left -= piece.end - from;
                parts.push(part);
            }
        }
        let Some(before) = tile.checked_sub(1) else {
            break;
        };
        (tile, below) = (before, None);
    }
    parts.reverse();
    parts.concat()
}

/// A label start that the text of a host leaves open, among those of the
/// lines of a paragraph: a `]` of a host after it could close it.
#[allow(clippy::struct_excessive_bools)]
struct Start {
    /// Which of the hosts it is of, and which of the starts that the
    /// host leaves open.
    host: usize,
    nth: usize,
    kind: LabelKind,
    inactive: bool,
    /// Whether a link formed in the text after it, with it the innermost
    /// start open: each start from it down to the innermost inline note
    /// is then none of a link.
    marked: bool,
    /// How much the text of the paragraph holds up to the end of its
    /// host, and how much bytes of that are after it.
    past: Width,
    rest: usize,
    /// What the text holds at its level, from it to the start after it,
    /// or to where the hosts are walked to.
    scan: CiteScan,
    /// Whether it is right after a key, and could be its tail; whether
    /// that key is the first of its section; and whether the start is
    /// told to be in a group or a tail, which takes such a key.
    author: bool,
    first: bool,
    taken: bool,
    /// The start that is open right before it.
    below: Option<usize>,
    /// What a `]` after its host made of it.
    fate: Option<Fate>,
}

impl Start {
    /// Whether a `]` after its host made a group or a tail of it.
    fn cite(&self) -> bool {
        matches!(
            self.fate,
            Some(Fate::Formed(LabelKind::Group | LabelKind::Tail { .. }))
        )
    }
}

/// The label starts that are open at a place in the lines of a paragraph:
/// each start of the lines so far, the innermost one that is open, and
/// how much are.
#[derive(Default)]
struct Open {
    starts: Vec<Start>,
    top: Option<usize>,
    depth: usize,
}

impl Open {
    /// The innermost `count` starts as a text is told of them, the
    /// outermost first, where the text of the paragraph holds `before`
    /// up to the text.
    fn told(&mut self, count: usize, before: Width) -> Vec<Far> {
        // A start more than a label before the text is as far as each
        // such start: what the text is told is the same wherever it is.
        let most = LABEL_PAST;
        let mut list = vec![];
        let mut at = self.top;
        let mut passes = false;
        while let Some(index) = at.filter(|_| list.len() < count) {
            let start = &mut self.starts[index];
            passes |= start.marked;
            if passes {
                match start.kind {
                    LabelKind::Note => passes = false,
                    LabelKind::Image => {}
                    _ => start.inactive = true,
                }
            }
            list.push(Far {
                kind: start.kind,
                inactive: start.inactive,
                outer: Outer {
                    reach: (before.bytes - start.past.bytes + start.rest).min(most),
                    scan: start.scan,
                    author: start.author,
                    taken: start.taken,
                },
            });
            at = start.below;
        }
        list.reverse();
        list
    }

    /// A link formed where the innermost start that is open is this one.
    fn mark(&mut self) {
        if let Some(at) = self.top {
            self.starts[at].marked = true;
        }
    }

    /// The starts right after the first key of a section of the group or
    /// the tail that each is in: the host of each and which of its starts
    /// it is.
    fn taken(&self) -> BTreeSet<(usize, usize)> {
        let around = |start: &Start| start.below.is_some_and(|below| self.starts[below].cite());
        self.starts
            .iter()
            .filter(|start| start.first && around(start))
            .map(|start| (start.host, start.nth))
            .collect()
    }

    /// The innermost start that is open holds `scan` after what it held.
    fn holds(&mut self, scan: CiteScan) {
        if let Some(at) = self.top {
            self.starts[at].scan = self.starts[at].scan.combine(scan);
        }
    }

    /// Take the innermost start that is open: a `]` closed it.
    fn close(&mut self) -> Option<usize> {
        let at = self.top?;
        let start = &self.starts[at];
        let passes = start.marked && start.kind != LabelKind::Note;
        self.top = start.below;
        self.depth -= 1;
        if passes {
            self.mark();
        }
        Some(at)
    }
}

/// What the brackets of a host come to among those of the lines of its
/// paragraph: which of the starts are its own, the starts of text before
/// it that a `]` of it made a node of, in the order they end, and the
/// innermost start that is open after them.
#[derive(Default)]
struct Bracketed {
    own: Range<usize>,
    closed: Vec<usize>,
    under: Option<usize>,
    /// What that start held where the text of the host starts, or where
    /// the start after it did.
    entry: Option<CiteScan>,
}

/// What reads the text of hosts again as the text around them tells: the
/// state, and the tiles of the hosts that were read again.
struct Teller<'a> {
    state: &'a mut DriverState,
    profile: &'a DialectProfile,
    switches: FaultSwitch,
    counters: &'a mut Counters,
    told: Vec<usize>,
}

impl Teller<'_> {
    /// Read the host `slot` of `tile` again with what `tell` tells, and
    /// tell what it reads then.
    fn tell(&mut self, (tile, slot): (usize, usize), tell: Told<'_>, follows: Asked) {
        rehost(
            self.state,
            (tile, slot),
            (tell, follows),
            self.profile,
            self.switches,
            self.counters,
        );
        self.told.push(tile);
    }
}

/// Pair the brackets of the lines of a paragraph across the tiles they
/// are in: `hosts` are those with a label start that no `]` of their text
/// followed, or with a `]` or a link that a start before their text
/// turns. Each is told the innermost starts that are open before it, as
/// much as it closes, and tells what each `]` makes of the start it
/// closes; then each host with a start that a `]` after it closed is told
/// what the start is. A host with a `]` a label or less after a start is
/// told the text between the two, which could be the label of a
/// reference: no tile is read as one with another for its brackets.
/// Tells each start of the lines, and what the brackets of each host
/// come to.
fn brackets(teller: &mut Teller<'_>, hosts: &[Coupled]) -> (Vec<Start>, Vec<Bracketed>) {
    // A tail whose key is the first of its section in a group or a tail
    // around it is what it is with no key. What the bracket around a
    // start is, its `]` tells, after the `]` of the start: the hosts are
    // walked again with what that told, until it tells no more. Each walk
    // settles the brackets one deeper, and reads a host again only where
    // it is told other than before: the first walk tells each host of
    // the starts before it what it was told last, so that hosts whose
    // brackets are as they were are not read again.
    let mut taken: Option<BTreeSet<(usize, usize)>> = None;
    let mut walks = 0;
    let (open, found) = loop {
        let (open, found) = paired(teller, hosts, taken.as_ref());
        let next = open.taken();
        walks += 1;
        if taken.as_ref() == Some(&next) || walks > hosts.len() + 1 {
            break (open, found);
        }
        taken = Some(next);
    };
    // Whether each start is in a link that a `]` after its host closes,
    // or is the start of one.
    let mut within: Vec<bool> = Vec::with_capacity(open.starts.len());
    for start in &open.starts {
        let link = matches!(start.fate, Some(Fate::Formed(kind)) if kind.links());
        within.push(link || start.below.is_some_and(|below| within[below]));
    }
    for (host, found) in hosts.iter().zip(&found) {
        let Some(data) = read_of(teller.state, host.tile, host.slot) else {
            continue;
        };
        let linked = found.under.is_some_and(|under| within[under]);
        let mut fates: Vec<Option<Fate>> = open.starts[found.own.clone()]
            .iter()
            .map(|start| start.fate)
            .collect();
        if fates.iter().all(Option::is_none) {
            fates.clear();
        }
        // A host in a group or a tail, with a `;` of it or the first key
        // of a section of it, reads the citations that it holds.
        let floor = found
            .under
            .map(|under| &open.starts[under])
            .filter(|start| start.cite())
            .zip(found.entry)
            .and_then(|(start, scan)| {
                let own = data.brackets.spans.get(data.brackets.made.len());
                let own = own.copied().unwrap_or_default();
                let held = if data.brackets.made.is_empty() {
                    scan
                } else {
                    scan.combine(CiteScan::HELD)
                };
                (own.has_semi || (own.first_has_key && !held.open_has_key())).then_some(Floor {
                    scan,
                    suffix: matches!(
                        start.fate,
                        Some(Fate::Formed(LabelKind::Tail { suffix: true, .. }))
                    ),
                })
            });
        if fates != data.brackets.fates
            || floor != data.brackets.floor
            || linked != data.brackets.linked
        {
            let tell = Told {
                fates: &fates,
                floor,
                linked,
                // How the runs paired is of the runs that the text had
                // with the brackets as they were told before: `runs`
                // pairs those that it has now.
                ties: None,
                ..Told::of(&data)
            };
            teller.tell((host.tile, host.slot), tell, data.follows);
        }
    }
    (open.starts, found)
}

/// Walk `hosts` once, as [`brackets`] does: each is told the starts that
/// are open before it, of which those of `taken` are right after the
/// first key of a section around them, and tells what its `]` make of
/// them. With no `taken`, each host is told of that what it was told
/// last.
fn paired(
    teller: &mut Teller<'_>,
    hosts: &[Coupled],
    taken: Option<&BTreeSet<(usize, usize)>>,
) -> (Open, Vec<Bracketed>) {
    let mut open = Open::default();
    let mut found: Vec<Bracketed> = vec![];
    // The key that ends the text of the host before, where one does:
    // which of the starts it is, and how much the text of the paragraph
    // holds up to the end of that host.
    let mut last: Option<(usize, usize)> = None;
    // Each start that starts a text right after such a key, and the key:
    // what a `]` of text after makes of the start, it makes of the key.
    let mut heads: Vec<(usize, usize)> = vec![];
    for (index, host) in hosts.iter().enumerate() {
        let place = (host.tile, host.slot);
        let Some(mut data) = read_of(teller.state, host.tile, host.slot) else {
            found.push(Bracketed::default());
            continue;
        };
        // The innermost start holds what is between the host before
        // this one and this.
        open.holds(host.since);
        // Each `]` that found no start in its text closes one before it,
        // and a link that such a start turns is told the innermost that
        // those leave open.
        let wants = |data: &InlineData| {
            data.brackets.made.len() + data.brackets.lone + usize::from(data.brackets.turns)
        };
        // A bracket that starts the text right after a key that ends the
        // text before it could be the tail of that key: the text is told
        // of the key, and whether a bracket around it takes the key.
        let near = last.take().filter(|(_, end)| *end == host.before.bytes);
        let mut tailed = near.map(|(at, _)| open.starts[at].taken);
        if taken.is_none() {
            tailed = tailed.map(|now| data.brackets.tailed.unwrap_or(now));
        }
        let mut count = 0;
        loop {
            count = count.max(wants(&data)).min(open.depth);
            let mut far = open.told(count, host.before);
            if taken.is_none() && far.len() == data.brackets.far.len() {
                for (far, last) in far.iter_mut().zip(&data.brackets.far) {
                    far.outer.taken = last.outer.taken;
                }
            }
            // What is between the text and each start that is a label
            // or less before it could be of a label.
            let reach = far.iter().map(|far| far.outer.reach);
            let reach = reach.filter(|reach| *reach < LABEL_PAST).max();
            let lead = reach.map_or(vec![], |reach| text_before(teller.state, place, reach));
            if far != data.brackets.far
                || lead != data.brackets.lead
                || tailed != data.brackets.tailed
            {
                let tell = Told {
                    far: &far,
                    lead: &lead,
                    tailed,
                    ties: None,
                    ..Told::of(&data)
                };
                teller.tell(place, tell, data.follows);
                let Some(next) = read_of(teller.state, host.tile, host.slot) else {
                    break;
                };
                data = next;
            }
            if data.brackets.lone > 0 && far.len() < open.depth {
                count = (2 * far.len()).max(1);
            } else if far.len() >= wants(&data).min(open.depth) {
                break;
            }
        }
        // The text tells what its first bracket makes of that key.
        if let (Some((at, _)), Some(suffix)) = (near, data.brackets.heads) {
            open.starts[at].fate = Some(Fate::Formed(LabelKind::Tail {
                author: None,
                fallback: Fallback::Data,
                suffix,
            }));
        }
        let mut closed = vec![];
        for (seen, fate) in data.brackets.made.iter().enumerate() {
            if data.brackets.marks == Some(seen) {
                open.mark();
            }
            let Some(at) = open.close() else {
                break;
            };
            match fate {
                Fate::Formed(_) => {
                    open.starts[at].fate = Some(*fate);
                    closed.push(at);
                }
                Fate::Shut(_) => open.starts[at].fate = Some(*fate),
            }
        }
        if data.brackets.marks == Some(data.brackets.made.len()) {
            open.mark();
        }
        // The innermost start that is open then holds each bracket that
        // the text closed as a bracket, and what the text has after
        // those, up to its first start that is open.
        let mut spans = data.brackets.spans.iter().skip(data.brackets.made.len());
        let entry = open.top.map(|top| open.starts[top].scan);
        if !data.brackets.made.is_empty() {
            open.holds(CiteScan::HELD);
        }
        let held = open.top.map(|top| open.starts[top].scan);
        open.holds(spans.next().copied().unwrap_or_default());
        let under = open.top;
        let from = open.starts.len();
        for (nth, start) in data.brackets.open.iter().enumerate() {
            // Whether the key before the start is the first of its
            // section: of what the text holds of it, and of what the
            // text before does.
            let first = match start.author {
                Some(Author::First) => true,
                Some(Author::Open) => held.is_some_and(|held| !held.open_has_key()),
                Some(Author::Ahead) => near.is_some_and(|(at, _)| open.starts[at].first),
                Some(Author::Rest) | None => false,
            };
            if let (Some(Author::Ahead), Some((at, _))) = (start.author, near) {
                heads.push((open.starts.len(), at));
            }
            open.starts.push(Start {
                host: index,
                nth,
                kind: start.kind,
                inactive: start.inactive,
                marked: false,
                past: host.before.with(data.width),
                rest: start.rest,
                scan: spans.next().copied().unwrap_or_default(),
                author: start.author.is_some(),
                first,
                taken: taken.is_some_and(|taken| taken.contains(&(index, nth))),
                below: open.top,
                fate: None,
            });
            open.top = Some(open.starts.len() - 1);
            open.depth += 1;
        }
        // The key that ends the text is a start that the first bracket of
        // the text after alone could close: it is of the starts of the
        // host, the last of them, and no `]` after that text finds it.
        if let Some(author) = data.brackets.author {
            let nth = data.brackets.open.len();
            let past = host.before.with(data.width);
            let first = match author {
                Author::First => true,
                Author::Open if nth == 0 => held.is_some_and(|held| !held.open_has_key()),
                Author::Open | Author::Rest | Author::Ahead => false,
            };
            open.starts.push(Start {
                host: index,
                nth,
                kind: LabelKind::Link,
                inactive: false,
                marked: false,
                past,
                rest: 0,
                scan: CiteScan::default(),
                author: true,
                first,
                taken: taken.is_some_and(|taken| taken.contains(&(index, nth))),
                below: open.top,
                fate: None,
            });
            last = Some((open.starts.len() - 1, past.bytes));
        }
        found.push(Bracketed {
            own: from..open.starts.len(),
            closed,
            under,
            entry,
        });
    }
    for (own, key) in heads {
        if let Some(Fate::Formed(LabelKind::Tail { .. })) = open.starts[own].fate {
            open.starts[key].fate = open.starts[own].fate;
        }
    }
    (open, found)
}

/// Pair the runs of attention markers of the lines of a paragraph across
/// the tiles they are in: `hosts` are those with a run that the text of
/// another could pair with. The runs are paired as the runs of one text,
/// each in the innermost node of a label that it is in, of those that
/// start in one host and end in another (`starts` and `found` tell them,
/// for the hosts `known`), and each host whose runs pair otherwise so
/// than its text alone pairs them is told how: a pair with one run
/// elsewhere leaves a node open at that end of the tile.
fn runs(
    teller: &mut Teller<'_>,
    hosts: &[Coupled],
    (starts, found, known): (&[Start], &[Bracketed], &[Coupled]),
) {
    // The innermost node of a label that each start is in, or is.
    let mut floor: Vec<Option<usize>> = Vec::with_capacity(starts.len());
    for (at, start) in starts.iter().enumerate() {
        let node = if matches!(start.fate, Some(Fate::Formed(_))) {
            Some(at)
        } else {
            start.below.and_then(|below| floor[below])
        };
        floor.push(node);
    }
    let blank = Bracketed::default();
    let mut lots: Vec<Lot> = Vec::new();
    let mut froms: Vec<usize> = Vec::new();
    // Which part of a citation the text of each start is in where a host
    // starts, of those that a group or a tail holds: a key or a `;` of
    // the start ends one, and a run pairs in the part that it is in.
    let mut parts: Vec<usize> = vec![0; starts.len()];
    // Each part that holds a run, in the order the runs come to them.
    let mut held: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    for host in hosts {
        froms.push(lots.len());
        let Some(data) = read_of(teller.state, host.tile, host.slot) else {
            continue;
        };
        let found = known
            .iter()
            .position(|other| (other.tile, other.slot) == (host.tile, host.slot))
            .map_or(&blank, |at| &found[at]);
        let formed: Vec<usize> = found
            .own
            .clone()
            .filter(|at| floor[*at] == Some(*at))
            .collect();
        let under = found.under.and_then(|at| floor[at]);
        // A host that is told of the group or the tail around it ends in
        // a part of that, which is the outermost node its text leaves
        // open, and another than the one it starts in where a `;` or the
        // key of the section ends that.
        let turns = data.brackets.floor.zip(under).map(|(told, at)| {
            let made = data.brackets.made.len();
            let own = data.brackets.spans.get(made).copied().unwrap_or_default();
            let ends = own.has_semi || (own.first_has_key && !told.held(made > 0));
            (at, parts[at] + usize::from(ends))
        });
        lots.extend(data.lots.iter().map(|lot| {
            let part = match (lot.within(), turns) {
                (Some(0), Some(part)) => Some(part),
                (Some(place), _) => formed
                    .get(place - usize::from(turns.is_some()))
                    .map(|at| (*at, 0)),
                (None, _) => found
                    .closed
                    .get(lot.stack)
                    .copied()
                    .or(under)
                    .map(|at| (at, parts[at])),
            };
            let next = held.len();
            let node = part.map(|part| *held.entry(part).or_insert(next));
            lot.placed(host.before.spaces, node)
        }));
        if let Some((at, part)) = turns {
            parts[at] = part;
        }
    }
    let (pairs, _) = attention::pair(&mut lots);
    let host_of = |run: usize| froms.partition_point(|from| *from <= run) - 1;
    let mut ties: Vec<Vec<Pair>> = vec![vec![]; hosts.len()];
    for each in pairs {
        let (Some(open), Some(close)) = (each.open, each.close) else {
            continue;
        };
        let (opener, closer) = (host_of(open), host_of(close));
        let (open, close) = (open - froms[opener], close - froms[closer]);
        if opener == closer {
            ties[opener].push(Pair {
                open: Some(open),
                close: Some(close),
                take: each.take,
            });
        } else {
            ties[opener].push(Pair {
                open: Some(open),
                close: None,
                take: each.take,
            });
            ties[closer].push(Pair {
                open: None,
                close: Some(close),
                take: each.take,
            });
        }
    }
    for (host, ties) in hosts.iter().zip(ties) {
        let Some(data) = read_of(teller.state, host.tile, host.slot) else {
            continue;
        };
        // A host whose runs pair as its text alone pairs them is told
        // nothing.
        let (alone, _) = attention::pair(&mut data.lots.clone());
        let ties = (ties != alone).then_some(ties);
        if ties == data.ties {
            continue;
        }
        let tell = Told {
            ties: ties.as_deref(),
            ..Told::of(&data)
        };
        teller.tell((host.tile, host.slot), tell, data.follows);
    }
}

/// Pair the markers of the lines of a paragraph that pair across the
/// tiles they are in: runs of attention markers, and brackets. Each tile
/// is read alone, and pairs the markers of its text as that text has
/// them; a marker that text of another tile could pair with is a loose
/// end of the lines. The markers of the tiles that such ends tie are
/// paired as those of one text ([`brackets`], [`runs`]), and each tile
/// whose markers pair otherwise so is told how, and read again with it.
/// A tile with no such end is neither read nor walked, so what is between
/// two markers that pair is as it was.
///
/// `seeds` are the tiles whose lines the transaction read, and those tied
/// to lines that it read or took away: the lines of no other tile pair
/// otherwise than before. Tells the tiles that were read again.
fn couple(
    state: &mut DriverState,
    seeds: &BTreeSet<usize>,
    profile: &DialectProfile,
    switches: FaultSwitch,
    counters: &mut Counters,
) -> Vec<usize> {
    let mut teller = Teller {
        state,
        profile,
        switches,
        counters,
        told: Vec::new(),
    };
    let mut done: Option<usize> = None;
    for seed in seeds {
        if done.is_some_and(|last| *seed <= last) {
            continue;
        }
        let tree = &teller.state.tree;
        // Lines that raw text holds as written pair with nothing.
        let prose = tree
            .tile_at(*seed)
            .and_then(|(_, rec)| prose_of(rec))
            .filter(|_| !veiled(tree, *seed));
        let Some(prose) = prose else {
            // What is no line of a paragraph with lines elsewhere, and
            // lines that pair with nothing, pair as each is read alone,
            // whatever its host was told before.
            let slots = tree.tile_at(*seed).map_or(0, |(_, rec)| rec.hosts.len());
            for slot in 0..slots {
                let Some(data) = read_of(teller.state, *seed, slot).filter(|data| {
                    data.ties.is_some()
                        || !data.brackets.far.is_empty()
                        || !data.brackets.fates.is_empty()
                        || data.brackets.floor.is_some()
                        || data.brackets.linked
                        || data.brackets.tailed.is_some()
                }) else {
                    continue;
                };
                let tell = Told {
                    ties: None,
                    far: &[],
                    lead: &[],
                    fates: &[],
                    floor: None,
                    linked: false,
                    tailed: None,
                    ..Told::of(&data)
                };
                teller.tell((*seed, slot), tell, data.follows);
            }
            continue;
        };
        let tiles = tied(tree, (*seed, *seed), prose.depth, COUPLES);
        done = Some(tiles.1);
        let known = couples(tree, tiles, prose.depth);
        let (starts, found) = brackets(&mut teller, &known);
        // What a host holds is told anew by what it read last.
        let hosts = couples(&teller.state.tree, tiles, prose.depth);
        runs(&mut teller, &hosts, (&starts, &found, &known));
    }
    teller.told
}

/// The tiles whose markers could pair otherwise after a transaction from
/// `prior` that read the tiles which start at `read`, and did `effects`:
/// each tile that was read, and each that had lines tied to lines that
/// are no more as they were.
fn coupled(
    state: &DriverState,
    prior: Option<&DriverState>,
    effects: &Effects,
    read: &BTreeSet<usize>,
) -> BTreeSet<usize> {
    let mut seeds: BTreeSet<usize> = read
        .iter()
        .filter_map(|start| state.tree.tile_at_byte(*start))
        .map(|(tile, _, _)| tile)
        .collect();
    let Some(prior) = prior else {
        return seeds;
    };
    let was = effects
        .removed
        .iter()
        .map(|(_, old)| old.start)
        .chain(effects.replaced.iter().map(|(_, old, _)| old.start));
    let old: BTreeSet<usize> = was
        .filter_map(|start| prior.tree.tile_at_byte(start))
        .map(|(tile, _, _)| tile)
        .collect();
    let now = Half::new(state);
    let mut done: Option<usize> = None;
    for tile in old {
        if done.is_some_and(|last| tile <= last) {
            continue;
        }
        // Lines with no such end were between the markers of the lines
        // around them, which could pair across them.
        let Some(prose) = prior.tree.tile_at(tile).and_then(|(_, rec)| prose_of(rec)) else {
            continue;
        };
        let (first, last) = tied(&prior.tree, (tile, tile), prose.depth, COUPLES);
        done = Some(last);
        for (spot, _, _) in loose(&prior.tree, (first, last), prose.depth) {
            let owner = prior.tree.tile_at(spot.tile).map(|(_, rec)| rec.owner_id);
            seeds.extend(
                owner
                    .and_then(|owner| now.piece(owner))
                    .map(|(tile, _)| tile),
            );
        }
    }
    seeds
}

impl Effects {
    /// What this pass and then the pass `next`, which read tiles again on
    /// the same text, did to the tiles of `prior`.
    fn then(&mut self, next: Effects, prior: &DriverState) {
        let prior = Half::new(prior);
        let was = |owner: OwnerId| prior.piece_of(owner);
        for (owner, _) in next.removed {
            self.remote.retain(|(other, _)| *other != owner);
            if let Some(at) = self.inserted.iter().position(|(other, _)| *other == owner) {
                self.inserted.remove(at);
            } else if let Some(at) = self
                .replaced
                .iter()
                .position(|(other, _, _)| *other == owner)
            {
                let (_, old, _) = self.replaced.remove(at);
                self.removed.push((owner, old));
            } else if let Some(old) = was(owner) {
                self.removed.push((owner, old));
            }
        }
        for (owner, _, now) in next.replaced {
            self.remote.retain(|(other, _)| *other != owner);
            if let Some(entry) = self.inserted.iter_mut().find(|(other, _)| *other == owner) {
                entry.1 = now;
            } else if let Some(entry) = self
                .replaced
                .iter_mut()
                .find(|(other, _, _)| *other == owner)
            {
                entry.2 = now;
            } else if let Some(old) = was(owner) {
                self.replaced.push((owner, old, now));
            }
        }
        self.inserted.extend(next.inserted);
    }
}

fn is_identical_reused_tile(
    pos_map: &PositionMap,
    o_start: usize,
    o_rec: &TileRecord,
    t_start: usize,
    raw: &RawTile,
) -> bool {
    let old_bounds = Bounds::new(o_start, o_start + o_rec.tile_bytes);
    !old_bounds_touched(pos_map, old_bounds)
        && pos_map.old_to_new(o_start, Side::Right) == t_start
        && raw.tile_bytes == o_rec.tile_bytes
        && raw.entry_state == o_rec.entry_state
        && raw.exit_state == o_rec.exit_state
        && raw.kept_depth == o_rec.kept_depth
        && raw.held_depth == o_rec.held_depth
        && raw.built_at_eof == o_rec.built_at_eof
        && events_equal(&raw.block_events, &o_rec.block_events)
}

fn events_equal(left: &[Event], right: &[Event]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    for (a, b) in left.iter().zip(right) {
        if a.kind != b.kind
            || a.name != b.name
            || a.point.line != b.point.line
            || a.point.column != b.point.column
            || a.point.index != b.point.index
            || a.point.vs != b.point.vs
        {
            return false;
        }
        match (&a.link, &b.link) {
            (None, None) => {}
            (Some(la), Some(lb)) => {
                if la.previous != lb.previous || la.next != lb.next || la.content != lb.content {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

fn last_piece_order_key(pieces: &[BlockPiece]) -> Option<OrderKey> {
    for piece in pieces.iter().rev() {
        match piece {
            BlockPiece::Records(recs) => {
                if let Some(last) = recs.last() {
                    return Some(last.order_key.clone());
                }
            }
            BlockPiece::Tiles(_) => return None,
        }
    }
    None
}

fn add_sub_counters(dst: &mut Counters, sub: &Counters) {
    dst.scanned_bytes += sub.scanned_bytes;
    dst.failed_probe_bytes += sub.failed_probe_bytes;
    dst.block_lines += sub.block_lines;
    dst.inline_hosts += sub.inline_hosts;
    dst.inline_bytes += sub.inline_bytes;
    dst.ref_lookups += sub.ref_lookups;
    dst.semantic_key_count += sub.semantic_key_count;
    dst.created_blocks += sub.created_blocks;
    dst.created_inlines += sub.created_inlines;
    dst.index_updates += sub.index_updates;
    dst.tree_steps += sub.tree_steps;
    dst.ran_to_eof |= sub.ran_to_eof;
}

fn rebuild_all_on_text(
    text: TextStore,
    doc_span_end: usize,
    profile: &DialectProfile,
    relations: &mut RelationIndex,
    ids: &mut IdSource,
    switches: FaultSwitch,
) -> (DriverState, Counters) {
    let mut counters = Counters::default();
    let doc_len = text.len_bytes();
    if doc_len == 0 {
        counters.ran_to_eof = true;
        return (
            DriverState {
                text,
                tree: TileTree::default(),
                relations: core::mem::take(relations),
                doc_span_end,
                _sealed: (),
            },
            counters,
        );
    }

    let mut raw_tiles = Vec::new();
    let mut pos = 0usize;
    let mut cur_cp = CheckpointState::doc_start(profile.id());
    while pos < doc_len {
        let raw = scan_tile_at(
            &text,
            profile,
            (pos, 0, &[], (&[], None)),
            &cur_cp,
            switches,
            &mut counters,
        );
        cur_cp = raw.exit_state.clone();
        cur_cp.at_doc_start = false;
        pos += raw.tile_bytes;
        raw_tiles.push(raw);
    }
    counters.ran_to_eof = true;

    let ord_list = OrderKey::between(None, None, raw_tiles.len());
    let mut owner_orders = Vec::with_capacity(raw_tiles.len());
    let mut added_defs = Vec::new();
    for (raw, ord_key) in raw_tiles.iter().zip(ord_list) {
        let owner = ids.alloc_owner();
        if !raw.defs.is_empty() {
            added_defs.push((owner, ord_key.clone(), raw.defs.clone()));
        }
        relations.put_owner_order(owner, ord_key.clone());
        owner_orders.push((owner, ord_key));
    }

    if !added_defs.is_empty() {
        let outcome = relations.update_batch(&[], &added_defs);
        counters.semantic_key_count += outcome.touched_key_count;
        counters.index_updates += outcome.mutation_count;
    }

    let mut records = Vec::with_capacity(raw_tiles.len());
    let mut cur_byte = 0usize;
    let mut tile_buf = Vec::new();
    for (raw, (owner, ord_key)) in raw_tiles.into_iter().zip(owner_orders) {
        tile_buf.clear();
        text.read_into(
            Bounds::new(cur_byte, cur_byte + raw.tile_bytes),
            &mut tile_buf,
        );
        let at_doc_end = cur_byte + raw.tile_bytes == doc_len;

        let mut hosts = Vec::with_capacity(raw.raw_hosts.len());
        for rh in raw.raw_hosts {
            let host_id = ids.alloc_host();
            let host_env = HostEnv {
                tile_bytes: &tile_buf,
                block_events: &raw.block_events,
                profile,
                relations,
                seams: seams(&raw.entry_state, &raw.exit_state),
            };
            let data = run_inline_host(
                &host_env,
                rh.head_event_idx,
                rh.in_table_cell,
                (&rh.rel_pieces, Told::default()),
                &mut counters,
            );
            let stored = filter_probes(&data.probed_defs, relations, switches);
            relations.record_host_probes(host_id, ord_key.clone(), stored);
            hosts.push(InlineHostSlot {
                host_id,
                head_event_idx: rh.head_event_idx,
                in_table_cell: rh.in_table_cell,
                rel_pieces: rh.rel_pieces,
                data,
            });
        }

        let rel_items = compile_block_record(
            &raw.block_events,
            (&hosts, None),
            &tile_buf,
            at_doc_end,
            profile,
            (&raw.entry_state, raw.kept_depth, &raw.exit_state),
        );
        counters.created_blocks += 1;
        cur_byte += raw.tile_bytes;

        let rec = TileRecord {
            owner_id: owner,
            order_key: ord_key,
            tile_bytes: raw.tile_bytes,
            read_ahead_bytes: raw.read_ahead_bytes,
            firm_ahead_bytes: raw.firm_ahead_bytes,
            asks: raw.asks,
            entry_state: raw.entry_state,
            exit_state: raw.exit_state,
            pre_cut_containers: raw.pre_cut_containers,
            kept_depth: raw.kept_depth,
            held_depth: raw.held_depth,
            ended_with_blank: raw.ended_with_blank,
            tail_blank_quotes: raw.tail_blank_quotes,
            built_at_eof: raw.built_at_eof,
            row_cells: raw.row_cells,
            defs: raw.defs,
            block_events: raw.block_events,
            hosts,
            rel_items: Arc::new(rel_items),
            alone: None,
            cached_stats: TileStats::default(),
        };
        records.push(Arc::new(rec.summed()));
    }

    let tree = TileTree::from_records(&records);
    let state = DriverState {
        text,
        tree,
        relations: core::mem::take(relations),
        doc_span_end,
        _sealed: (),
    };
    let read = state
        .tree
        .iter_tiles()
        .into_iter()
        .map(|(start, _)| start)
        .collect();
    let pass = Pass {
        state,
        effects: Effects::default(),
        read,
        stale: BTreeSet::new(),
        fronts: Vec::new(),
        backs: Vec::new(),
    };
    let (state, _) = unite(pass, None, profile, ids, switches, &mut counters);
    (state, counters)
}

fn filter_probes(
    probes: &[DefKey],
    relations: &RelationIndex,
    switches: FaultSwitch,
) -> Vec<DefKey> {
    if !switches.drop_miss_deps {
        return probes.to_vec();
    }
    probes
        .iter()
        .filter(|k| match k {
            DefKey::LinkRef(id) => relations.has_link(id),
            DefKey::Footnote(id) => relations.has_note(id),
        })
        .cloned()
        .collect()
}

fn piece_bytes(piece: &BlockPiece) -> usize {
    match piece {
        BlockPiece::Tiles(tiles) => tiles.all::<Bytes>().0,
        BlockPiece::Records(recs) => recs.iter().map(|r| r.tile_bytes).sum(),
    }
}

fn old_bounds_touched(pos_map: &PositionMap, old_bounds: Bounds) -> bool {
    for edit in &pos_map.edits {
        if edit.old_range.start == edit.old_range.end {
            if edit.old_range.start >= old_bounds.start && edit.old_range.start < old_bounds.end {
                return true;
            }
        } else if edit.old_range.start < old_bounds.end && edit.old_range.end > old_bounds.start {
            return true;
        }
    }
    false
}

/// What the text told tiles, by where each tile starts.
type Answers = BTreeMap<usize, Vec<Ask>>;

fn build_rescan_windows(
    prior: &DriverState,
    new_text: &TextStore,
    pos_map: &PositionMap,
    profile: &DialectProfile,
    counters: &mut Counters,
) -> (Vec<RescanWindow>, Answers, Answers) {
    let tile_count = prior.tree.piece_count();
    // The tiles that asked the text past an edit, and that it tells what
    // it told them: where each starts, and what it tells now.
    let mut told: BTreeMap<usize, Vec<Ask>> = BTreeMap::new();
    // Whether the tile `rec` at `start` is read again for the bytes from
    // `from` on being others: it read them, or asked the text of them
    // and is told otherwise now.
    let mut hit = |start: usize, rec: &TileRecord, from: usize| {
        let end = start + rec.tile_bytes;
        if rec.read_ahead_bytes == 0 || end + rec.read_ahead_bytes < from {
            return false;
        }
        if rec.asks.is_empty() || end + rec.firm_ahead_bytes >= from {
            return true;
        }
        let base = pos_map.old_to_new(start, Side::Right);
        let text = ParseState {
            bytes: &[],
            definitions: Definitions::default(),
            profile: Some(profile),
            lookup: None,
            store: Some((new_text, base)),
            known: &[],
            prior: None,
        };
        let mut asks = Vec::with_capacity(rec.asks.len());
        for ask in &rec.asks {
            // What was asked of a line that starts at or after the bytes
            // is asked of another place now.
            if start + ask.start() >= from {
                return true;
            }
            let now = anew(ask, &text, (start, pos_map));
            if !now.same(ask) {
                return true;
            }
            asks.push(now);
        }
        told.insert(start, asks);
        false
    };
    let new_len = new_text.len_bytes();
    let mut raw_wins: Vec<RescanWindow> = Vec::with_capacity(pos_map.edits.len());

    // What is read again: the bytes that each edit wrote over, from where
    // to where they were, and where what it wrote ends.
    let touched: Vec<(usize, usize, usize)> = pos_map
        .edits
        .iter()
        .map(|edit| (edit.old_range.start, edit.old_range.end, edit.new_range.end))
        .collect();
    for (o_s, o_e, n_e) in touched {
        let init_tile = match prior.tree.tile_at_byte(o_s) {
            Some((idx, t_start, rec)) => {
                if o_s == t_start + rec.tile_bytes && idx + 1 < tile_count {
                    idx + 1
                } else {
                    idx
                }
            }
            None => tile_count.saturating_sub(1),
        };
        let mut start_tile = init_tile;

        let mut stop_tile = if o_e <= o_s {
            start_tile
        } else {
            match prior.tree.tile_at_byte(o_e) {
                Some((idx, t_start, _)) => {
                    if o_e == t_start {
                        idx
                    } else {
                        (idx + 1).min(tile_count)
                    }
                }
                None => tile_count,
            }
        };

        // Rewind predecessor tiles when lookahead, EOF extension, or immediate border cut changed.
        while start_tile > 0 {
            counters.tree_steps += 1;
            let prev_idx = start_tile - 1;
            let (p_old_start, p_rec) = prior.tree.tile_at(prev_idx).expect("prev tile");
            let p_new_start = pos_map.old_to_new(p_old_start, Side::Right);
            let p_new_end = p_new_start + p_rec.tile_bytes;

            let horizon_hit = hit(p_old_start, p_rec, o_s);
            let eof_extended = p_rec.built_at_eof && p_new_end < new_len;

            // Only the predecessor directly bordering `init_tile` (or within 2 lines for `DefinitionLists`)
            // can have its cut invalidated by bytes edited at `o_s`!
            let touches_edit = prev_idx + 1 == init_tile;
            let near_def_list = profile.has(Feature::DefinitionLists) && prev_idx + 2 >= init_tile;

            let border_broken = if touches_edit {
                predecessor_cut_broken(p_rec, new_text, p_new_start, p_new_end, profile)
            } else if near_def_list {
                line_at_has_def_marker(new_text, p_new_end)
                    || (p_new_end < new_len && line_after_blank_has_def_marker(new_text, p_new_end))
            } else {
                false
            };

            if horizon_hit || eof_extended || border_broken {
                start_tile = prev_idx;
            } else {
                break;
            }
        }

        // A tile before those that read as far as the edit is read again
        // alone: what is between it and the edit read none of it. The
        // summaries tell each such tile (`max_reach`), in `O(log B)` a
        // tile.
        let (reached, steps) = prior.tree.reach_tiles(start_tile, o_s);
        counters.tree_steps += steps;
        for tile in reached {
            let read = prior
                .tree
                .tile_at(tile)
                .is_some_and(|(start, rec)| hit(start, rec, o_s));
            if read {
                raw_wins.push(RescanWindow {
                    start_tile: tile,
                    stop_tile: tile + 1,
                    req_new_end: 0,
                });
            }
        }

        stop_tile = stop_tile.max(start_tile);
        raw_wins.push(RescanWindow {
            start_tile,
            stop_tile,
            req_new_end: n_e,
        });
    }

    raw_wins.sort_by_key(|win| (win.start_tile, win.stop_tile));
    let mut fused: Vec<RescanWindow> = Vec::with_capacity(raw_wins.len());
    for win in raw_wins {
        if let Some(last) = fused.last_mut() {
            if win.start_tile <= last.stop_tile {
                last.stop_tile = last.stop_tile.max(win.stop_tile);
                last.req_new_end = last.req_new_end.max(win.req_new_end);
                continue;
            }
        }
        fused.push(win);
    }
    // A tile that is read again is told nothing. What it asked of the
    // lines up to a far one, and the text tells still, is known where
    // the tile starts now: the scan that asks it again is told so.
    let mut known: BTreeMap<usize, Vec<Ask>> = BTreeMap::new();
    for win in &fused {
        for tile in win.start_tile..win.stop_tile {
            let Some((start, rec)) = prior.tree.tile_at(tile) else {
                continue;
            };
            told.remove(&start);
            let base = pos_map.old_to_new(start, Side::Right);
            let text = ParseState {
                bytes: &[],
                definitions: Definitions::default(),
                profile: Some(profile),
                lookup: None,
                store: Some((new_text, base)),
                known: &[],
                prior: None,
            };
            let still: Vec<Ask> = rec
                .asks
                .iter()
                .filter_map(|ask| {
                    let Ask::Closes { point, .. } = ask else {
                        return None;
                    };
                    let at = pos_map
                        .old_to_new(start + point.index, Side::Left)
                        .checked_sub(base)?;
                    let now = anew(ask, &text, (start, pos_map));
                    let Ask::Closes {
                        stack,
                        line,
                        found,
                        last,
                        far,
                        ..
                    } = now
                    else {
                        return None;
                    };
                    now_same(ask, found).then(|| Ask::Closes {
                        point: Point {
                            index: at,
                            ..point.clone()
                        },
                        stack,
                        line,
                        found,
                        last,
                        far,
                    })
                })
                .collect();
            if !still.is_empty() {
                known.insert(base, still);
            }
        }
    }
    (fused, told, known)
}

/// Whether the text tells `found` of what `ask` asked, as it told it.
fn now_same(ask: &Ask, found: bool) -> bool {
    matches!(ask, Ask::Closes { found: was, .. } if *was == found)
}

/// Ask the text `text` what `ask` asked: the line is where it was, from
/// where `text` starts.
///
/// What tells whether a line closes a leaf is asked of the lines that
/// the edits of `map` wrote alone, for a tile that was at `start`: each
/// other line before the one that told so is what it was.
fn anew(ask: &Ask, text: &ParseState, (start, map): (usize, &PositionMap)) -> Ask {
    match ask {
        Ask::Closes {
            point,
            stack,
            line,
            found,
            last,
            far,
        } => {
            let base = map.old_to_new(start, Side::Right);
            let (from, was, end) = (start + point.index, start + last, start + far);
            let mut same = true;
            for edit in &map.edits {
                let (old, new) = (&edit.old_range, &edit.new_range);
                if old.end < from || old.start > end || (old.start == end && was < end) {
                    continue;
                }
                // The line that told so is written over, or the text
                // goes on where it ended with none.
                if old.end >= was {
                    same = false;
                    break;
                }
                // Each line that holds what the edit wrote goes on as
                // the line it was written in did: the line that starts
                // where the edit ends too, which is what is left of that
                // line after a line ending that the edit wrote.
                let mut at = text.line_back(new.start - base);
                loop {
                    let start = Point {
                        index: at,
                        ..point.clone()
                    };
                    same = LineSort::of(text, &start, stack, *line) == LineSort::Holds;
                    at = text.line_after(text.line_end(at));
                    if !same || at > new.end - base || at >= text.end() {
                        break;
                    }
                }
                if !same {
                    break;
                }
            }
            let now = |at: usize| map.old_to_new(start + at, Side::Left) - base;
            // A line that is another now may tell otherwise: the tile is
            // read again to ask.
            Ask::Closes {
                point: point.clone(),
                stack: stack.clone(),
                line: *line,
                found: *found == same,
                last: now(*last),
                far: now(*far),
            }
        }
        Ask::Head {
            point,
            interrupt,
            stack,
            ..
        } => {
            let (cells, far) = table::head_at(text, point, *interrupt, stack);
            Ask::Head {
                point: point.clone(),
                interrupt: *interrupt,
                stack: stack.clone(),
                cells,
                far,
            }
        }
        Ask::Bare { index, .. } => {
            let (bare, far) = table::bare_at(text, *index);
            Ask::Bare {
                index: *index,
                bare,
                far,
            }
        }
        Ask::Near { index, .. } => {
            let (near, _, far) = definition_term::near(text, *index);
            Ask::Near {
                index: *index,
                near,
                far,
            }
        }
    }
}

fn line_at_has_def_marker(store: &TextStore, at_byte: usize) -> bool {
    at_byte < store.len_bytes()
        && crate::construct::definition_body::lead(store.bytes_on(at_byte, store.len_bytes()))
            .marks()
}

fn line_after_blank_has_def_marker(store: &TextStore, at_byte: usize) -> bool {
    let line = |from: usize| {
        crate::construct::definition_body::lead(store.bytes_on(from, store.len_bytes()))
    };
    at_byte < store.len_bytes()
        && line(at_byte)
            .blank()
            .is_some_and(|size| line(at_byte + size).marks())
}

fn predecessor_cut_broken(
    p_rec: &TileRecord,
    store: &TextStore,
    p_new_start: usize,
    p_new_end: usize,
    profile: &DialectProfile,
) -> bool {
    if !p_rec.ended_with_blank {
        // Non-blank cut (e.g. tight list item or heading): rewind 1 tile so `scan_tile_at` re-verifies cut!
        return true;
    }
    if p_new_end <= p_new_start || p_new_end > store.len_bytes() {
        return true;
    }
    if p_new_end >= store.len_bytes() {
        // Next tile became empty / EOF -> `p_rec` is now at EOF (`built_at_eof` changed)!
        return !p_rec.built_at_eof;
    }

    // The line is read as far as its containers and its first bytes go:
    // what a longer line is past that is asked of the text.
    let line_end = store.next_line_end(p_new_end);
    let next_end = line_end.min(p_new_end + PROBE_BYTES);
    let part = next_end < line_end;
    let mut next_line = Vec::new();
    store.read_into(Bounds::new(p_new_end, next_end), &mut next_line);

    if profile.has(Feature::DefinitionLists)
        && (crate::construct::definition_body::lead(next_line.iter().copied()).marks()
            || line_after_blank_has_def_marker(store, p_new_end))
    {
        return true;
    }

    // Indented code reaches past blank lines to the next indented line:
    // where the tile ends in such code, a next line that starts with that
    // much space, past the prefixes of its containers, moves the cut.
    let lead = next_line
        .iter()
        .take_while(|byte| matches!(byte, b' ' | b'\t' | b'>'))
        .count();
    // Prefixes that the part read does not end: the cut is read again.
    if part && lead == next_line.len() {
        return true;
    }
    let deep = next_line[..lead].contains(&b'\t')
        || next_line[..lead].windows(4).any(|part| part == b"    ");
    if deep && lead < next_line.len() && !matches!(next_line[lead], b'\n' | b'\r') {
        let last = p_rec.block_events.iter().rev().find(|event| {
            event.kind == EventKind::Enter && matches!(event.name.role(), Role::Block(_))
        });
        if last.is_some_and(|event| event.name == Name::CodeIndented) {
            return true;
        }
    }

    let probe = probe_line_prefix(
        &next_line,
        (0, next_line.len(), !part),
        &p_rec.pre_cut_containers,
        (false, false, false),
        profile,
    );

    // If `next_line` became blank, a directive closer `:::`, or changed how many `pre_cut_containers` continue,
    // `p_rec`'s cut boundary or `exit_state` changed!
    if part && probe.has_no_flow_bytes {
        return true;
    }
    let blank = probe.is_flow_blank
        && (!part
            || store
                .row(Bounds::new(next_end, store.line_end_from(p_new_end)))
                .blank());
    blank || probe.is_directive_closer || probe.continued_in != p_rec.exit_state.containers.len()
}

#[allow(clippy::struct_excessive_bools)]
struct LineProbe {
    continued_in: usize,
    pierced: bool,
    is_directive_closer: bool,
    is_flow_blank: bool,
    has_no_flow_bytes: bool,
}

fn probe_line_prefix(
    window: &[u8],
    (line_start, line_end, whole): (usize, usize, bool),
    frames_in: &[ContainerFrame],
    (open, interrupt, concrete): (bool, bool, bool),
    profile: &DialectProfile,
) -> LineProbe {
    let ps = ParseState {
        bytes: window,
        definitions: Definitions::default(),
        profile: Some(profile),
        lookup: None,
        store: None,
        known: &[],
        prior: None,
    };
    let start = Point {
        line: 1,
        column: 1,
        index: line_start,
        vs: 0,
    };
    let stack: Vec<ContainerState> = frames_in
        .iter()
        .map(|frame| ContainerState {
            kind: frame.kind,
            blank_initial: frame.blank_initial,
            size: frame.size,
            closed: frame.closed,
            resume: Resume::Open,
            headed: frame.headed,
        })
        .collect();
    let scratch = document::lead(
        &ps,
        &start,
        &stack,
        (open, interrupt, concrete),
        (line_end, whole),
    );

    let is_directive_closer = scratch
        .document
        .stack
        .iter()
        .enumerate()
        .any(|(i, c)| c.closed && !frames_in.get(i).is_some_and(|f| f.closed));
    let open_rem = scratch
        .document
        .stack
        .iter()
        .take_while(|c| c.resume == Resume::Open)
        .count();
    let continued_in = scratch.document.continued.min(open_rem);
    let pierced = scratch.document.child.as_ref().is_some_and(|c| c.pierce);
    let flow_start = scratch
        .document
        .data
        .map_or(line_end, |ev_idx| scratch.events[ev_idx].point.index);
    let is_flow_blank =
        !pierced && !is_directive_closer && is_blank_slice(&window[flow_start..line_end]);
    let has_no_flow_bytes = flow_start >= line_end;

    LineProbe {
        continued_in,
        pierced,
        is_directive_closer,
        is_flow_blank,
        has_no_flow_bytes,
    }
}

fn tok_stack_to_frames(
    stack: &[ContainerState],
    in_frames: &[ContainerFrame],
) -> Vec<ContainerFrame> {
    let mut out = Vec::with_capacity(stack.len());
    for (idx, cs) in stack.iter().enumerate() {
        if cs.resume == Resume::Exited {
            continue;
        }
        let marker = if cs.resume == Resume::Open && idx < in_frames.len() {
            in_frames[idx].marker
        } else {
            0
        };
        out.push(ContainerFrame {
            kind: cs.kind,
            size: cs.size,
            blank_initial: cs.blank_initial,
            closed: cs.closed,
            marker,
            headed: cs.headed,
        });
    }
    out
}

/// What the text told before of lines past a tile and tells still, and
/// the tiles of a parse before that tell of such lines.
type Heard<'a> = (&'a [Ask], Option<Prior<'a>>);

/// Scan the tile that starts at `tile_start` in `store`.
///
/// The tile ends at the first line where the text can be cut, and before
/// that where its items would leave the one chain of containers a tile
/// holds ([`chain_break`]): the line that starts the item which does is
/// where the tile is cut instead. What the cut depends on is all that the
/// scans read.
fn scan_tile_at(
    store: &TextStore,
    profile: &DialectProfile,
    (tile_start, hold, kept, (known, prior)): (usize, usize, &[usize], Heard<'_>),
    entry_state: &CheckpointState,
    switches: FaultSwitch,
    counters: &mut Counters,
) -> RawTile {
    let mut limit: Option<Limit> = None;
    // No paragraph is cut at or before here: the tile holds its lines up
    // to `hold`, or its content was not settled.
    let mut floor = hold.saturating_sub(1);
    let mut skip = 0;
    let mut reach = 0;
    // As much of that as each byte was read of, and what each scan asked
    // of the text past it: the last answer to each.
    let mut firm = 0;
    let mut asks: Vec<Ask> = Vec::new();
    let heard = |asks: &mut Vec<Ask>, firm: &mut usize, (read, more): (usize, Vec<Ask>)| {
        *firm = (*firm).max(read);
        asks.retain(|ask| more.iter().all(|other| other.start() != ask.start()));
        asks.extend(more);
    };
    loop {
        // A scan that asks what the text told before and tells still
        // (`known`), or what it told a scan before, is told the same.
        let told: Vec<Ask> = known.iter().chain(&asks).cloned().collect();
        let scan = scan_tile_once(
            store,
            profile,
            tile_start,
            entry_state.clone(),
            (limit, floor, kept, (&told, prior)),
            switches,
            counters,
        );
        let (mut raw, window) = match scan {
            Scan::Prose { at, seen, asked } => {
                reach = reach.max(seen);
                heard(&mut asks, &mut firm, asked);
                limit = Some(Limit {
                    at,
                    prose: true,
                    starts: false,
                    lax: false,
                });
                continue;
            }
            Scan::Tile(raw, window) => (*raw, window),
        };
        reach = reach.max(raw.tile_bytes + raw.read_ahead_bytes);
        let own = raw.tile_bytes + raw.firm_ahead_bytes;
        heard(&mut asks, &mut firm, (own, core::mem::take(&mut raw.asks)));
        if raw.unsettled && raw.exit_state.pos == LinePos::MidLine && raw.exit_state.flow.text() {
            // The content was not settled where its line was cut.
            floor = raw.tile_bytes + skip;
            skip = raw.tile_bytes.max(skip * 2);
            continue;
        }
        if let Some(Limit {
            at, prose: true, ..
        }) = limit
        {
            if raw.tile_bytes == at && raw.unsettled {
                // The next line first, and then twice as far each time:
                // the lines are read a number of times that their count
                // does not tell.
                floor = at + skip;
                skip = at.max(skip * 2);
                limit = None;
                continue;
            }
        }
        let slice = &window[..raw.tile_bytes];
        let items = compile_block_record(
            &raw.block_events,
            (&[], None),
            slice,
            raw.built_at_eof,
            profile,
            (&raw.entry_state, raw.kept_depth, &raw.exit_state),
        );
        // The line of the item: its containers start the line.
        let broke = chain_break(&items);
        let cut = broke.map(|at| {
            slice[..at.min(slice.len())]
                .iter()
                .rposition(|byte| matches!(byte, b'\n' | b'\r'))
                .map_or(0, |end| end + 1)
        });
        // A paragraph or a table starts at the line: with content open
        // before it, the line is one of that content, or interrupts it
        // from where it is.
        // A leaf of one line is none of that content: it ends each
        // container that its line leaves.
        let starts = items.iter().any(|item| {
            let content = match item {
                TileItem::Node(TileNode::Leaf {
                    node,
                    resumed: false,
                    lines: LeafLines::Text { .. },
                    ..
                }) => matches!(node.kind, Kind::Paragraph { .. }),
                TileItem::Node(TileNode::TableStart { .. })
                | TileItem::Open(OpenHead::TableRow { head: true, .. }) => true,
                _ => false,
            };
            content && item.start() == broke
        });
        // No container ended before the item: its line left none.
        let lax = !items
            .iter()
            .take_while(|item| item.start() != broke)
            .any(|item| matches!(item, TileItem::Close(_)));
        match cut {
            Some(at) if at > 0 && limit.is_none_or(|limit| at < limit.at) => {
                limit = Some(Limit {
                    at,
                    prose: false,
                    starts,
                    lax,
                });
            }
            _ => {
                debug_assert!(cut.is_none(), "expected one chain of containers");
                raw.read_ahead_bytes = reach - raw.tile_bytes;
                raw.firm_ahead_bytes = firm.saturating_sub(raw.tile_bytes);
                // What was asked of a line that the tile reads each byte
                // of is told by those bytes.
                asks.retain(|ask| ask.far() > firm);
                raw.asks = asks;
                return raw;
            }
        }
    }
}

/// Scan one tile from `tile_start`, which ends at `limit` at the latest: a
/// line start in it, from `tile_start`.
#[allow(clippy::too_many_lines)]
fn scan_tile_once(
    store: &TextStore,
    profile: &DialectProfile,
    tile_start: usize,
    entry_state: CheckpointState,
    (limit, floor, kept, (known, prior)): (Option<Limit>, usize, &[usize], Heard<'_>),
    switches: FaultSwitch,
    counters: &mut Counters,
) -> Scan {
    let in_prose = limit.is_some_and(|limit| limit.prose);
    let starts = limit.is_some_and(|limit| limit.starts);
    let was_lax = limit.is_some_and(|limit| limit.lax);
    let mut limit = limit.map(|limit| limit.at);
    let doc_len = store.len_bytes();
    let in_frames = &entry_state.containers;
    // The tile starts in a row of a table: it ends with its line at the
    // latest.
    let mid = entry_state.pos == LinePos::MidLine;
    // It starts in a row of a table, and else in a line of a paragraph.
    let in_row = matches!(entry_state.flow, FlowState::TableRow { .. });
    let per = switches.row_tile.unwrap_or((ROW_CELLS, ROW_BYTES));
    let span = switches.prose_span.unwrap_or(PROSE_SPAN);

    let step = switches.window.unwrap_or(INIT_WIN_BYTES);
    let first = switches
        .window
        .unwrap_or(INIT_WIN_BYTES.max(2 * per.1).max(most_piece(span) + 16));
    let mut win_aim = first;
    let mut window: Vec<u8> = Vec::new();
    let mut loaded_end = tile_start;
    // Whether the line after the tile is read to its end to tell what it
    // is.
    let mut probe_whole = false;

    loop {
        // The window ends where it does: a line that is cut needs no end
        // in it, and what such a line is past it is asked of the text.
        let aim_end = (tile_start + win_aim).min(doc_len);
        if aim_end > loaded_end {
            store.read_into(Bounds::new(loaded_end, aim_end), &mut window);
            loaded_end = aim_end;
        }
        let win_at_eof = loaded_end == doc_len;

        let parse_state = ParseState {
            bytes: &window,
            definitions: Definitions::default(),
            profile: Some(profile),
            lookup: None,
            store: Some((store, tile_start)),
            known,
            prior,
        };
        let mut tok = Tokenizer::new(
            Point {
                line: 1,
                column: 1,
                index: 0,
                vs: 0,
            },
            &parse_state,
        );

        for f in in_frames.iter() {
            tok.enter(f.kind.name());
            tok.document.stack.push(ContainerState {
                kind: f.kind,
                blank_initial: f.blank_initial,
                size: f.size,
                closed: f.closed,
                resume: Resume::Open,
                headed: f.headed,
            });
        }
        if let Some(exited_kind) = entry_state.exited {
            tok.document.stack.push(ContainerState {
                kind: exited_kind,
                blank_initial: false,
                size: 0,
                closed: false,
                resume: Resume::Exited,
                headed: false,
            });
        }
        let mut state = document::prepare_tile(
            &mut tok,
            entry_state.at_doc_start,
            entry_state.flow,
            entry_state.pos,
        );

        let mut cur = 0usize;
        let mut lines: Vec<(usize, usize)> = Vec::new();
        let mut looked = 0usize;
        let mut lines_fed = 0usize;
        let mut saw_filled = false;
        let mut last_line_blank = false;
        let mut need_wider = false;
        let mut cut_rel = window.len();
        let mut cut_at_eof = win_at_eof;
        let mut keep_stack_len = 0usize;
        let mut cut_pierced = false;
        let mut cut_content = false;
        let mut cut_prose = false;
        // How much cells of the row that the tile was cut in ended before
        // the cut, and whether the cut is in the text of a cell.
        let mut cut_row: Option<(usize, bool)> = None;
        // The tile was cut in a line of this flow: one of a paragraph, of
        // a heading, or of a leaf that keeps its lines as written.
        let mut cut_line: Option<FlowState> = None;
        let mut cut_more = true;
        // Where the line ends that the tile was cut before: what the cut
        // is turns on it.
        let mut probed = 0usize;
        // How far the window was read to tell where a line is cut.
        let mut cut_seen = 0usize;

        while cur < window.len() {
            let mut l_end = raw_line_end(&window, cur);
            let has_break = ends_with_break(&window[cur..l_end]);
            let whole = has_break || win_at_eof;
            // The row that goes on here is cut where the window shows a
            // cut of it, and else ends with its line.
            let resumed = mid && in_row && cur == 0;
            // The line of a paragraph that goes on here needs no end in
            // the window when it is cut before that.
            // Where the row is cut, and whether in the text of a cell.
            let mut cut = None;
            let words =
                |sort: RowSort| (sort != RowSort::Rule).then_some((kept, span, floor, win_at_eof));
            if resumed {
                // The cells before the piece are told by the pieces
                // before it: the piece counts its own.
                let (text, words) = match entry_state.flow {
                    FlowState::TableRow { text, sort, .. } => (text, words(sort)),
                    _ => (false, None),
                };
                // The cell whose text goes on here ends its tile.
                let each = if text { (1, 0) } else { per };
                match row_part(&window, (0, 0), whole, false, (each, kept), words, None) {
                    RowCut::At(found) => cut = Some((found, false)),
                    RowCut::Text(found) => cut = Some((found, true)),
                    RowCut::Wider => {
                        need_wider = true;
                        break;
                    }
                    RowCut::None => limit = Some(l_end),
                }
            }
            // Where the line is cut when it is one of a paragraph.
            let mut split = None;
            // The place that the line alone tells, where it was cut at
            // another before.
            let mut alone = None;
            // The line starts in a leaf that keeps its lines as written:
            // when it is a line of that leaf, it is cut as one.
            let raw = if cur == 0 {
                matches!(entry_state.flow, FlowState::Raw(_))
            } else {
                let child = tok.document.child.as_ref();
                child.is_some_and(|child| matches!(child.flow, FlowState::Raw(_)))
            };
            if cut.is_none() && !resumed && (!whole || l_end - cur > 2 * span) {
                match prose_cut(&window, (cur, floor), kept, (span, raw), win_at_eof) {
                    ProseCut::At(found, first) => {
                        split = Some(found);
                        alone = Some(first);
                    }
                    ProseCut::Wider => {
                        need_wider = true;
                        break;
                    }
                    ProseCut::None => {}
                }
            }
            if cut.is_none() && split.is_none() && !whole {
                need_wider = true;
                break;
            }

            lines.push((cur, tok.events.len()));
            let mut fed = cur;
            // A line that is long or has much pipes may be a row to cut:
            // what the flow is in at its first pipe tells.
            let pipe = (!resumed && row_like(&window[cur..l_end], per))
                .then(|| pipe_from(&window, cur, l_end))
                .flatten();
            // The cut that is first in the line is tried first.
            let split_first = split.is_some_and(|(at, _)| pipe.is_none_or(|pipe| at <= pipe));
            let mut content = split
                .filter(|_| split_first)
                .and_then(|(at, _)| content_from(&mut tok, &mut state, &mut fed, (alone, at)));
            // The line is no line of the leaf that it starts in: it is
            // cut where its words tell, after where it was read to.
            if raw && content.is_some_and(|flow| !matches!(flow, FlowState::Raw(_))) {
                content = None;
                split = None;
                match prose_cut(
                    &window,
                    (cur, floor.max(fed)),
                    kept,
                    (span, false),
                    win_at_eof,
                ) {
                    ProseCut::At(found, _) => {
                        content = content_at(&mut tok, &mut state, &mut fed, found.0);
                        split = content.map(|_| found);
                    }
                    ProseCut::Wider => {
                        need_wider = true;
                        break;
                    }
                    ProseCut::None => {}
                }
            }
            // The line is a row where it was read to, in the text of a
            // cell: a cell that is cut in its text can be cut at that
            // place.
            let held = split
                .filter(|_| split_first && content.is_none() && in_cell(&tok))
                .map(|(_, seen)| (fed, seen));
            if content.is_none() {
                if let Some(pipe) = pipe.filter(|_| held.is_none()) {
                    state = tok.push((fed, 0), (pipe + 1, 0), state);
                    fed = pipe + 1;
                    if state == State::Next(StateName::Document(document::Step::FlowInside)) {
                        document::feed_flow(&mut tok);
                    }
                }
                let row = (state == State::Next(StateName::Document(document::Step::FlowInside)))
                    .then(|| match tok.document.child.as_ref()?.flow {
                        FlowState::TableRow { sort, .. } => Some(sort),
                        _ => None,
                    })
                    .flatten();
                let from = tok
                    .document
                    .data
                    .map(|data| tok.events[data].point.index)
                    .zip(row.filter(|_| !resumed));
                if let Some((from, sort)) = from {
                    let fed = held.or(Some((fed, 0)));
                    match row_part(
                        &window,
                        (from, cur),
                        true,
                        true,
                        (per, kept),
                        words(sort),
                        fed,
                    ) {
                        RowCut::At(found) => cut = Some((found, false)),
                        RowCut::Text(found) => cut = Some((found, true)),
                        RowCut::Wider => {
                            need_wider = true;
                            break;
                        }
                        RowCut::None => {}
                    }
                }
            }
            // The text of a cell is cut where the row is in it.
            if let Some(((at, _, _), true)) = cut {
                state = tok.push((fed, 0), (at, 0), state);
                fed = at;
                document::feed_flow(&mut tok);
                if !in_cell(&tok) {
                    cut = None;
                    if resumed {
                        limit = Some(l_end);
                    }
                }
            }
            if let Some(((at, cells, seen), text)) = cut {
                state = tok.push((fed, 0), (at, 0), state);
                document::feed_flow(&mut tok);
                lines_fed += 1;
                if tok.seen_end() >= window.len() && !win_at_eof {
                    need_wider = true;
                    break;
                }
                last_line_blank = false;
                cut_rel = at;
                cut_at_eof = false;
                // A row on a lax line after open content is in each
                // container that is open, as that content is.
                let lax = tok.document.open
                    && tok.document.child.as_ref().is_some_and(|child| child.lazy);
                keep_stack_len = if lax {
                    tok.document.stack.len()
                } else {
                    tok.document.continued
                };
                cut_row = Some((cells, text));
                cut_seen = seen;
                break;
            }
            if let Some((at, seen)) = split {
                if !split_first && content.is_none() {
                    content = content_from(&mut tok, &mut state, &mut fed, (alone, at));
                }
                // The line is content as far as it was read: a tile ends
                // there.
                if content.is_some() {
                    if tok.seen_end() >= window.len() && !win_at_eof {
                        need_wider = true;
                        break;
                    }
                    lines_fed += 1;
                    last_line_blank = false;
                    cut_rel = at;
                    cut_at_eof = false;
                    keep_stack_len = tok
                        .document
                        .stack
                        .iter()
                        .take_while(|frame| frame.resume != Resume::Exited)
                        .count();
                    // A leaf of one line and a line of a leaf that is kept
                    // as written are no lax lines: each is in the
                    // containers that its line goes on with, and in no
                    // other that the line before left open.
                    if matches!(content, Some(FlowState::Line(_) | FlowState::Raw(_))) {
                        keep_stack_len = keep_stack_len.min(tok.document.continued);
                    }
                    cut_line = content;
                    cut_seen = seen;
                    break;
                }
            }
            // A line that is not cut is read to its end.
            if !whole {
                need_wider = true;
                break;
            }
            state = tok.push((fed, 0), (l_end, 0), state);
            lines_fed += 1;

            if tok.seen_end() >= window.len() && !win_at_eof {
                need_wider = true;
                break;
            }

            if l_end == window.len() && win_at_eof {
                cut_rel = l_end;
                cut_at_eof = true;
                keep_stack_len = 0;
                break;
            }

            if state == State::Next(StateName::Document(document::Step::FlowEnd)) {
                state = document::settle_line_end(&mut tok);
                if tok.seen_end() >= window.len() && !win_at_eof {
                    need_wider = true;
                    break;
                }
            }

            let line_pure_blank = is_line_pure_blank(&tok, cur);
            last_line_blank = line_pure_blank;
            if !line_pure_blank {
                saw_filled = true;
            }

            // The line goes on with the paragraph of the line before it:
            // the tile ends before it, and the paragraph kept open.
            if limit.is_none()
                && state == State::Next(StateName::Document(document::Step::ContainerOldBefore))
            {
                if let Some(at) = runs_on(&tok, &lines, &mut looked, floor) {
                    return Scan::Prose {
                        at,
                        seen: tok.reach_end().max(l_end),
                        asked: (tok.firm_end().max(l_end), tok.asks().cloned().collect()),
                    };
                }
            }

            if !saw_filled && limit != Some(l_end) {
                cur = l_end;
                continue;
            }

            if state == State::Next(StateName::Document(document::Step::ContainerOldBefore)) {
                let mut done_scan = false;
                // Absorb any contiguous flow-blank continuation lines before probing cut!
                loop {
                    if l_end == window.len() {
                        if win_at_eof {
                            cut_rel = l_end;
                            cut_at_eof = true;
                            keep_stack_len = 0;
                            done_scan = true;
                        } else {
                            need_wider = true;
                        }
                        break;
                    }
                    // The line after is read as far as its containers
                    // and its first bytes go: a longer line needs no end
                    // in the window.
                    let mut next_end = raw_line_end(&window, l_end);
                    let mut short = false;
                    if !ends_with_break(&window[l_end..next_end]) && !win_at_eof {
                        if probe_whole || next_end - l_end < PROBE_BYTES {
                            need_wider = true;
                            break;
                        }
                        next_end = l_end + PROBE_BYTES;
                        short = true;
                    }

                    let cur_frames = tok_stack_to_frames(&tok.document.stack, in_frames);
                    let (child_interrupt, child_concrete) = tok
                        .document
                        .child
                        .as_ref()
                        .map_or((false, false), |c| (c.interrupt, c.concrete));
                    let probe = probe_line_prefix(
                        &window,
                        (l_end, next_end, !short),
                        &cur_frames,
                        (tok.document.open, child_interrupt, child_concrete),
                        profile,
                    );
                    // What the line is past its prefixes, the part read
                    // does not tell.
                    if short && (probe.has_no_flow_bytes || probe.is_flow_blank) {
                        probe_whole = true;
                        need_wider = true;
                        break;
                    }

                    let forced = limit == Some(l_end);
                    if !forced
                        && probe.is_flow_blank
                        && tok.document.closer.is_none()
                        && tok
                            .document
                            .child
                            .as_ref()
                            .is_some_and(|c| !c.concrete && c.term.is_none())
                    {
                        if next_end == window.len() && win_at_eof {
                            lines.push((l_end, tok.events.len()));
                            state = tok.push((l_end, 0), (next_end, 0), state);
                            lines_fed += 1;
                            last_line_blank = true;
                            cut_rel = next_end;
                            cut_at_eof = true;
                            keep_stack_len = 0;
                            done_scan = true;
                            break;
                        }
                        lines.push((l_end, tok.events.len()));
                        state = tok.push((l_end, 0), (next_end, 0), state);
                        lines_fed += 1;
                        if state == State::Next(StateName::Document(document::Step::FlowEnd)) {
                            state = document::settle_line_end(&mut tok);
                        }
                        last_line_blank = true;
                        l_end = next_end;
                        continue;
                    }

                    // The line goes on with content that is open: a
                    // line of its paragraph, the first one or a later.
                    // An identifier line is content with the line after
                    // it when that line is lax: it continues no container
                    // that the identifier line is in, and opens none.
                    let lax = probe.continued_in < tok.document.stack.len()
                        && !probe.pierced
                        && !probe.is_flow_blank;
                    let named =
                        tok.document.child.as_ref().is_some_and(|child| {
                            child.stack.as_slice() == [Name::BlockIdentifierLine]
                        });
                    let content = (lax && named)
                        || tok
                            .document
                            .child
                            .as_ref()
                            .is_some_and(|child| content_open(child));
                    // The header of a callout takes a lax line as the
                    // first content of the callout.
                    let header =
                        lax && was_lax && tok.document.stack.iter().any(|frame| frame.headed);
                    let on = forced && (in_prose || (starts && (content || header)));
                    let keep = if on {
                        // What closed where the tile started is not open.
                        Some(
                            tok.document
                                .stack
                                .iter()
                                .take_while(|frame| frame.resume != Resume::Exited)
                                .count(),
                        )
                    } else if forced {
                        Some(probe.continued_in)
                    } else {
                        decide_cut_at(&tok, &probe, switches)
                    };
                    if let Some(keep_len) = keep {
                        cut_rel = l_end;
                        cut_at_eof = false;
                        keep_stack_len = keep_len;
                        cut_pierced = probe.pierced && !on;
                        (cut_more, cut_seen) = leaf_runs(&tok, &probe, &window, l_end, next_end);
                        // What interrupts content interrupts an
                        // identifier line too, whatever line is after it.
                        cut_content = content || named;
                        cut_prose = forced && in_prose;
                        probed = next_end;
                        done_scan = true;
                    } else {
                        cur = l_end;
                    }
                    break;
                }
                if need_wider || done_scan {
                    break;
                }
                continue;
            }

            cur = l_end;
        }

        if need_wider {
            let doubled = if win_aim <= doc_len / 2 {
                win_aim * 2
            } else {
                doc_len
            };
            win_aim = doubled.max(window.len() + step);
            continue;
        }

        let child_failed = tok.document.child.as_ref().map_or(0, |c| c.failed_bytes);
        let tok_failed = tok.failed_bytes + child_failed;

        let pre_cut_vec = tok_stack_to_frames(&tok.document.stack, in_frames);
        let raw_exit_stack = if cut_at_eof {
            Vec::new()
        } else {
            tok.document.stack[..keep_stack_len.min(tok.document.stack.len())].to_vec()
        };
        let kept_depth = raw_exit_stack
            .iter()
            .take_while(|c| c.resume == Resume::Open)
            .count();
        let held_depth = tok
            .document
            .held()
            .map_or(kept_depth, |held| held.min(kept_depth));
        let exited = (!cut_at_eof && cut_row.is_none() && cut_line.is_none())
            .then(|| {
                tok.document
                    .stack
                    .get(raw_exit_stack.len())
                    .filter(|c| c.resume != Resume::Exited)
                    .map(|c| c.kind)
            })
            .flatten();

        let child_flow = tok
            .document
            .child
            .as_ref()
            .map_or(FlowState::Idle, |child| child.flow);
        let (exit_flow, keep_flow_open) =
            if let (Some((_, text)), FlowState::TableRow { columns, sort, .. }) =
                (cut_row, child_flow)
            {
                // The row goes on after the cut. How much cells of it are
                // before is told by the pieces before ([`TileRecord::row_cells`]),
                // so that a piece reads the same wherever in its row it is.
                (
                    FlowState::TableRow {
                        columns,
                        sort,
                        text,
                    },
                    true,
                )
            } else if let Some(flow) = cut_line {
                // The line goes on after the cut.
                (flow, true)
            } else if !cut_at_eof && keep_stack_len == pre_cut_vec.len() && !cut_pierced {
                if let Some(child) = tok.document.child.as_ref() {
                    if matches!(child.flow, FlowState::Raw(_)) {
                        if switches.weak_fence_check || !cut_more {
                            (FlowState::Idle, false)
                        } else {
                            (child.flow, true)
                        }
                    } else if matches!(child.flow, FlowState::TableRow { .. }) {
                        // The head row ended: the delimiter row is the
                        // line after it.
                        (child.flow, true)
                    } else if !last_line_blank
                        && child.stack.is_empty()
                        && child_ended_with_table(child)
                    {
                        (child.flow, false)
                    } else {
                        (FlowState::Idle, false)
                    }
                } else {
                    (FlowState::Idle, false)
                }
            } else {
                (FlowState::Idle, false)
            };

        // Content is open at the cut, and no container pierced it: the
        // line after it goes on with its paragraph, or is read as it was,
        // as what interrupts the paragraph.
        let exit_flow =
            if cut_prose || (exit_flow == FlowState::Idle && cut_content && !cut_pierced) {
                FlowState::Paragraph
            } else {
                exit_flow
            };

        let exit_pos = if cut_row.is_some() || cut_line.is_some() {
            LinePos::MidLine
        } else {
            LinePos::LineStart
        };
        let unsettled = if cut_at_eof {
            tok.flush(state, true).unsettled
        } else {
            document::finish_cut_tile(
                &mut tok,
                raw_exit_stack.len(),
                (keep_flow_open, cut_prose),
                exit_pos,
            )
            .unsettled
        };

        // Attributes that end the line of a setext heading, or the title
        // of a callout, are read from the last of its line: no line is
        // cut in what could be those.
        let tailed = matches!(
            cut_line,
            Some(FlowState::Paragraph | FlowState::Line(LineLeaf::Title))
        );
        let unsettled = unsettled
            || (tailed && {
                let line = window[..cut_rel]
                    .iter()
                    .rposition(|byte| matches!(byte, b'\n' | b'\r'))
                    .map_or(0, |end| end + 1);
                attributes::line_open(&tok, line, cut_rel)
            });

        let max_seen = tok.reach_end().max(cut_seen);
        let firm = tok.firm_end().max(cut_seen);
        let asks: Vec<Ask> = tok.asks().cloned().collect();
        let mut events = tok.events;

        // A line went on with a paragraph, which was not known before the
        // tile ended.
        if limit.is_none() {
            if let Some(at) = went_on(&events, &lines, floor).filter(|at| *at < cut_rel) {
                // A line that could be the head of a table is known to be
                // content by the line after it, which the tile ends
                // before.
                return Scan::Prose {
                    at,
                    seen: max_seen.max(cut_rel).max(probed),
                    asked: (firm.max(cut_rel).max(probed), asks),
                };
            }
        }

        let tile_slice = &window[..cut_rel];
        let tile_ps = ParseState {
            bytes: tile_slice,
            definitions: Definitions::default(),
            profile: Some(profile),
            lookup: None,
            store: None,
            known: &[],
            prior: None,
        };
        heading::settle(&mut events, &tile_ps);
        loop {
            let sub = subtokenize(&mut events, &tile_ps, Some(&Content::String));
            if sub.done {
                break;
            }
        }

        counters.scanned_bytes += cut_rel;
        counters.failed_probe_bytes += tok_failed;
        counters.block_lines += lines_fed;

        let exit_frames =
            build_exit_frames(&raw_exit_stack, kept_depth, in_frames, &events, tile_slice);
        let pre_cut_containers =
            build_pre_cut_frames(&pre_cut_vec, &exit_frames, &events, tile_slice);
        let exit_state = CheckpointState::new(
            profile.id(),
            false,
            exited,
            (exit_flow, exit_pos),
            &exit_frames,
        );
        let tail_quotes = compute_tail_blank_quotes(tile_slice);

        let defs = extract_defs(&events, tile_slice);
        let raw_hosts = extract_raw_hosts(&events);
        let read_ahead_bytes = max_seen.saturating_sub(cut_rel);

        let raw = RawTile {
            tile_bytes: cut_rel,
            read_ahead_bytes,
            firm_ahead_bytes: firm.saturating_sub(cut_rel),
            asks,
            entry_state,
            exit_state,
            pre_cut_containers,
            kept_depth,
            held_depth,
            ended_with_blank: last_line_blank,
            tail_blank_quotes: tail_quotes,
            built_at_eof: cut_at_eof,
            block_events: Arc::new(events),
            raw_hosts,
            defs,
            unsettled,
            row_cells: cut_row.map_or(0, |(cells, _)| cells),
        };
        return Scan::Tile(Box::new(raw), window);
    }
}

/// Read the line on to `at`, and tell the flow that is in text there
/// which goes on with the bytes after it as it would from there alone:
/// the content of a paragraph, the text of a heading, or a line of a
/// leaf that keeps its lines as written.
fn content_at(
    tok: &mut Tokenizer,
    state: &mut State,
    fed: &mut usize,
    at: usize,
) -> Option<FlowState> {
    *state = tok.push((*fed, 0), (at, 0), state.clone());
    *fed = at;
    if *state != State::Next(StateName::Document(document::Step::FlowInside)) {
        return None;
    }
    document::feed_flow(tok);
    match tok.document.state {
        Some(State::Next(StateName::Content(content::Step::ChunkInside))) => {
            Some(FlowState::Paragraph)
        }
        Some(State::Next(name))
            if raw_lines::cuts(name) || heading_atx::cuts(name) || callout::cuts(name) =>
        {
            tok.document
                .child
                .as_ref()
                .map(|child| child.flow)
                .filter(|flow| matches!(flow, FlowState::Raw(_) | FlowState::Line(_)))
        }
        _ => None,
    }
}

/// What [`content_at`] tells of the place `at`, where a line is cut: one
/// that the line was cut at before (`first` is before it) is a place to
/// cut at when the place that the line alone tells is one, so that a line
/// is cut or is whole as its text alone tells, whatever it was before.
fn content_from(
    tok: &mut Tokenizer,
    state: &mut State,
    fed: &mut usize,
    (first, at): (Option<usize>, usize),
) -> Option<FlowState> {
    if let Some(first) = first.filter(|first| *first < at) {
        content_at(tok, state, fed, first)?;
    }
    content_at(tok, state, fed, at)
}

/// Where the window shows that a line of a paragraph is cut.
enum ProseCut {
    /// At this place, and the bytes up to the last place told so; and the
    /// place that the line alone tells, which is this one or before it.
    At((usize, usize), usize),
    /// Not in its line.
    None,
    /// Where more of the line tells.
    Wider,
}

/// Which places of a line are delimiters, where it can be cut.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Fine {
    /// Where words start and meet.
    Words,
    /// Those, and each place where no construct is told by the
    /// characters around it ([`inert`]). A line with no word near is cut
    /// at one of these.
    Inert,
    /// Each place between two characters: a line that is kept as written
    /// holds no construct.
    Each,
}

/// Whether a word starts before the byte at `at` of `window`, after a
/// space or a tab, or two words meet there that no space parts, and then
/// whether that is after the end of a sentence.
fn word(window: &[u8], at: usize) -> Option<bool> {
    let byte = window[at];
    if byte.is_ascii() && !byte.is_ascii_alphanumeric() {
        return None;
    }
    let letter = |bytes: &[u8]| {
        core::str::from_utf8(bytes)
            .ok()
            .and_then(|text| text.chars().next())
    };
    if !byte.is_ascii() {
        let size = match byte {
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            _ => 4,
        };
        let word = window
            .get(at..at + size)
            .and_then(letter)
            .is_some_and(char::is_alphanumeric);
        if !word {
            return None;
        }
    }
    let before = window[at - 1];
    if matches!(before, b' ' | b'\t') {
        return Some(at >= 2 && matches!(window[at - 2], b'.' | b'!' | b'?'));
    }
    if before.is_ascii() || byte.is_ascii() {
        return None;
    }
    let start = (at.saturating_sub(4)..at)
        .rev()
        .find(|start| !(0x80..0xC0).contains(&window[*start]));
    match start.and_then(|start| letter(&window[start..at])) {
        Some('\u{3002}' | '\u{FF01}' | '\u{FF1F}') => Some(true),
        Some(other) if other.is_alphanumeric() => Some(false),
        _ => None,
    }
}

/// How much letters and digits are on each side of a place in a word
/// where a line is cut: more than each construct reads of a word to tell
/// what it is, but an address, which tells when it is cut.
const WORD_SPAN: usize = 32;

/// Whether the place before the byte at `at` of `window` is one where no
/// construct is told by the characters around it: after a comma, a
/// semicolon or one equals sign, before a letter, a digit or a quote,
/// but a `w`, which could start an address that the character before it
/// tells of, and but a word that is cut in itself ([`lasts`]); after a
/// space or a tab, before a character that is not
/// ASCII; between two characters that are not ASCII; and in a run of
/// ASCII letters and digits, `WORD_SPAN` of them from each of its ends.
/// Two equals signs are a marker, and no place after them is one. `Err`
/// tells that the window ends before the bytes that tell do.
fn inert(window: &[u8], at: usize, whole: bool) -> Result<bool, ()> {
    let (before, byte) = (window[at - 1], window[at]);
    let parts = match before {
        b',' | b';' => true,
        b'=' => at >= 2 && window[at - 2] != b'=',
        _ => false,
    };
    if parts {
        let address = matches!(byte, b'W' | b'w');
        let starts = byte.is_ascii_alphanumeric() && !address && !lasts(window, at, whole)?;
        return Ok(starts || byte == b'"' || !byte.is_ascii());
    }
    if matches!(before, b' ' | b'\t') {
        return Ok(!byte.is_ascii());
    }
    if !before.is_ascii() || !byte.is_ascii() {
        return Ok(!before.is_ascii() && !byte.is_ascii());
    }
    if at < WORD_SPAN
        || !window[at - WORD_SPAN..at]
            .iter()
            .all(u8::is_ascii_alphanumeric)
    {
        return Ok(false);
    }
    let end = (at + WORD_SPAN).min(window.len());
    let word = window[at..end].iter().all(u8::is_ascii_alphanumeric);
    if word && end < at + WORD_SPAN {
        return if whole { Ok(false) } else { Err(()) };
    }
    Ok(word)
}

/// Whether the word that starts at `at` of `window` is one that is cut in
/// itself: `WORD_SPAN` letters and digits of ASCII are on each side of a
/// place in it. No line is cut where such a word starts: the text that
/// the word starts in asks for what the word is of. `Err` tells that the
/// window ends before the bytes that tell do.
fn lasts(window: &[u8], at: usize, whole: bool) -> Result<bool, ()> {
    let end = (at + 2 * WORD_SPAN).min(window.len());
    let word = window[at..end].iter().all(u8::is_ascii_alphanumeric);
    if word && end < at + 2 * WORD_SPAN {
        return if whole { Ok(false) } else { Err(()) };
    }
    Ok(word)
}

/// What the delimiter before the byte at `at` of `window` is to those
/// around it, when one is there by `fine`: the less, the better a line is
/// cut at it. One where a word starts is better than each where none
/// does, and one after the end of a sentence is better than each that is
/// not. What else it is to the others is told by the bytes right at it,
/// so that it is the same wherever the line is read from. `Err` tells
/// that the window ends before those bytes do.
fn delimiter(window: &[u8], at: usize, whole: bool, fine: Fine) -> Result<Option<u64>, ()> {
    if (0x80..0xC0).contains(&window[at]) {
        return Ok(None);
    }
    let starts = match word(window, at) {
        Some(_) if lasts(window, at, whole)? => None,
        other => other,
    };
    let sort = match (starts, fine) {
        (Some(sentence), _) => u64::from(!sentence),
        (None, Fine::Each) => 2,
        (None, Fine::Inert) if inert(window, at, whole)? => 2,
        _ => return Ok(None),
    };
    let end = (at + 7).min(window.len());
    let end = window[at..end]
        .iter()
        .position(|byte| matches!(byte, b'\n' | b'\r'))
        .map_or(end, |more| at + more);
    if end < at + 7 && end == window.len() && !whole {
        return Err(());
    }
    // FNV-1a over the bytes at the delimiter, mixed once more.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in &window[at - 1..end] {
        hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash ^= hash >> 29;
    hash = hash.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    hash ^= hash >> 32;
    Ok(Some((sort << 62) | (hash >> 2)))
}

/// Where the line of a paragraph that is read from `from` of `window` is
/// cut: at the first delimiter after `floor` that is better than each
/// delimiter of the line less than `span` bytes before it, and no worse
/// than each that is no more than `span` bytes after it. The start of the
/// line, and where it was cut before, are better than each delimiter, and
/// so is its end: a piece of a line has more than `span` bytes. It has no
/// more than [`most_piece`] of it: where no such delimiter is that
/// near, the line is cut at the best one that is, the first of those as
/// good, and where none is there at all, at the first one after: a word
/// is in one piece, however long it is. Each part of the rule is of the
/// bytes of the line alone, so a line is cut at the same places however
/// it came to be, and a change of it moves the cuts near it alone: but
/// where the line tells no best delimiter and was cut before at one that
/// is near and no better place is after (`kept`), it is cut there again,
/// so that a line of the same words over and over is cut where it was
/// when one of them is another. Where no word starts for `span` bytes,
/// the places between characters that are no markers are delimiters too
/// ([`Fine::Inert`]), and in a line that is kept as written (`raw`) each
/// place between two characters is one.
/// `whole` tells that the text ends where the window does.
fn prose_cut(
    window: &[u8],
    (from, floor): (usize, usize),
    kept: &[usize],
    (span, raw): (usize, bool),
    whole: bool,
) -> ProseCut {
    // Where a word started last.
    let mut worded = from;
    // The delimiters of the last `span` bytes that are the best of those
    // after them so far, in order: the first is the best of all.
    let mut recent: VecDeque<(usize, u64)> = VecDeque::new();
    let mut found: Option<(usize, u64)> = None;
    // The best delimiter that the line can be cut at so far, and the
    // first one that it was cut at before.
    let mut best: Option<(usize, u64)> = None;
    let mut held: Option<usize> = None;
    let mut seen = from;
    for at in from + 1..window.len() {
        if matches!(window[at], b'\n' | b'\r') {
            return ProseCut::None;
        }
        if let Some((cut, _)) = found {
            if at > cut + span {
                return ProseCut::At((cut, seen.max(at + 1)), cut);
            }
        }
        // The piece, and the line ending after it when it is the last of
        // its line, would be more than the most a piece is.
        if let Some((cut, _)) = best.filter(|_| at + 2 > from + most_piece(span)) {
            let held = held.filter(|held| *held > cut);
            return ProseCut::At((held.unwrap_or(cut), seen.max(at + 1)), cut);
        }
        let fine = if raw {
            Fine::Each
        } else if at > worded + span {
            Fine::Inert
        } else {
            Fine::Words
        };
        // Whether a place in a word is a delimiter is told by the word as
        // far as `WORD_SPAN` after it, where it is one and where it is
        // none.
        if fine == Fine::Inert {
            seen = seen.max((at + WORD_SPAN).min(window.len()));
        }
        // Whether a word starts at a delimiter is told by the word as far
        // as it is cut in itself.
        if window[at].is_ascii_alphanumeric() && !window[at - 1].is_ascii_alphanumeric() {
            seen = seen.max((at + 2 * WORD_SPAN).min(window.len()));
        }
        let Ok(rank) = delimiter(window, at, whole, fine) else {
            return ProseCut::Wider;
        };
        let Some(rank) = rank else {
            continue;
        };
        if rank >> 62 < 2 {
            worded = at;
        }
        seen = seen.max((at + 7).min(window.len()));
        while recent.front().is_some_and(|(place, _)| place + span < at) {
            recent.pop_front();
        }
        if found.is_some_and(|(_, best)| rank < best) {
            found = None;
        }
        if at > from + span && at > floor {
            if found.is_none() && recent.front().is_some_and(|(_, least)| rank < *least) {
                found = Some((at, rank));
            }
            if best.is_none_or(|(_, least)| rank < least) {
                best = Some((at, rank));
            }
            if held.is_none() && kept.contains(&at) {
                held = Some(at);
            }
        }
        while recent.back().is_some_and(|(_, other)| *other >= rank) {
            recent.pop_back();
        }
        recent.push_back((at, rank));
    }
    if whole {
        ProseCut::None
    } else {
        ProseCut::Wider
    }
}

/// Where the window shows that a row of a table is cut.
enum RowCut {
    /// After a pipe, at this place: this much cells of the row ended
    /// before it, and the bytes up to the last place told so.
    At((usize, usize, usize)),
    /// In the text of a cell, at this place: this much cells of the row
    /// ended before it, and the bytes up to the last place told so.
    Text((usize, usize, usize)),
    /// Not in its line.
    None,
    /// Where more of the line tells.
    Wider,
}

/// Whether a line may be a row of a table that is cut: `per` is how much
/// cells and how much bytes a tile of a row has.
fn row_like(line: &[u8], (cells, bytes): (usize, usize)) -> bool {
    line.len() >= bytes
        || line
            .iter()
            .filter(|byte| **byte == b'|')
            .nth(cells - 1)
            .is_some()
}

/// Where the first pipe from `from` is that no backslash keeps in a cell,
/// before `end`.
fn pipe_from(window: &[u8], from: usize, end: usize) -> Option<usize> {
    (from..end).find(|at| window[*at] == b'|' && (*at == 0 || window[*at - 1] != b'\\'))
}

/// How much bytes after a pipe of a row tell whether the row is cut there.
const KEY_BYTES: usize = 8;

/// A number for the bytes right after the pipe before `at` in `window`, up
/// to `KEY_BYTES` of them and no further than the next pipe or `end`: a
/// row is cut at a pipe where it is a multiple of the cells a piece has,
/// so that where a row is cut is told by its bytes around each place
/// alone, and a cell more or less before it moves no cut after it. `None`
/// tells that the window ends before the bytes that tell do.
fn cell_key(window: &[u8], at: usize, end: usize, whole: bool) -> Option<u64> {
    let stop = (at + KEY_BYTES).min(end);
    let stop = pipe_from(window, at, stop).unwrap_or(stop);
    if stop < at + KEY_BYTES && stop == window.len() && !whole {
        return None;
    }
    // FNV-1a over the bytes, mixed once more.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in &window[at..stop] {
        hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash ^= hash >> 29;
    hash = hash.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    Some(hash ^ (hash >> 32))
}

/// Where the row of a table that goes on from `from`, in a tile or a line
/// that starts at `start`, is cut: after the first pipe that is half of
/// `per.1` bytes on and whose key is a multiple of `per.0` ([`cell_key`]),
/// or is `per.1` bytes on, and has more of the row after it. `fresh`
/// tells that the row starts at `from`: a pipe that starts it closes no
/// cell. The cells are counted from `from` on: those before are told by
/// the pieces before ([`TileRecord::row_cells`]). The line is `whole` in the window when its end is.
/// A cell before that pipe that is more than `most` bytes is cut in its
/// text, and is told as [`RowCut::Text`], with where it starts; the row
/// is cut at the pipe before it when cells of it ended after `from`.
fn row_cut(
    window: &[u8],
    (from, start): (usize, usize),
    whole: bool,
    fresh: bool,
    (per, kept): ((usize, usize), &[usize]),
    most: usize,
) -> RowCut {
    let end = window[from..]
        .iter()
        .position(|byte| matches!(byte, b'\n' | b'\r'))
        .map_or(window.len(), |at| from + at);
    let blank = |byte: &u8| matches!(byte, b' ' | b'\t');
    let mut at = from;
    // Whether the row has no more than spaces and tabs so far.
    let mut lead = fresh;
    // How much cells ended after `from`.
    let mut cells = 0;
    // The pipe with the least key so far that the row could be cut at: its
    // key, where it is, the cells before it, and how far was read.
    let mut best: Option<(u64, usize, usize, usize)> = None;
    // The first pipe that the row was cut at before, of those it could be
    // cut at.
    let mut held: Option<(u64, usize, usize, usize)> = None;
    loop {
        let pipe = pipe_from(window, at, end);
        let stop = pipe.unwrap_or(end);
        // The pieces of a cell that is cut in its text are in tiles of
        // their own: the tile of the cells before it ends at its pipe.
        match window[at..stop].iter().position(|byte| !blank(byte)) {
            Some(more) if stop - at > most && cells > 0 => {
                return RowCut::At((at, cells, at + more + 1));
            }
            Some(_) if stop - at > most => return RowCut::Text((at, cells, 0)),
            _ => {}
        }
        let Some(pipe) = pipe else {
            break;
        };
        at = pipe + 1;
        if lead && window[from..pipe].iter().all(blank) {
            lead = false;
            continue;
        }
        lead = false;
        cells += 1;
        let size = at - start;
        if 2 * size < per.1 {
            continue;
        }
        // Whether the pipe is one to cut at is told by the bytes right
        // after it, wherever the piece starts; they were read too.
        let Some(key) = cell_key(window, at, end, whole) else {
            return RowCut::Wider;
        };
        let told = (at + KEY_BYTES).min(end);
        let Some(more) = window[at..end].iter().position(|byte| !blank(byte)) else {
            // The row ends here.
            return if whole || end < window.len() {
                RowCut::None
            } else {
                RowCut::Wider
            };
        };
        let place = (key, at, cells, (at + more + 1).max(told));
        if key.is_multiple_of(per.0 as u64) {
            return RowCut::At((at, cells, place.3));
        }
        // Where no pipe is one to cut at by `per.1` bytes on, the row is
        // cut where it was cut before (`kept`), and else at the pipe whose
        // key is least, the first of those alike: a row of cells alike is
        // cut where it is half of `per.1` on, and where it was cut before
        // once a cell of it is another.
        if best.is_none_or(|(least, ..)| key < least) {
            best = Some(place);
        }
        if held.is_none() && kept.contains(&at) {
            held = Some(place);
        }
        if size >= per.1 {
            let (_, at, cells, _) = held.or(best).unwrap_or(place);
            return RowCut::At((at, cells, place.3));
        }
    }
    if whole || end < window.len() {
        RowCut::None
    } else {
        RowCut::Wider
    }
}

/// Where a row of a table is cut ([`row_cut`]): after a pipe, or in the
/// text of a cell that is more than a piece of a line, where its words
/// tell as those of a line of a paragraph do ([`prose_cut`], with what it
/// is told: the places `kept`, the `span`, the `floor`, and whether the
/// text ends where the window does). `fed` is how far the row was read,
/// and the bytes seen to tell so when that place is one where its words
/// tell.
fn row_part(
    window: &[u8],
    place: (usize, usize),
    whole: bool,
    fresh: bool,
    (per, held): ((usize, usize), &[usize]),
    words: Option<(&[usize], usize, usize, bool)>,
    fed: Option<(usize, usize)>,
) -> RowCut {
    let per = (per, held);
    // The cells of a delimiter row hold no words.
    let Some((kept, span, floor, ends)) = words else {
        return row_cut(window, place, whole, fresh, per, usize::MAX);
    };
    let (from, cells) = match row_cut(window, place, whole, fresh, per, most_piece(span)) {
        RowCut::Text((from, cells, _)) => (from, cells),
        other => return other,
    };
    let (read, seen) = fed.unwrap_or((from, 0));
    let end = window[from..]
        .iter()
        .position(|byte| matches!(byte, b'\n' | b'\r'))
        .map_or(window.len(), |at| from + at);
    let end = pipe_from(window, from, end).unwrap_or(end);
    // The place that the row was read to is in the cell: one where the
    // words of the line tell.
    if seen > 0 && (from..end).contains(&read) {
        return RowCut::Text((read, cells, seen));
    }
    match prose_cut(window, (from, floor), kept, (span, false), ends) {
        ProseCut::At((at, seen), _) if at >= read && at < end => RowCut::Text((at, cells, seen)),
        ProseCut::Wider => RowCut::Wider,
        _ => row_cut(window, place, whole, fresh, per, usize::MAX),
    }
}

/// Whether the flow of the line that was read is in the text of a cell,
/// where a tile can end.
fn in_cell(tok: &Tokenizer) -> bool {
    matches!(tok.document.state, Some(State::Next(name)) if table::cuts(name))
}

/// Where the first line after `floor` starts that is known to go on with
/// the content of the line before it: content after content, with no new
/// container between them. `lines` holds, per line fed, where it starts
/// and where its events do, and `from` where in the events of the flow
/// to look from: before it there is none. The last line fed is not known
/// to go on before the line after it is fed: [`went_on`] tells of it once
/// no line is.
fn runs_on(
    tok: &Tokenizer,
    lines: &[(usize, usize)],
    from: &mut usize,
    floor: usize,
) -> Option<usize> {
    let child = tok.document.child.as_ref()?;
    if child.term.is_some() {
        return None;
    }
    let events = &child.events;
    // Where the lines of content end: at the head of a table that is
    // open, or where the events do.
    let count = match child.stack.as_slice() {
        [] => events.len(),
        [Name::TableHead] => events
            .iter()
            .rposition(|event| event.kind == EventKind::Enter && event.name == Name::TableHead)?,
        _ => return None,
    };
    let is = |at: usize, kind: EventKind, name: Name| {
        events
            .get(at)
            .is_some_and(|event| event.kind == kind && event.name == name)
    };
    // A line of content that ended, and its line ending.
    let line = |at: usize| {
        at + 4 <= count
            && is(at, EventKind::Enter, Name::Content)
            && is(at + 1, EventKind::Exit, Name::Content)
            && is(at + 2, EventKind::Enter, Name::LineEnding)
    };
    while *from + 4 <= count {
        let next = *from + 4;
        if line(*from) {
            // The line after it is not known yet.
            if next + 4 > count {
                break;
            }
            if line(next) {
                let start = unpierced(&tok.events, lines, events[next].point.index);
                if let Some(start) = start.filter(|start| *start > floor) {
                    return Some(start);
                }
            }
        }
        *from += 1;
    }
    None
}

/// Where the line of `at` starts, when it opens no container.
fn unpierced(events: &[Event], lines: &[(usize, usize)], at: usize) -> Option<usize> {
    let index = lines.iter().rposition(|(start, _)| *start <= at)?;
    let (start, fed) = lines[index];
    let end = lines.get(index + 1).map_or(events.len(), |line| line.1);
    let pierced = events[fed.min(end)..end].iter().any(|event| {
        event.kind == EventKind::Enter
            && matches!(
                event.name,
                Name::BlockQuote
                    | Name::ListItem
                    | Name::FootnoteDefinition
                    | Name::DirectiveContainer
                    | Name::DefinitionBody
            )
    });
    (!pierced).then_some(start)
}

/// What [`runs_on`] tells, of the events of a tile that ended: the lines
/// of a paragraph are the chunks of its text.
fn went_on(events: &[Event], lines: &[(usize, usize)], floor: usize) -> Option<usize> {
    // How many chunks the text that is open has so far.
    let mut chunks = None;
    for event in events {
        match (&event.kind, &event.name) {
            (EventKind::Enter, Name::Paragraph | Name::HeadingSetextText) => chunks = Some(0usize),
            (EventKind::Exit, Name::Paragraph | Name::HeadingSetextText) => chunks = None,
            (EventKind::Enter, Name::Data) if event.link.is_some() => {
                if let Some(count) = chunks.as_mut() {
                    *count += 1;
                    if *count > 1 {
                        let start = unpierced(events, lines, event.point.index);
                        if let Some(start) = start.filter(|start| *start > floor) {
                            return Some(start);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    None
}

/// Whether content is open in the flow `child`: its last line is content.
fn content_open(child: &Tokenizer) -> bool {
    if child.term.is_some() || child.events.is_empty() || !child.stack.is_empty() {
        return false;
    }
    let last = skip::opt_back(
        &child.events,
        child.events.len() - 1,
        &[Name::LineEnding, Name::SpaceOrTab],
    );
    child.events[last].name == Name::Content
}

fn child_ended_with_table(child: &Tokenizer) -> bool {
    !child.events.is_empty()
        && matches!(
            child.events[skip::opt_back(
                &child.events,
                child.events.len() - 1,
                &[Name::LineEnding, Name::SpaceOrTab],
            )]
            .name,
            Name::TableHead | Name::TableRow
        )
}

fn is_line_pure_blank(tok: &Tokenizer, line_start_byte: usize) -> bool {
    for ev in tok.events.iter().rev() {
        if ev.point.index < line_start_byte {
            break;
        }
        if ev.kind == EventKind::Enter
            && !matches!(
                ev.name,
                Name::SpaceOrTab
                    | Name::ContainerIndent
                    | Name::BlockQuotePrefix
                    | Name::BlockQuoteMarker
                    | Name::Data
            )
        {
            return false;
        }
    }
    let Some(ch) = tok.document.child.as_ref() else {
        return false;
    };
    let mut saw_blank_eol = false;
    for ev in ch.events.iter().rev() {
        if ev.point.index < line_start_byte {
            break;
        }
        if ev.kind == EventKind::Enter {
            if ev.name == Name::BlankLineEnding {
                saw_blank_eol = true;
            } else if ev.name != Name::SpaceOrTab {
                return false;
            }
        }
    }
    saw_blank_eol
}

/// Whether the leaf that is open where a tile ends is open after it, and
/// how far the line after the tile was looked at to tell: a leaf that
/// ends with what closes it is open, and one that a line which is not of
/// it ends is when the line after the tile is one of it.
fn leaf_runs(
    tok: &Tokenizer,
    probe: &LineProbe,
    window: &[u8],
    next_start: usize,
    next_end: usize,
) -> (bool, usize) {
    let flow = tok.document.child.as_ref().map(|child| child.flow);
    match flow {
        Some(FlowState::Raw(leaf)) if !leaf.concrete() || leaf.interleaves() => {
            let (indent, seen) = line_indent_after_containers(tok, window, next_start, next_end);
            // A line of a leaf that no container forms in is one of it;
            // of another, when it is indented as one.
            let line = leaf.concrete()
                || (probe.continued_in == tok.document.stack.len()
                    && !probe.pierced
                    && indent >= TAB_SIZE);
            (line && !probe.is_flow_blank, seen)
        }
        _ => (true, 0),
    }
}

fn decide_cut_at(tok: &Tokenizer, probe: &LineProbe, switches: FaultSwitch) -> Option<usize> {
    if tok.document.closer.is_some() || probe.is_directive_closer {
        return None;
    }
    let child = tok.document.child.as_ref()?;
    if child.term.is_some() {
        return None;
    }
    // A leaf that keeps its lines as written is cut at each line of it.
    if matches!(child.flow, FlowState::Raw(_)) {
        if probe.has_no_flow_bytes {
            return None;
        }
        // A blank line is one of a leaf that a line closes, where no
        // container tells otherwise; of another, when a line of it is
        // after.
        let nested = !tok.document.stack.is_empty();
        if probe.is_flow_blank && (nested || !child.concrete) {
            return None;
        }
        if nested && switches.weak_fence_check {
            return None;
        }
        return Some(probe.continued_in);
    }
    if child.concrete {
        return None;
    }

    // Subcase A: Flow leaf is completely closed (`!open && child.stack.is_empty() && !interrupt`)!
    if !tok.document.open && child.stack.is_empty() && !child.interrupt {
        return Some(probe.continued_in);
    }

    // Subcase C: Open non-concrete flow (`Paragraph` / candidate `TableHead` / `BlockIdentifierLine` / `Callout` header)
    // pierced by a new container!
    if tok.document.open && probe.pierced {
        return Some(probe.continued_in);
    }

    None
}

fn line_indent_after_containers(
    tok: &Tokenizer,
    window: &[u8],
    line_start: usize,
    line_end: usize,
) -> (usize, usize) {
    // Re-run prefix consume to find exact column after continued containers.
    let ps = ParseState {
        bytes: window,
        definitions: Definitions::default(),
        profile: tok.parse_state.profile,
        lookup: None,
        store: None,
        known: &[],
        prior: None,
    };
    let start = Point {
        line: 1,
        column: 1,
        index: line_start,
        vs: 0,
    };
    let scratch = document::lead(
        &ps,
        &start,
        &tok.document.stack,
        (false, false, false),
        (line_end, true),
    );
    // Where the flow starts: a tab that a container took part of is
    // there, less the columns taken.
    let (from, taken) = scratch.document.data.map_or((line_end, 0), |index| {
        let point = &scratch.events[index].point;
        (point.index, point.vs)
    });
    let width = |column: usize, byte: &u8| match byte {
        b'\t' => column + TAB_SIZE - column % TAB_SIZE,
        _ => column + 1,
    };
    let before = window[line_start..from].iter().fold(0, width);
    let blank = window[from..line_end]
        .iter()
        .position(|byte| !matches!(byte, b' ' | b'\t'));
    let stop = blank.map_or(line_end, |at| from + at);
    let column = window[from..stop].iter().fold(before, width);
    (
        column.saturating_sub(before + taken),
        (stop + 1).min(line_end),
    )
}

fn build_exit_frames(
    raw_exit_stack: &[ContainerState],
    kept_depth: usize,
    in_frames: &[ContainerFrame],
    events: &[Event],
    tile_slice: &[u8],
) -> Vec<ContainerFrame> {
    if raw_exit_stack.is_empty() {
        return Vec::new();
    }
    let mut exits = vec![0usize; events.len()];
    let mut st = Vec::new();
    for (i, ev) in events.iter().enumerate() {
        if ev.kind == EventKind::Enter {
            st.push(i);
        } else if let Some(en) = st.pop() {
            exits[en] = i;
        }
    }

    let mut out = Vec::with_capacity(raw_exit_stack.len());
    for (idx, cs) in raw_exit_stack.iter().enumerate().take(kept_depth) {
        out.push(ContainerFrame {
            kind: cs.kind,
            size: cs.size,
            blank_initial: cs.blank_initial,
            closed: cs.closed,
            marker: in_frames[idx].marker,
            headed: cs.headed,
        });
    }

    let (mut cur_from, mut cur_to) = if kept_depth == 0 {
        (0usize, events.len())
    } else {
        (kept_depth, exits[kept_depth - 1])
    };

    for cs in raw_exit_stack.iter().skip(kept_depth) {
        let want = cs.kind.name();
        let last_ch = top_last_enter(events, &exits, cur_from, cur_to);
        let mut chosen = last_ch.unwrap_or(0);
        if let Some(ch) = last_ch {
            let nm = events[ch].name;
            if nm == want {
                chosen = ch;
            } else if matches!(nm, Name::ListOrdered | Name::ListUnordered) {
                if let Some(sub) = top_last_enter(events, &exits, ch + 1, exits[ch]) {
                    chosen = sub;
                }
            } else if nm == Name::DefinitionList {
                if let Some(di) = top_last_enter(events, &exits, ch + 1, exits[ch]) {
                    if let Some(db) =
                        last_enter_named(events, &exits, di + 1, exits[di], Name::DefinitionBody)
                    {
                        chosen = db;
                    }
                }
            }
        }
        let marker = if cs.kind == Container::ListItem {
            let m_idx = skip::to(events, chosen, &[Name::ListItemMarker]);
            if m_idx < events.len() {
                tile_slice
                    .get(events[m_idx].point.index)
                    .copied()
                    .unwrap_or(b'-')
            } else {
                b'-'
            }
        } else {
            0
        };
        out.push(ContainerFrame {
            kind: cs.kind,
            size: cs.size,
            blank_initial: cs.blank_initial,
            closed: cs.closed,
            marker,
            headed: cs.headed,
        });
        cur_from = chosen + 1;
        cur_to = exits[chosen];
    }

    out
}

fn build_pre_cut_frames(
    pre_cut_vec: &[ContainerFrame],
    exit_frames: &[ContainerFrame],
    events: &[Event],
    tile_slice: &[u8],
) -> Arc<[ContainerFrame]> {
    if pre_cut_vec.is_empty() {
        return CheckpointState::doc_start(crate::session::ProfileId(0)).containers;
    }
    let mut out = pre_cut_vec.to_vec();
    for (idx, ef) in exit_frames.iter().enumerate() {
        if idx < out.len() {
            out[idx].marker = ef.marker;
        }
    }
    let last_marker = find_last_list_marker(events, tile_slice);
    for slot in &mut out {
        if slot.kind == Container::ListItem && slot.marker == 0 {
            slot.marker = last_marker.unwrap_or(b'-');
        }
    }
    Arc::from(out)
}

fn top_last_enter(events: &[Event], exits: &[usize], from: usize, to: usize) -> Option<usize> {
    let mut idx = from;
    let mut last = None;
    while idx < to {
        if events[idx].kind == EventKind::Enter {
            last = Some(idx);
            idx = exits[idx] + 1;
        } else {
            idx += 1;
        }
    }
    last
}

fn last_enter_named(
    events: &[Event],
    exits: &[usize],
    from: usize,
    to: usize,
    want: Name,
) -> Option<usize> {
    let mut idx = from;
    let mut last = None;
    while idx < to {
        if events[idx].kind == EventKind::Enter {
            if events[idx].name == want {
                last = Some(idx);
            }
            idx = exits[idx] + 1;
        } else {
            idx += 1;
        }
    }
    last
}

fn compute_tail_blank_quotes(tile_slice: &[u8]) -> Option<u16> {
    let last_b = *tile_slice.last()?;
    if !matches!(last_b, b'\n' | b'\r') {
        return None;
    }
    let mut cur = tile_slice.len() - 1;
    if last_b == b'\n' && cur > 0 && tile_slice[cur - 1] == b'\r' {
        cur -= 1;
    }
    let mut quotes: u16 = 0;
    while cur > 0 && !matches!(tile_slice[cur - 1], b'\n' | b'\r') {
        cur -= 1;
        match tile_slice[cur] {
            b' ' | b'\t' | b'\r' => {}
            b'>' => quotes = quotes.saturating_add(1),
            _ => return None,
        }
    }
    Some(quotes)
}

struct HostEnv<'a> {
    tile_bytes: &'a [u8],
    block_events: &'a [Event],
    profile: &'a DialectProfile,
    relations: &'a RelationIndex,
    /// Whether the tile starts, and whether it ends, in a line of a
    /// paragraph.
    seams: (bool, bool),
}

/// Whether a tile between the states `entry` and `exit` starts, and
/// whether it ends, in a line of text: of a paragraph, of a heading, or
/// of a cell.
fn seams(entry: &CheckpointState, exit: &CheckpointState) -> (bool, bool) {
    let cut = |state: &CheckpointState| state.pos == LinePos::MidLine && state.flow.text();
    (cut(entry), cut(exit))
}

/// Whether the text of a host goes on before its first piece, and whether
/// after its last: the text of the line that its tile starts in, or ends
/// in, where the tile has the `seams` and is `tile_bytes` long.
fn host_seams(seams: (bool, bool), pieces: &[Bounds], tile_bytes: usize) -> (bool, bool) {
    (
        seams.0 && pieces.first().is_some_and(|piece| piece.start == 0),
        seams.1 && pieces.last().is_some_and(|piece| piece.end == tile_bytes),
    )
}

/// What the text around a host tells of how its text is read: what the
/// text starts in, the scans that the text after refuses, the opener of
/// raw text that the text after closes, how its runs of attention
/// markers pair with those of the text around, the label starts that are
/// open before it, and what a `]` after it makes of each label start
/// that it leaves open.
#[derive(Clone, Copy, Default)]
struct Told<'a> {
    enter: LexMode,
    bars: &'a [(usize, u64)],
    opens: Option<(usize, u64)>,
    ties: Option<&'a [Pair]>,
    /// The scans that the text after leaves as they were read.
    kept: &'a [usize],
    far: &'a [Far],
    lead: &'a [u8],
    /// That a key ends the text right before the text, and whether a
    /// bracket around it takes that key.
    tailed: Option<bool>,
    fates: &'a [Option<Fate>],
    floor: Option<Floor>,
    /// Whether a link is around the text, from a start before it to a
    /// `]` after it.
    linked: bool,
}

impl<'a> Told<'a> {
    /// What the host that read `data` was told.
    fn of(data: &'a InlineData) -> Self {
        Told {
            enter: data.lex.0,
            bars: &data.bars,
            opens: data.opens,
            ties: data.ties.as_deref(),
            kept: &data.kept,
            far: &data.brackets.far,
            lead: &data.brackets.lead,
            tailed: data.brackets.tailed,
            fates: &data.brackets.fates,
            floor: data.brackets.floor,
            linked: data.brackets.linked,
        }
    }

    /// Whether it tells nothing of the brackets around the text. A host
    /// that was told of them is read again where its tile is read again:
    /// the lines around it that told it may be no more, and no line tells
    /// a host that no bracket ties to it.
    fn is_none(&self) -> bool {
        self.far.is_empty()
            && self.lead.is_empty()
            && self.fates.is_empty()
            && self.tailed.is_none()
            && self.floor.is_none()
            && !self.linked
    }

    /// What the host that read `data` was told of the brackets around
    /// it, and nothing else: what scans, and how the runs pair, is told
    /// by the text as it is read then.
    fn around(data: &'a InlineData) -> Self {
        Told {
            far: &data.brackets.far,
            lead: &data.brackets.lead,
            tailed: data.brackets.tailed,
            fates: &data.brackets.fates,
            floor: data.brackets.floor,
            linked: data.brackets.linked,
            ..Told::default()
        }
    }
}

/// Tell a tokenizer the brackets of the text around its text: the label
/// starts `far` that are open before it, with the text `lead` before it
/// that the label of one could hold, and the `fates` of those it leaves
/// open. The starts before the text have no events in it: a `]` finds
/// them below the starts of the text.
fn bracket(
    tok: &mut Tokenizer,
    (far, lead, tailed): (&[Far], &[u8], Option<bool>),
    fates: &[Option<Fate>],
    (floor, linked): (Option<Floor>, bool),
) {
    tok.labels.starts = far
        .iter()
        .map(|far| LabelStart {
            kind: far.kind,
            start: (0, 0),
            inactive: far.inactive,
            outer: Some(far.outer),
        })
        .collect();
    tok.brackets.far = far.to_vec();
    tok.brackets.lead = lead.to_vec();
    tok.brackets.tailed = tailed;
    tok.brackets.fates = fates.to_vec();
    tok.brackets.floor = floor;
    tok.brackets.linked = linked;
    tok.brackets.tells = true;
}

/// Run `InlineLevel` (`Content::Text` / `Content::Cell` + nested sublinks) on a single host.
fn run_inline_host(
    env: &HostEnv<'_>,
    head_event_idx: usize,
    in_table_cell: bool,
    (rel_pieces, told): (&[Bounds], Told<'_>),
    counters: &mut Counters,
) -> Arc<InlineData> {
    let bars = told.bars;
    let ps = ParseState {
        bytes: env.tile_bytes,
        definitions: Definitions::default(),
        profile: Some(env.profile),
        lookup: Some(env.relations),
        store: None,
        known: &[],
        prior: None,
    };

    let head = &env.block_events[head_event_idx];
    let mut tok = Tokenizer::new(head.point.clone(), &ps);
    tok.cell = in_table_cell;
    tok.seams = host_seams(env.seams, rel_pieces, env.tile_bytes.len());
    tok.bars = bars.iter().map(|(start, _)| *start).collect();
    tok.lex.0 = told.enter;
    tok.opens = told.opens.map(|(start, _)| start);
    tok.ties = told.ties.map(<[Pair]>::to_vec);
    bracket(
        &mut tok,
        (told.far, told.lead, told.tailed),
        told.fates,
        (told.floor, told.linked),
    );
    let open = tok.seams.1;
    let init_state = State::Next(StateName::Text(text::Step::Before));
    let end_state = feed(&mut tok, env.block_events, head_event_idx, init_state);
    let _ = tok.flush(end_state, true);

    // What the bytes here could close, of what text before left open.
    let mut ends = tok.ends;
    let led = tok.led;
    // A scan that the text after refused waits for what it scans for
    // still: text that shows it could let it go on.
    // So does the opener of raw text that the text after closes: text
    // that shows its closer could close it elsewhere.
    for (_, sort) in bars.iter().chain(told.opens.iter()) {
        ends.offers |= sort;
    }
    // A text that was told of the brackets around it is an end of them
    // while it is: where its text holds them no more, it is told so.
    if !told.far.is_empty() {
        ends.shows |= SpanEnds::LABEL;
    }
    // So is a text that was told of the key before it, where no key is
    // there more.
    if told.tailed.is_some() {
        ends.shows |= SpanEnds::KEY;
    }
    if told.fates.iter().any(Option::is_some) {
        ends.offers |= SpanEnds::LABEL;
    }
    // A text that was told what a bracket around it holds is told anew
    // where no bracket is open around it more.
    if told.floor.is_some() {
        ends.shows |= SpanEnds::SECTION | SpanEnds::LABEL;
    }
    let stops = core::mem::take(&mut tok.stops);
    let (lex, shares) = (tok.lex, tok.shares);
    let lots = core::mem::take(&mut tok.lots);
    let spaces = if let Some(spaces) = tok.spaces {
        spaces
    } else {
        let mut lookups = 0;
        let spaces = attention::text_spaces(&ps, &tok.events, &mut lookups);
        tok.lookups += lookups;
        spaces
    };
    // What the text has after each label start that it leaves open.
    let mut brackets = core::mem::take(&mut tok.brackets);
    brackets.lone = tok.lone.len();
    for start in &mut brackets.open {
        start.rest = rel_pieces
            .iter()
            .filter(|piece| piece.end > start.end)
            .map(|piece| piece.end - piece.start.max(start.end))
            .sum();
    }
    // A `;` or a key of the text that a bracket around it holds as its
    // own: a group of citations there is told by each.
    if brackets
        .spans
        .get(brackets.made.len())
        .is_some_and(|own| own.has_semi || own.first_has_key)
    {
        ends.shows |= SpanEnds::SECTION;
    }
    // A text whose brackets are closed in it holds one stretch, at the
    // level of what is around it.
    let whole = brackets.made.is_empty() && brackets.open.is_empty();
    let width = Width {
        spaces,
        bytes: rel_pieces.iter().map(|piece| piece.end - piece.start).sum(),
        cite: brackets
            .spans
            .first()
            .copied()
            .filter(|_| whole)
            .unwrap_or_default(),
    };
    // A node that a run of the text after closes ends where the text
    // does, with no bytes: the text is what is before that.
    let halves = tok.halves;
    let written = tok.events.len() - halves.1;
    // What the bytes show, whatever they are read as, and what raw text
    // that they close none of holds of them: each piece but one that goes
    // on in its line starts a line.
    let mut plain = 0;
    let mut veil = vec![];
    // A number for what raw text holds of the bytes as they are written
    // (FNV-1a).
    let mut bytes_mark = 0xCBF2_9CE4_8422_2325_u64;
    for (index, piece) in rel_pieces.iter().enumerate() {
        let bytes = &env.tile_bytes[piece.start..piece.end];
        plain |= SpanEnds::lexical(bytes);
        let mut from = piece.start;
        for (end, name) in LexMode::held(bytes, index > 0 || !tok.seams.0) {
            // What raw text holds of the bytes is what is between the
            // line endings: a line ending is one, whatever its bytes.
            if name == Name::Data {
                let line = &env.tile_bytes[from..piece.start + end];
                bytes_mark = line.iter().fold(bytes_mark, |sum, byte| {
                    (sum ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01B3)
                });
            }
            veil.push((Bounds::new(from, piece.start + end), name));
            from = piece.start + end;
        }
    }
    if rel_pieces.first().is_some_and(|piece| {
        env.tile_bytes[piece.start..piece.end]
            .iter()
            .find(|byte| !matches!(byte, b'\t' | b' '))
            == Some(&b'[')
    }) {
        plain |= SpanEnds::KEY;
    }
    // A text that is cut at both ends and is all letters and digits is
    // what each other such text is to an address around it. Each other
    // text shows what a word that was cut scans for.
    let solid = |piece: &Bounds| {
        env.tile_bytes[piece.start..piece.end]
            .iter()
            .all(u8::is_ascii_alphanumeric)
    };
    let inner = tok.seams.0 && open && rel_pieces.iter().all(solid);
    if !inner {
        plain |= SpanEnds::NAME;
    }
    ends.shows |= plain;
    // A word that the cut ends scans for the first text that shows its
    // end: an address could go on from it there, or start in it. A text
    // in such a word is asked of by the text that the word starts in.
    let word = open
        && lex.1 == LexMode::Text
        && !inner
        && tok.events[..written]
            .last()
            .is_some_and(|event| event.name == Name::Data)
        && rel_pieces.last().is_some_and(|piece| {
            env.tile_bytes[piece.start..piece.end]
                .last()
                .is_some_and(u8::is_ascii_alphanumeric)
        });
    if word {
        ends.offers |= SpanEnds::NAME;
    }
    // What reads on, or scans so, is asked of the text after it at the
    // cut: what holds the last byte and goes on there forms across the
    // two. No construct starts at the cut, so what is asked there is that
    // alone.
    let mut stops = stops;
    let sort = if word {
        SpanEnds::NAME
    } else {
        ends.offers & SpanEnds::MORE
    };
    if let Some(last) = rel_pieces.last().filter(|_| sort != 0) {
        stops.push((last.end, sort));
    }
    let mut roles = core::mem::take(&mut tok.roles);
    let mut sub_events = tok.events;
    let mut probed_defs = tok.probed_defs;
    let mut custom_tokens = tok.custom_tokens;
    let mut tallies = (tok.failed_bytes, tok.lookups);

    resolve_nested_links(
        &mut sub_events,
        &ps,
        &mut probed_defs,
        (&mut custom_tokens, &mut roles),
        &mut tallies,
    );
    let (failed_bytes, lookups) = tallies;

    let host_bytes: usize = rel_pieces.iter().map(|b| b.end - b.start).sum();
    counters.inline_hosts += 1;
    counters.created_inlines += 1;
    counters.inline_bytes += host_bytes;
    counters.failed_probe_bytes += failed_bytes;
    counters.ref_lookups += lookups;

    let named = named(&sub_events, env.tile_bytes, &brackets.ids, halves.1);
    let spare = bare_of(&sub_events, &roles, rel_pieces);

    Arc::new(InlineData {
        sub_events,
        custom_tokens,
        probed_defs,
        named,
        bare: spare,
        ends,
        stops,
        bars: bars.to_vec(),
        kept: told.kept.to_vec(),
        follows: Asked::default(),
        lex,
        led,
        shares,
        opens: told.opens,
        lots,
        width,
        ties: told.ties.map(<[Pair]>::to_vec),
        halves,
        brackets,
        // A bracket that raw text holds as written is the tail of no key.
        shown: plain & !SpanEnds::KEY,
        veil,
        written: bytes_mark,
    })
}

/// The brackets of no construct that `events` hold, each as `roles` tell
/// it, and the brackets that `roles` tell wall them off, of inline notes
/// and of links, in the text of the pieces `rel_pieces`: in order.
fn bare_of(
    events: &[Event],
    roles: &BTreeMap<usize, BareRole>,
    rel_pieces: &[Bounds],
) -> Vec<BareBracket> {
    let mut bare = vec![];
    for (index, event) in events.iter().enumerate() {
        if event.kind == EventKind::Enter
            && matches!(
                event.name,
                Name::MarkerUnresolvedOpen | Name::MarkerUnresolvedClose
            )
        {
            let start = event.point.index;
            let span = Bounds::new(start, events[index + 1].point.index);
            let role = roles
                .get(&start)
                .copied()
                .filter(|role| matches!(role, BareRole::Open { .. } | BareRole::Close))
                .unwrap_or(if event.name == Name::MarkerUnresolvedOpen {
                    BareRole::Open {
                        plain: span.end - span.start == 1,
                        embed: false,
                        link: false,
                        caret: false,
                    }
                } else {
                    BareRole::Close
                });
            bare.push(BareBracket { span, role });
        }
    }
    let from = rel_pieces.first().map_or(0, |piece| piece.start);
    let to = rel_pieces.last().map_or(0, |piece| piece.end);
    let marked = bare.len();
    for (at, role) in roles.range(from..to) {
        let size = match role {
            BareRole::NoteOpen => 2,
            BareRole::Open { plain, .. } => 2 - usize::from(*plain),
            BareRole::NoteClose | BareRole::Link | BareRole::Close => 1,
        };
        // The brackets of a pair whose `]` the end of the text stopped
        // after have no `Unresolved` marker: their role alone tells them.
        if matches!(role, BareRole::Open { .. } | BareRole::Close)
            && bare[..marked]
                .get(bare[..marked].partition_point(|bracket| bracket.span.start < *at))
                .is_some_and(|bracket| bracket.span.start == *at)
        {
            continue;
        }
        bare.push(BareBracket {
            span: Bounds::new(*at, at + size),
            role: *role,
        });
    }
    bare.sort_by_key(|bracket| bracket.span.start);
    bare
}

/// The definitions that the links and the images of `events` are of: each
/// whose node holds the label of one, and no resource. A node that ends in
/// the text of another piece (the last `left` events exit such) is told by
/// that piece, and the label of one that starts in the text of another is
/// in `ids`, by where it ends.
fn named(events: &[Event], bytes: &[u8], ids: &[(usize, String)], left: usize) -> Vec<DefKey> {
    let mut out: Vec<DefKey> = Vec::new();
    // Each node that is open: whether it has a resource, and the events
    // that the text of its label and that of its reference are between.
    let mut open: Vec<(bool, [Option<Bounds>; 2])> = Vec::new();
    let mut texts: Vec<usize> = Vec::new();
    let whole = events.len() - left;
    for (index, event) in events.iter().enumerate() {
        let node = matches!(event.name, Name::Link | Name::Image);
        let text = match event.name {
            Name::LabelText => Some(0),
            Name::ReferenceText => Some(1),
            _ => None,
        };
        match (&event.kind, text) {
            (EventKind::Enter, _) if node => open.push((false, [None, None])),
            (EventKind::Enter, _) if event.name == Name::Resource => {
                if let Some(top) = open.last_mut() {
                    top.0 = true;
                }
            }
            (EventKind::Enter, Some(_)) => texts.push(index),
            (EventKind::Exit, Some(sort)) => {
                if let (Some(from), Some(top)) = (texts.pop(), open.last_mut()) {
                    top.1[sort] = Some(Bounds::new(from, index));
                }
            }
            (EventKind::Exit, _) if node => {
                let Some((false, [text, reference])) = open.pop() else {
                    continue;
                };
                let Some(held) = reference.or(text).filter(|_| index < whole) else {
                    continue;
                };
                let (from, to) = (held.start, held.end);
                let end = events[to].point.index;
                let told = ids.iter().find(|(at, _)| *at == end);
                let id = told.map_or_else(
                    || caret_label(bytes, events, from, to),
                    |(_, id)| id.clone(),
                );
                let name = DefKey::LinkRef(id);
                if !out.contains(&name) {
                    out.push(name);
                }
            }
            _ => {}
        }
    }
    out
}

/// What the nested runs of a host add to it: its custom tokens, and what
/// its brackets of no construct are.
type Collected<'a> = (
    &'a mut Vec<(usize, usize, String, bool)>,
    &'a mut BTreeMap<usize, BareRole>,
);

fn resolve_nested_links(
    events: &mut Vec<Event>,
    ps: &ParseState,
    probed_defs: &mut Vec<DefKey>,
    (custom_tokens, roles): Collected<'_>,
    (failed_bytes, lookups): &mut (usize, usize),
) {
    loop {
        let mut map = EditMap::new();
        let mut done = true;
        let mut acc = (0usize, 0usize);
        let mut idx = 0usize;

        while idx < events.len() {
            if let Some(ref link) = events[idx].link {
                if link.previous.is_none() {
                    let mut sub_tok = Tokenizer::new(events[idx].point.clone(), ps);
                    sub_tok.cell = link.content == Content::Cell;
                    let init = State::Next(match link.content {
                        Content::Content => StateName::Content(content::Step::DefinitionBefore),
                        Content::String => StateName::String(string::Step::Start),
                        _ => StateName::Text(text::Step::Before),
                    });
                    let end_st = feed(&mut sub_tok, events, idx, init);
                    let _ = sub_tok.flush(end_st, true);
                    for k in sub_tok.probed_defs {
                        if !probed_defs.contains(&k) {
                            probed_defs.push(k);
                        }
                    }
                    custom_tokens.extend(sub_tok.custom_tokens);
                    roles.extend(sub_tok.roles);
                    *failed_bytes += sub_tok.failed_bytes;
                    *lookups += sub_tok.lookups;
                    done = false;
                    acc = divide_events(&mut map, events, idx, &mut sub_tok.events, acc);
                }
            }
            idx += 1;
        }

        map.consume(events);
        if done {
            break;
        }
    }
}

/// What a tile is read between: the state where it starts, how much of
/// the containers there it keeps, and the state where it ends.
type TileStates<'a> = (&'a CheckpointState, usize, &'a CheckpointState);

/// The items of a tile, of its events and what its `hosts` read. `united`
/// are the loose ends of the lines of a paragraph that the tile reads as
/// one, each read alone ([`alone_ends`]).
fn compile_block_record(
    block_events: &[Event],
    (hosts, united): (&[InlineHostSlot], Option<SpanEnds>),
    tile_bytes: &[u8],
    at_doc_end: bool,
    profile: &DialectProfile,
    states: TileStates<'_>,
) -> Vec<TileItem> {
    let mut items =
        compile_tile_events(block_events, hosts, tile_bytes, at_doc_end, profile, states);
    for item in &mut items {
        let TileItem::Node(TileNode::Leaf {
            node,
            resumed,
            seam,
            lines:
                LeafLines::Text {
                    ends,
                    lead,
                    tail,
                    bare,
                    spans,
                    shared,
                    width,
                    rest,
                    floor,
                    mute,
                    ..
                },
            ..
        }) = item
        else {
            continue;
        };
        // Raw text that goes on from the lines before, and in those after.
        let mut read = hosts.iter().filter(|host| hosted(node, host));
        *lead = read
            .clone()
            .next()
            .is_some_and(|host| host.data.shares.0.is_some());
        let first = read.clone().next();
        let last = read.next_back();
        *mute = (
            first.is_some_and(|host| host.data.brackets.mute.0),
            last.is_some_and(|host| host.data.brackets.mute.1),
        );
        *tail = last.is_some_and(|host| host.data.lex.1 != LexMode::Text);
        *rest = last.map_or(0, |host| host.data.brackets.rest);
        *floor = last.is_some_and(|host| host.data.brackets.floor.is_some());
        // What ties the lines to those of other tiles: the loose ends of
        // each read alone. What all of them read as one offer is asked of
        // the text after, or pairs with it, and ties them to none: lines
        // are tied as a text that was never united ties them.
        let own = hosts
            .iter()
            .filter(|host| hosted(node, host))
            .fold(SpanEnds::default(), |ends, host| ends.with(host.data.ends));
        // What reads on at the end of a line is told too: it ties no line
        // (no sort of ties holds it), but a line that raw text held, and
        // holds no more, is settled by it ([`flip`]).
        *ends = own;
        if let Some(lines) = united {
            ends.shows |= lines.shows;
        }
        // Attributes that end the line of a heading are text where a
        // token of its text ends in them: what scans, or waits, at the
        // end of lines before them is asked of them with the text of
        // their line ([`append`]), so they show what their bytes do. Each
        // line that ends as attributes do could hold them, whatever it
        // was read as here.
        let end = node.span.end.min(tile_bytes.len());
        let shown = tile_bytes[node.span.start.min(end)..end]
            .split(|byte| matches!(byte, b'\n' | b'\r'))
            .fold(0, |shown, line| {
                let line = line.trim_ascii_end();
                match line.iter().position(|byte| *byte == b'{') {
                    Some(brace) if line.ends_with(b"}") => {
                        shown | SpanEnds::lexical(&line[brace..])
                    }
                    _ => shown,
                }
            });
        ends.shows |= shown;
        // What the lines were told of the brackets around them.
        let told = |host: &&InlineHostSlot| {
            let told = &host.data.brackets;
            !told.far.is_empty() || told.linked || told.floor.is_some() || told.tailed.is_some()
        };
        if hosts
            .iter()
            .filter(|host| hosted(node, host))
            .any(|host| told(&host))
        {
            ends.shows |= SpanEnds::TOLD;
        }
        // What the lines show in raw text that holds them as written.
        *bare = hosts
            .iter()
            .filter(|host| hosted(node, host))
            .fold(shown, |bare, host| bare | host.data.shown);
        // The nodes that markers of other pieces open or close, and
        // what such a pair is told by: the line ending before a line that
        // goes on is whitespace of it, where the line starts in no raw
        // text.
        let plain = hosts
            .iter()
            .find(|host| hosted(node, host))
            .is_none_or(|host| host.data.lex.0 == LexMode::Text);
        width.spaces += usize::from(*resumed && !*seam && plain);
        for host in hosts.iter().filter(|host| hosted(node, host)) {
            *width = width.with(host.data.width);
            // Each such node is two constructs, the node and its text,
            // in the events that the text starts with, or ends with.
            let events = &host.data.sub_events;
            let (enters, exits) = host.data.halves;
            let nodes = |events: &[Event]| {
                let wholes = events
                    .iter()
                    .filter(|event| event.name.sort() == Sort::Whole)
                    .count();
                u32::try_from(wholes / 2).unwrap_or(u32::MAX)
            };
            spans.closes += nodes(&events[..enters]);
            spans.opens += nodes(&events[events.len() - exits..]);
            // Raw text that goes on from before the text and on after it
            // has no end here.
            let (from, to) = host.data.shares;
            *shared = shared.combine(Balance {
                closes: u32::from(from.is_some() && from != to),
                opens: u32::from(to.is_some() && from != to),
            });
        }
    }
    items
}

fn compile_tile_events(
    block_events: &[Event],
    hosts: &[InlineHostSlot],
    tile_bytes: &[u8],
    at_doc_end: bool,
    profile: &DialectProfile,
    (entry_state, kept_depth, exit_state): TileStates<'_>,
) -> Vec<TileItem> {
    if hosts.is_empty() {
        return compile_tile_items(
            TileCompileInput {
                events: block_events,
                bytes: tile_bytes,
                at_doc_end,
                custom_tokens: &[],
                labels: &[],
                profile: Some(profile),
                in_depth: entry_state.containers.len(),
                kept_depth,
                entry_flow: entry_state.flow,
                exit_flow: exit_state.flow,
                entry_mid: entry_state.pos == LinePos::MidLine,
                exit_mid: exit_state.pos == LinePos::MidLine,
                exit_frames: &exit_state.containers,
                shares: (None, None),
            },
            &entry_state.containers,
        );
    }

    let mut expanded = block_events.to_vec();
    let mut map = EditMap::new();
    let mut acc = (0usize, 0usize);
    let mut custom_tokens = Vec::new();
    let mut labels = Vec::new();

    for slot in hosts {
        let mut child_evs = slot.data.sub_events.clone();
        acc = divide_events(
            &mut map,
            &expanded,
            slot.head_event_idx,
            &mut child_evs,
            acc,
        );
        if !slot.data.custom_tokens.is_empty() {
            custom_tokens.extend_from_slice(&slot.data.custom_tokens);
        }
        labels.extend_from_slice(&slot.data.brackets.ids);
    }
    map.consume(&mut expanded);

    compile_tile_items(
        TileCompileInput {
            events: &expanded,
            bytes: tile_bytes,
            at_doc_end,
            custom_tokens: &custom_tokens,
            labels: &labels,
            profile: Some(profile),
            in_depth: entry_state.containers.len(),
            kept_depth,
            entry_flow: entry_state.flow,
            exit_flow: exit_state.flow,
            entry_mid: entry_state.pos == LinePos::MidLine,
            exit_mid: exit_state.pos == LinePos::MidLine,
            exit_frames: &exit_state.containers,
            shares: (
                hosts
                    .iter()
                    .find_map(|host| Some((host.data.shares.0?, host.data.lex.0))),
                hosts.iter().rev().find_map(|host| host.data.shares.1),
            ),
        },
        &entry_state.containers,
    )
}

fn find_last_list_marker(events: &[Event], tile_bytes: &[u8]) -> Option<u8> {
    let mut found = None;
    for ev in events {
        if ev.kind == EventKind::Exit && ev.name == Name::ListItemMarker && ev.point.index > 0 {
            if let Some(&b) = tile_bytes.get(ev.point.index - 1) {
                found = Some(b);
            }
        }
    }
    found
}

fn extract_raw_hosts(events: &[Event]) -> Vec<RawHost> {
    let mut out = Vec::new();
    for (idx, ev) in events.iter().enumerate() {
        if ev.kind == EventKind::Enter {
            if let Some(ref lnk) = ev.link {
                if lnk.previous.is_none() && matches!(lnk.content, Content::Text | Content::Cell) {
                    let mut rel_pieces = Vec::new();
                    let mut cur = Some(idx);
                    while let Some(c) = cur {
                        let s = events[c].point.index;
                        let e = events[c + 1].point.index;
                        rel_pieces.push(Bounds::new(s, e));
                        cur = events[c].link.as_ref().and_then(|l| l.next);
                    }
                    out.push(RawHost {
                        head_event_idx: idx,
                        in_table_cell: lnk.content == Content::Cell,
                        rel_pieces,
                    });
                }
            }
        }
    }
    out
}

fn extract_defs(events: &[Event], bytes: &[u8]) -> Vec<DefRecord> {
    let has_def = events.iter().any(|e| {
        e.kind == EventKind::Enter && matches!(e.name, Name::Definition | Name::FootnoteDefinition)
    });
    if !has_def {
        return Vec::new();
    }

    let mut exits = vec![0usize; events.len()];
    let mut stack = Vec::new();
    for (i, ev) in events.iter().enumerate() {
        if ev.kind == EventKind::Enter {
            stack.push(i);
        } else if let Some(en) = stack.pop() {
            exits[en] = i;
        }
    }

    let mut out = Vec::new();
    let mut ord = 0u32;
    let mut idx = 0usize;
    while idx < events.len() {
        if events[idx].kind == EventKind::Enter {
            if events[idx].name == Name::Definition {
                let end = exits[idx];
                if let Some(rec) = decode_link_def(events, &exits, bytes, idx, end, ord) {
                    out.push(rec);
                    ord += 1;
                }
            } else if events[idx].name == Name::FootnoteDefinition {
                let end = exits[idx];
                if let Some(rec) = decode_note_def(events, &exits, bytes, idx, end, ord) {
                    out.push(rec);
                    ord += 1;
                }
            }
        }
        idx += 1;
    }
    out
}

fn decode_link_def(
    events: &[Event],
    exits: &[usize],
    bytes: &[u8],
    enter: usize,
    exit: usize,
    local_ord: u32,
) -> Option<DefRecord> {
    let nodes = compile_tile(&events[enter..=exit], bytes, false, &[], None);
    for n in &nodes {
        if let Kind::Reference {
            label: lbl,
            dest: Destination::Url(url),
            title,
        } = &n.kind
        {
            let _ = exits;
            return Some(DefRecord {
                local_ord,
                key: DefKey::LinkRef(lbl.clone()),
                destination: url.clone(),
                title: title.clone(),
            });
        }
    }
    None
}

fn decode_note_def(
    events: &[Event],
    exits: &[usize],
    bytes: &[u8],
    enter: usize,
    exit: usize,
    local_ord: u32,
) -> Option<DefRecord> {
    let mut i = enter + 1;
    while i < exit {
        if events[i].kind == EventKind::Enter && events[i].name == Name::FootnoteDefinitionLabelText
        {
            let norm = normalize_label(&label(bytes, events, i, exits[i]));
            return Some(DefRecord {
                local_ord,
                key: DefKey::Footnote(norm),
                destination: String::new(),
                title: None,
            });
        }
        i += 1;
    }
    None
}

fn compute_doc_span_end(store: &TextStore) -> usize {
    let len = store.len_bytes();
    if len == 0 {
        return 0;
    }
    let tail_start = len.saturating_sub(4);
    let mut tail = Vec::with_capacity(4);
    store.read_into(Bounds::new(tail_start, len), &mut tail);
    tail_start + line_start_before_end(&tail)
}

fn raw_line_end(bytes: &[u8], from: usize) -> usize {
    let mut idx = from;
    while idx < bytes.len() {
        let b = bytes[idx];
        if b == b'\n' {
            return idx + 1;
        }
        if b == b'\r' {
            if idx + 1 < bytes.len() && bytes[idx + 1] == b'\n' {
                return idx + 2;
            }
            return idx + 1;
        }
        idx += 1;
    }
    bytes.len()
}

fn ends_with_break(line: &[u8]) -> bool {
    matches!(line.last(), Some(b'\n' | b'\r'))
}

fn is_blank_slice(line: &[u8]) -> bool {
    line.iter()
        .all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
}
