//! The tiles of a document (`BlockTree`): tile-relative syntax fragments in a summarized tree.
//!
//! Separates immutable syntax content (`Arc<BlockRecord>`, `Arc<InlineData>`,
//! `Arc<Vec<TileItem>>` with tile-relative `Bounds`) from absolute document byte offsets,
//! supporting both top-level and container-interior incremental splicing in `O(log B)`
//! with zero recursive functions or recursive `Clone`/`Drop` instantiations.

use crate::ast::{Attributes, Bounds, Delimiter, Flavor, Flow, Kind, Node, Note, Referent, Status};
use crate::event::Event;
use crate::session::floor::{BodyRun, ScopeStats};
use crate::session::index::{DefKey, DefRecord, OrderKey};
use crate::session::sum::{SumTree, TreeItem, TreeStats, Visit, Walk};
use crate::session::{HostId, OwnerId, ProfileId};
use crate::tokenizer::{Container, FlowState};
use std::sync::Arc;

const BLOCK_WHITESPACE: &[char] = &[' ', '\t', '\n', '\r'];

/// Active open container descriptor at a tile border.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContainerFrame {
    pub kind: Container,
    pub size: usize,
    pub blank_initial: bool,
    pub closed: bool,
    pub marker: u8,
}

fn vacant_frames() -> Arc<[ContainerFrame]> {
    Arc::from([] as [ContainerFrame; 0])
}

fn hash_frames(frames: &[ContainerFrame]) -> u64 {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    for f in frames {
        let k: u8 = match f.kind {
            Container::BlockQuote => 1,
            Container::ListItem => 2,
            Container::FootnoteDefinition => 3,
            Container::Directive => 4,
            Container::DefinitionBody => 5,
        };
        h = h.rotate_left(13) ^ u64::from(k);
        h = h.rotate_left(13) ^ (f.size as u64);
        h = h.rotate_left(13) ^ u64::from(f.blank_initial);
        h = h.rotate_left(13) ^ u64::from(f.closed);
        h = h.rotate_left(13) ^ u64::from(f.marker);
    }
    h
}

/// Checkpoint state verified before splicing untouched suffix tiles.
#[derive(Clone, Debug)]
pub struct CheckpointState {
    pub profile_id: ProfileId,
    pub at_doc_start: bool,
    pub exited: Option<Container>,
    pub flow: FlowState,
    pub containers: Arc<[ContainerFrame]>,
    pub containers_hash: u64,
}

impl PartialEq for CheckpointState {
    fn eq(&self, other: &Self) -> bool {
        self.profile_id == other.profile_id
            && self.at_doc_start == other.at_doc_start
            && self.exited == other.exited
            && self.flow == other.flow
            && self.containers_hash == other.containers_hash
            && (Arc::ptr_eq(&self.containers, &other.containers)
                || *self.containers == *other.containers)
    }
}

impl Eq for CheckpointState {}

impl CheckpointState {
    /// Initial checkpoint at byte `0` of a document.
    #[must_use]
    pub fn doc_start(profile_id: ProfileId) -> Self {
        Self {
            profile_id,
            at_doc_start: true,
            exited: None,
            flow: FlowState::Idle,
            containers: vacant_frames(),
            containers_hash: hash_frames(&[]),
        }
    }

    /// Construct a checkpoint state with explicit open container stack `frames` and `flow`.
    #[must_use]
    pub fn new(
        profile_id: ProfileId,
        at_doc_start: bool,
        exited: Option<Container>,
        flow: FlowState,
        frames: &[ContainerFrame],
    ) -> Self {
        let containers = if frames.is_empty() {
            vacant_frames()
        } else {
            Arc::from(frames)
        };
        Self {
            profile_id,
            at_doc_start,
            exited,
            flow,
            containers,
            containers_hash: hash_frames(frames),
        }
    }
}

/// Opening metadata of a container that begins in this tile and stays open past tile end.
#[derive(Debug)]
pub enum OpenHead {
    Callout {
        rel_start: usize,
        variant: Option<String>,
        collapsed: Option<bool>,
        rel_title: Option<Vec<Node>>,
        anchor: Option<String>,
        attributes: Attributes,
    },
    ListItem {
        rel_start: usize,
        marker: u8,
        flavor: Flavor,
        start_value: Option<u64>,
        delimiter: Option<Delimiter>,
        status: Option<Status>,
        anchor: Option<String>,
    },
    Directive {
        rel_start: usize,
        name: String,
        rel_label: Option<Box<Node>>,
        anchor: Option<String>,
        attributes: Attributes,
    },
    Footnote {
        rel_start: usize,
        label: Option<String>,
    },
    Definition {
        rel_start: usize,
        rel_min_end: usize,
        rel_term: Vec<Node>,
        compact: bool,
    },
    PeerDefBody {
        rel_start: usize,
        rel_min_end: usize,
    },
}

/// Complete tile-relative block or sibling construct item inside the active container scope.
#[derive(Debug)]
pub enum TileNode {
    Block(Node),
    ListItem {
        marker: u8,
        flavor: Flavor,
        start_value: Option<u64>,
        delimiter: Option<Delimiter>,
        item_loose: bool,
        tail_blank: bool,
        rel_list_end: usize,
        node: Node,
    },
    Definition(Node),
    PeerDefBody {
        rel_start: usize,
        rel_end: usize,
        content: Vec<Node>,
    },
    TableStart {
        rel_span: Bounds,
        columns: Vec<Flow>,
        head: Vec<Node>,
        rows: Vec<Node>,
    },
    TableRow {
        node: Node,
    },
    CodeFencedStart {
        rel_span: Bounds,
        info: Option<String>,
        language: Option<String>,
        is_formula: bool,
        finishes: bool,
        fence_closed: bool,
        anchor: Option<String>,
        attributes: Attributes,
        literal: String,
    },
    CodeFencedPiece {
        rel_end: Option<usize>,
        finishes: bool,
        fence_closed: bool,
        literal: String,
    },
    AnchorLine {
        rel_id_span: Bounds,
        rel_line_span: Bounds,
        id: String,
        quotes_before: u16,
        local_blank_before: Option<bool>,
    },
}

/// Closing span metadata of an open container that exits in this tile.
#[derive(Clone, Copy, Debug)]
pub enum CloseTail {
    Callout {
        rel_end: usize,
    },
    ListItem {
        rel_item_end: usize,
        rel_list_end: usize,
        tail_blank: bool,
    },
    Directive {
        rel_end: usize,
        /// Whether a fence of its own closes the directive.
        fence_closed: bool,
    },
    Footnote {
        rel_end: usize,
    },
    DefBody {
        rel_end: usize,
    },
}

/// Bracketed AST construction operation emitted by a [`BlockRecord`].
#[derive(Debug)]
pub enum TileItem {
    Node(TileNode),
    Open(OpenHead),
    ItemStep {
        item_depth: usize,
        local_loose: bool,
        has_block: bool,
        has_blank: bool,
    },
    Close(CloseTail),
}

/// Cached, position-independent inline parse artifact of one [`InlineHostSlot`].
#[derive(Clone, Debug)]
pub struct InlineData {
    /// Resolved inline events with tile-relative `point.index` coordinates.
    pub(crate) sub_events: Vec<Event>,
    /// Custom inline tokens `(rel_start, rel_end, literal, as_code)` emitted inside this host.
    pub(crate) custom_tokens: Vec<(usize, usize, String, bool)>,
    /// All normalized `DefKey`s probed (both hits and misses) while resolving this host.
    pub probed_defs: Vec<DefKey>,
}

/// Descriptor and cached result of one inline region (`Text` or `Cell`) inside a [`BlockRecord`].
#[derive(Clone, Debug)]
pub struct InlineHostSlot {
    pub host_id: HostId,
    pub head_event_idx: usize,
    pub in_table_cell: bool,
    /// Physical source segments relative to the owning tile's start byte.
    pub rel_pieces: Vec<Bounds>,
    pub data: Arc<InlineData>,
}

/// Immutable, tile-relative syntax unit stored in [`BlockTree`].
#[derive(Clone, Debug)]
pub struct BlockRecord {
    pub owner_id: OwnerId,
    pub order_key: OrderKey,
    /// Total byte width of this tile (`[tile_start, tile_end)`), including trailing blank lines.
    pub tile_bytes: usize,
    /// Furthest lookahead byte offset past `tile_bytes` inspected when parsing this tile.
    pub read_ahead_bytes: usize,
    pub entry_state: CheckpointState,
    pub exit_state: CheckpointState,
    /// Open containers at the end of this tile's lines right before cut-exit trimming.
    pub pre_cut_containers: Arc<[ContainerFrame]>,
    /// Number of `entry_state.containers` that survived unbroken through this entire tile.
    pub kept_depth: usize,
    /// True if this tile ended on a blank continuation line.
    pub ended_with_blank: bool,
    /// Quote marker count on the final physical line if that line held only spaces/tabs/`>`.
    pub tail_blank_quotes: Option<u16>,
    /// True if this tile ends at document EOF and relied on EOF line-ending trimming.
    pub built_at_eof: bool,
    pub defs: Vec<DefRecord>,
    /// Unexpanded block-level event stream (tile-relative byte indices).
    pub(crate) block_events: Arc<Vec<Event>>,
    pub hosts: Vec<InlineHostSlot>,
    /// Optional `Metadata` node (tile-relative `Bounds`) when this tile begins with frontmatter.
    pub rel_metadata: Option<Arc<Node>>,
    /// Bracketed tile-relative AST operations (`Node`, `Open`, `ItemStep`, `Close`).
    pub rel_items: Arc<Vec<TileItem>>,
    /// Cached single-tile summary.
    pub cached_stats: BlockStats,
}

impl BlockRecord {
    #[must_use]
    pub fn stats(&self) -> BlockStats {
        self.cached_stats
    }

    /// The summary of each of the items.
    #[must_use]
    pub(crate) fn pieces(&self) -> Vec<ScopeStats> {
        pieces(self.entry_state.containers.len(), &self.rel_items)
    }

    /// The summary of the end of the tile, with no item.
    #[must_use]
    pub(crate) fn tail(&self) -> ScopeStats {
        ScopeStats::level(self.exit_state.containers.len()).closed(self.tail_blank_quotes)
    }
}

/// An item of a tile.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Spot {
    pub tile: usize,
    pub item: usize,
}

/// A stretch of items side by side, as a walk over the tiles found it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Run {
    /// Its summary, with offsets from `base`.
    pub stats: ScopeStats,
    /// Where the first tile of the stretch starts.
    pub base: usize,
    /// The item that the stretch does not fit with, and its summary: none
    /// when the tiles ran out.
    pub stop: Option<(Spot, ScopeStats)>,
    /// The item at the end of the stretch that the walk went to: its
    /// first item when the walk went back, the item after its last one
    /// when it went on.
    pub cut: Spot,
}

/// What the peers of the innermost scope of a tile are, so far.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Chain {
    /// No peer.
    Vacant,
    /// Complete blocks, each a node of the scope.
    Plain,
    /// Rows of one table.
    Table,
    /// One peer that is a part of a node of more tiles.
    Sole,
    /// A container closed: the scope is an outer one, and holds no more.
    Closed,
}

/// Where the first item of `items` starts that is not on the one chain of
/// containers that a tile holds, from the start of the tile.
///
/// A tile opens containers, each in the one before; has peers in the
/// innermost one, which are complete blocks, or the rows of one table, or
/// one part of a list, a definition list or a fenced block; and closes
/// containers. So the containers of a tile are a path, and its nodes are in
/// the last of them.
pub(crate) fn chain_break(items: &[TileItem]) -> Option<usize> {
    let mut chain = Chain::Vacant;
    for item in items {
        let next = match item {
            TileItem::ItemStep { .. } => continue,
            TileItem::Close(_) => Some(Chain::Closed),
            TileItem::Open(_) => (chain == Chain::Vacant).then_some(Chain::Vacant),
            TileItem::Node(node) => match (chain, node) {
                (Chain::Vacant | Chain::Plain, TileNode::Block(_))
                | (Chain::Plain, TileNode::AnchorLine { .. }) => Some(Chain::Plain),
                (Chain::Vacant, TileNode::TableStart { .. })
                | (Chain::Vacant | Chain::Table, TileNode::TableRow { .. }) => Some(Chain::Table),
                (Chain::Vacant, _) => Some(Chain::Sole),
                _ => None,
            },
        };
        match next {
            Some(next) => chain = next,
            None => return item.start(),
        }
    }
    None
}

impl TileItem {
    /// Where the peer that this item starts does, from the start of the
    /// tile, when the item tells.
    #[must_use]
    pub(crate) fn start(&self) -> Option<usize> {
        match self {
            TileItem::Open(
                OpenHead::Callout { rel_start, .. }
                | OpenHead::ListItem { rel_start, .. }
                | OpenHead::Directive { rel_start, .. }
                | OpenHead::Footnote { rel_start, .. }
                | OpenHead::Definition { rel_start, .. }
                | OpenHead::PeerDefBody { rel_start, .. },
            )
            | TileItem::Node(TileNode::PeerDefBody { rel_start, .. }) => Some(*rel_start),
            TileItem::Node(
                TileNode::Block(node)
                | TileNode::Definition(node)
                | TileNode::ListItem { node, .. }
                | TileNode::TableRow { node },
            ) => Some(node.span.start),
            TileItem::Node(
                TileNode::TableStart { rel_span, .. } | TileNode::CodeFencedStart { rel_span, .. },
            ) => Some(rel_span.start),
            TileItem::Node(TileNode::AnchorLine { rel_line_span, .. }) => Some(rel_line_span.start),
            TileItem::Node(TileNode::CodeFencedPiece { .. })
            | TileItem::ItemStep { .. }
            | TileItem::Close(_) => None,
        }
    }
}

/// What a stretch of tiles side by side sums up to.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BlockStats {
    pub bytes: usize,
    pub tiles: usize,
    pub max_reach: usize,
    /// The depths of the stretch and the peers at its floor, with offsets
    /// from the start of the first tile.
    pub scope: ScopeStats,
}

/// The summary of each of `items`, the first of which is at depth `entry`.
///
/// What the lines of a list item do to its list is told by an item step,
/// which comes before the items of the scope it is of: it is summed up
/// where the items are at the depth of that scope, at the step or else
/// after the item that closes down to it.
#[must_use]
pub(crate) fn pieces(entry: usize, items: &[TileItem]) -> Vec<ScopeStats> {
    let mut out = Vec::with_capacity(items.len());
    let mut depth = entry;
    let mut waits: Vec<(usize, BodyRun)> = Vec::new();
    for item in items {
        let mut piece = ScopeStats::of_item(depth, item);
        match item {
            TileItem::ItemStep {
                item_depth,
                local_loose,
                has_block,
                has_blank,
            } => {
                let body = BodyRun {
                    loose: *local_loose,
                    block: *has_block,
                    blank: *has_blank,
                };
                if item_depth + 1 == depth {
                    piece = ScopeStats::of_body(depth, body);
                } else {
                    waits.push((item_depth + 1, body));
                }
            }
            TileItem::Open(_) => depth += 1,
            TileItem::Close(_) => {
                depth = depth.saturating_sub(1);
                if let Some(at) = waits.iter().position(|(scope, _)| *scope == depth) {
                    let (_, body) = waits.swap_remove(at);
                    piece = piece.combine(ScopeStats::of_body(depth, body), 0);
                }
            }
            TileItem::Node(_) => {}
        }
        out.push(piece);
    }
    out
}

impl BlockStats {
    /// The summary of one tile.
    #[must_use]
    pub fn from_tile(
        tile_bytes: usize,
        read_ahead_bytes: usize,
        entry_state: &CheckpointState,
        exit_state: &CheckpointState,
        kept_depth: usize,
        tail_blank_quotes: Option<u16>,
        items: &[TileItem],
    ) -> Self {
        let max_reach = if read_ahead_bytes > 0 {
            tile_bytes + read_ahead_bytes
        } else {
            0
        };
        let entry = entry_state.containers.len();
        let mut scope = ScopeStats::level(entry);
        for piece in pieces(entry, items) {
            scope = scope.combine(piece, 0);
        }
        debug_assert_eq!(
            usize::from(scope.exit_depth),
            exit_state.containers.len(),
            "the items of a tile leave open what the tile leaves open"
        );
        debug_assert_eq!(
            usize::from(scope.min_depth),
            kept_depth,
            "the items of a tile close what the tile closes"
        );
        Self {
            bytes: tile_bytes,
            tiles: 1,
            max_reach,
            scope: scope.closed(tail_blank_quotes),
        }
    }

    #[must_use]
    pub fn combine(self, right: Self) -> Self {
        if self.tiles == 0 {
            return right;
        }
        if right.tiles == 0 {
            return self;
        }
        let right_reach = if right.max_reach > 0 {
            self.bytes + right.max_reach
        } else {
            0
        };
        Self {
            bytes: self.bytes + right.bytes,
            tiles: self.tiles + right.tiles,
            max_reach: self.max_reach.max(right_reach),
            scope: self.scope.combine(right.scope, self.bytes),
        }
    }
}

impl TreeStats for BlockStats {
    fn combine(self, right: Self) -> Self {
        BlockStats::combine(self, right)
    }
}

impl TreeItem for BlockRecord {
    type Stats = BlockStats;

    fn stats(&self) -> BlockStats {
        self.cached_stats
    }
}

/// The tiles of a document, in order, with their summaries.
#[derive(Clone, Debug, Default)]
pub struct BlockTree {
    tree: SumTree<BlockRecord>,
}

impl BlockTree {
    #[must_use]
    pub fn from_records(records: &[Arc<BlockRecord>]) -> Self {
        Self {
            tree: SumTree::from_items(records),
        }
    }

    /// The summary of all tiles (`O(1)`).
    #[must_use]
    pub fn stats(&self) -> BlockStats {
        self.tree.stats()
    }

    #[must_use]
    pub fn tile_count(&self) -> usize {
        self.tree.count()
    }

    #[must_use]
    pub fn ast_block_count(&self) -> usize {
        self.stats().scope.blocks_at(0).unwrap_or(0)
    }

    #[must_use]
    pub fn total_bytes(&self) -> usize {
        self.stats().bytes
    }

    /// Look up tile `tile_idx` and its absolute start byte in `O(log B)`.
    #[must_use]
    pub fn tile_at(&self, tile_idx: usize) -> Option<(usize, &Arc<BlockRecord>)> {
        let place = self.tree.place(tile_idx)?;
        Some((place.before.bytes, place.item))
    }

    /// Find `(tile_idx, tile_start_byte, rec)` matching `aim`, by the order of the `OrderKey`s.
    #[must_use]
    pub fn tile_at_order_key(&self, aim: &OrderKey) -> Option<(usize, usize, &Arc<BlockRecord>)> {
        let place = self.tree.search(|rec| rec.order_key.cmp(aim))?;
        Some((place.index, place.before.bytes, place.item))
    }

    /// Find the tile at `byte_offset` in `O(log B)`, returning `(tile_idx, tile_start, rec)`.
    #[must_use]
    pub fn tile_at_byte(&self, byte_offset: usize) -> Option<(usize, usize, &Arc<BlockRecord>)> {
        let clamped = byte_offset.min(self.stats().bytes);
        let place = self.tree.seek(|stats| stats.bytes > clamped)?;
        Some((place.index, place.before.bytes, place.item))
    }

    /// Find the earliest tile in `0..limit_tile` whose `read_ahead_bytes > 0` reaches `>= mark_offset`,
    /// pruning entire subtrees whose `max_reach` falls short in `O(log B)`. Returns `(tile_idx, visited_steps)`.
    #[must_use]
    pub fn first_reach_tile(
        &self,
        limit_tile: usize,
        mark_offset: usize,
    ) -> (Option<usize>, usize) {
        let all = self.stats();
        let cap = limit_tile.min(all.tiles);
        if cap == 0 || all.max_reach == 0 || all.max_reach < mark_offset {
            return (None, 1);
        }
        let mut steps = 0usize;
        let mut byte_pos = 0usize;
        let mut found = None;
        self.tree.walk(0, &mut |visit| {
            steps += 1;
            match visit {
                Visit::Tree { stats, first } => {
                    if first >= cap {
                        return Walk::Stop;
                    }
                    if stats.max_reach == 0 || byte_pos + stats.max_reach < mark_offset {
                        byte_pos += stats.bytes;
                        return Walk::Pass;
                    }
                    Walk::Open
                }
                Visit::Item { item, index } => {
                    if index >= cap {
                        return Walk::Stop;
                    }
                    if item.read_ahead_bytes > 0
                        && byte_pos + item.tile_bytes + item.read_ahead_bytes >= mark_offset
                    {
                        found = Some(index);
                        return Walk::Stop;
                    }
                    byte_pos += item.tile_bytes;
                    Walk::Pass
                }
            }
        });
        (found, steps)
    }

    /// The item that starts top-level block `index`, with the start of its
    /// tile and the tile, in `O(log B)`.
    #[must_use]
    pub(crate) fn block_spot(&self, index: usize) -> Option<(Spot, usize, &Arc<BlockRecord>)> {
        let past = |scope: &ScopeStats| scope.blocks_at(0).is_some_and(|blocks| blocks > index);
        if !past(&self.stats().scope) {
            return None;
        }
        let place = self.tree.seek(|stats| past(&stats.scope))?;
        let mut scope = place.before.scope;
        for (item, piece) in place.item.pieces().iter().enumerate() {
            scope = scope.combine(*piece, place.before.bytes);
            if past(&scope) {
                let spot = Spot {
                    tile: place.index,
                    item,
                };
                return Some((spot, place.before.bytes, place.item));
            }
        }
        None
    }

    /// The bounds of top-level block `index`, in `O(log B)`.
    #[must_use]
    pub fn ast_block_bounds(&self, index: usize) -> Option<Bounds> {
        let (spot, base, rec) = self.block_spot(index)?;
        let start = base + rec.rel_items.get(spot.item)?.start()?;
        let run = self.run_ahead(spot, |scope| {
            scope.blocks_at(0).is_some_and(|blocks| blocks <= 1)
        });
        let end = run.stats.floor.end.map_or(start, |end| run.base + end);
        Some(Bounds::new(start, end.max(start)))
    }

    /// The longest stretch of items from the item at `from` on whose
    /// summary `fits`, where a stretch that fits does so without its last
    /// items too. A stretch of tiles that fits whole is passed whole:
    /// `O(log B)`.
    pub(crate) fn run_ahead(&self, from: Spot, fits: impl Fn(&ScopeStats) -> bool) -> Run {
        let mut stats = ScopeStats::default();
        let mut base = self.total_bytes();
        let mut span = 0usize;
        let mut first = from.tile;
        if let Some((start, rec)) = self.tile_at(from.tile) {
            base = start;
            if from.item > 0 {
                for (item, piece) in rec.pieces().iter().enumerate().skip(from.item) {
                    let next = stats.combine(*piece, 0);
                    if !fits(&next) {
                        let spot = Spot {
                            tile: from.tile,
                            item,
                        };
                        return Run {
                            stats,
                            base,
                            stop: Some((spot, *piece)),
                            cut: spot,
                        };
                    }
                    stats = next;
                }
                if stats.live {
                    stats = stats.closed(rec.tail_blank_quotes);
                    span = rec.tile_bytes;
                } else {
                    base += rec.tile_bytes;
                }
                first += 1;
            }
        }
        let mut stop = None;
        self.tree.walk(first, &mut |visit| match visit {
            Visit::Tree { stats: all, .. } => {
                let next = stats.combine(all.scope, span);
                if !fits(&next) {
                    return Walk::Open;
                }
                stats = next;
                span += all.bytes;
                Walk::Pass
            }
            Visit::Item { item: rec, index } => {
                let next = stats.combine(rec.cached_stats.scope, span);
                if fits(&next) {
                    stats = next;
                    span += rec.tile_bytes;
                    return Walk::Pass;
                }
                for (item, piece) in rec.pieces().iter().enumerate() {
                    let next = stats.combine(*piece, span);
                    if !fits(&next) {
                        stop = Some((Spot { tile: index, item }, *piece));
                        return Walk::Stop;
                    }
                    stats = next;
                }
                stats = stats.combine(rec.tail(), span);
                span += rec.tile_bytes;
                Walk::Pass
            }
        });
        let cut = stop.map_or(
            Spot {
                tile: self.tile_count(),
                item: 0,
            },
            |(spot, _)| spot,
        );
        Run {
            stats,
            base,
            stop,
            cut,
        }
    }

    /// The longest stretch of items before the item at `before` whose
    /// summary `fits`, where a stretch that fits does so without its first
    /// items too. A stretch of tiles that fits whole is passed whole:
    /// `O(log B)`.
    pub(crate) fn run_back(&self, before: Spot, fits: impl Fn(&ScopeStats) -> bool) -> Run {
        let mut stats = ScopeStats::default();
        let mut base = self.total_bytes();
        let mut limit = self.tile_count();
        if let Some((start, rec)) = self.tile_at(before.tile) {
            base = start;
            limit = before.tile;
            if before.item > 0 {
                let list = rec.pieces();
                let to = before.item.min(list.len());
                if to == list.len() {
                    stats = rec.tail();
                }
                for item in (0..to).rev() {
                    let next = list[item].combine(stats, 0);
                    if !fits(&next) {
                        let spot = Spot {
                            tile: before.tile,
                            item,
                        };
                        return Run {
                            stats,
                            base,
                            stop: Some((spot, list[item])),
                            cut: Spot {
                                tile: before.tile,
                                item: item + 1,
                            },
                        };
                    }
                    stats = next;
                }
            }
        }
        let mut stop = None;
        self.tree.walk_back(limit, &mut |visit| match visit {
            Visit::Tree { stats: all, .. } => {
                let next = all.scope.combine(stats, all.bytes);
                if !fits(&next) {
                    return Walk::Open;
                }
                stats = next;
                base -= all.bytes;
                Walk::Pass
            }
            Visit::Item { item: rec, index } => {
                let next = rec.cached_stats.scope.combine(stats, rec.tile_bytes);
                if fits(&next) {
                    stats = next;
                    base -= rec.tile_bytes;
                    return Walk::Pass;
                }
                let list = rec.pieces();
                let mut part = rec.tail();
                for item in (0..list.len()).rev() {
                    let next = list[item].combine(part, 0);
                    if !fits(&next.combine(stats, rec.tile_bytes)) {
                        stop = Some((Spot { tile: index, item }, list[item]));
                        break;
                    }
                    part = next;
                }
                stats = part.combine(stats, rec.tile_bytes);
                base -= rec.tile_bytes;
                if stop.is_some() {
                    Walk::Stop
                } else {
                    Walk::Pass
                }
            }
        });
        let cut = stop.map_or(Spot { tile: 0, item: 0 }, |(spot, _)| Spot {
            tile: spot.tile,
            item: spot.item + 1,
        });
        Run {
            stats,
            base,
            stop,
            cut,
        }
    }

    /// Replace a single tile at `tile_idx` in `O(log B)`, sharing all sibling subtrees.
    #[must_use]
    pub fn replace_tile(&self, tile_idx: usize, replacement: &Arc<BlockRecord>) -> Self {
        Self {
            tree: self
                .tree
                .splice(tile_idx, tile_idx + 1, core::slice::from_ref(replacement)),
        }
    }

    /// The tiles `start_tile..end_tile` as they are, whole subtrees shared
    /// (`O(log B)`).
    pub(crate) fn collect_tile_range(
        &self,
        start_tile: usize,
        end_tile: usize,
        out: &mut Vec<BlockPiece>,
    ) {
        let limit = end_tile.min(self.tile_count());
        if start_tile < limit {
            out.push(BlockPiece::Tiles(
                self.tree.prefix(limit).suffix(start_tile),
            ));
        }
    }

    /// The tree of `pieces` in order, in `O(log B)` per piece and `O(1)`
    /// per record of a piece that lists its records.
    pub(crate) fn assemble(pieces: Vec<BlockPiece>) -> Self {
        let mut tree = SumTree::default();
        for piece in pieces {
            tree = match piece {
                BlockPiece::Tiles(tiles) => tree.concat(&tiles),
                BlockPiece::Records(records) => tree.concat(&SumTree::from_items(&records)),
            };
        }
        Self { tree }
    }

    /// Iterate all `(tile_start_byte, &Arc<BlockRecord>)` pairs in document order.
    #[must_use]
    pub fn iter_tiles(&self) -> Vec<(usize, &Arc<BlockRecord>)> {
        let mut out = Vec::with_capacity(self.tile_count());
        let mut pos = 0usize;
        for rec in self.tree.items(0) {
            out.push((pos, rec));
            pos += rec.tile_bytes;
        }
        out
    }

    /// Explicitly materialize the full canonical [`Node`] AST (`O(n)` iterative walk, zero recursion).
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn materialize_ast(&self, doc_span_end: usize) -> (Node, usize) {
        let mut metadata: Option<Box<Node>> = None;
        let mut node_count = 1usize;
        let mut byte_pos = 0usize;
        let mut prev_tile_quotes: Option<u16> = None;

        let mut stack: Vec<ScopeFrame> = Vec::with_capacity(8);
        stack.push(ScopeFrame::new(
            FrameKind::Root,
            self.stats().scope.blocks_at(0).unwrap_or(0),
        ));

        for rec in self.tree.items(0) {
            if byte_pos == 0 {
                if let Some(meta) = &rec.rel_metadata {
                    let (shifted, count) = clone_shifted(meta, 0);
                    node_count += count;
                    metadata = Some(Box::new(shifted));
                }
            }

            for item in rec.rel_items.iter() {
                match item {
                    TileItem::Open(oh) => {
                        let parent = stack.last_mut().expect("non-vacant scope stack");
                        match oh {
                            OpenHead::Callout {
                                rel_start,
                                variant,
                                collapsed,
                                rel_title,
                                anchor,
                                attributes,
                            } => {
                                parent.flush_active(&mut node_count);
                                let title = rel_title.as_ref().map(|nodes| {
                                    clone_vec_shifted(nodes, byte_pos, &mut node_count)
                                });
                                stack.push(ScopeFrame::new(
                                    FrameKind::Callout {
                                        abs_start: byte_pos + *rel_start,
                                        variant: variant.clone(),
                                        collapsed: *collapsed,
                                        title,
                                        anchor: anchor.clone(),
                                        attributes: attributes.clone(),
                                    },
                                    4,
                                ));
                            }
                            OpenHead::ListItem {
                                rel_start,
                                marker,
                                flavor,
                                start_value,
                                delimiter,
                                status,
                                anchor,
                            } => {
                                parent.flush_non_list(&mut node_count);
                                stack.push(ScopeFrame::new(
                                    FrameKind::ListItem {
                                        abs_start: byte_pos + *rel_start,
                                        marker: *marker,
                                        flavor: *flavor,
                                        start_value: *start_value,
                                        delimiter: *delimiter,
                                        status: *status,
                                        anchor: anchor.clone(),
                                        seen_blank: false,
                                        item_loose: false,
                                    },
                                    4,
                                ));
                            }
                            OpenHead::Directive {
                                rel_start,
                                name,
                                rel_label,
                                anchor,
                                attributes,
                            } => {
                                parent.flush_active(&mut node_count);
                                let label = rel_label.as_ref().map(|lbl| {
                                    let (s, c) = clone_shifted(lbl, byte_pos);
                                    node_count += c;
                                    Box::new(s)
                                });
                                stack.push(ScopeFrame::new(
                                    FrameKind::Directive {
                                        abs_start: byte_pos + *rel_start,
                                        name: name.clone(),
                                        label,
                                        anchor: anchor.clone(),
                                        attributes: attributes.clone(),
                                    },
                                    4,
                                ));
                            }
                            OpenHead::Footnote { rel_start, label } => {
                                parent.flush_active(&mut node_count);
                                stack.push(ScopeFrame::new(
                                    FrameKind::Footnote {
                                        abs_start: byte_pos + *rel_start,
                                        label: label.clone(),
                                    },
                                    4,
                                ));
                            }
                            OpenHead::Definition {
                                rel_start,
                                rel_min_end,
                                rel_term,
                                compact,
                            } => {
                                parent.flush_non_def_list(&mut node_count);
                                let term = clone_vec_shifted(rel_term, byte_pos, &mut node_count);
                                stack.push(ScopeFrame::new(
                                    FrameKind::Definition {
                                        abs_start: byte_pos + *rel_start,
                                        abs_min_end: byte_pos + *rel_min_end,
                                        term,
                                        compact: *compact,
                                    },
                                    4,
                                ));
                            }
                            OpenHead::PeerDefBody { rel_min_end, .. } => {
                                parent.flush_non_def_list(&mut node_count);
                                stack.push(ScopeFrame::new(
                                    FrameKind::PeerDefBody {
                                        abs_min_end: byte_pos + *rel_min_end,
                                    },
                                    4,
                                ));
                            }
                        }
                    }
                    TileItem::ItemStep {
                        item_depth,
                        local_loose,
                        has_block,
                        has_blank,
                    } => {
                        let slot_idx = *item_depth + 1;
                        if slot_idx < stack.len() {
                            let aim_frame = &mut stack[slot_idx];
                            if let FrameKind::ListItem {
                                seen_blank,
                                item_loose,
                                ..
                            } = &mut aim_frame.kind
                            {
                                if *local_loose || (*seen_blank && *has_block) {
                                    *item_loose = true;
                                }
                                if *has_blank {
                                    *seen_blank = true;
                                }
                            }
                        }
                    }
                    TileItem::Close(ct) => {
                        if stack.len() > 1 {
                            let mut finished = stack.pop().expect("open scope frame");
                            finished.flush_active(&mut node_count);
                            let parent = stack.last_mut().expect("parent scope frame");
                            finalize_closed_frame(finished, *ct, byte_pos, parent, &mut node_count);
                        }
                    }
                    TileItem::Node(tn) => {
                        let top = stack.last_mut().expect("active scope frame");
                        match tn {
                            TileNode::Block(rel_n) => {
                                let (shifted, count) = clone_shifted(rel_n, byte_pos);
                                node_count += count;
                                top.push_block(shifted, &mut node_count);
                            }
                            TileNode::ListItem {
                                marker,
                                flavor,
                                start_value,
                                delimiter,
                                item_loose,
                                tail_blank,
                                rel_list_end,
                                node,
                            } => {
                                let (shifted, count) = clone_shifted(node, byte_pos);
                                node_count += count;
                                top.push_list_item(
                                    ListItemPush {
                                        marker: *marker,
                                        flavor: *flavor,
                                        start_value: *start_value,
                                        delimiter: *delimiter,
                                        item_loose: *item_loose,
                                        tail_blank: *tail_blank,
                                        abs_list_end: byte_pos + *rel_list_end,
                                        node: shifted,
                                    },
                                    &mut node_count,
                                );
                            }
                            TileNode::Definition(rel_def) => {
                                let (shifted, count) = clone_shifted(rel_def, byte_pos);
                                node_count += count;
                                top.push_definition(shifted, &mut node_count);
                            }
                            TileNode::PeerDefBody {
                                rel_end, content, ..
                            } => {
                                let shifted_body =
                                    clone_vec_shifted(content, byte_pos, &mut node_count);
                                top.push_peer_def_body(
                                    byte_pos + *rel_end,
                                    shifted_body,
                                    &mut node_count,
                                );
                            }
                            TileNode::TableStart {
                                rel_span,
                                columns,
                                head,
                                rows,
                            } => {
                                let shifted_head =
                                    clone_vec_shifted(head, byte_pos, &mut node_count);
                                let shifted_rows =
                                    clone_vec_shifted(rows, byte_pos, &mut node_count);
                                top.push_table_start(
                                    Bounds::new(byte_pos + rel_span.start, byte_pos + rel_span.end),
                                    columns.clone(),
                                    shifted_head,
                                    shifted_rows,
                                    &mut node_count,
                                );
                            }
                            TileNode::TableRow { node } => {
                                let (shifted, count) = clone_shifted(node, byte_pos);
                                node_count += count;
                                top.push_table_row(shifted, &mut node_count);
                            }
                            TileNode::CodeFencedStart {
                                rel_span,
                                info,
                                language,
                                is_formula,
                                finishes,
                                fence_closed,
                                anchor,
                                attributes,
                                literal,
                            } => {
                                top.push_code_start(
                                    CodeStartPush {
                                        abs_span: Bounds::new(
                                            byte_pos + rel_span.start,
                                            byte_pos + rel_span.end,
                                        ),
                                        info: info.clone(),
                                        language: language.clone(),
                                        is_formula: *is_formula,
                                        finishes: *finishes,
                                        fence_closed: *fence_closed,
                                        anchor: anchor.clone(),
                                        attributes: attributes.clone(),
                                        literal: literal.clone(),
                                    },
                                    &mut node_count,
                                );
                            }
                            TileNode::CodeFencedPiece {
                                rel_end,
                                finishes,
                                fence_closed,
                                literal,
                            } => {
                                top.push_code_piece(
                                    rel_end.map(|re| byte_pos + re),
                                    *finishes,
                                    *fence_closed,
                                    literal,
                                    &mut node_count,
                                );
                            }
                            TileNode::AnchorLine {
                                rel_id_span,
                                rel_line_span,
                                id,
                                quotes_before,
                                local_blank_before,
                            } => {
                                let blank_ok = local_blank_before.unwrap_or_else(|| {
                                    byte_pos > 0
                                        && prev_tile_quotes.is_some_and(|pq| pq <= *quotes_before)
                                });
                                top.push_anchor_line(
                                    Bounds::new(
                                        byte_pos + rel_id_span.start,
                                        byte_pos + rel_id_span.end,
                                    ),
                                    Bounds::new(
                                        byte_pos + rel_line_span.start,
                                        byte_pos + rel_line_span.end,
                                    ),
                                    id,
                                    blank_ok,
                                    &mut node_count,
                                );
                            }
                        }
                    }
                }
            }

            prev_tile_quotes = rec.tail_blank_quotes;
            byte_pos += rec.tile_bytes;
        }

        // Defensively close any residual open frames at `doc_span_end`.
        while stack.len() > 1 {
            let mut finished = stack.pop().expect("residual frame");
            finished.flush_active(&mut node_count);
            let fallback_ct = match &finished.kind {
                FrameKind::Callout { .. } => CloseTail::Callout {
                    rel_end: doc_span_end,
                },
                FrameKind::ListItem { .. } => CloseTail::ListItem {
                    rel_item_end: doc_span_end,
                    rel_list_end: doc_span_end,
                    tail_blank: false,
                },
                FrameKind::Directive { .. } => CloseTail::Directive {
                    rel_end: doc_span_end,
                    fence_closed: false,
                },
                FrameKind::Footnote { .. } => CloseTail::Footnote {
                    rel_end: doc_span_end,
                },
                FrameKind::Definition { .. } | FrameKind::PeerDefBody { .. } => {
                    CloseTail::DefBody {
                        rel_end: doc_span_end,
                    }
                }
                FrameKind::Root => unreachable!(),
            };
            let parent = stack.last_mut().expect("parent frame");
            finalize_closed_frame(finished, fallback_ct, 0, parent, &mut node_count);
        }

        let mut root_frame = stack.pop().expect("root frame");
        root_frame.flush_active(&mut node_count);

        let doc = Node::new(
            Kind::Document {
                metadata,
                content: root_frame.nodes,
            },
            Bounds::new(0, doc_span_end),
        );
        (doc, node_count)
    }
}

enum FrameKind {
    Root,
    Callout {
        abs_start: usize,
        variant: Option<String>,
        collapsed: Option<bool>,
        title: Option<Vec<Node>>,
        anchor: Option<String>,
        attributes: Attributes,
    },
    ListItem {
        abs_start: usize,
        marker: u8,
        flavor: Flavor,
        start_value: Option<u64>,
        delimiter: Option<Delimiter>,
        status: Option<Status>,
        anchor: Option<String>,
        seen_blank: bool,
        item_loose: bool,
    },
    Directive {
        abs_start: usize,
        name: String,
        label: Option<Box<Node>>,
        anchor: Option<String>,
        attributes: Attributes,
    },
    Footnote {
        abs_start: usize,
        label: Option<String>,
    },
    Definition {
        abs_start: usize,
        abs_min_end: usize,
        term: Vec<Node>,
        compact: bool,
    },
    PeerDefBody {
        abs_min_end: usize,
    },
}

struct ActiveList {
    marker: u8,
    flavor: Flavor,
    start_value: Option<u64>,
    delimiter: Option<Delimiter>,
    span_start: usize,
    span_end: usize,
    loose: bool,
    last_tail_blank: bool,
    items: Vec<Node>,
}

struct ActiveDefList {
    span_start: usize,
    span_end: usize,
    definitions: Vec<Node>,
}

struct ActiveTable {
    span_start: usize,
    span_end: usize,
    columns: Vec<Flow>,
    head: Vec<Node>,
    rows: Vec<Node>,
}

struct ActiveCode {
    span_start: usize,
    span_end: usize,
    info: Option<String>,
    language: Option<String>,
    is_formula: bool,
    closed: bool,
    anchor: Option<String>,
    attributes: Attributes,
    literal: String,
}

struct CodeStartPush {
    abs_span: Bounds,
    info: Option<String>,
    language: Option<String>,
    is_formula: bool,
    finishes: bool,
    fence_closed: bool,
    anchor: Option<String>,
    attributes: Attributes,
    literal: String,
}

struct ListItemPush {
    marker: u8,
    flavor: Flavor,
    start_value: Option<u64>,
    delimiter: Option<Delimiter>,
    item_loose: bool,
    tail_blank: bool,
    abs_list_end: usize,
    node: Node,
}

struct ScopeFrame {
    kind: FrameKind,
    nodes: Vec<Node>,
    active_list: Option<ActiveList>,
    active_def_list: Option<ActiveDefList>,
    active_table: Option<ActiveTable>,
    active_code: Option<ActiveCode>,
}

impl ScopeFrame {
    fn new(kind: FrameKind, cap: usize) -> Self {
        Self {
            kind,
            nodes: Vec::with_capacity(cap),
            active_list: None,
            active_def_list: None,
            active_table: None,
            active_code: None,
        }
    }

    fn flush_list(&mut self, node_count: &mut usize) {
        if let Some(al) = self.active_list.take() {
            *node_count += 1;
            self.nodes.push(Node::new(
                Kind::List {
                    flavor: al.flavor,
                    start: al.start_value,
                    delimiter: al.delimiter,
                    tight: !al.loose,
                    items: al.items,
                },
                Bounds::new(al.span_start, al.span_end.max(al.span_start)),
            ));
        }
    }

    fn flush_def_list(&mut self, node_count: &mut usize) {
        if let Some(adl) = self.active_def_list.take() {
            *node_count += 1;
            self.nodes.push(Node::new(
                Kind::DefinitionList {
                    definitions: adl.definitions,
                },
                Bounds::new(adl.span_start, adl.span_end.max(adl.span_start)),
            ));
        }
    }

    fn flush_table(&mut self, node_count: &mut usize) {
        if let Some(at) = self.active_table.take() {
            *node_count += 1;
            self.nodes.push(Node::new(
                Kind::Table {
                    columns: at.columns,
                    head: at.head,
                    content: at.rows,
                },
                Bounds::new(at.span_start, at.span_end.max(at.span_start)),
            ));
        }
    }

    fn flush_code(&mut self, node_count: &mut usize) {
        if let Some(ac) = self.active_code.take() {
            *node_count += 1;
            let span = Bounds::new(ac.span_start, ac.span_end.max(ac.span_start));
            if ac.is_formula {
                self.nodes.push(Node::new(
                    Kind::FormulaBlock {
                        literal: ac.literal.trim_matches(BLOCK_WHITESPACE).to_string(),
                    },
                    span,
                ));
            } else {
                let mut node = Node::new(
                    Kind::CodeBlock {
                        info: ac.info,
                        language: ac.language,
                        literal: ac.literal,
                        fenced: true,
                        closed: ac.closed,
                    },
                    span,
                );
                node.anchor = ac.anchor;
                node.attributes = ac.attributes;
                self.nodes.push(node);
            }
        }
    }

    fn flush_non_list(&mut self, node_count: &mut usize) {
        self.flush_def_list(node_count);
        self.flush_table(node_count);
        self.flush_code(node_count);
    }

    fn flush_non_def_list(&mut self, node_count: &mut usize) {
        self.flush_list(node_count);
        self.flush_table(node_count);
        self.flush_code(node_count);
    }

    fn flush_active(&mut self, node_count: &mut usize) {
        self.flush_list(node_count);
        self.flush_def_list(node_count);
        self.flush_table(node_count);
        self.flush_code(node_count);
    }

    fn push_block(&mut self, node: Node, node_count: &mut usize) {
        self.flush_active(node_count);
        self.nodes.push(node);
    }

    fn push_list_item(&mut self, item: ListItemPush, node_count: &mut usize) {
        self.flush_non_list(node_count);
        if let Some(ref mut al) = self.active_list {
            if al.marker == item.marker {
                al.loose |= al.last_tail_blank || item.item_loose;
                al.last_tail_blank = item.tail_blank;
                al.span_end = item.node.span.end.max(item.abs_list_end);
                al.items.push(item.node);
                return;
            }
        }
        self.flush_list(node_count);
        self.active_list = Some(ActiveList {
            marker: item.marker,
            flavor: item.flavor,
            start_value: item.start_value,
            delimiter: item.delimiter,
            span_start: item.node.span.start,
            span_end: item.node.span.end.max(item.abs_list_end),
            loose: item.item_loose,
            last_tail_blank: item.tail_blank,
            items: vec![item.node],
        });
    }

    fn push_definition(&mut self, def_node: Node, node_count: &mut usize) {
        self.flush_non_def_list(node_count);
        if let Some(ref mut adl) = self.active_def_list {
            adl.span_end = def_node.span.end;
            adl.definitions.push(def_node);
        } else {
            self.active_def_list = Some(ActiveDefList {
                span_start: def_node.span.start,
                span_end: def_node.span.end,
                definitions: vec![def_node],
            });
        }
    }

    fn push_peer_def_body(
        &mut self,
        abs_end: usize,
        body_nodes: Vec<Node>,
        node_count: &mut usize,
    ) {
        self.flush_non_def_list(node_count);
        let body_last_end = body_nodes.last().map_or(abs_end, Node::end).max(abs_end);
        if let Some(ref mut adl) = self.active_def_list {
            if let Some(last_def) = adl.definitions.last_mut() {
                if let Kind::Definition { bodies, .. } = &mut last_def.kind {
                    bodies.push(body_nodes);
                }
                last_def.span.end = last_def.span.end.max(body_last_end);
                adl.span_end = adl.span_end.max(last_def.span.end);
            }
        }
    }

    fn push_table_start(
        &mut self,
        abs_span: Bounds,
        columns: Vec<Flow>,
        head: Vec<Node>,
        rows: Vec<Node>,
        node_count: &mut usize,
    ) {
        self.flush_active(node_count);
        let span_end = rows
            .last()
            .map_or(abs_span.end, Node::end)
            .max(abs_span.end);
        self.active_table = Some(ActiveTable {
            span_start: abs_span.start,
            span_end,
            columns,
            head,
            rows,
        });
    }

    fn push_table_row(&mut self, row: Node, node_count: &mut usize) {
        if let Some(ref mut at) = self.active_table {
            at.span_end = at.span_end.max(row.span.end);
            at.rows.push(row);
            return;
        }
        self.flush_active(node_count);
        let col_len = match &row.kind {
            Kind::TableRow { cells } => cells.len(),
            _ => 0,
        };
        self.active_table = Some(ActiveTable {
            span_start: row.span.start,
            span_end: row.span.end,
            columns: vec![Flow::None; col_len],
            head: Vec::new(),
            rows: vec![row],
        });
    }

    fn push_code_start(&mut self, item: CodeStartPush, node_count: &mut usize) {
        self.flush_active(node_count);
        self.active_code = Some(ActiveCode {
            span_start: item.abs_span.start,
            span_end: item.abs_span.end,
            info: item.info,
            language: item.language,
            is_formula: item.is_formula,
            closed: item.fence_closed,
            anchor: item.anchor,
            attributes: item.attributes,
            literal: item.literal,
        });
        if item.finishes {
            self.flush_code(node_count);
        }
    }

    fn push_code_piece(
        &mut self,
        abs_end: Option<usize>,
        finishes: bool,
        fence_closed: bool,
        literal: &str,
        node_count: &mut usize,
    ) {
        if let Some(ref mut ac) = self.active_code {
            if let Some(ae) = abs_end {
                ac.span_end = ae.max(ac.span_start);
            }
            ac.literal.push_str(literal);
            if fence_closed {
                ac.closed = true;
            }
            if finishes {
                self.flush_code(node_count);
            }
        }
    }

    fn push_anchor_line(
        &mut self,
        abs_id_span: Bounds,
        abs_line_span: Bounds,
        id: &str,
        blank_ok: bool,
        node_count: &mut usize,
    ) {
        self.flush_active(node_count);
        if let Some(owner) = self.nodes.last_mut() {
            let trailed = matches!(
                owner.kind,
                Kind::List { .. } | Kind::Callout { .. } | Kind::Table { .. }
            );
            if trailed && owner.anchor.is_none() && blank_ok {
                owner.anchor = Some(id.to_string());
                owner.span.end = abs_id_span.end.max(owner.span.start);
                return;
            }
        }
        let mut raw_text = String::with_capacity(id.len() + 2);
        raw_text.push('#');
        raw_text.push_str(id);
        raw_text.push('#');
        *node_count += 2;
        self.nodes.push(Node::new(
            Kind::Paragraph {
                content: vec![Node::new(Kind::Text { literal: raw_text }, abs_id_span)],
            },
            abs_line_span,
        ));
    }
}

fn finalize_closed_frame(
    finished: ScopeFrame,
    ct: CloseTail,
    tile_byte: usize,
    parent: &mut ScopeFrame,
    node_count: &mut usize,
) {
    match (finished.kind, ct) {
        (
            FrameKind::Callout {
                abs_start,
                variant,
                collapsed,
                title,
                anchor,
                attributes,
            },
            CloseTail::Callout { rel_end },
        ) => {
            *node_count += 1;
            let end = (tile_byte + rel_end).max(abs_start);
            let mut node = Node::new(
                Kind::Callout {
                    variant,
                    collapsed,
                    title,
                    content: finished.nodes,
                },
                Bounds::new(abs_start, end),
            );
            node.anchor = anchor;
            node.attributes = attributes;
            parent.push_block(node, node_count);
        }
        (
            FrameKind::ListItem {
                abs_start,
                marker,
                flavor,
                start_value,
                delimiter,
                status,
                anchor,
                item_loose,
                ..
            },
            CloseTail::ListItem {
                rel_item_end,
                rel_list_end,
                tail_blank,
            },
        ) => {
            *node_count += 1;
            let end = (tile_byte + rel_item_end).max(abs_start);
            let mut node = Node::new(
                Kind::ListItem {
                    status,
                    content: finished.nodes,
                },
                Bounds::new(abs_start, end),
            );
            node.anchor = anchor;
            parent.push_list_item(
                ListItemPush {
                    marker,
                    flavor,
                    start_value,
                    delimiter,
                    item_loose,
                    tail_blank,
                    abs_list_end: (tile_byte + rel_list_end).max(end),
                    node,
                },
                node_count,
            );
        }
        (
            FrameKind::Directive {
                abs_start,
                name,
                label,
                anchor,
                attributes,
            },
            CloseTail::Directive { rel_end, .. },
        ) => {
            *node_count += 1;
            let end = (tile_byte + rel_end).max(abs_start);
            let mut node = Node::new(
                Kind::DirectiveBlock {
                    name,
                    label,
                    content: finished.nodes,
                },
                Bounds::new(abs_start, end),
            );
            node.anchor = anchor;
            node.attributes = attributes;
            parent.push_block(node, node_count);
        }
        (FrameKind::Footnote { abs_start, label }, CloseTail::Footnote { rel_end }) => {
            *node_count += 1;
            let end = (tile_byte + rel_end).max(abs_start);
            let node = Node::new(
                Kind::Footnote {
                    label,
                    content: finished.nodes,
                },
                Bounds::new(abs_start, end),
            );
            parent.push_block(node, node_count);
        }
        (
            FrameKind::Definition {
                abs_start,
                abs_min_end,
                term,
                compact,
            },
            CloseTail::DefBody { rel_end },
        ) => {
            *node_count += 1;
            let last_end = (tile_byte + rel_end).max(abs_min_end).max(abs_start);
            let def_node = Node::new(
                Kind::Definition {
                    term,
                    bodies: vec![finished.nodes],
                    compact,
                },
                Bounds::new(abs_start, last_end),
            );
            parent.push_definition(def_node, node_count);
        }
        (FrameKind::PeerDefBody { abs_min_end }, CloseTail::DefBody { rel_end }) => {
            let end = (tile_byte + rel_end).max(abs_min_end);
            parent.push_peer_def_body(end, finished.nodes, node_count);
        }
        _ => {}
    }
}

fn clone_vec_shifted(nodes: &[Node], offset: usize, node_count: &mut usize) -> Vec<Node> {
    let mut out = Vec::with_capacity(nodes.len());
    for n in nodes {
        let (s, c) = clone_shifted(n, offset);
        *node_count += c;
        out.push(s);
    }
    out
}

/// A run of tiles to build a tree of: tiles of a tree as they are, or
/// records.
#[derive(Clone, Debug)]
pub(crate) enum BlockPiece {
    Tiles(SumTree<BlockRecord>),
    Records(Vec<Arc<BlockRecord>>),
}

/// Clone `root` while adding `offset` to every `Node.span` using an explicit post-order
/// heap stack so recursive `<Node as Clone>::clone` is never instantiated in LLVM IR.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn clone_shifted(root: &Node, offset: usize) -> (Node, usize) {
    enum Task<'a> {
        Enter(&'a Node),
        Assemble(&'a Node, usize),
    }

    let mut tasks = vec![Task::Enter(root)];
    let mut built: Vec<Node> = Vec::new();
    let mut count = 0usize;

    while let Some(task) = tasks.pop() {
        match task {
            Task::Enter(node) => {
                let children = node.owned();
                tasks.push(Task::Assemble(node, children.len()));
                for child in children.into_iter().rev() {
                    tasks.push(Task::Enter(child));
                }
            }
            Task::Assemble(node, owned_len) => {
                count += 1;
                let span = Bounds::new(node.span.start + offset, node.span.end + offset);
                let split_at = built.len() - owned_len;
                let mut iter = built.split_off(split_at).into_iter();
                let take_n = |it: &mut std::vec::IntoIter<Node>, n: usize| -> Vec<Node> {
                    it.by_ref().take(n).collect()
                };

                let kind = match &node.kind {
                    Kind::Document { metadata, content } => {
                        let m = metadata
                            .as_ref()
                            .map(|_| Box::new(iter.next().expect("metadata child")));
                        let c = take_n(&mut iter, content.len());
                        Kind::Document {
                            metadata: m,
                            content: c,
                        }
                    }
                    Kind::Callout {
                        variant,
                        collapsed,
                        title,
                        content,
                    } => {
                        let t = title.as_ref().map(|items| take_n(&mut iter, items.len()));
                        let c = take_n(&mut iter, content.len());
                        Kind::Callout {
                            variant: variant.clone(),
                            collapsed: *collapsed,
                            title: t,
                            content: c,
                        }
                    }
                    Kind::Paragraph { content } => Kind::Paragraph {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Heading { level, content } => Kind::Heading {
                        level: *level,
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::ThematicBreak => Kind::ThematicBreak,
                    Kind::List {
                        flavor,
                        start,
                        delimiter,
                        tight,
                        items,
                    } => Kind::List {
                        flavor: *flavor,
                        start: *start,
                        delimiter: *delimiter,
                        tight: *tight,
                        items: take_n(&mut iter, items.len()),
                    },
                    Kind::ListItem { status, content } => Kind::ListItem {
                        status: *status,
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::CodeBlock {
                        info,
                        language,
                        literal,
                        fenced,
                        closed,
                    } => Kind::CodeBlock {
                        info: info.clone(),
                        language: language.clone(),
                        literal: literal.clone(),
                        fenced: *fenced,
                        closed: *closed,
                    },
                    Kind::HtmlBlock { literal } => Kind::HtmlBlock {
                        literal: literal.clone(),
                    },
                    Kind::FormulaBlock { literal } => Kind::FormulaBlock {
                        literal: literal.clone(),
                    },
                    Kind::Table {
                        columns,
                        head,
                        content,
                    } => {
                        let h = take_n(&mut iter, head.len());
                        let c = take_n(&mut iter, content.len());
                        Kind::Table {
                            columns: columns.clone(),
                            head: h,
                            content: c,
                        }
                    }
                    Kind::DirectiveBlock {
                        name,
                        label,
                        content,
                    } => {
                        let l = label
                            .as_ref()
                            .map(|_| Box::new(iter.next().expect("label child")));
                        let c = take_n(&mut iter, content.len());
                        Kind::DirectiveBlock {
                            name: name.clone(),
                            label: l,
                            content: c,
                        }
                    }
                    Kind::Text { literal } => Kind::Text {
                        literal: literal.clone(),
                    },
                    Kind::SoftBreak => Kind::SoftBreak,
                    Kind::LineBreak => Kind::LineBreak,
                    Kind::Code { literal } => Kind::Code {
                        literal: literal.clone(),
                    },
                    Kind::Html { literal } => Kind::Html {
                        literal: literal.clone(),
                    },
                    Kind::Formula { mode, literal } => Kind::Formula {
                        mode: *mode,
                        literal: literal.clone(),
                    },
                    Kind::Emphasis { content } => Kind::Emphasis {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Strong { content } => Kind::Strong {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Strikethrough { content } => Kind::Strikethrough {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Link {
                        dest,
                        title,
                        content,
                    } => Kind::Link {
                        dest: dest.clone(),
                        title: title.clone(),
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Embed {
                        dest,
                        title,
                        dimensions,
                        content,
                    } => Kind::Embed {
                        dest: dest.clone(),
                        title: title.clone(),
                        dimensions: *dimensions,
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Directive { name, label } => Kind::Directive {
                        name: name.clone(),
                        label: label
                            .as_ref()
                            .map(|_| Box::new(iter.next().expect("label child"))),
                    },
                    Kind::Cite { citations } => Kind::Cite {
                        citations: take_n(&mut iter, citations.len()),
                    },
                    Kind::TableRow { cells } => Kind::TableRow {
                        cells: take_n(&mut iter, cells.len()),
                    },
                    Kind::TableCell { content } => Kind::TableCell {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::DirectiveLabel { content } => Kind::DirectiveLabel {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Comment { literal } => Kind::Comment {
                        literal: literal.clone(),
                    },
                    Kind::CrossLink { dest, label } => Kind::CrossLink {
                        dest: dest.clone(),
                        label: label.clone(),
                    },
                    Kind::Mark { content } => Kind::Mark {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::CrossEmbed {
                        dest,
                        label,
                        dimensions,
                    } => Kind::CrossEmbed {
                        dest: dest.clone(),
                        label: label.clone(),
                        dimensions: *dimensions,
                    },
                    Kind::Insertion { content } => Kind::Insertion {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Span { content } => Kind::Span {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Superscript { content } => Kind::Superscript {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Subscript { content } => Kind::Subscript {
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::DefinitionList { definitions } => Kind::DefinitionList {
                        definitions: take_n(&mut iter, definitions.len()),
                    },
                    Kind::Definition {
                        term,
                        bodies,
                        compact,
                    } => {
                        let t = take_n(&mut iter, term.len());
                        let mut b_out = Vec::with_capacity(bodies.len());
                        for body in bodies {
                            b_out.push(take_n(&mut iter, body.len()));
                        }
                        Kind::Definition {
                            term: t,
                            bodies: b_out,
                            compact: *compact,
                        }
                    }
                    Kind::Citation {
                        referent,
                        prefix,
                        suffix,
                    } => {
                        let r = match referent {
                            Referent::Bib { key, mode } => Referent::Bib {
                                key: key.clone(),
                                mode: *mode,
                            },
                            Referent::Footnote(Note::Label(lbl)) => {
                                Referent::Footnote(Note::Label(lbl.clone()))
                            }
                            Referent::Footnote(Note::Inline(_)) => Referent::Footnote(
                                Note::Inline(Box::new(iter.next().expect("inline note child"))),
                            ),
                        };
                        let p = take_n(&mut iter, prefix.len());
                        let s = take_n(&mut iter, suffix.len());
                        Kind::Citation {
                            referent: r,
                            prefix: p,
                            suffix: s,
                        }
                    }
                    Kind::Footnote { label, content } => Kind::Footnote {
                        label: label.clone(),
                        content: take_n(&mut iter, content.len()),
                    },
                    Kind::Metadata { fields } => Kind::Metadata {
                        fields: fields.clone(),
                    },
                    Kind::Reference { label, dest, title } => Kind::Reference {
                        label: label.clone(),
                        dest: dest.clone(),
                        title: title.clone(),
                    },
                    Kind::Topic { name } => Kind::Topic { name: name.clone() },
                };

                built.push(Node {
                    span,
                    anchor: node.anchor.clone(),
                    attributes: node.attributes.clone(),
                    kind,
                });
            }
        }
    }

    (built.pop().expect("expected root node"), count)
}
