//! Persistent 3-level B-tree sum-tree (`BlockTree`) of tile-relative syntax fragments.
//!
//! Separates immutable syntax content (`Arc<BlockRecord>`, `Arc<InlineData>`,
//! `Arc<Vec<TileItem>>` with tile-relative `Bounds`) from absolute document byte offsets,
//! supporting both top-level and container-interior incremental splicing in `O(log B)`
//! with zero recursive functions or recursive `Clone`/`Drop` instantiations.

use crate::ast::{Attributes, Bounds, Delimiter, Flavor, Flow, Kind, Node, Note, Referent, Status};
use crate::event::Event;
use crate::session::index::{DefKey, DefRecord, OrderKey};
use crate::session::{HostId, OwnerId, ProfileId};
use crate::tokenizer::{Container, FlowState};
use std::sync::Arc;

const BLOCK_FANOUT: usize = 64;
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
        prior_items: Vec<Vec<Node>>,
    },
    PeerDefBody {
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

/// First depth-0 syntax action of a subtree (when `entry_depth == 0` or after closing to depth 0).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TopLeft {
    #[default]
    Vacant,
    Plain,
    List {
        marker: u8,
    },
    DefList,
    TableRow,
    CodePiece,
    AnchorLine {
        quotes: u16,
        has_local_blank: bool,
    },
}

/// Right-border depth-0 state after evaluating a subtree.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TopRight {
    #[default]
    Vacant,
    Plain,
    Anchorable,
    List {
        marker: u8,
        unanchored: bool,
    },
    DefList,
    Table,
    OpenCode,
    OpenCallout {
        unanchored: bool,
    },
    OpenListItem {
        marker: u8,
    },
    OpenDef,
    OpenPlain,
}

/// Pure `List` transducer at the subtree's `min_depth` (`O(log B)` across nested sublists and open items).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
pub struct ListRun {
    /// `Some((min_depth, marker))` iff every `min_depth` event in this subtree belongs to a single `List` of `marker`.
    pub uniform: Option<(u16, u8)>,
    pub left_open_block: bool,
    pub left_open_loose: bool,
    pub internal_loose: bool,
    pub right_tail_blank: bool,
    pub right_open_blank: bool,
    pub right_open_loose: bool,
    pub has_closed_end: bool,
    pub last_rel_end: usize,
}

/// Associative `ItemStep` summary at `item_depth = min_depth - 1` when `min_depth >= 1`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
pub struct ItemBodyRun {
    pub local_loose: bool,
    pub has_block: bool,
    pub has_blank: bool,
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

    /// Whether a table is open where this tile starts.
    #[must_use]
    pub(crate) fn enters_table(&self) -> bool {
        matches!(self.entry_state.flow, FlowState::Table { .. })
    }

    /// Whether a table is open where this tile ends.
    #[must_use]
    pub(crate) fn leaves_table(&self) -> bool {
        matches!(self.exit_state.flow, FlowState::Table { .. })
    }

    /// Whether a fenced block is open where this tile starts.
    #[must_use]
    pub(crate) fn enters_code(&self) -> bool {
        matches!(self.entry_state.flow, FlowState::Fence(_))
    }

    /// Whether a fenced block is open where this tile ends.
    #[must_use]
    pub(crate) fn leaves_code(&self) -> bool {
        matches!(self.exit_state.flow, FlowState::Fence(_))
    }
}

/// Associative summary over a contiguous sequence of [`BlockRecord`]s.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
pub struct BlockStats {
    pub bytes: usize,
    pub tiles: usize,
    pub max_reach: usize,
    pub entry_depth: u16,
    pub exit_depth: u16,
    pub min_depth: u16,
    /// True if this subtree reaches `depth == 0` (`min_depth == 0`).
    pub touches_top: bool,
    /// Top-level AST blocks formed standalone within this subtree (assuming `TopRight::Vacant` on the left).
    pub top_blocks: usize,
    /// First depth-0 item kind in this subtree (after any initial depth-0 `Close`).
    pub first_top: TopLeft,
    /// True if this subtree's depth-0 activity starts by closing an open container from the left.
    pub closes_open_top: bool,
    /// Right-border depth-0 state when entered from `TopRight::Vacant` (or after resetting left state).
    pub last_top: TopRight,
    /// True if this subtree's depth-0 activity is SOLELY a single `AnchorLine` at its start.
    pub lone_anchor_line: bool,
    /// True if this subtree's depth-0 activity is SOLELY closing an open container from the left (plus optional `AnchorLine` on it).
    pub closes_top_alone: bool,
    /// True if an `AnchorLine` attached to the closed left container when `closes_top_alone` is true.
    pub closed_top_anchored: bool,
    /// `tail_blank_quotes` of the last tile in this subtree.
    pub last_tail_quotes: Option<u16>,
    /// Generalized `List` transducer at `min_depth`.
    pub list_run: ListRun,
    /// Uniform `DefinitionList` run at depth 0 (`true` when every tile is depth-0 `Definition` / `PeerDefBody`).
    pub uniform_top_def_list: bool,
    /// True when every tile in this subtree is a uniform open-table `TableRow` continuation at `min_depth`.
    pub all_table_rows: bool,
    /// True when every tile in this subtree is an interior `CodeFencedPiece` continuation (`!finishes`) at `min_depth`.
    pub all_open_code: bool,
    /// Associative `ListItem` interior summary at `item_depth = min_depth - 1` (for `min_depth >= 1`).
    pub item_body: ItemBodyRun,
    /// The peers of the scope at `min_depth`, as a definition list sorts them.
    pub peers: PeerRun,
}

/// How many of the peers of one scope are definitions, how many are further
/// bodies of a definition, and how many are neither.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PeerRun {
    pub terms: u32,
    pub extras: u32,
    pub others: u32,
}

impl PeerRun {
    /// The peers of the scope at `kept_depth` in a tile entered at `d_in`.
    fn of_tile(d_in: usize, kept_depth: usize, items: &[TileItem]) -> Self {
        let mut run = Self::default();
        let mut level = d_in;
        for item in items {
            let slot = match item {
                TileItem::ItemStep { .. } => continue,
                TileItem::Close(_) => {
                    level = level.saturating_sub(1);
                    continue;
                }
                TileItem::Open(head) => {
                    level += 1;
                    if level != kept_depth + 1 {
                        continue;
                    }
                    match head {
                        OpenHead::Definition { .. } => &mut run.terms,
                        OpenHead::PeerDefBody { .. } => &mut run.extras,
                        _ => &mut run.others,
                    }
                }
                TileItem::Node(_) if level != kept_depth => continue,
                TileItem::Node(TileNode::Definition(_)) => &mut run.terms,
                TileItem::Node(TileNode::PeerDefBody { .. }) => &mut run.extras,
                TileItem::Node(_) => &mut run.others,
            };
            *slot = slot.saturating_add(1);
        }
        run
    }

    /// The peers of the scope at the lesser of two depths, over two
    /// stretches of tiles side by side.
    fn combine(self, depth: u16, right: Self, right_depth: u16) -> Self {
        match depth.cmp(&right_depth) {
            std::cmp::Ordering::Less => self,
            std::cmp::Ordering::Greater => right,
            std::cmp::Ordering::Equal => Self {
                terms: self.terms.saturating_add(right.terms),
                extras: self.extras.saturating_add(right.extras),
                others: self.others.saturating_add(right.others),
            },
        }
    }

    /// Whether a peer is here that ends a definition's own bodies.
    pub(crate) fn ends_definition(&self) -> bool {
        self.terms > 0 || self.others > 0
    }

    /// Whether a peer is here that ends a definition list.
    pub(crate) fn ends_definitions(&self) -> bool {
        self.others > 0
    }
}

fn clamp_depth(d: usize) -> u16 {
    u16::try_from(d).unwrap_or(u16::MAX)
}

fn close_open_top(left: TopRight) -> TopRight {
    match left {
        TopRight::OpenCallout { unanchored } => {
            if unanchored {
                TopRight::Anchorable
            } else {
                TopRight::Plain
            }
        }
        TopRight::OpenListItem { marker } => TopRight::List {
            marker,
            unanchored: true,
        },
        TopRight::OpenDef => TopRight::DefList,
        _ => TopRight::Plain,
    }
}

fn fuses_at_border(left: TopRight, left_quotes: Option<u16>, right: TopLeft) -> bool {
    match (left, right) {
        (TopRight::List { marker: m1, .. }, TopLeft::List { marker: m2 }) => m1 == m2,
        (TopRight::DefList, TopLeft::DefList)
        | (TopRight::Table, TopLeft::TableRow)
        | (TopRight::OpenCode, TopLeft::CodePiece) => true,
        (
            TopRight::Anchorable
            | TopRight::Table
            | TopRight::List {
                unanchored: true, ..
            },
            TopLeft::AnchorLine {
                quotes,
                has_local_blank,
            },
        ) => has_local_blank || left_quotes.is_some_and(|pq| pq <= quotes),
        _ => false,
    }
}

impl BlockStats {
    /// Compute the exact [`BlockStats`] for a single [`BlockRecord`] payload.
    #[must_use]
    #[allow(clippy::too_many_lines)]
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
        let d_in = entry_state.containers.len();
        let d_out = exit_state.containers.len();
        let entry_depth = clamp_depth(d_in);
        let exit_depth = clamp_depth(d_out);
        let min_depth = clamp_depth(kept_depth);

        let list_run = compute_tile_list_run(entry_state, d_in, kept_depth, items);
        let item_body = compute_tile_item_body(entry_state, kept_depth, items);
        let (all_table_rows, all_open_code) =
            compute_tile_flow_runs(entry_state, exit_state, d_in, d_out, kept_depth, items);
        let peers = PeerRun::of_tile(d_in, kept_depth, items);

        if kept_depth > 0 {
            return Self {
                bytes: tile_bytes,
                tiles: 1,
                max_reach,
                entry_depth,
                exit_depth,
                min_depth,
                touches_top: false,
                top_blocks: 0,
                first_top: TopLeft::Vacant,
                closes_open_top: false,
                last_top: TopRight::Vacant,
                lone_anchor_line: false,
                closes_top_alone: false,
                closed_top_anchored: false,
                last_tail_quotes: tail_blank_quotes,
                list_run,
                uniform_top_def_list: false,
                all_table_rows,
                all_open_code,
                item_body,
                peers,
            };
        }

        // Evaluate depth-0 transitions across `items`.
        let mut cur_d = d_in;
        let closes_open_top = d_in > 0;
        let mut top_blocks = 0usize;
        let mut first_top = TopLeft::Vacant;
        let mut saw_first = false;
        let mut state = TopRight::Vacant;
        let mut after_close_count = 0usize;
        let mut first_after_close_was_anchor = false;
        let mut closed_top_anchored = false;
        let mut all_def_list = !closes_open_top && d_out == 0;
        let mut saw_any_def = false;

        for item in items {
            match item {
                TileItem::Open(head) => {
                    if cur_d == 0 {
                        after_close_count += 1;
                        let (t_left, next_st, is_def) = match head {
                            OpenHead::Callout { anchor, .. } => (
                                TopLeft::Plain,
                                TopRight::OpenCallout {
                                    unanchored: anchor.is_none(),
                                },
                                false,
                            ),
                            OpenHead::ListItem { marker, .. } => (
                                TopLeft::List { marker: *marker },
                                TopRight::OpenListItem { marker: *marker },
                                false,
                            ),
                            OpenHead::Definition { .. } | OpenHead::PeerDefBody { .. } => {
                                (TopLeft::DefList, TopRight::OpenDef, true)
                            }
                            OpenHead::Directive { .. } | OpenHead::Footnote { .. } => {
                                (TopLeft::Plain, TopRight::OpenPlain, false)
                            }
                        };
                        all_def_list &= is_def;
                        if !saw_first {
                            first_top = t_left;
                            saw_first = true;
                        }
                        if !fuses_at_border(state, None, t_left) {
                            top_blocks += 1;
                        }
                        state = next_st;
                    }
                    cur_d += 1;
                }
                TileItem::Close(tail) => {
                    cur_d = cur_d.saturating_sub(1);
                    if cur_d == 0 && closes_open_top && after_close_count == 0 {
                        state = match tail {
                            CloseTail::Callout { .. } => TopRight::Anchorable,
                            CloseTail::ListItem { .. } => {
                                let m = entry_state.containers.first().map_or(b'-', |f| f.marker);
                                TopRight::List {
                                    marker: m,
                                    unanchored: true,
                                }
                            }
                            CloseTail::DefBody { .. } => TopRight::DefList,
                            CloseTail::Directive { .. } | CloseTail::Footnote { .. } => {
                                TopRight::Plain
                            }
                        };
                    }
                }
                TileItem::Node(tn) if cur_d == 0 => {
                    after_close_count += 1;
                    match tn {
                        TileNode::Block(n) => {
                            all_def_list = false;
                            if !saw_first {
                                first_top = TopLeft::Plain;
                                saw_first = true;
                            }
                            top_blocks += 1;
                            let is_anc =
                                matches!(n.kind, Kind::Callout { .. } | Kind::Table { .. })
                                    && n.anchor.is_none();
                            state = if is_anc {
                                TopRight::Anchorable
                            } else {
                                TopRight::Plain
                            };
                        }
                        TileNode::ListItem { marker, .. } => {
                            all_def_list = false;
                            let tl = TopLeft::List { marker: *marker };
                            if !saw_first {
                                first_top = tl;
                                saw_first = true;
                            }
                            if !fuses_at_border(state, None, tl) {
                                top_blocks += 1;
                            }
                            state = TopRight::List {
                                marker: *marker,
                                unanchored: true,
                            };
                        }
                        TileNode::Definition(_) | TileNode::PeerDefBody { .. } => {
                            saw_any_def = true;
                            if !saw_first {
                                first_top = TopLeft::DefList;
                                saw_first = true;
                            }
                            if !fuses_at_border(state, None, TopLeft::DefList) {
                                top_blocks += 1;
                            }
                            state = TopRight::DefList;
                        }
                        TileNode::TableStart { .. } => {
                            all_def_list = false;
                            if !saw_first {
                                first_top = TopLeft::Plain;
                                saw_first = true;
                            }
                            top_blocks += 1;
                            state = TopRight::Table;
                        }
                        TileNode::TableRow { .. } => {
                            all_def_list = false;
                            if !saw_first {
                                first_top = TopLeft::TableRow;
                                saw_first = true;
                            }
                            if !fuses_at_border(state, None, TopLeft::TableRow) {
                                top_blocks += 1;
                            }
                            state = TopRight::Table;
                        }
                        TileNode::CodeFencedStart { finishes, .. } => {
                            all_def_list = false;
                            if !saw_first {
                                first_top = TopLeft::Plain;
                                saw_first = true;
                            }
                            top_blocks += 1;
                            state = if *finishes {
                                TopRight::Plain
                            } else {
                                TopRight::OpenCode
                            };
                        }
                        TileNode::CodeFencedPiece { finishes, .. } => {
                            all_def_list = false;
                            if !saw_first {
                                first_top = TopLeft::CodePiece;
                                saw_first = true;
                            }
                            if !fuses_at_border(state, None, TopLeft::CodePiece) {
                                top_blocks += 1;
                            }
                            state = if *finishes {
                                TopRight::Plain
                            } else {
                                TopRight::OpenCode
                            };
                        }
                        TileNode::AnchorLine {
                            quotes_before,
                            local_blank_before,
                            ..
                        } => {
                            all_def_list = false;
                            if saw_first {
                                let local_ok = local_blank_before.unwrap_or(false);
                                let can_attach = local_ok
                                    && matches!(
                                        state,
                                        TopRight::Anchorable
                                            | TopRight::Table
                                            | TopRight::List {
                                                unanchored: true,
                                                ..
                                            }
                                    );
                                if can_attach {
                                    state = match state {
                                        TopRight::List { marker, .. } => TopRight::List {
                                            marker,
                                            unanchored: false,
                                        },
                                        _ => TopRight::Plain,
                                    };
                                } else {
                                    top_blocks += 1;
                                    state = TopRight::Plain;
                                }
                            } else {
                                if after_close_count == 1 {
                                    first_after_close_was_anchor = true;
                                }
                                if closes_open_top {
                                    first_top = TopLeft::Plain;
                                    saw_first = true;
                                    let local_ok = local_blank_before.unwrap_or(false);
                                    let can_attach = local_ok
                                        && matches!(
                                            state,
                                            TopRight::Anchorable
                                                | TopRight::Table
                                                | TopRight::List {
                                                    unanchored: true,
                                                    ..
                                                }
                                        );
                                    if can_attach {
                                        if after_close_count == 1 {
                                            closed_top_anchored = true;
                                        }
                                        state = match state {
                                            TopRight::List { marker, .. } => TopRight::List {
                                                marker,
                                                unanchored: false,
                                            },
                                            _ => TopRight::Plain,
                                        };
                                    } else {
                                        top_blocks += 1;
                                        state = TopRight::Plain;
                                    }
                                } else if *local_blank_before == Some(false) {
                                    first_top = TopLeft::Plain;
                                    saw_first = true;
                                    top_blocks += 1;
                                    state = TopRight::Plain;
                                } else {
                                    // First top-level item of this tile: attachment depends on predecessor tile!
                                    first_top = TopLeft::AnchorLine {
                                        quotes: *quotes_before,
                                        has_local_blank: *local_blank_before == Some(true),
                                    };
                                    saw_first = true;
                                    top_blocks += 1;
                                    state = TopRight::Plain;
                                }
                            }
                        }
                    }
                }
                TileItem::Node(_) | TileItem::ItemStep { .. } => {}
            }
        }

        let lone_anchor_line = !closes_open_top
            && after_close_count == 1
            && first_after_close_was_anchor
            && matches!(first_top, TopLeft::AnchorLine { .. });
        let closes_top_alone = closes_open_top
            && (after_close_count == 0 || closed_top_anchored && after_close_count == 1);

        Self {
            bytes: tile_bytes,
            tiles: 1,
            max_reach,
            entry_depth,
            exit_depth,
            min_depth: 0,
            touches_top: true,
            top_blocks,
            first_top,
            closes_open_top,
            last_top: state,
            lone_anchor_line,
            closes_top_alone,
            closed_top_anchored,
            last_tail_quotes: tail_blank_quotes,
            list_run,
            uniform_top_def_list: all_def_list && saw_any_def,
            all_table_rows,
            all_open_code,
            item_body,
            peers,
        }
    }

    /// Number of new top-level AST blocks contributed by `self` when preceded by `(left_top, left_quotes)`.
    #[must_use]
    pub fn added_after(&self, left_top: TopRight, left_quotes: Option<u16>) -> usize {
        if !self.touches_top {
            return 0;
        }
        let eff_left = if self.closes_open_top {
            let closed = close_open_top(left_top);
            if self.closed_top_anchored {
                match closed {
                    TopRight::List { marker, .. } => TopRight::List {
                        marker,
                        unanchored: false,
                    },
                    _ => TopRight::Plain,
                }
            } else {
                closed
            }
        } else {
            left_top
        };
        let eff_quotes = if self.closes_open_top {
            None
        } else {
            left_quotes
        };
        let fused = usize::from(fuses_at_border(eff_left, eff_quotes, self.first_top));
        self.top_blocks.saturating_sub(fused)
    }

    /// Resulting `(TopRight, Option<u16>)` after evaluating `self` following `(left_top, left_quotes)`.
    #[must_use]
    pub fn next_after(
        &self,
        left_top: TopRight,
        left_quotes: Option<u16>,
    ) -> (TopRight, Option<u16>) {
        if !self.touches_top {
            return (left_top, self.last_tail_quotes);
        }
        let eff_left = if self.closes_open_top {
            let closed = close_open_top(left_top);
            if self.closed_top_anchored {
                match closed {
                    TopRight::List { marker, .. } => TopRight::List {
                        marker,
                        unanchored: false,
                    },
                    _ => TopRight::Plain,
                }
            } else {
                closed
            }
        } else {
            left_top
        };

        if self.closes_top_alone {
            return (eff_left, self.last_tail_quotes);
        }

        let eff_quotes = if self.closes_open_top {
            None
        } else {
            left_quotes
        };
        if self.lone_anchor_line && fuses_at_border(eff_left, eff_quotes, self.first_top) {
            let anchored_state = match eff_left {
                TopRight::List { marker, .. } => TopRight::List {
                    marker,
                    unanchored: false,
                },
                _ => TopRight::Plain,
            };
            return (anchored_state, self.last_tail_quotes);
        }
        if self.uniform_top_def_list && eff_left == TopRight::DefList {
            return (TopRight::DefList, self.last_tail_quotes);
        }
        if self.all_table_rows && self.min_depth == 0 && eff_left == TopRight::Table {
            return (TopRight::Table, self.last_tail_quotes);
        }
        if self.all_open_code && self.min_depth == 0 && eff_left == TopRight::OpenCode {
            return (TopRight::OpenCode, self.last_tail_quotes);
        }
        (self.last_top, self.last_tail_quotes)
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
        let bytes = self.bytes + right.bytes;
        let tiles = self.tiles + right.tiles;
        let max_reach = self.max_reach.max(right_reach);
        let entry_depth = self.entry_depth;
        let exit_depth = right.exit_depth;
        let min_depth = self.min_depth.min(right.min_depth);

        let list_run = combine_list_run(&self, &right);
        let item_body = combine_item_body(
            self.item_body,
            self.min_depth,
            right.item_body,
            right.min_depth,
        );
        let peers = self
            .peers
            .combine(self.min_depth, right.peers, right.min_depth);
        let flat_same_depth = self.min_depth == right.min_depth
            && self.entry_depth == self.min_depth
            && self.exit_depth == self.min_depth
            && right.entry_depth == right.min_depth
            && right.exit_depth == right.min_depth;
        let all_table_rows = flat_same_depth && self.all_table_rows && right.all_table_rows;
        let all_open_code = flat_same_depth && self.all_open_code && right.all_open_code;

        if !self.touches_top && !right.touches_top {
            return Self {
                bytes,
                tiles,
                max_reach,
                entry_depth,
                exit_depth,
                min_depth,
                touches_top: false,
                top_blocks: 0,
                first_top: TopLeft::Vacant,
                closes_open_top: false,
                last_top: TopRight::Vacant,
                lone_anchor_line: false,
                closes_top_alone: false,
                closed_top_anchored: false,
                last_tail_quotes: right.last_tail_quotes,
                list_run,
                uniform_top_def_list: false,
                all_table_rows,
                all_open_code,
                item_body,
                peers,
            };
        }
        if !right.touches_top {
            let mut out = self;
            out.bytes = bytes;
            out.tiles = tiles;
            out.max_reach = max_reach;
            out.exit_depth = exit_depth;
            out.min_depth = min_depth;
            out.last_tail_quotes = right.last_tail_quotes;
            out.list_run = list_run;
            out.all_table_rows = false;
            out.all_open_code = false;
            out.item_body = item_body;
            out.peers = peers;
            return out;
        }
        if !self.touches_top {
            let mut out = right;
            out.bytes = bytes;
            out.tiles = tiles;
            out.max_reach = max_reach;
            out.entry_depth = entry_depth;
            out.min_depth = min_depth;
            out.list_run = list_run;
            out.all_table_rows = false;
            out.all_open_code = false;
            out.item_body = item_body;
            out.peers = peers;
            return out;
        }

        // Both `self` and `right` touch `depth == 0`!
        let added_r = right.added_after(self.last_top, self.last_tail_quotes);
        let top_blocks = self.top_blocks + added_r;
        let (last_top, last_tail_quotes) = right.next_after(self.last_top, self.last_tail_quotes);

        let closes_open_top = self.closes_open_top;
        let closes_top_alone = self.closes_top_alone
            && right.lone_anchor_line
            && !self.closed_top_anchored
            && match right.first_top {
                TopLeft::AnchorLine {
                    quotes,
                    has_local_blank,
                } => has_local_blank || self.last_tail_quotes.is_some_and(|pq| pq <= quotes),
                _ => false,
            };
        let closed_top_anchored = self.closed_top_anchored || closes_top_alone;

        let first_top = if self.closes_top_alone {
            if closes_top_alone {
                TopLeft::Vacant
            } else if matches!(right.first_top, TopLeft::AnchorLine { .. }) {
                TopLeft::Plain
            } else {
                right.first_top
            }
        } else {
            self.first_top
        };

        let uniform_top_def_list = self.uniform_top_def_list && right.uniform_top_def_list;

        Self {
            bytes,
            tiles,
            max_reach,
            entry_depth,
            exit_depth,
            min_depth: 0,
            touches_top: true,
            top_blocks,
            first_top,
            closes_open_top,
            last_top,
            lone_anchor_line: false,
            closes_top_alone,
            closed_top_anchored,
            last_tail_quotes,
            list_run,
            uniform_top_def_list,
            all_table_rows,
            all_open_code,
            item_body,
            peers,
        }
    }
}

fn compute_tile_flow_runs(
    entry_state: &CheckpointState,
    exit_state: &CheckpointState,
    d_in: usize,
    d_out: usize,
    kept_depth: usize,
    items: &[TileItem],
) -> (bool, bool) {
    if d_in != kept_depth || d_out != kept_depth {
        return (false, false);
    }
    let mut saw_row = false;
    let mut all_rows = matches!(entry_state.flow, FlowState::Table { .. })
        && matches!(exit_state.flow, FlowState::Table { .. });
    let mut saw_code = false;
    let mut all_code = matches!(entry_state.flow, FlowState::Fence(_))
        && matches!(exit_state.flow, FlowState::Fence(_));
    if !all_rows && !all_code {
        return (false, false);
    }
    for item in items {
        match item {
            TileItem::ItemStep { .. } => {}
            TileItem::Node(TileNode::TableRow { .. }) => {
                saw_row = true;
                all_code = false;
            }
            TileItem::Node(TileNode::CodeFencedPiece {
                finishes: false, ..
            }) => {
                saw_code = true;
                all_rows = false;
            }
            _ => return (false, false),
        }
    }
    (all_rows && saw_row, all_code && saw_code)
}

#[allow(clippy::too_many_lines)]
fn compute_tile_list_run(
    entry_state: &CheckpointState,
    d_in: usize,
    kept_depth: usize,
    items: &[TileItem],
) -> ListRun {
    let mut marker_opt: Option<u8> = if d_in > kept_depth {
        let Some(frame) = entry_state.containers.get(kept_depth) else {
            return ListRun::default();
        };
        if frame.kind != Container::ListItem {
            return ListRun::default();
        }
        Some(frame.marker)
    } else {
        None
    };

    let mut cur_d = d_in;
    let mut in_left_open = d_in > kept_depth;
    let mut left_open_block = false;
    let mut left_open_loose = false;
    let mut in_local_open = false;
    let mut local_open_blank = false;
    let mut local_open_loose = false;
    let mut has_prev_closed = false;
    let mut prev_tail_blank = false;
    let mut internal_loose = false;
    let mut has_closed_end = false;
    let mut last_rel_end = 0usize;
    let mut saw_at_min = false;

    for item in items {
        match item {
            TileItem::ItemStep {
                item_depth,
                local_loose,
                has_block,
                has_blank,
            } => {
                if *item_depth == kept_depth {
                    if in_left_open {
                        left_open_loose = *local_loose;
                        left_open_block = *has_block;
                    } else if in_local_open {
                        if *local_loose || (local_open_blank && *has_block) {
                            local_open_loose = true;
                        }
                        if *has_blank {
                            local_open_blank = true;
                        }
                    }
                }
            }
            TileItem::Open(oh) => {
                if cur_d == kept_depth {
                    let OpenHead::ListItem { marker, .. } = oh else {
                        return ListRun::default();
                    };
                    if let Some(m) = marker_opt {
                        if m != *marker {
                            return ListRun::default();
                        }
                    } else {
                        marker_opt = Some(*marker);
                    }
                    saw_at_min = true;
                    if has_prev_closed && prev_tail_blank {
                        internal_loose = true;
                    }
                    in_local_open = true;
                    local_open_blank = false;
                    local_open_loose = false;
                }
                cur_d += 1;
            }
            TileItem::Close(ct) => {
                cur_d = cur_d.saturating_sub(1);
                if cur_d < kept_depth {
                    return ListRun::default();
                }
                if cur_d == kept_depth {
                    let CloseTail::ListItem {
                        rel_item_end,
                        rel_list_end,
                        tail_blank,
                    } = ct
                    else {
                        return ListRun::default();
                    };
                    saw_at_min = true;
                    if in_left_open {
                        in_left_open = false;
                    } else if in_local_open {
                        internal_loose |= local_open_loose;
                        in_local_open = false;
                    }
                    has_prev_closed = true;
                    prev_tail_blank = *tail_blank;
                    has_closed_end = true;
                    last_rel_end = (*rel_item_end).max(*rel_list_end);
                }
            }
            TileItem::Node(tn) if cur_d == kept_depth => {
                let TileNode::ListItem {
                    marker,
                    item_loose,
                    tail_blank,
                    rel_list_end,
                    node,
                    ..
                } = tn
                else {
                    return ListRun::default();
                };
                if let Some(m) = marker_opt {
                    if m != *marker {
                        return ListRun::default();
                    }
                } else {
                    marker_opt = Some(*marker);
                }
                saw_at_min = true;
                if has_prev_closed && prev_tail_blank {
                    internal_loose = true;
                }
                internal_loose |= *item_loose;
                has_prev_closed = true;
                prev_tail_blank = *tail_blank;
                has_closed_end = true;
                last_rel_end = node.span.end.max(*rel_list_end);
            }
            TileItem::Node(_) => {}
        }
    }

    let Some(marker) = marker_opt.filter(|_| saw_at_min && !in_left_open) else {
        return ListRun::default();
    };

    ListRun {
        uniform: Some((clamp_depth(kept_depth), marker)),
        left_open_block,
        left_open_loose,
        internal_loose,
        right_tail_blank: if in_local_open {
            false
        } else {
            prev_tail_blank
        },
        right_open_blank: local_open_blank,
        right_open_loose: local_open_loose,
        has_closed_end,
        last_rel_end,
    }
}

fn combine_list_run(left: &BlockStats, right: &BlockStats) -> ListRun {
    if left.exit_depth != right.entry_depth {
        return ListRun::default();
    }
    let m = left.min_depth.min(right.min_depth);
    let border = left.exit_depth;

    if left.min_depth == m && right.min_depth == m {
        let (Some((d1, mk1)), Some((d2, mk2))) = (left.list_run.uniform, right.list_run.uniform)
        else {
            return ListRun::default();
        };
        if d1 != m || d2 != m || mk1 != mk2 || border < m {
            return ListRun::default();
        }
        let lr = left.list_run;
        let rr = right.list_run;
        let middle_loose = if border == m {
            lr.right_tail_blank
        } else {
            lr.right_open_loose || rr.left_open_loose || (lr.right_open_blank && rr.left_open_block)
        };
        let (has_closed_end, last_rel_end) = if rr.has_closed_end {
            (true, left.bytes + rr.last_rel_end)
        } else {
            (lr.has_closed_end, lr.last_rel_end)
        };
        return ListRun {
            uniform: Some((m, mk1)),
            left_open_block: lr.left_open_block,
            left_open_loose: lr.left_open_loose,
            internal_loose: lr.internal_loose || rr.internal_loose || middle_loose,
            right_tail_blank: rr.right_tail_blank,
            right_open_blank: rr.right_open_blank,
            right_open_loose: rr.right_open_loose,
            has_closed_end,
            last_rel_end,
        };
    }

    if left.min_depth == m {
        // `right.min_depth > m`, so `right` remains inside `left`'s unclosed `ListItem` at `m`.
        let Some((d1, _)) = left.list_run.uniform else {
            return ListRun::default();
        };
        if d1 != m || border <= m {
            return ListRun::default();
        }
        let mut out = left.list_run;
        if right.min_depth == m.saturating_add(1) {
            let ib = right.item_body;
            out.right_open_loose =
                out.right_open_loose || ib.local_loose || (out.right_open_blank && ib.has_block);
            out.right_open_blank |= ib.has_blank;
        }
        return out;
    }

    // `left.min_depth > m && right.min_depth == m`, so `left` precedes `right`'s left-open `ListItem` close at `m`.
    let Some((d2, _)) = right.list_run.uniform else {
        return ListRun::default();
    };
    if d2 != m || border <= m {
        return ListRun::default();
    }
    let mut out = right.list_run;
    if left.min_depth == m.saturating_add(1) {
        let ib = left.item_body;
        out.left_open_loose =
            ib.local_loose || out.left_open_loose || (ib.has_blank && out.left_open_block);
        out.left_open_block |= ib.has_block;
    }
    if out.has_closed_end {
        out.last_rel_end += left.bytes;
    }
    out
}

fn compute_tile_item_body(
    entry_state: &CheckpointState,
    kept_depth: usize,
    items: &[TileItem],
) -> ItemBodyRun {
    if kept_depth == 0 {
        return ItemBodyRun::default();
    }
    let parent_idx = kept_depth - 1;
    if entry_state.containers.get(parent_idx).map(|f| f.kind) != Some(Container::ListItem) {
        return ItemBodyRun::default();
    }
    for item in items {
        if let TileItem::ItemStep {
            item_depth,
            local_loose,
            has_block,
            has_blank,
        } = item
        {
            if *item_depth == parent_idx {
                return ItemBodyRun {
                    local_loose: *local_loose,
                    has_block: *has_block,
                    has_blank: *has_blank,
                };
            }
        }
    }
    ItemBodyRun::default()
}

fn combine_item_body(
    left: ItemBodyRun,
    m_left: u16,
    right: ItemBodyRun,
    m_right: u16,
) -> ItemBodyRun {
    let m = m_left.min(m_right);
    if m == 0 {
        return ItemBodyRun::default();
    }
    if m_left == m && m_right == m {
        return ItemBodyRun {
            local_loose: left.local_loose
                || right.local_loose
                || (left.has_blank && right.has_block),
            has_block: left.has_block || right.has_block,
            has_blank: left.has_blank || right.has_blank,
        };
    }
    if m_left == m {
        left
    } else {
        right
    }
}

#[derive(Clone, Debug)]
pub(crate) struct BlockLeaf {
    stats: BlockStats,
    items: Vec<Arc<BlockRecord>>,
}

impl BlockLeaf {
    fn new(items: Vec<Arc<BlockRecord>>) -> Arc<Self> {
        let mut stats = BlockStats::default();
        for item in &items {
            stats = stats.combine(item.stats());
        }
        Arc::new(Self { stats, items })
    }

    pub(crate) fn bytes(&self) -> usize {
        self.stats.bytes
    }
}

#[derive(Clone, Debug)]
pub(crate) struct BlockNode1 {
    stats: BlockStats,
    items: Vec<Arc<BlockLeaf>>,
}

impl BlockNode1 {
    fn new(items: Vec<Arc<BlockLeaf>>) -> Arc<Self> {
        let mut stats = BlockStats::default();
        for item in &items {
            stats = stats.combine(item.stats);
        }
        Arc::new(Self { stats, items })
    }

    pub(crate) fn bytes(&self) -> usize {
        self.stats.bytes
    }
}

#[derive(Clone, Debug)]
struct BlockNode2 {
    stats: BlockStats,
    items: Vec<Arc<BlockNode1>>,
}

impl BlockNode2 {
    fn new(items: Vec<Arc<BlockNode1>>) -> Arc<Self> {
        let mut stats = BlockStats::default();
        for item in &items {
            stats = stats.combine(item.stats);
        }
        Arc::new(Self { stats, items })
    }
}

/// Head tile metadata `(tile_idx, tile_start_byte, rec, local_top_skip, left_top, left_quotes)` for a top-level AST block.
pub type AstBlockHead<'a> = (
    usize,
    usize,
    &'a Arc<BlockRecord>,
    usize,
    TopRight,
    Option<u16>,
);

/// Information about a `List` surrounding a tile, computed in `O(log B)`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OuterListSpan {
    pub head_owner: OwnerId,
    pub start_tile: usize,
    /// Index of the list's first item among `rel_items` of `start_tile`.
    pub start_item: usize,
    pub end_tile: usize,
    pub span: Bounds,
    pub tight: bool,
}

/// Persistent 3-level B-tree sum-tree over [`BlockRecord`]s with zero recursive types.
#[derive(Clone, Debug, Default)]
pub struct BlockTree {
    stats: BlockStats,
    roots: Vec<Arc<BlockNode2>>,
}

impl BlockTree {
    #[must_use]
    pub fn from_records(records: &[Arc<BlockRecord>]) -> Self {
        if records.is_empty() {
            return Self::default();
        }
        let mut leaves = Vec::with_capacity(records.len().div_ceil(BLOCK_FANOUT));
        for chunk in records.chunks(BLOCK_FANOUT) {
            leaves.push(BlockLeaf::new(chunk.to_vec()));
        }
        let mut n1_list = Vec::with_capacity(leaves.len().div_ceil(BLOCK_FANOUT));
        for chunk in leaves.chunks(BLOCK_FANOUT) {
            n1_list.push(BlockNode1::new(chunk.to_vec()));
        }
        let mut roots = Vec::with_capacity(n1_list.len().div_ceil(BLOCK_FANOUT));
        for chunk in n1_list.chunks(BLOCK_FANOUT) {
            roots.push(BlockNode2::new(chunk.to_vec()));
        }
        Self::from_roots(roots)
    }

    fn from_roots(roots: Vec<Arc<BlockNode2>>) -> Self {
        let mut stats = BlockStats::default();
        for r in &roots {
            stats = stats.combine(r.stats);
        }
        Self { stats, roots }
    }

    #[must_use]
    pub fn tile_count(&self) -> usize {
        self.stats.tiles
    }

    #[must_use]
    pub fn ast_block_count(&self) -> usize {
        self.stats.top_blocks
    }

    #[must_use]
    pub fn total_bytes(&self) -> usize {
        self.stats.bytes
    }

    /// Look up tile `tile_idx` and its absolute start byte in `O(log B)`.
    #[must_use]
    pub fn tile_at(&self, tile_idx: usize) -> Option<(usize, &Arc<BlockRecord>)> {
        if tile_idx >= self.stats.tiles {
            return None;
        }
        let mut rem = tile_idx;
        let mut byte_off = 0usize;
        for n2 in &self.roots {
            if rem >= n2.stats.tiles {
                rem -= n2.stats.tiles;
                byte_off += n2.stats.bytes;
                continue;
            }
            for n1 in &n2.items {
                if rem >= n1.stats.tiles {
                    rem -= n1.stats.tiles;
                    byte_off += n1.stats.bytes;
                    continue;
                }
                for leaf in &n1.items {
                    if rem >= leaf.stats.tiles {
                        rem -= leaf.stats.tiles;
                        byte_off += leaf.stats.bytes;
                        continue;
                    }
                    for rec in &leaf.items {
                        if rem == 0 {
                            return Some((byte_off, rec));
                        }
                        rem -= 1;
                        byte_off += rec.tile_bytes;
                    }
                }
            }
        }
        None
    }

    /// Find `(tile_idx, tile_start_byte, rec)` matching `aim` in `O(log B)` using monotonic `OrderKey` order.
    #[must_use]
    pub fn tile_at_order_key(&self, aim: &OrderKey) -> Option<(usize, usize, &Arc<BlockRecord>)> {
        let mut tile_off = 0usize;
        let mut byte_off = 0usize;
        for n2 in &self.roots {
            let last2 = n2
                .items
                .last()
                .and_then(|n1| n1.items.last())
                .and_then(|lf| lf.items.last())?;
            if *aim > last2.order_key {
                tile_off += n2.stats.tiles;
                byte_off += n2.stats.bytes;
                continue;
            }
            for n1 in &n2.items {
                let last1 = n1.items.last().and_then(|lf| lf.items.last())?;
                if *aim > last1.order_key {
                    tile_off += n1.stats.tiles;
                    byte_off += n1.stats.bytes;
                    continue;
                }
                for leaf in &n1.items {
                    let last0 = leaf.items.last()?;
                    if *aim > last0.order_key {
                        tile_off += leaf.stats.tiles;
                        byte_off += leaf.stats.bytes;
                        continue;
                    }
                    let mut lo = 0usize;
                    let mut hi = leaf.items.len();
                    let mut found_pos = None;
                    while lo < hi {
                        let mid = lo + (hi - lo) / 2;
                        let ord = leaf.items[mid].order_key.cmp(aim);
                        if ord == core::cmp::Ordering::Less {
                            lo = mid + 1;
                        } else if ord == core::cmp::Ordering::Equal {
                            found_pos = Some(mid);
                            break;
                        } else {
                            hi = mid;
                        }
                    }
                    let pos = found_pos?;
                    for rec in &leaf.items[..pos] {
                        byte_off += rec.tile_bytes;
                    }
                    return Some((tile_off + pos, byte_off, &leaf.items[pos]));
                }
            }
        }
        None
    }

    /// Find the tile at `byte_offset` in `O(log B)`, returning `(tile_idx, tile_start, rec)`.
    #[must_use]
    pub fn tile_at_byte(&self, byte_offset: usize) -> Option<(usize, usize, &Arc<BlockRecord>)> {
        if self.stats.tiles == 0 {
            return None;
        }
        let clamped = byte_offset.min(self.stats.bytes);
        let mut tile_idx = 0usize;
        let mut byte_pos = 0usize;
        for n2 in &self.roots {
            if byte_pos + n2.stats.bytes < clamped
                || (byte_pos + n2.stats.bytes == clamped
                    && tile_idx + n2.stats.tiles < self.stats.tiles)
            {
                byte_pos += n2.stats.bytes;
                tile_idx += n2.stats.tiles;
                continue;
            }
            for n1 in &n2.items {
                if byte_pos + n1.stats.bytes < clamped
                    || (byte_pos + n1.stats.bytes == clamped
                        && tile_idx + n1.stats.tiles < self.stats.tiles)
                {
                    byte_pos += n1.stats.bytes;
                    tile_idx += n1.stats.tiles;
                    continue;
                }
                for leaf in &n1.items {
                    if byte_pos + leaf.stats.bytes < clamped
                        || (byte_pos + leaf.stats.bytes == clamped
                            && tile_idx + leaf.stats.tiles < self.stats.tiles)
                    {
                        byte_pos += leaf.stats.bytes;
                        tile_idx += leaf.stats.tiles;
                        continue;
                    }
                    for rec in &leaf.items {
                        let rec_end = byte_pos + rec.tile_bytes;
                        if clamped < rec_end || tile_idx + 1 == self.stats.tiles {
                            return Some((tile_idx, byte_pos, rec));
                        }
                        byte_pos = rec_end;
                        tile_idx += 1;
                    }
                }
            }
        }
        None
    }

    /// Find the earliest tile in `0..limit_tile` whose `read_ahead_bytes > 0` reaches `>= mark_offset`,
    /// pruning entire subtrees whose `max_reach` falls short in `O(log B)`. Returns `(tile_idx, visited_steps)`.
    #[must_use]
    pub fn first_reach_tile(
        &self,
        limit_tile: usize,
        mark_offset: usize,
    ) -> (Option<usize>, usize) {
        let cap = limit_tile.min(self.stats.tiles);
        if cap == 0 || self.stats.max_reach == 0 || self.stats.max_reach < mark_offset {
            return (None, 1);
        }
        let mut steps = 0usize;
        let mut tile_idx = 0usize;
        let mut byte_pos = 0usize;
        for n2 in &self.roots {
            steps += 1;
            if tile_idx >= cap {
                break;
            }
            if n2.stats.max_reach == 0 || byte_pos + n2.stats.max_reach < mark_offset {
                tile_idx += n2.stats.tiles;
                byte_pos += n2.stats.bytes;
                continue;
            }
            for n1 in &n2.items {
                steps += 1;
                if tile_idx >= cap {
                    break;
                }
                if n1.stats.max_reach == 0 || byte_pos + n1.stats.max_reach < mark_offset {
                    tile_idx += n1.stats.tiles;
                    byte_pos += n1.stats.bytes;
                    continue;
                }
                for leaf in &n1.items {
                    steps += 1;
                    if tile_idx >= cap {
                        break;
                    }
                    if leaf.stats.max_reach == 0 || byte_pos + leaf.stats.max_reach < mark_offset {
                        tile_idx += leaf.stats.tiles;
                        byte_pos += leaf.stats.bytes;
                        continue;
                    }
                    for rec in &leaf.items {
                        steps += 1;
                        if tile_idx >= cap {
                            break;
                        }
                        if rec.read_ahead_bytes > 0
                            && byte_pos + rec.tile_bytes + rec.read_ahead_bytes >= mark_offset
                        {
                            return (Some(tile_idx), steps);
                        }
                        tile_idx += 1;
                        byte_pos += rec.tile_bytes;
                    }
                }
            }
        }
        (None, steps)
    }

    /// Locate the head tile `(tile_idx, tile_start_byte, rec, local_top_skip)` of the `ast_idx`-th
    /// top-level AST block in `O(log B)`.
    #[must_use]
    pub fn ast_block_head(&self, ast_idx: usize) -> Option<AstBlockHead<'_>> {
        if ast_idx >= self.stats.top_blocks {
            return None;
        }
        let mut rem = ast_idx;
        let mut tile_idx = 0usize;
        let mut byte_off = 0usize;
        let mut left_st = TopRight::Vacant;
        let mut left_q: Option<u16> = None;

        for n2 in &self.roots {
            let added = n2.stats.added_after(left_st, left_q);
            if rem >= added {
                rem -= added;
                tile_idx += n2.stats.tiles;
                byte_off += n2.stats.bytes;
                (left_st, left_q) = n2.stats.next_after(left_st, left_q);
                continue;
            }
            for n1 in &n2.items {
                let added1 = n1.stats.added_after(left_st, left_q);
                if rem >= added1 {
                    rem -= added1;
                    tile_idx += n1.stats.tiles;
                    byte_off += n1.stats.bytes;
                    (left_st, left_q) = n1.stats.next_after(left_st, left_q);
                    continue;
                }
                for leaf in &n1.items {
                    let added0 = leaf.stats.added_after(left_st, left_q);
                    if rem >= added0 {
                        rem -= added0;
                        tile_idx += leaf.stats.tiles;
                        byte_off += leaf.stats.bytes;
                        (left_st, left_q) = leaf.stats.next_after(left_st, left_q);
                        continue;
                    }
                    for rec in &leaf.items {
                        let added_r = rec.cached_stats.added_after(left_st, left_q);
                        if rem < added_r {
                            return Some((tile_idx, byte_off, rec, rem, left_st, left_q));
                        }
                        rem -= added_r;
                        tile_idx += 1;
                        byte_off += rec.tile_bytes;
                        (left_st, left_q) = rec.cached_stats.next_after(left_st, left_q);
                    }
                }
            }
        }
        None
    }

    /// Compute the exact absolute UTF-8 [`Bounds`] of top-level AST block `ast_idx` in `O(log B)`.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn ast_block_bounds(&self, ast_idx: usize) -> Option<Bounds> {
        let (head_tile, head_byte, head_rec, local_skip, left_st, left_q) =
            self.ast_block_head(ast_idx)?;

        // Walk depth-0 items inside `head_rec` to find the `local_skip`-th newly started top-level block!
        let mut cur_d = head_rec.entry_state.containers.len();
        let mut st = left_st;
        let mut q = left_q;
        let mut skipped = 0usize;
        let mut found_start = 0usize;
        let mut found_end = 0usize;
        let mut active_mode: TopScanMode = TopScanMode::None;

        for item in head_rec.rel_items.iter() {
            match item {
                TileItem::Open(oh) => {
                    if cur_d == 0 {
                        let (tl, rel_s, mode) = match oh {
                            OpenHead::Callout {
                                rel_start, anchor, ..
                            } => (
                                TopLeft::Plain,
                                *rel_start,
                                TopScanMode::OpenContainer {
                                    unanchored_callout: anchor.is_none(),
                                    list_marker: None,
                                    is_def: false,
                                },
                            ),
                            OpenHead::ListItem {
                                rel_start, marker, ..
                            } => (
                                TopLeft::List { marker: *marker },
                                *rel_start,
                                TopScanMode::OpenContainer {
                                    unanchored_callout: false,
                                    list_marker: Some(*marker),
                                    is_def: false,
                                },
                            ),
                            OpenHead::Definition {
                                rel_start,
                                rel_min_end,
                                ..
                            } => (
                                TopLeft::DefList,
                                *rel_start,
                                TopScanMode::OpenDef {
                                    abs_min_end: head_byte + *rel_min_end,
                                },
                            ),
                            OpenHead::PeerDefBody { rel_min_end } => (
                                TopLeft::DefList,
                                0,
                                TopScanMode::OpenDef {
                                    abs_min_end: head_byte + *rel_min_end,
                                },
                            ),
                            OpenHead::Directive { rel_start, .. }
                            | OpenHead::Footnote { rel_start, .. } => (
                                TopLeft::Plain,
                                *rel_start,
                                TopScanMode::OpenContainer {
                                    unanchored_callout: false,
                                    list_marker: None,
                                    is_def: false,
                                },
                            ),
                        };
                        let fused = fuses_at_border(st, q, tl);
                        if !fused {
                            if active_mode != TopScanMode::None {
                                return Some(Bounds::new(found_start, found_end.max(found_start)));
                            }
                            if skipped == local_skip {
                                found_start = head_byte + rel_s;
                                found_end = found_start;
                                active_mode = mode;
                            } else {
                                skipped += 1;
                            }
                        } else if active_mode != TopScanMode::None {
                            active_mode = mode;
                        }
                        st = match oh {
                            OpenHead::Callout { anchor, .. } => TopRight::OpenCallout {
                                unanchored: anchor.is_none(),
                            },
                            OpenHead::ListItem { marker, .. } => {
                                TopRight::OpenListItem { marker: *marker }
                            }
                            OpenHead::Definition { .. } | OpenHead::PeerDefBody { .. } => {
                                TopRight::OpenDef
                            }
                            OpenHead::Directive { .. } | OpenHead::Footnote { .. } => {
                                TopRight::OpenPlain
                            }
                        };
                        q = None;
                    }
                    cur_d += 1;
                }
                TileItem::Close(_) => {
                    cur_d = cur_d.saturating_sub(1);
                    if cur_d == 0 {
                        st = close_open_top(st);
                        q = None;
                    }
                }
                TileItem::Node(tn) if cur_d == 0 => match tn {
                    TileNode::Block(n) => {
                        if active_mode != TopScanMode::None {
                            return Some(Bounds::new(found_start, found_end.max(found_start)));
                        }
                        let is_anc = matches!(n.kind, Kind::Callout { .. } | Kind::Table { .. })
                            && n.anchor.is_none();
                        if skipped == local_skip {
                            found_start = head_byte + n.span.start;
                            found_end = head_byte + n.span.end;
                            active_mode = if is_anc {
                                TopScanMode::ClosedAnchorable
                            } else {
                                TopScanMode::Done
                            };
                        } else {
                            skipped += 1;
                        }
                        st = if is_anc {
                            TopRight::Anchorable
                        } else {
                            TopRight::Plain
                        };
                        q = None;
                    }
                    TileNode::ListItem {
                        marker,
                        rel_list_end,
                        node,
                        ..
                    } => {
                        let tl = TopLeft::List { marker: *marker };
                        if fuses_at_border(st, q, tl) {
                            if active_mode != TopScanMode::None {
                                found_end =
                                    (head_byte + node.span.end).max(head_byte + *rel_list_end);
                            }
                        } else {
                            if active_mode != TopScanMode::None {
                                return Some(Bounds::new(found_start, found_end.max(found_start)));
                            }
                            if skipped == local_skip {
                                found_start = head_byte + node.span.start;
                                found_end =
                                    (head_byte + node.span.end).max(head_byte + *rel_list_end);
                                active_mode = TopScanMode::ClosedList {
                                    marker: *marker,
                                    unanchored: true,
                                };
                            } else {
                                skipped += 1;
                            }
                        }
                        st = TopRight::List {
                            marker: *marker,
                            unanchored: true,
                        };
                        q = None;
                    }
                    TileNode::Definition(n) => {
                        if fuses_at_border(st, q, TopLeft::DefList) {
                            if active_mode != TopScanMode::None {
                                found_end = head_byte + n.span.end;
                            }
                        } else {
                            if active_mode != TopScanMode::None {
                                return Some(Bounds::new(found_start, found_end.max(found_start)));
                            }
                            if skipped == local_skip {
                                found_start = head_byte + n.span.start;
                                found_end = head_byte + n.span.end;
                                active_mode = TopScanMode::ClosedDefList;
                            } else {
                                skipped += 1;
                            }
                        }
                        st = TopRight::DefList;
                        q = None;
                    }
                    TileNode::PeerDefBody { rel_end, .. } => {
                        if active_mode != TopScanMode::None {
                            found_end = found_end.max(head_byte + *rel_end);
                        }
                        st = TopRight::DefList;
                        q = None;
                    }
                    TileNode::TableStart { rel_span, rows, .. } => {
                        if active_mode != TopScanMode::None {
                            return Some(Bounds::new(found_start, found_end.max(found_start)));
                        }
                        let last_r = rows
                            .last()
                            .map_or(rel_span.end, Node::end)
                            .max(rel_span.end);
                        if skipped == local_skip {
                            found_start = head_byte + rel_span.start;
                            found_end = head_byte + last_r;
                            active_mode = TopScanMode::ClosedTable;
                        } else {
                            skipped += 1;
                        }
                        st = TopRight::Table;
                        q = None;
                    }
                    TileNode::TableRow { node } => {
                        if fuses_at_border(st, q, TopLeft::TableRow) {
                            if active_mode != TopScanMode::None {
                                found_end = found_end.max(head_byte + node.span.end);
                            }
                        } else {
                            if active_mode != TopScanMode::None {
                                return Some(Bounds::new(found_start, found_end.max(found_start)));
                            }
                            if skipped == local_skip {
                                found_start = head_byte + node.span.start;
                                found_end = head_byte + node.span.end;
                                active_mode = TopScanMode::ClosedTable;
                            } else {
                                skipped += 1;
                            }
                        }
                        st = TopRight::Table;
                        q = None;
                    }
                    TileNode::CodeFencedStart {
                        rel_span, finishes, ..
                    } => {
                        if active_mode != TopScanMode::None {
                            return Some(Bounds::new(found_start, found_end.max(found_start)));
                        }
                        if skipped == local_skip {
                            found_start = head_byte + rel_span.start;
                            found_end = head_byte + rel_span.end;
                            active_mode = if *finishes {
                                TopScanMode::Done
                            } else {
                                TopScanMode::OpenCode
                            };
                        } else {
                            skipped += 1;
                        }
                        st = if *finishes {
                            TopRight::Plain
                        } else {
                            TopRight::OpenCode
                        };
                        q = None;
                    }
                    TileNode::CodeFencedPiece {
                        rel_end, finishes, ..
                    } => {
                        if fuses_at_border(st, q, TopLeft::CodePiece) {
                            if active_mode != TopScanMode::None {
                                if let Some(re) = rel_end {
                                    found_end = (head_byte + *re).max(found_start);
                                }
                                if *finishes {
                                    active_mode = TopScanMode::Done;
                                }
                            }
                        } else if active_mode != TopScanMode::None {
                            return Some(Bounds::new(found_start, found_end.max(found_start)));
                        }
                        st = if *finishes {
                            TopRight::Plain
                        } else {
                            TopRight::OpenCode
                        };
                        q = None;
                    }
                    TileNode::AnchorLine {
                        rel_id_span,
                        rel_line_span,
                        quotes_before,
                        local_blank_before,
                        ..
                    } => {
                        let ok = local_blank_before
                            .unwrap_or_else(|| q.is_some_and(|pq| pq <= *quotes_before));
                        let can_att = ok
                            && matches!(
                                st,
                                TopRight::Anchorable
                                    | TopRight::Table
                                    | TopRight::List {
                                        unanchored: true,
                                        ..
                                    }
                            );
                        if can_att {
                            if active_mode != TopScanMode::None {
                                found_end = (head_byte + rel_id_span.end).max(found_start);
                                active_mode = match active_mode {
                                    TopScanMode::ClosedList { marker, .. } => {
                                        TopScanMode::ClosedList {
                                            marker,
                                            unanchored: false,
                                        }
                                    }
                                    _ => TopScanMode::Done,
                                };
                            }
                            st = match st {
                                TopRight::List { marker, .. } => TopRight::List {
                                    marker,
                                    unanchored: false,
                                },
                                _ => TopRight::Plain,
                            };
                        } else {
                            if active_mode != TopScanMode::None {
                                return Some(Bounds::new(found_start, found_end.max(found_start)));
                            }
                            if skipped == local_skip {
                                found_start = head_byte + rel_line_span.start;
                                found_end = head_byte + rel_line_span.end;
                                return Some(Bounds::new(found_start, found_end.max(found_start)));
                            }
                            skipped += 1;
                            st = TopRight::Plain;
                        }
                        q = None;
                    }
                },
                TileItem::Node(_) | TileItem::ItemStep { .. } => {}
            }
        }

        if active_mode == TopScanMode::Done {
            return Some(Bounds::new(found_start, found_end.max(found_start)));
        }

        // Continue forward past `head_tile + 1` in `O(log B)` skipping interior / uniform subtrees!
        found_end = self.scan_top_end_from(
            head_tile + 1,
            head_byte + head_rec.tile_bytes,
            found_start,
            found_end,
            active_mode,
            head_rec.tail_blank_quotes,
        );
        Some(Bounds::new(found_start, found_end.max(found_start)))
    }

    #[allow(clippy::too_many_lines)]
    fn scan_top_end_from(
        &self,
        from_tile: usize,
        from_byte: usize,
        found_start: usize,
        mut found_end: usize,
        mut mode: TopScanMode,
        mut prev_quotes: Option<u16>,
    ) -> usize {
        if from_tile >= self.stats.tiles {
            return found_end;
        }
        let mut cur_tile = 0usize;
        let mut cur_byte = 0usize;

        for n2 in &self.roots {
            if cur_tile + n2.stats.tiles <= from_tile {
                cur_tile += n2.stats.tiles;
                cur_byte += n2.stats.bytes;
                continue;
            }
            if cur_tile >= from_tile {
                let prior_mode = mode;
                if skip_top_subtree(&n2.stats, cur_byte, &mut found_end, &mut mode) {
                    if let Some(last_rec_end) = self.subtree_tail_end_n2(n2, cur_byte, prior_mode) {
                        found_end = found_end.max(last_rec_end);
                    }
                    prev_quotes = n2.stats.last_tail_quotes;
                    cur_tile += n2.stats.tiles;
                    cur_byte += n2.stats.bytes;
                    continue;
                }
            }
            for n1 in &n2.items {
                if cur_tile + n1.stats.tiles <= from_tile {
                    cur_tile += n1.stats.tiles;
                    cur_byte += n1.stats.bytes;
                    continue;
                }
                if cur_tile >= from_tile {
                    let prior_mode = mode;
                    if skip_top_subtree(&n1.stats, cur_byte, &mut found_end, &mut mode) {
                        if let Some(last_rec_end) =
                            self.subtree_tail_end_n1(n1, cur_byte, prior_mode)
                        {
                            found_end = found_end.max(last_rec_end);
                        }
                        prev_quotes = n1.stats.last_tail_quotes;
                        cur_tile += n1.stats.tiles;
                        cur_byte += n1.stats.bytes;
                        continue;
                    }
                }
                for leaf in &n1.items {
                    if cur_tile + leaf.stats.tiles <= from_tile {
                        cur_tile += leaf.stats.tiles;
                        cur_byte += leaf.stats.bytes;
                        continue;
                    }
                    if cur_tile >= from_tile {
                        let prior_mode = mode;
                        if skip_top_subtree(&leaf.stats, cur_byte, &mut found_end, &mut mode) {
                            if let Some(last_rec_end) =
                                self.subtree_tail_end_leaf(leaf, cur_byte, prior_mode)
                            {
                                found_end = found_end.max(last_rec_end);
                            }
                            prev_quotes = leaf.stats.last_tail_quotes;
                            cur_tile += leaf.stats.tiles;
                            cur_byte += leaf.stats.bytes;
                            continue;
                        }
                    }
                    for rec in &leaf.items {
                        if cur_tile < from_tile {
                            cur_tile += 1;
                            cur_byte += rec.tile_bytes;
                            let _ = from_byte;
                            continue;
                        }
                        let step_ok = advance_top_mode_on_rec(
                            rec,
                            cur_byte,
                            found_start,
                            &mut found_end,
                            &mut mode,
                            prev_quotes,
                        );
                        prev_quotes = rec.tail_blank_quotes;
                        cur_tile += 1;
                        cur_byte += rec.tile_bytes;
                        if !step_ok || mode == TopScanMode::Done {
                            return found_end;
                        }
                    }
                }
            }
        }
        found_end
    }

    fn subtree_tail_end_n2(
        &self,
        n2: &BlockNode2,
        n2_byte: usize,
        mode: TopScanMode,
    ) -> Option<usize> {
        if matches!(
            mode,
            TopScanMode::OpenContainer { .. } | TopScanMode::ClosedList { .. }
        ) {
            return None;
        }
        let last_n1 = n2.items.last()?;
        let n1_byte = n2_byte + n2.stats.bytes - last_n1.stats.bytes;
        self.subtree_tail_end_n1(last_n1, n1_byte, mode)
    }

    fn subtree_tail_end_n1(
        &self,
        n1: &BlockNode1,
        n1_byte: usize,
        mode: TopScanMode,
    ) -> Option<usize> {
        if matches!(
            mode,
            TopScanMode::OpenContainer { .. } | TopScanMode::ClosedList { .. }
        ) {
            return None;
        }
        let last_leaf = n1.items.last()?;
        let leaf_byte = n1_byte + n1.stats.bytes - last_leaf.stats.bytes;
        self.subtree_tail_end_leaf(last_leaf, leaf_byte, mode)
    }

    fn subtree_tail_end_leaf(
        &self,
        leaf: &BlockLeaf,
        leaf_byte: usize,
        mode: TopScanMode,
    ) -> Option<usize> {
        let _ = self;
        if matches!(
            mode,
            TopScanMode::OpenContainer { .. } | TopScanMode::ClosedList { .. }
        ) {
            return None;
        }
        let last_rec = leaf.items.last()?;
        let rec_byte = leaf_byte + leaf.stats.bytes - last_rec.tile_bytes;
        match mode {
            TopScanMode::OpenDef { .. } => last_block_end_in_rec(last_rec, rec_byte),
            TopScanMode::ClosedDefList => last_def_end_in_rec(last_rec, rec_byte),
            TopScanMode::ClosedTable => last_table_end_in_rec(last_rec, rec_byte),
            TopScanMode::OpenCode => last_code_end_in_rec(last_rec, rec_byte),
            _ => None,
        }
    }

    /// Query the innermost `List` surrounding or containing `tile_idx` in `O(log B)`, if any.
    #[must_use]
    pub fn outer_list_span(&self, tile_idx: usize) -> Option<OuterListSpan> {
        let (_, center_rec) = self.tile_at(tile_idx)?;
        let (list_depth, marker) = find_list_aim(center_rec)?;
        self.list_span_for_marker(tile_idx, center_rec, list_depth, marker)
    }

    /// Query the `List` at explicit container depth `list_depth` surrounding or containing `tile_idx` in `O(log B)`.
    #[must_use]
    pub fn list_span_at_depth(&self, tile_idx: usize, list_depth: usize) -> Option<OuterListSpan> {
        let (_, center_rec) = self.tile_at(tile_idx)?;
        let marker = find_marker_at_depth(center_rec, list_depth)?;
        self.list_span_for_marker(tile_idx, center_rec, list_depth, marker)
    }

    /// The `List` of `marker` at `list_depth` whose first item in tile
    /// `tile_idx` is item `start_item` of that tile and which starts there,
    /// in `O(log B)`.
    #[must_use]
    pub(crate) fn list_span_from_item(
        &self,
        tile_idx: usize,
        start_item: usize,
        list_depth: usize,
        marker: u8,
    ) -> Option<OuterListSpan> {
        self.eval_list_from(tile_idx, start_item, list_depth, marker)
    }

    /// The `List` of `marker` at `list_depth` that the last item of tile
    /// `tile_idx` at that depth is in, in `O(log B)`.
    #[must_use]
    pub(crate) fn list_span_of_tail(
        &self,
        tile_idx: usize,
        list_depth: usize,
        marker: u8,
    ) -> Option<OuterListSpan> {
        let (_, rec) = self.tile_at(tile_idx)?;
        let (broken, start) = rec_list_suffix_start(rec, list_depth, marker);
        if broken {
            self.eval_list_from(tile_idx, start?, list_depth, marker)
        } else {
            let (start_tile, start_item) = if tile_idx == 0 {
                (0, start.unwrap_or(0))
            } else {
                self.find_list_start(tile_idx, rec, list_depth, marker)
            };
            self.eval_list_from(start_tile, start_item, list_depth, marker)
        }
    }

    /// The last tile before `before` that does not keep its entry container
    /// `depth` (counted from 0) through: the one that opened the container
    /// at that depth which is open where tile `before` starts. `O(log B)`.
    #[must_use]
    pub(crate) fn last_tile_below(&self, before: usize, depth: usize) -> Option<usize> {
        let d_u16 = clamp_depth(depth);
        let mut total = self.stats.tiles;
        for n2 in self.roots.iter().rev() {
            let start2 = total - n2.stats.tiles;
            if start2 >= before || n2.stats.min_depth > d_u16 {
                total = start2;
                continue;
            }
            let mut t1 = total;
            for n1 in n2.items.iter().rev() {
                let start1 = t1 - n1.stats.tiles;
                if start1 >= before || n1.stats.min_depth > d_u16 {
                    t1 = start1;
                    continue;
                }
                let mut t0 = t1;
                for leaf in n1.items.iter().rev() {
                    let start0 = t0 - leaf.stats.tiles;
                    if start0 >= before || leaf.stats.min_depth > d_u16 {
                        t0 = start0;
                        continue;
                    }
                    let mut index = t0;
                    for rec in leaf.items.iter().rev() {
                        index -= 1;
                        if index < before && rec.kept_depth <= depth {
                            return Some(index);
                        }
                    }
                    t0 = start0;
                }
                t1 = start1;
            }
            total = start2;
        }
        None
    }

    /// The first tile from `from` on that does not keep its entry container
    /// `depth` (counted from 0) through: the one that closes the container
    /// at that depth which is open where tile `from` starts. `O(log B)`.
    #[must_use]
    pub(crate) fn first_tile_below(&self, from: usize, depth: usize) -> Option<usize> {
        let d_u16 = clamp_depth(depth);
        let mut base = 0usize;
        for n2 in &self.roots {
            let end2 = base + n2.stats.tiles;
            if end2 <= from || n2.stats.min_depth > d_u16 {
                base = end2;
                continue;
            }
            for n1 in &n2.items {
                let end1 = base + n1.stats.tiles;
                if end1 <= from || n1.stats.min_depth > d_u16 {
                    base = end1;
                    continue;
                }
                for leaf in &n1.items {
                    let end0 = base + leaf.stats.tiles;
                    if end0 <= from || leaf.stats.min_depth > d_u16 {
                        base = end0;
                        continue;
                    }
                    for rec in &leaf.items {
                        if base >= from && rec.kept_depth <= depth {
                            return Some(base);
                        }
                        base += 1;
                    }
                }
            }
        }
        None
    }

    /// The last tile before `before` where the scope at `depth` starts or
    /// has a peer that `stops` minds. `O(log B)`.
    #[must_use]
    pub(crate) fn last_peer_stop(
        &self,
        before: usize,
        depth: usize,
        stops: fn(&PeerRun) -> bool,
    ) -> Option<usize> {
        let level = clamp_depth(depth);
        let passes = |stats: &BlockStats| {
            stats.min_depth > level || stats.min_depth == level && !stops(&stats.peers)
        };
        let mut total = self.stats.tiles;
        for n2 in self.roots.iter().rev() {
            let start2 = total - n2.stats.tiles;
            if start2 >= before || passes(&n2.stats) {
                total = start2;
                continue;
            }
            let mut t1 = total;
            for n1 in n2.items.iter().rev() {
                let start1 = t1 - n1.stats.tiles;
                if start1 >= before || passes(&n1.stats) {
                    t1 = start1;
                    continue;
                }
                let mut t0 = t1;
                for leaf in n1.items.iter().rev() {
                    let start0 = t0 - leaf.stats.tiles;
                    if start0 >= before || passes(&leaf.stats) {
                        t0 = start0;
                        continue;
                    }
                    let mut index = t0;
                    for rec in leaf.items.iter().rev() {
                        index -= 1;
                        if index < before && !passes(&rec.cached_stats) {
                            return Some(index);
                        }
                    }
                    t0 = start0;
                }
                t1 = start1;
            }
            total = start2;
        }
        None
    }

    /// The first tile from `from` on where the scope at `depth` ends or has
    /// a peer that `stops` minds. `O(log B)`.
    #[must_use]
    pub(crate) fn first_peer_stop(
        &self,
        from: usize,
        depth: usize,
        stops: fn(&PeerRun) -> bool,
    ) -> Option<usize> {
        let level = clamp_depth(depth);
        let passes = |stats: &BlockStats| {
            stats.min_depth > level || stats.min_depth == level && !stops(&stats.peers)
        };
        let mut base = 0usize;
        for n2 in &self.roots {
            let end2 = base + n2.stats.tiles;
            if end2 <= from || passes(&n2.stats) {
                base = end2;
                continue;
            }
            for n1 in &n2.items {
                let end1 = base + n1.stats.tiles;
                if end1 <= from || passes(&n1.stats) {
                    base = end1;
                    continue;
                }
                for leaf in &n1.items {
                    let end0 = base + leaf.stats.tiles;
                    if end0 <= from || passes(&leaf.stats) {
                        base = end0;
                        continue;
                    }
                    for rec in &leaf.items {
                        if base >= from && !passes(&rec.cached_stats) {
                            return Some(base);
                        }
                        base += 1;
                    }
                }
            }
        }
        None
    }

    /// How many further bodies of definitions the scope at `depth` has in
    /// tiles `from..to`, none of which it starts or ends in. `O(log B)`.
    #[must_use]
    pub(crate) fn extras_between(&self, from: usize, to: usize, depth: usize) -> u32 {
        let level = clamp_depth(depth);
        let own = |stats: &BlockStats| {
            if stats.min_depth == level {
                stats.peers.extras
            } else {
                0
            }
        };
        let mut sum = 0u32;
        let mut base = 0usize;
        for n2 in &self.roots {
            let end2 = base + n2.stats.tiles;
            if end2 <= from || base >= to {
                base = end2;
                continue;
            }
            if from <= base && end2 <= to {
                sum = sum.saturating_add(own(&n2.stats));
                base = end2;
                continue;
            }
            for n1 in &n2.items {
                let end1 = base + n1.stats.tiles;
                if end1 <= from || base >= to {
                    base = end1;
                    continue;
                }
                if from <= base && end1 <= to {
                    sum = sum.saturating_add(own(&n1.stats));
                    base = end1;
                    continue;
                }
                for leaf in &n1.items {
                    let end0 = base + leaf.stats.tiles;
                    if end0 <= from || base >= to {
                        base = end0;
                        continue;
                    }
                    if from <= base && end0 <= to {
                        sum = sum.saturating_add(own(&leaf.stats));
                        base = end0;
                        continue;
                    }
                    for rec in &leaf.items {
                        if base >= from && base < to {
                            sum = sum.saturating_add(own(&rec.cached_stats));
                        }
                        base += 1;
                    }
                }
            }
        }
        sum
    }

    pub(crate) fn list_span_for_marker(
        &self,
        tile_idx: usize,
        center_rec: &BlockRecord,
        list_depth: usize,
        marker: u8,
    ) -> Option<OuterListSpan> {
        let (start_tile, start_item_idx) =
            self.find_list_start(tile_idx, center_rec, list_depth, marker);
        self.eval_list_from(start_tile, start_item_idx, list_depth, marker)
    }

    /// Single-pass reverse `O(log B)` descent finding `(start_tile, start_item_idx)` of `(list_depth, marker)`.
    fn find_list_start(
        &self,
        from_tile: usize,
        center_rec: &BlockRecord,
        list_depth: usize,
        marker: u8,
    ) -> (usize, usize) {
        let (broken_left, first_start) = rec_list_first_start(center_rec, list_depth, marker);
        if broken_left {
            return (from_tile, first_start.unwrap_or(0));
        }

        let d_u16 = clamp_depth(list_depth);
        let mut cur = from_tile;
        let mut cur_entry_open = center_rec.entry_state.containers.len() > list_depth;
        if cur == 0 {
            return (0, 0);
        }

        let mut total = self.stats.tiles;
        for n2 in self.roots.iter().rev() {
            let start2 = total - n2.stats.tiles;
            if start2 >= cur {
                total = start2;
                continue;
            }
            if total == cur && can_skip_list_left(&n2.stats, d_u16, marker, &mut cur_entry_open) {
                cur = start2;
                total = start2;
                if cur == 0 {
                    return (0, 0);
                }
                continue;
            }
            let mut t1 = total;
            for n1 in n2.items.iter().rev() {
                let start1 = t1 - n1.stats.tiles;
                if start1 >= cur {
                    t1 = start1;
                    continue;
                }
                if t1 == cur && can_skip_list_left(&n1.stats, d_u16, marker, &mut cur_entry_open) {
                    cur = start1;
                    t1 = start1;
                    if cur == 0 {
                        return (0, 0);
                    }
                    continue;
                }
                let mut t0 = t1;
                for leaf in n1.items.iter().rev() {
                    let start0 = t0 - leaf.stats.tiles;
                    if start0 >= cur {
                        t0 = start0;
                        continue;
                    }
                    if t0 == cur
                        && can_skip_list_left(&leaf.stats, d_u16, marker, &mut cur_entry_open)
                    {
                        cur = start0;
                        t0 = start0;
                        if cur == 0 {
                            return (0, 0);
                        }
                        continue;
                    }
                    let mut r_idx = t0;
                    for rec in leaf.items.iter().rev() {
                        r_idx -= 1;
                        if r_idx >= cur {
                            continue;
                        }
                        if cur_entry_open {
                            if rec.kept_depth > list_depth {
                                cur = r_idx;
                                cur_entry_open = true;
                                continue;
                            }
                            let (r_broken, r_start) =
                                rec_list_suffix_start(rec, list_depth, marker);
                            if r_broken {
                                return (r_idx, r_start.unwrap_or(0));
                            }
                            cur = r_idx;
                            cur_entry_open = rec.entry_state.containers.len() > list_depth;
                        } else {
                            if rec.exit_state.containers.len() != list_depth {
                                return (cur, 0);
                            }
                            if rec.rel_items.is_empty() {
                                if rec.kept_depth < list_depth {
                                    return (cur, 0);
                                }
                                cur = r_idx;
                                cur_entry_open = rec.entry_state.containers.len() > list_depth;
                                continue;
                            }
                            if !rec_ends_with_list_item(rec, list_depth, marker) {
                                return (cur, 0);
                            }
                            let (r_broken, r_start) =
                                rec_list_suffix_start(rec, list_depth, marker);
                            if r_broken {
                                return match r_start {
                                    Some(idx) => (r_idx, idx),
                                    None => (cur, 0),
                                };
                            }
                            cur = r_idx;
                            cur_entry_open = rec.entry_state.containers.len() > list_depth;
                        }
                    }
                    t0 = start0;
                }
                t1 = start1;
            }
            total = start2;
        }
        (cur, 0)
    }

    /// Single-pass forward `O(log B)` evaluation from `(start_tile, start_item_idx)` to the end of the `List`.
    #[allow(clippy::too_many_lines)]
    fn eval_list_from(
        &self,
        start_tile: usize,
        start_item_idx: usize,
        list_depth: usize,
        marker: u8,
    ) -> Option<OuterListSpan> {
        let d_u16 = clamp_depth(list_depth);
        let mut st = ListEvalState {
            head_owner: None,
            list_start: 0,
            list_end: 0,
            last_tile: start_tile,
            loose: false,
            last_tail_blank: false,
            open_item_blank: false,
            open_item_loose: false,
            in_open_item: false,
            prev_quotes: None,
            started: false,
        };

        let mut base = 0usize;
        let mut byte_pos = 0usize;

        for n2 in &self.roots {
            let end2 = base + n2.stats.tiles;
            if end2 <= start_tile {
                base = end2;
                byte_pos += n2.stats.bytes;
                continue;
            }
            if st.started
                && base > start_tile
                && skip_list_eval(&n2.stats, byte_pos, end2, d_u16, marker, &mut st)
            {
                base = end2;
                byte_pos += n2.stats.bytes;
                continue;
            }
            for n1 in &n2.items {
                let end1 = base + n1.stats.tiles;
                if end1 <= start_tile {
                    base = end1;
                    byte_pos += n1.stats.bytes;
                    continue;
                }
                if st.started
                    && base > start_tile
                    && skip_list_eval(&n1.stats, byte_pos, end1, d_u16, marker, &mut st)
                {
                    base = end1;
                    byte_pos += n1.stats.bytes;
                    continue;
                }
                for leaf in &n1.items {
                    let end0 = base + leaf.stats.tiles;
                    if end0 <= start_tile {
                        base = end0;
                        byte_pos += leaf.stats.bytes;
                        continue;
                    }
                    if st.started
                        && base > start_tile
                        && skip_list_eval(&leaf.stats, byte_pos, end0, d_u16, marker, &mut st)
                    {
                        base = end0;
                        byte_pos += leaf.stats.bytes;
                        continue;
                    }
                    for rec in &leaf.items {
                        if base < start_tile {
                            base += 1;
                            byte_pos += rec.tile_bytes;
                            continue;
                        }
                        let skip_items = if base == start_tile {
                            start_item_idx
                        } else {
                            0
                        };
                        if !advance_list_eval_rec(
                            rec, base, byte_pos, skip_items, list_depth, marker, &mut st,
                        ) {
                            return st.finish(start_tile, start_item_idx);
                        }
                        base += 1;
                        byte_pos += rec.tile_bytes;
                    }
                }
            }
        }

        st.finish(start_tile, start_item_idx)
    }

    /// Query the enclosing multi-tile `CodeFenced` block around `tile_idx` in `O(log B)`, if any.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn outer_code_span(&self, tile_idx: usize) -> Option<(OwnerId, usize, usize, Bounds)> {
        let (_, center_rec) = self.tile_at(tile_idx)?;
        let (start_tile, code_depth) = if matches!(center_rec.entry_state.flow, FlowState::Fence(_))
        {
            let d = center_rec.entry_state.containers.len();
            let s = self.find_code_start_tile(tile_idx, clamp_depth(d));
            (s, d)
        } else if matches!(center_rec.exit_state.flow, FlowState::Fence(_)) {
            (tile_idx, center_rec.exit_state.containers.len())
        } else {
            return None;
        };

        let d_u16 = clamp_depth(code_depth);
        let mut head_owner: Option<OwnerId> = None;
        let mut code_start = 0usize;
        let mut code_end = 0usize;
        let mut end_tile = start_tile;
        let mut started = false;
        let mut base = 0usize;
        let mut byte_pos = 0usize;

        for n2 in &self.roots {
            let end2 = base + n2.stats.tiles;
            if end2 <= start_tile {
                base = end2;
                byte_pos += n2.stats.bytes;
                continue;
            }
            if started && base > start_tile && n2.stats.all_open_code && n2.stats.min_depth == d_u16
            {
                if let Some(re) = self.subtree_tail_end_n2(n2, byte_pos, TopScanMode::OpenCode) {
                    code_end = re.max(code_start);
                }
                end_tile = end2 - 1;
                base = end2;
                byte_pos += n2.stats.bytes;
                continue;
            }
            for n1 in &n2.items {
                let end1 = base + n1.stats.tiles;
                if end1 <= start_tile {
                    base = end1;
                    byte_pos += n1.stats.bytes;
                    continue;
                }
                if started
                    && base > start_tile
                    && n1.stats.all_open_code
                    && n1.stats.min_depth == d_u16
                {
                    if let Some(re) = self.subtree_tail_end_n1(n1, byte_pos, TopScanMode::OpenCode)
                    {
                        code_end = re.max(code_start);
                    }
                    end_tile = end1 - 1;
                    base = end1;
                    byte_pos += n1.stats.bytes;
                    continue;
                }
                for leaf in &n1.items {
                    let end0 = base + leaf.stats.tiles;
                    if end0 <= start_tile {
                        base = end0;
                        byte_pos += leaf.stats.bytes;
                        continue;
                    }
                    if started
                        && base > start_tile
                        && leaf.stats.all_open_code
                        && leaf.stats.min_depth == d_u16
                    {
                        if let Some(re) =
                            self.subtree_tail_end_leaf(leaf, byte_pos, TopScanMode::OpenCode)
                        {
                            code_end = re.max(code_start);
                        }
                        end_tile = end0 - 1;
                        base = end0;
                        byte_pos += leaf.stats.bytes;
                        continue;
                    }
                    for rec in &leaf.items {
                        if base < start_tile {
                            base += 1;
                            byte_pos += rec.tile_bytes;
                            continue;
                        }
                        if base == start_tile {
                            let mut cur_d = rec.entry_state.containers.len();
                            for item in rec.rel_items.iter() {
                                match item {
                                    TileItem::Open(_) => cur_d += 1,
                                    TileItem::Close(_) => cur_d = cur_d.saturating_sub(1),
                                    TileItem::Node(TileNode::CodeFencedStart {
                                        rel_span,
                                        finishes: false,
                                        ..
                                    }) if cur_d == code_depth => {
                                        head_owner = Some(rec.owner_id);
                                        code_start = byte_pos + rel_span.start;
                                        code_end = byte_pos + rel_span.end;
                                        started = true;
                                    }
                                    _ => {}
                                }
                            }
                            if !started {
                                return None;
                            }
                        } else {
                            let mut cur_d = rec.entry_state.containers.len();
                            for item in rec.rel_items.iter() {
                                match item {
                                    TileItem::Open(_) => cur_d += 1,
                                    TileItem::Close(_) => {
                                        cur_d = cur_d.saturating_sub(1);
                                        if cur_d < code_depth {
                                            return head_owner.map(|ho| {
                                                (
                                                    ho,
                                                    start_tile,
                                                    end_tile,
                                                    Bounds::new(code_start, code_end),
                                                )
                                            });
                                        }
                                    }
                                    TileItem::Node(TileNode::CodeFencedPiece {
                                        rel_end,
                                        finishes,
                                        ..
                                    }) if cur_d == code_depth => {
                                        end_tile = base;
                                        if let Some(re) = rel_end {
                                            code_end = (byte_pos + *re).max(code_start);
                                        }
                                        if *finishes {
                                            return head_owner.map(|ho| {
                                                (
                                                    ho,
                                                    start_tile,
                                                    end_tile,
                                                    Bounds::new(code_start, code_end),
                                                )
                                            });
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        base += 1;
                        byte_pos += rec.tile_bytes;
                    }
                }
            }
        }
        head_owner.map(|ho| (ho, start_tile, end_tile, Bounds::new(code_start, code_end)))
    }

    fn find_code_start_tile(&self, from_tile: usize, d_u16: u16) -> usize {
        let mut cur = from_tile;
        let mut total = self.stats.tiles;
        for n2 in self.roots.iter().rev() {
            let start2 = total - n2.stats.tiles;
            if start2 >= cur {
                total = start2;
                continue;
            }
            if total == cur && n2.stats.all_open_code && n2.stats.min_depth == d_u16 {
                cur = start2;
                total = start2;
                continue;
            }
            let mut t1 = total;
            for n1 in n2.items.iter().rev() {
                let start1 = t1 - n1.stats.tiles;
                if start1 >= cur {
                    t1 = start1;
                    continue;
                }
                if t1 == cur && n1.stats.all_open_code && n1.stats.min_depth == d_u16 {
                    cur = start1;
                    t1 = start1;
                    continue;
                }
                let mut t0 = t1;
                for leaf in n1.items.iter().rev() {
                    let start0 = t0 - leaf.stats.tiles;
                    if start0 >= cur {
                        t0 = start0;
                        continue;
                    }
                    if t0 == cur && leaf.stats.all_open_code && leaf.stats.min_depth == d_u16 {
                        cur = start0;
                        t0 = start0;
                        continue;
                    }
                    let mut r_idx = t0;
                    for rec in leaf.items.iter().rev() {
                        r_idx -= 1;
                        if r_idx >= cur {
                            continue;
                        }
                        if matches!(rec.entry_state.flow, FlowState::Fence(_))
                            && rec.kept_depth == usize::from(d_u16)
                            && matches!(rec.exit_state.flow, FlowState::Fence(_))
                            && !rec.rel_items.iter().any(|it| {
                                matches!(it, TileItem::Node(TileNode::CodeFencedStart { .. }))
                            })
                        {
                            cur = r_idx;
                        } else {
                            return r_idx;
                        }
                    }
                    t0 = start0;
                }
                t1 = start1;
            }
            total = start2;
        }
        cur.saturating_sub(1)
    }

    /// The tile where a multi-tile table of `tile_idx` starts, and the depth
    /// of its scope: the table that is open where the tile ends when
    /// `exits`, otherwise the one that is open where it starts. One tile
    /// can hold the last row of a table and the first rows of the next.
    fn table_first(&self, tile_idx: usize, exits: bool) -> Option<(usize, usize)> {
        let (_, rec) = self.tile_at(tile_idx)?;
        let enters = matches!(rec.entry_state.flow, FlowState::Table { .. });
        let leaves = matches!(rec.exit_state.flow, FlowState::Table { .. });
        let depth = if exits {
            rec.exit_state.containers.len()
        } else {
            rec.entry_state.containers.len()
        };
        if exits {
            if !leaves {
                return None;
            }
            let mut level = rec.entry_state.containers.len();
            let mut starts = false;
            for item in rec.rel_items.iter() {
                match item {
                    TileItem::Open(_) => level += 1,
                    TileItem::Close(_) => level = level.saturating_sub(1),
                    TileItem::Node(TileNode::TableStart { .. }) if level == depth => starts = true,
                    _ => {}
                }
            }
            if starts || !enters {
                return Some((tile_idx, depth));
            }
        } else if !enters {
            return None;
        }
        Some((
            self.find_table_start_tile(tile_idx, clamp_depth(depth)),
            depth,
        ))
    }

    /// Query the enclosing multi-tile `Table`'s `(head_tile, head_owner, columns)` around `tile_idx` in `O(log B)`.
    /// The table is the one `table_first` names.
    #[must_use]
    pub fn table_head_at(&self, tile_idx: usize, exits: bool) -> Option<(usize, OwnerId, &[Flow])> {
        let (head_tile, table_depth) = self.table_first(tile_idx, exits)?;
        let (_, head_rec) = self.tile_at(head_tile)?;
        let mut cur_d = head_rec.entry_state.containers.len();
        let mut cols_found: Option<&[Flow]> = None;
        for item in head_rec.rel_items.iter() {
            match item {
                TileItem::Open(_) => cur_d += 1,
                TileItem::Close(_) => cur_d = cur_d.saturating_sub(1),
                TileItem::Node(TileNode::TableStart { columns, .. }) if cur_d == table_depth => {
                    cols_found = Some(columns.as_slice());
                }
                _ => {}
            }
        }
        cols_found.map(|cols| (head_tile, head_rec.owner_id, cols))
    }

    fn find_table_start_tile(&self, from_tile: usize, d_u16: u16) -> usize {
        let mut cur = from_tile;
        let mut total = self.stats.tiles;
        for n2 in self.roots.iter().rev() {
            let start2 = total - n2.stats.tiles;
            if start2 >= cur {
                total = start2;
                continue;
            }
            if total == cur && n2.stats.all_table_rows && n2.stats.min_depth == d_u16 {
                cur = start2;
                total = start2;
                continue;
            }
            let mut t1 = total;
            for n1 in n2.items.iter().rev() {
                let start1 = t1 - n1.stats.tiles;
                if start1 >= cur {
                    t1 = start1;
                    continue;
                }
                if t1 == cur && n1.stats.all_table_rows && n1.stats.min_depth == d_u16 {
                    cur = start1;
                    t1 = start1;
                    continue;
                }
                let mut t0 = t1;
                for leaf in n1.items.iter().rev() {
                    let start0 = t0 - leaf.stats.tiles;
                    if start0 >= cur {
                        t0 = start0;
                        continue;
                    }
                    if t0 == cur && leaf.stats.all_table_rows && leaf.stats.min_depth == d_u16 {
                        cur = start0;
                        t0 = start0;
                        continue;
                    }
                    let mut r_idx = t0;
                    for rec in leaf.items.iter().rev() {
                        r_idx -= 1;
                        if r_idx >= cur {
                            continue;
                        }
                        if matches!(rec.entry_state.flow, FlowState::Table { .. })
                            && rec.kept_depth == usize::from(d_u16)
                            && matches!(rec.exit_state.flow, FlowState::Table { .. })
                            && !rec
                                .rel_items
                                .iter()
                                .any(|it| matches!(it, TileItem::Node(TileNode::TableStart { .. })))
                        {
                            cur = r_idx;
                        } else {
                            return r_idx;
                        }
                    }
                    t0 = start0;
                }
                t1 = start1;
            }
            total = start2;
        }
        cur.saturating_sub(1)
    }

    /// Query the full span of a multi-tile `Table` around `tile_idx` in `O(log B)`.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn outer_table_span(
        &self,
        tile_idx: usize,
        exits: bool,
    ) -> Option<(OwnerId, usize, usize, Bounds)> {
        let (head_tile, table_depth) = self.table_first(tile_idx, exits)?;
        let d_u16 = clamp_depth(table_depth);

        let mut head_owner: Option<OwnerId> = None;
        let mut t_start = 0usize;
        let mut t_end = 0usize;
        let mut end_tile = head_tile;
        let mut prev_quotes: Option<u16> = None;
        let mut started = false;
        let mut base = 0usize;
        let mut byte_pos = 0usize;

        for n2 in &self.roots {
            let end2 = base + n2.stats.tiles;
            if end2 <= head_tile {
                base = end2;
                byte_pos += n2.stats.bytes;
                continue;
            }
            if started && base > head_tile && n2.stats.all_table_rows && n2.stats.min_depth == d_u16
            {
                if let Some(re) = self.subtree_tail_end_n2(n2, byte_pos, TopScanMode::ClosedTable) {
                    t_end = t_end.max(re);
                }
                prev_quotes = n2.stats.last_tail_quotes;
                end_tile = end2 - 1;
                base = end2;
                byte_pos += n2.stats.bytes;
                continue;
            }
            for n1 in &n2.items {
                let end1 = base + n1.stats.tiles;
                if end1 <= head_tile {
                    base = end1;
                    byte_pos += n1.stats.bytes;
                    continue;
                }
                if started
                    && base > head_tile
                    && n1.stats.all_table_rows
                    && n1.stats.min_depth == d_u16
                {
                    if let Some(re) =
                        self.subtree_tail_end_n1(n1, byte_pos, TopScanMode::ClosedTable)
                    {
                        t_end = t_end.max(re);
                    }
                    prev_quotes = n1.stats.last_tail_quotes;
                    end_tile = end1 - 1;
                    base = end1;
                    byte_pos += n1.stats.bytes;
                    continue;
                }
                for leaf in &n1.items {
                    let end0 = base + leaf.stats.tiles;
                    if end0 <= head_tile {
                        base = end0;
                        byte_pos += leaf.stats.bytes;
                        continue;
                    }
                    if started
                        && base > head_tile
                        && leaf.stats.all_table_rows
                        && leaf.stats.min_depth == d_u16
                    {
                        if let Some(re) =
                            self.subtree_tail_end_leaf(leaf, byte_pos, TopScanMode::ClosedTable)
                        {
                            t_end = t_end.max(re);
                        }
                        prev_quotes = leaf.stats.last_tail_quotes;
                        end_tile = end0 - 1;
                        base = end0;
                        byte_pos += leaf.stats.bytes;
                        continue;
                    }
                    for rec in &leaf.items {
                        if base < head_tile {
                            base += 1;
                            byte_pos += rec.tile_bytes;
                            continue;
                        }
                        if base == head_tile {
                            let mut cur_d = rec.entry_state.containers.len();
                            for item in rec.rel_items.iter() {
                                match item {
                                    TileItem::Open(_) => cur_d += 1,
                                    TileItem::Close(_) => cur_d = cur_d.saturating_sub(1),
                                    TileItem::Node(TileNode::TableStart {
                                        rel_span, rows, ..
                                    }) if cur_d == table_depth => {
                                        let r_end = rows
                                            .last()
                                            .map_or(rel_span.end, Node::end)
                                            .max(rel_span.end);
                                        head_owner = Some(rec.owner_id);
                                        t_start = byte_pos + rel_span.start;
                                        t_end = byte_pos + r_end;
                                        started = true;
                                    }
                                    _ => {}
                                }
                            }
                            if !started {
                                return None;
                            }
                        } else {
                            if rec.entry_state.containers.len() != table_depth {
                                return head_owner.map(|ho| {
                                    (ho, head_tile, end_tile, Bounds::new(t_start, t_end))
                                });
                            }
                            let mut cur_d = rec.entry_state.containers.len();
                            for item in rec.rel_items.iter() {
                                match item {
                                    TileItem::ItemStep { .. } => {}
                                    TileItem::Node(TileNode::TableRow { node })
                                        if cur_d == table_depth =>
                                    {
                                        t_end = t_end.max(byte_pos + node.span.end);
                                        end_tile = base;
                                        prev_quotes = None;
                                    }
                                    TileItem::Node(TileNode::AnchorLine {
                                        rel_id_span,
                                        quotes_before,
                                        local_blank_before,
                                        ..
                                    }) if cur_d == table_depth => {
                                        let ok = local_blank_before.unwrap_or_else(|| {
                                            prev_quotes.is_some_and(|pq| pq <= *quotes_before)
                                        });
                                        if ok {
                                            t_end = (byte_pos + rel_id_span.end).max(t_start);
                                            end_tile = base;
                                        }
                                        return head_owner.map(|ho| {
                                            (ho, head_tile, end_tile, Bounds::new(t_start, t_end))
                                        });
                                    }
                                    _ => {
                                        let _ = &mut cur_d;
                                        return head_owner.map(|ho| {
                                            (ho, head_tile, end_tile, Bounds::new(t_start, t_end))
                                        });
                                    }
                                }
                            }
                        }
                        prev_quotes = rec.tail_blank_quotes;
                        base += 1;
                        byte_pos += rec.tile_bytes;
                    }
                }
            }
        }
        head_owner.map(|ho| (ho, head_tile, end_tile, Bounds::new(t_start, t_end)))
    }

    /// Replace a single tile at `tile_idx` in `O(log B)`, sharing all sibling subtrees.
    #[must_use]
    pub fn replace_tile(&self, tile_idx: usize, replacement: &Arc<BlockRecord>) -> Self {
        let mut rem = tile_idx;
        let mut new_roots = Vec::with_capacity(self.roots.len());
        for n2 in &self.roots {
            if rem >= n2.stats.tiles {
                rem -= n2.stats.tiles;
                new_roots.push(Arc::clone(n2));
                continue;
            }
            let mut rem1 = rem;
            let mut new_n1 = Vec::with_capacity(n2.items.len());
            for n1 in &n2.items {
                if rem1 >= n1.stats.tiles {
                    rem1 -= n1.stats.tiles;
                    new_n1.push(Arc::clone(n1));
                    continue;
                }
                let mut rem0 = rem1;
                let mut new_leaves = Vec::with_capacity(n1.items.len());
                for leaf in &n1.items {
                    if rem0 >= leaf.stats.tiles {
                        rem0 -= leaf.stats.tiles;
                        new_leaves.push(Arc::clone(leaf));
                        continue;
                    }
                    let mut items = leaf.items.clone();
                    items[rem0] = Arc::clone(replacement);
                    new_leaves.push(BlockLeaf::new(items));
                    rem0 = usize::MAX / 2;
                }
                new_n1.push(BlockNode1::new(new_leaves));
                rem1 = usize::MAX / 2;
            }
            new_roots.push(BlockNode2::new(new_n1));
            rem = usize::MAX / 2;
        }
        Self::from_roots(new_roots)
    }

    /// Collect untouched tile sub-range `[start_tile, end_tile)` into `out_n1` in `O(log B)`
    /// without visiting individual `BlockRecord`s inside interior subtrees!
    pub(crate) fn collect_tile_range(
        &self,
        start_tile: usize,
        end_tile: usize,
        out_n1: &mut Vec<Arc<BlockPiece>>,
    ) {
        if start_tile >= end_tile || start_tile >= self.stats.tiles {
            return;
        }
        let limit = end_tile.min(self.stats.tiles);
        let mut cur = 0usize;
        for n2 in &self.roots {
            let n2_end = cur + n2.stats.tiles;
            if n2_end <= start_tile {
                cur = n2_end;
                continue;
            }
            if cur >= limit {
                break;
            }
            for n1 in &n2.items {
                let n1_end = cur + n1.stats.tiles;
                if n1_end <= start_tile {
                    cur = n1_end;
                    continue;
                }
                if cur >= limit {
                    break;
                }
                if cur >= start_tile && n1_end <= limit {
                    out_n1.push(Arc::new(BlockPiece::Node1(Arc::clone(n1))));
                    cur = n1_end;
                    continue;
                }
                for leaf in &n1.items {
                    let l_end = cur + leaf.stats.tiles;
                    if l_end <= start_tile {
                        cur = l_end;
                        continue;
                    }
                    if cur >= limit {
                        break;
                    }
                    if cur >= start_tile && l_end <= limit {
                        out_n1.push(Arc::new(BlockPiece::Leaf(Arc::clone(leaf))));
                    } else {
                        let from = start_tile.saturating_sub(cur);
                        let to = (limit - cur).min(leaf.items.len());
                        out_n1.push(Arc::new(BlockPiece::Records(leaf.items[from..to].to_vec())));
                    }
                    cur = l_end;
                }
            }
        }
    }

    /// Rebuild a balanced `BlockTree` from spliced pieces in `O(pieces)`.
    pub(crate) fn assemble(pieces: Vec<Arc<BlockPiece>>) -> Self {
        let mut n1_out: Vec<Arc<BlockNode1>> = Vec::new();
        let mut leaf_held: Vec<Arc<BlockLeaf>> = Vec::new();
        let mut rec_held: Vec<Arc<BlockRecord>> = Vec::new();

        let flush_recs = |rec_held: &mut Vec<Arc<BlockRecord>>,
                          leaf_held: &mut Vec<Arc<BlockLeaf>>| {
            if rec_held.is_empty() {
                return;
            }
            let recs = core::mem::take(rec_held);
            for chunk in recs.chunks(BLOCK_FANOUT) {
                leaf_held.push(BlockLeaf::new(chunk.to_vec()));
            }
        };
        let flush_leaves = |leaf_held: &mut Vec<Arc<BlockLeaf>>,
                            n1_out: &mut Vec<Arc<BlockNode1>>| {
            if leaf_held.is_empty() {
                return;
            }
            let leaves = core::mem::take(leaf_held);
            for chunk in leaves.chunks(BLOCK_FANOUT) {
                n1_out.push(BlockNode1::new(chunk.to_vec()));
            }
        };

        for piece in pieces {
            match piece.as_ref() {
                BlockPiece::Node1(n1) => {
                    flush_recs(&mut rec_held, &mut leaf_held);
                    if n1.items.len() >= BLOCK_FANOUT / 4 && leaf_held.is_empty() {
                        n1_out.push(Arc::clone(n1));
                    } else {
                        leaf_held.extend(n1.items.iter().cloned());
                        while leaf_held.len() >= BLOCK_FANOUT {
                            let rest = leaf_held.split_off(BLOCK_FANOUT);
                            n1_out.push(BlockNode1::new(leaf_held));
                            leaf_held = rest;
                        }
                    }
                }
                BlockPiece::Leaf(leaf) => {
                    if leaf.items.len() >= BLOCK_FANOUT / 4 && rec_held.is_empty() {
                        leaf_held.push(Arc::clone(leaf));
                        if leaf_held.len() >= BLOCK_FANOUT {
                            let rest = leaf_held.split_off(BLOCK_FANOUT);
                            n1_out.push(BlockNode1::new(leaf_held));
                            leaf_held = rest;
                        }
                    } else {
                        rec_held.extend(leaf.items.iter().cloned());
                        while rec_held.len() >= BLOCK_FANOUT {
                            let rest = rec_held.split_off(BLOCK_FANOUT);
                            leaf_held.push(BlockLeaf::new(rec_held));
                            rec_held = rest;
                        }
                    }
                }
                BlockPiece::Records(recs) => {
                    rec_held.extend(recs.iter().cloned());
                    while rec_held.len() >= BLOCK_FANOUT {
                        let rest = rec_held.split_off(BLOCK_FANOUT);
                        leaf_held.push(BlockLeaf::new(rec_held));
                        rec_held = rest;
                    }
                }
            }
        }
        flush_recs(&mut rec_held, &mut leaf_held);
        flush_leaves(&mut leaf_held, &mut n1_out);

        let mut roots = Vec::with_capacity(n1_out.len().div_ceil(BLOCK_FANOUT));
        for chunk in n1_out.chunks(BLOCK_FANOUT) {
            roots.push(BlockNode2::new(chunk.to_vec()));
        }
        Self::from_roots(roots)
    }

    /// Iterate all `(tile_start_byte, &Arc<BlockRecord>)` pairs in document order.
    #[must_use]
    pub fn iter_tiles(&self) -> Vec<(usize, &Arc<BlockRecord>)> {
        let mut out = Vec::with_capacity(self.stats.tiles);
        let mut pos = 0usize;
        for n2 in &self.roots {
            for n1 in &n2.items {
                for leaf in &n1.items {
                    for rec in &leaf.items {
                        out.push((pos, rec));
                        pos += rec.tile_bytes;
                    }
                }
            }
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
        stack.push(ScopeFrame::new(FrameKind::Root, self.stats.top_blocks));

        for n2 in &self.roots {
            for n1 in &n2.items {
                for leaf in &n1.items {
                    for rec in &leaf.items {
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
                                            prior_items,
                                        } => {
                                            parent.flush_non_def_list(&mut node_count);
                                            let term = clone_vec_shifted(
                                                rel_term,
                                                byte_pos,
                                                &mut node_count,
                                            );
                                            let mut p_out = Vec::with_capacity(prior_items.len());
                                            for body_vec in prior_items {
                                                p_out.push(clone_vec_shifted(
                                                    body_vec,
                                                    byte_pos,
                                                    &mut node_count,
                                                ));
                                            }
                                            stack.push(ScopeFrame::new(
                                                FrameKind::Definition {
                                                    abs_start: byte_pos + *rel_start,
                                                    abs_min_end: byte_pos + *rel_min_end,
                                                    term,
                                                    compact: *compact,
                                                    prior_items: p_out,
                                                },
                                                4,
                                            ));
                                        }
                                        OpenHead::PeerDefBody { rel_min_end } => {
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
                                        finalize_closed_frame(
                                            finished,
                                            *ct,
                                            byte_pos,
                                            parent,
                                            &mut node_count,
                                        );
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
                                        TileNode::PeerDefBody { rel_end, content } => {
                                            let shifted_body = clone_vec_shifted(
                                                content,
                                                byte_pos,
                                                &mut node_count,
                                            );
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
                                                Bounds::new(
                                                    byte_pos + rel_span.start,
                                                    byte_pos + rel_span.end,
                                                ),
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
                                            let blank_ok =
                                                local_blank_before.unwrap_or_else(|| {
                                                    byte_pos > 0
                                                        && prev_tile_quotes
                                                            .is_some_and(|pq| pq <= *quotes_before)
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
                }
            }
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

#[derive(Clone, Copy, Eq, PartialEq)]
enum TopScanMode {
    None,
    Done,
    OpenContainer {
        unanchored_callout: bool,
        list_marker: Option<u8>,
        is_def: bool,
    },
    OpenDef {
        abs_min_end: usize,
    },
    ClosedAnchorable,
    ClosedList {
        marker: u8,
        unanchored: bool,
    },
    ClosedDefList,
    ClosedTable,
    OpenCode,
}

fn skip_top_subtree(
    stats: &BlockStats,
    subtree_byte: usize,
    found_end: &mut usize,
    mode: &mut TopScanMode,
) -> bool {
    match *mode {
        TopScanMode::OpenContainer {
            list_marker: None, ..
        }
        | TopScanMode::OpenDef { .. } => !stats.touches_top,
        TopScanMode::OpenContainer {
            list_marker: Some(m),
            ..
        } => {
            if !stats.touches_top {
                return true;
            }
            if stats.entry_depth > 0 && stats.list_run.uniform == Some((0, m)) {
                if stats.list_run.has_closed_end {
                    *found_end = subtree_byte + stats.list_run.last_rel_end;
                }
                *mode = if stats.exit_depth == 0 {
                    TopScanMode::ClosedList {
                        marker: m,
                        unanchored: true,
                    }
                } else {
                    TopScanMode::OpenContainer {
                        unanchored_callout: false,
                        list_marker: Some(m),
                        is_def: false,
                    }
                };
                return true;
            }
            false
        }
        TopScanMode::ClosedList { marker: m, .. } => {
            if stats.entry_depth == 0 && stats.list_run.uniform == Some((0, m)) {
                if stats.list_run.has_closed_end {
                    *found_end = subtree_byte + stats.list_run.last_rel_end;
                }
                *mode = if stats.exit_depth == 0 {
                    TopScanMode::ClosedList {
                        marker: m,
                        unanchored: true,
                    }
                } else {
                    TopScanMode::OpenContainer {
                        unanchored_callout: false,
                        list_marker: Some(m),
                        is_def: false,
                    }
                };
                return true;
            }
            false
        }
        TopScanMode::ClosedDefList => stats.uniform_top_def_list,
        TopScanMode::ClosedTable => stats.all_table_rows && stats.min_depth == 0,
        TopScanMode::OpenCode => stats.all_open_code && stats.min_depth == 0,
        _ => false,
    }
}

#[allow(clippy::too_many_lines)]
fn advance_top_mode_on_rec(
    rec: &BlockRecord,
    rec_byte: usize,
    found_start: usize,
    found_end: &mut usize,
    mode: &mut TopScanMode,
    mut prev_quotes: Option<u16>,
) -> bool {
    let mut cur_d = rec.entry_state.containers.len();
    for item in rec.rel_items.iter() {
        match item {
            TileItem::Open(oh) => {
                if cur_d == 0 {
                    match (*mode, oh) {
                        (
                            TopScanMode::ClosedList { marker, .. },
                            OpenHead::ListItem { marker: m2, .. },
                        ) if marker == *m2 => {
                            *mode = TopScanMode::OpenContainer {
                                unanchored_callout: false,
                                list_marker: Some(marker),
                                is_def: false,
                            };
                        }
                        (
                            TopScanMode::ClosedDefList,
                            OpenHead::Definition { rel_min_end, .. }
                            | OpenHead::PeerDefBody { rel_min_end },
                        ) => {
                            *mode = TopScanMode::OpenDef {
                                abs_min_end: rec_byte + *rel_min_end,
                            };
                        }
                        _ => {
                            *mode = TopScanMode::Done;
                            return false;
                        }
                    }
                }
                cur_d += 1;
            }
            TileItem::Close(ct) => {
                cur_d = cur_d.saturating_sub(1);
                if cur_d == 0 {
                    match (*mode, ct) {
                        (
                            TopScanMode::OpenContainer {
                                unanchored_callout,
                                list_marker: None,
                                is_def: false,
                            },
                            CloseTail::Callout { rel_end }
                            | CloseTail::Directive { rel_end }
                            | CloseTail::Footnote { rel_end },
                        ) => {
                            *found_end = rec_byte + *rel_end;
                            *mode = if unanchored_callout {
                                TopScanMode::ClosedAnchorable
                            } else {
                                TopScanMode::Done
                            };
                            prev_quotes = None;
                            if *mode == TopScanMode::Done {
                                return false;
                            }
                        }
                        (
                            TopScanMode::OpenContainer {
                                list_marker: Some(m),
                                ..
                            },
                            CloseTail::ListItem {
                                rel_item_end,
                                rel_list_end,
                                ..
                            },
                        ) => {
                            *found_end = (rec_byte + *rel_item_end).max(rec_byte + *rel_list_end);
                            *mode = TopScanMode::ClosedList {
                                marker: m,
                                unanchored: true,
                            };
                            prev_quotes = None;
                        }
                        (TopScanMode::OpenDef { abs_min_end }, CloseTail::DefBody { rel_end }) => {
                            *found_end = (*found_end).max(abs_min_end).max(rec_byte + *rel_end);
                            *mode = TopScanMode::ClosedDefList;
                            prev_quotes = None;
                        }
                        _ => {
                            *mode = TopScanMode::Done;
                            return false;
                        }
                    }
                } else if cur_d == 1 && matches!(*mode, TopScanMode::OpenDef { .. }) {
                    let child_e = match ct {
                        CloseTail::Callout { rel_end }
                        | CloseTail::Directive { rel_end }
                        | CloseTail::Footnote { rel_end }
                        | CloseTail::DefBody { rel_end } => rec_byte + *rel_end,
                        CloseTail::ListItem {
                            rel_item_end,
                            rel_list_end,
                            ..
                        } => (rec_byte + *rel_item_end).max(rec_byte + *rel_list_end),
                    };
                    *found_end = (*found_end).max(child_e);
                }
            }
            TileItem::Node(tn) => {
                if cur_d == 1 && matches!(*mode, TopScanMode::OpenDef { .. }) {
                    let child_e = match tn {
                        TileNode::Block(n) | TileNode::Definition(n) => rec_byte + n.span.end,
                        TileNode::ListItem {
                            rel_list_end, node, ..
                        } => (rec_byte + node.span.end).max(rec_byte + *rel_list_end),
                        TileNode::PeerDefBody { rel_end, .. } => rec_byte + *rel_end,
                        TileNode::TableStart { rel_span, rows, .. } => {
                            let r_end = rows
                                .last()
                                .map_or(rel_span.end, Node::end)
                                .max(rel_span.end);
                            rec_byte + r_end
                        }
                        TileNode::TableRow { node } => rec_byte + node.span.end,
                        TileNode::CodeFencedStart { rel_span, .. } => rec_byte + rel_span.end,
                        TileNode::CodeFencedPiece { rel_end, .. } => {
                            rel_end.map_or(*found_end, |re| rec_byte + re)
                        }
                        TileNode::AnchorLine {
                            rel_id_span,
                            rel_line_span,
                            ..
                        } => (rec_byte + rel_id_span.end).max(rec_byte + rel_line_span.end),
                    };
                    *found_end = (*found_end).max(child_e);
                } else if cur_d == 0 {
                    match (*mode, tn) {
                        (
                            TopScanMode::ClosedList { marker, .. },
                            TileNode::ListItem {
                                marker: m2,
                                rel_list_end,
                                node,
                                ..
                            },
                        ) if marker == *m2 => {
                            *found_end = (rec_byte + node.span.end).max(rec_byte + *rel_list_end);
                            prev_quotes = None;
                        }
                        (TopScanMode::ClosedDefList, TileNode::Definition(n)) => {
                            *found_end = rec_byte + n.span.end;
                            prev_quotes = None;
                        }
                        (TopScanMode::ClosedDefList, TileNode::PeerDefBody { rel_end, .. }) => {
                            *found_end = (*found_end).max(rec_byte + *rel_end);
                            prev_quotes = None;
                        }
                        (TopScanMode::ClosedTable, TileNode::TableRow { node }) => {
                            *found_end = (*found_end).max(rec_byte + node.span.end);
                            prev_quotes = None;
                        }
                        (
                            TopScanMode::OpenCode,
                            TileNode::CodeFencedPiece {
                                rel_end, finishes, ..
                            },
                        ) => {
                            if let Some(re) = rel_end {
                                *found_end = (rec_byte + *re).max(found_start);
                            }
                            prev_quotes = None;
                            if *finishes {
                                *mode = TopScanMode::Done;
                                return false;
                            }
                        }
                        (
                            TopScanMode::ClosedAnchorable
                            | TopScanMode::ClosedTable
                            | TopScanMode::ClosedList {
                                unanchored: true, ..
                            },
                            TileNode::AnchorLine {
                                rel_id_span,
                                quotes_before,
                                local_blank_before,
                                ..
                            },
                        ) => {
                            let ok = local_blank_before.unwrap_or_else(|| {
                                prev_quotes.is_some_and(|pq| pq <= *quotes_before)
                            });
                            if ok {
                                *found_end = (rec_byte + rel_id_span.end).max(found_start);
                            }
                            *mode = TopScanMode::Done;
                            return false;
                        }
                        _ => {
                            *mode = TopScanMode::Done;
                            return false;
                        }
                    }
                }
            }
            TileItem::ItemStep { .. } => {}
        }
    }
    true
}

fn last_block_end_in_rec(rec: &BlockRecord, rec_byte: usize) -> Option<usize> {
    let mut best: Option<usize> = None;
    for item in rec.rel_items.iter() {
        if let TileItem::Node(tn) = item {
            let e_opt = match tn {
                TileNode::Block(n) | TileNode::Definition(n) => Some(rec_byte + n.span.end),
                TileNode::ListItem {
                    rel_list_end, node, ..
                } => Some((rec_byte + node.span.end).max(rec_byte + *rel_list_end)),
                TileNode::PeerDefBody { rel_end, .. } => Some(rec_byte + *rel_end),
                TileNode::TableStart { rel_span, rows, .. } => {
                    let r_end = rows
                        .last()
                        .map_or(rel_span.end, Node::end)
                        .max(rel_span.end);
                    Some(rec_byte + r_end)
                }
                TileNode::TableRow { node } => Some(rec_byte + node.span.end),
                TileNode::CodeFencedStart { rel_span, .. } => Some(rec_byte + rel_span.end),
                TileNode::CodeFencedPiece { rel_end, .. } => rel_end.map(|re| rec_byte + re),
                TileNode::AnchorLine { rel_line_span, .. } => Some(rec_byte + rel_line_span.end),
            };
            if let Some(e) = e_opt {
                best = Some(best.map_or(e, |b| b.max(e)));
            }
        }
    }
    best
}

fn last_def_end_in_rec(rec: &BlockRecord, rec_byte: usize) -> Option<usize> {
    let mut best: Option<usize> = None;
    for item in rec.rel_items.iter() {
        match item {
            TileItem::Node(TileNode::Definition(n)) => best = Some(rec_byte + n.span.end),
            TileItem::Node(TileNode::PeerDefBody { rel_end, .. })
            | TileItem::Close(CloseTail::DefBody { rel_end }) => {
                best = Some(rec_byte + *rel_end);
            }
            _ => {}
        }
    }
    best
}

fn last_table_end_in_rec(rec: &BlockRecord, rec_byte: usize) -> Option<usize> {
    let mut best: Option<usize> = None;
    for item in rec.rel_items.iter() {
        match item {
            TileItem::Node(TileNode::TableStart { rel_span, rows, .. }) => {
                let r_end = rows
                    .last()
                    .map_or(rel_span.end, Node::end)
                    .max(rel_span.end);
                best = Some(rec_byte + r_end);
            }
            TileItem::Node(TileNode::TableRow { node }) => {
                best = Some(rec_byte + node.span.end);
            }
            _ => {}
        }
    }
    best
}

fn last_code_end_in_rec(rec: &BlockRecord, rec_byte: usize) -> Option<usize> {
    let mut best: Option<usize> = None;
    for item in rec.rel_items.iter() {
        match item {
            TileItem::Node(TileNode::CodeFencedStart { rel_span, .. }) => {
                best = Some(rec_byte + rel_span.end);
            }
            TileItem::Node(TileNode::CodeFencedPiece {
                rel_end: Some(re), ..
            }) => {
                best = Some(rec_byte + *re);
            }
            _ => {}
        }
    }
    best
}

fn find_list_aim(rec: &BlockRecord) -> Option<(usize, u8)> {
    // 1. Check if `rec` itself emits or opens a `ListItem` at `rec.kept_depth`.
    let mut cur_d = rec.entry_state.containers.len();
    for item in rec.rel_items.iter() {
        match item {
            TileItem::Open(OpenHead::ListItem { marker, .. }) if cur_d == rec.kept_depth => {
                return Some((cur_d, *marker));
            }
            TileItem::Open(_) => cur_d += 1,
            TileItem::Close(_) => cur_d = cur_d.saturating_sub(1),
            TileItem::Node(TileNode::ListItem { marker, .. }) if cur_d == rec.kept_depth => {
                return Some((cur_d, *marker));
            }
            TileItem::Node(_) | TileItem::ItemStep { .. } => {}
        }
    }
    // 2. Otherwise check the innermost enclosing `ListItem` in `entry_state.containers`.
    for (d, frame) in rec.entry_state.containers.iter().enumerate().rev() {
        if frame.kind == Container::ListItem {
            return Some((d, frame.marker));
        }
    }
    None
}

fn find_marker_at_depth(rec: &BlockRecord, list_depth: usize) -> Option<u8> {
    let mut cur_d = rec.entry_state.containers.len();
    for item in rec.rel_items.iter() {
        match item {
            TileItem::Open(OpenHead::ListItem { marker, .. }) if cur_d == list_depth => {
                return Some(*marker);
            }
            TileItem::Open(_) => cur_d += 1,
            TileItem::Close(_) => cur_d = cur_d.saturating_sub(1),
            TileItem::Node(TileNode::ListItem { marker, .. }) if cur_d == list_depth => {
                return Some(*marker);
            }
            TileItem::Node(_) | TileItem::ItemStep { .. } => {}
        }
    }
    rec.entry_state
        .containers
        .get(list_depth)
        .filter(|f| f.kind == Container::ListItem)
        .map(|f| f.marker)
}

fn rec_list_first_start(rec: &BlockRecord, list_depth: usize, marker: u8) -> (bool, Option<usize>) {
    let d_in = rec.entry_state.containers.len();
    if d_in > list_depth {
        if let Some(frame) = rec.entry_state.containers.get(list_depth) {
            if frame.kind == Container::ListItem && frame.marker == marker {
                return (false, Some(0));
            }
        }
    }
    let mut cur_d = d_in;
    let mut broken_left = d_in < list_depth;
    for (idx, item) in rec.rel_items.iter().enumerate() {
        match item {
            TileItem::Open(oh) => {
                if cur_d < list_depth {
                    broken_left = true;
                } else if cur_d == list_depth {
                    if matches!(oh, OpenHead::ListItem { marker: m, .. } if *m == marker) {
                        return (broken_left, Some(idx));
                    }
                    broken_left = true;
                }
                cur_d += 1;
            }
            TileItem::Close(ct) => {
                cur_d = cur_d.saturating_sub(1);
                if cur_d < list_depth {
                    broken_left = true;
                } else if cur_d == list_depth {
                    let ok =
                        matches!(ct, CloseTail::ListItem { .. })
                            && rec.entry_state.containers.get(list_depth).is_some_and(|f| {
                                f.kind == Container::ListItem && f.marker == marker
                            });
                    if ok {
                        return (broken_left, Some(0));
                    }
                    broken_left = true;
                }
            }
            TileItem::Node(tn) if cur_d == list_depth => {
                if matches!(tn, TileNode::ListItem { marker: m, .. } if *m == marker) {
                    return (broken_left, Some(idx));
                }
                broken_left = true;
            }
            TileItem::Node(_) | TileItem::ItemStep { .. } => {}
        }
    }
    (broken_left, None)
}

fn rec_list_suffix_start(
    rec: &BlockRecord,
    list_depth: usize,
    marker: u8,
) -> (bool, Option<usize>) {
    let d_in = rec.entry_state.containers.len();
    let mut cur_d = d_in;
    let mut broken_left = d_in < list_depth;
    let mut suffix_start: Option<usize> = if d_in > list_depth
        && rec
            .entry_state
            .containers
            .get(list_depth)
            .is_some_and(|f| f.kind == Container::ListItem && f.marker == marker)
    {
        Some(0)
    } else {
        None
    };

    for (idx, item) in rec.rel_items.iter().enumerate() {
        match item {
            TileItem::Open(oh) => {
                if cur_d < list_depth {
                    broken_left = true;
                    suffix_start = None;
                } else if cur_d == list_depth {
                    if matches!(oh, OpenHead::ListItem { marker: m, .. } if *m == marker) {
                        if suffix_start.is_none() {
                            suffix_start = Some(idx);
                        }
                    } else {
                        broken_left = true;
                        suffix_start = None;
                    }
                }
                cur_d += 1;
            }
            TileItem::Close(ct) => {
                cur_d = cur_d.saturating_sub(1);
                if cur_d < list_depth {
                    broken_left = true;
                    suffix_start = None;
                } else if cur_d == list_depth {
                    let ok =
                        matches!(ct, CloseTail::ListItem { .. })
                            && rec.entry_state.containers.get(list_depth).is_some_and(|f| {
                                f.kind == Container::ListItem && f.marker == marker
                            });
                    if !ok {
                        broken_left = true;
                        suffix_start = None;
                    }
                }
            }
            TileItem::Node(tn) if cur_d == list_depth => {
                if matches!(tn, TileNode::ListItem { marker: m, .. } if *m == marker) {
                    if suffix_start.is_none() {
                        suffix_start = Some(idx);
                    }
                } else {
                    broken_left = true;
                    suffix_start = None;
                }
            }
            TileItem::Node(_) | TileItem::ItemStep { .. } => {}
        }
    }
    (broken_left, suffix_start)
}

fn can_skip_list_left(
    stats: &BlockStats,
    d_u16: u16,
    marker: u8,
    cur_entry_open: &mut bool,
) -> bool {
    if *cur_entry_open {
        if stats.min_depth > d_u16 && stats.exit_depth > d_u16 {
            *cur_entry_open = true;
            return true;
        }
        if stats.min_depth == d_u16
            && stats.exit_depth > d_u16
            && stats.list_run.uniform == Some((d_u16, marker))
        {
            *cur_entry_open = stats.entry_depth > d_u16;
            return true;
        }
        false
    } else if stats.min_depth == d_u16
        && stats.exit_depth == d_u16
        && stats.list_run.uniform == Some((d_u16, marker))
    {
        *cur_entry_open = stats.entry_depth > d_u16;
        true
    } else {
        false
    }
}

fn rec_ends_with_list_item(rec: &BlockRecord, depth: usize, marker: u8) -> bool {
    let mut cur_d = rec.entry_state.containers.len();
    let mut matched = false;
    for item in rec.rel_items.iter() {
        match item {
            TileItem::Open(oh) => {
                if cur_d == depth {
                    matched = matches!(oh, OpenHead::ListItem { marker: m, .. } if *m == marker);
                }
                cur_d += 1;
            }
            TileItem::Close(ct) => {
                cur_d = cur_d.saturating_sub(1);
                if cur_d < depth {
                    matched = false;
                } else if cur_d == depth {
                    if matches!(ct, CloseTail::ListItem { .. }) {
                        let m = rec
                            .entry_state
                            .containers
                            .get(depth)
                            .map_or(0, |f| f.marker);
                        matched = m == marker;
                    } else {
                        matched = false;
                    }
                }
            }
            TileItem::Node(tn) if cur_d == depth => {
                matched = matches!(tn, TileNode::ListItem { marker: m, .. } if *m == marker);
            }
            TileItem::Node(_) | TileItem::ItemStep { .. } => {}
        }
    }
    matched
}

#[allow(clippy::struct_excessive_bools)]
struct ListEvalState {
    head_owner: Option<OwnerId>,
    list_start: usize,
    list_end: usize,
    last_tile: usize,
    loose: bool,
    last_tail_blank: bool,
    open_item_blank: bool,
    open_item_loose: bool,
    in_open_item: bool,
    prev_quotes: Option<u16>,
    started: bool,
}

impl ListEvalState {
    fn finish(self, start_tile: usize, start_item: usize) -> Option<OuterListSpan> {
        let head_owner = self.head_owner?;
        let loose = self.loose || (self.in_open_item && self.open_item_loose);
        Some(OuterListSpan {
            head_owner,
            start_tile,
            start_item,
            end_tile: self.last_tile,
            span: Bounds::new(self.list_start, self.list_end.max(self.list_start)),
            tight: !loose,
        })
    }
}

fn skip_list_eval(
    stats: &BlockStats,
    byte_pos: usize,
    end_tile_excl: usize,
    d_u16: u16,
    marker: u8,
    st: &mut ListEvalState,
) -> bool {
    if st.in_open_item {
        if stats.min_depth > d_u16 {
            if stats.min_depth == d_u16.saturating_add(1) {
                let ib = stats.item_body;
                if ib.local_loose || (st.open_item_blank && ib.has_block) {
                    st.open_item_loose = true;
                }
                if ib.has_blank {
                    st.open_item_blank = true;
                }
            }
            st.last_tile = end_tile_excl - 1;
            st.prev_quotes = stats.last_tail_quotes;
            return true;
        }
        if stats.min_depth == d_u16
            && stats.entry_depth > d_u16
            && stats.list_run.uniform == Some((d_u16, marker))
        {
            let lr = stats.list_run;
            let closed_loose = st.open_item_loose
                || lr.left_open_loose
                || (st.open_item_blank && lr.left_open_block);
            st.loose |= closed_loose || lr.internal_loose;
            if lr.has_closed_end {
                st.list_end = byte_pos + lr.last_rel_end;
            }
            st.last_tile = end_tile_excl - 1;
            if stats.exit_depth > d_u16 {
                st.in_open_item = true;
                st.open_item_blank = lr.right_open_blank;
                st.open_item_loose = lr.right_open_loose;
                st.last_tail_blank = false;
            } else {
                st.in_open_item = false;
                st.open_item_blank = false;
                st.open_item_loose = false;
                st.last_tail_blank = lr.right_tail_blank;
            }
            st.prev_quotes = stats.last_tail_quotes;
            return true;
        }
        false
    } else if stats.entry_depth == d_u16
        && stats.min_depth == d_u16
        && stats.list_run.uniform == Some((d_u16, marker))
    {
        let lr = stats.list_run;
        st.loose |= st.last_tail_blank || lr.internal_loose;
        if lr.has_closed_end {
            st.list_end = byte_pos + lr.last_rel_end;
        }
        st.last_tile = end_tile_excl - 1;
        if stats.exit_depth > d_u16 {
            st.in_open_item = true;
            st.open_item_blank = lr.right_open_blank;
            st.open_item_loose = lr.right_open_loose;
            st.last_tail_blank = false;
        } else {
            st.in_open_item = false;
            st.open_item_blank = false;
            st.open_item_loose = false;
            st.last_tail_blank = lr.right_tail_blank;
        }
        st.prev_quotes = stats.last_tail_quotes;
        true
    } else {
        false
    }
}

#[allow(clippy::too_many_lines)]
fn advance_list_eval_rec(
    rec: &BlockRecord,
    tile_idx: usize,
    byte_pos: usize,
    skip_items: usize,
    list_depth: usize,
    marker: u8,
    st: &mut ListEvalState,
) -> bool {
    let mut cur_d = rec.entry_state.containers.len();
    if !st.started && cur_d < list_depth && skip_items == 0 && rec.rel_items.is_empty() {
        return false;
    }
    if st.started && !st.in_open_item && cur_d < list_depth {
        return false;
    }
    for (idx, item) in rec.rel_items.iter().enumerate() {
        if idx < skip_items {
            match item {
                TileItem::Open(_) => cur_d += 1,
                TileItem::Close(_) => cur_d = cur_d.saturating_sub(1),
                TileItem::Node(_) | TileItem::ItemStep { .. } => {}
            }
            continue;
        }
        match item {
            TileItem::ItemStep {
                item_depth,
                local_loose,
                has_block,
                has_blank,
            } => {
                if st.in_open_item && *item_depth == list_depth {
                    if *local_loose || (st.open_item_blank && *has_block) {
                        st.open_item_loose = true;
                    }
                    if *has_blank {
                        st.open_item_blank = true;
                    }
                }
            }
            TileItem::Open(oh) => {
                if cur_d == list_depth {
                    let OpenHead::ListItem {
                        rel_start,
                        marker: m2,
                        ..
                    } = oh
                    else {
                        return false;
                    };
                    if *m2 != marker {
                        return false;
                    }
                    if st.started {
                        st.loose |= st.last_tail_blank;
                    } else {
                        st.head_owner = Some(rec.owner_id);
                        st.list_start = byte_pos + *rel_start;
                        st.list_end = st.list_start;
                        st.started = true;
                    }
                    st.last_tail_blank = false;
                    st.in_open_item = true;
                    st.open_item_blank = false;
                    st.open_item_loose = false;
                    st.last_tile = tile_idx;
                    st.prev_quotes = None;
                }
                cur_d += 1;
            }
            TileItem::Close(ct) => {
                cur_d = cur_d.saturating_sub(1);
                if cur_d < list_depth {
                    return false;
                }
                if cur_d == list_depth {
                    let CloseTail::ListItem {
                        rel_item_end,
                        rel_list_end,
                        tail_blank,
                    } = ct
                    else {
                        return false;
                    };
                    st.loose |= st.open_item_loose;
                    st.in_open_item = false;
                    st.open_item_blank = false;
                    st.open_item_loose = false;
                    st.last_tail_blank = *tail_blank;
                    st.list_end = (byte_pos + *rel_item_end).max(byte_pos + *rel_list_end);
                    st.last_tile = tile_idx;
                    st.prev_quotes = None;
                }
            }
            TileItem::Node(tn) if cur_d == list_depth => match tn {
                TileNode::ListItem {
                    marker: m2,
                    item_loose,
                    tail_blank,
                    rel_list_end,
                    node,
                    ..
                } if *m2 == marker => {
                    if st.started {
                        st.loose |= st.last_tail_blank;
                    } else {
                        st.head_owner = Some(rec.owner_id);
                        st.list_start = byte_pos + node.span.start;
                        st.started = true;
                    }
                    st.loose |= *item_loose;
                    st.last_tail_blank = *tail_blank;
                    st.list_end = (byte_pos + node.span.end).max(byte_pos + *rel_list_end);
                    st.last_tile = tile_idx;
                    st.prev_quotes = None;
                }
                TileNode::AnchorLine {
                    rel_id_span,
                    quotes_before,
                    local_blank_before,
                    ..
                } if st.started && !st.in_open_item => {
                    let ok = local_blank_before
                        .unwrap_or_else(|| st.prev_quotes.is_some_and(|pq| pq <= *quotes_before));
                    if ok {
                        st.list_end = (byte_pos + rel_id_span.end).max(st.list_start);
                        st.last_tile = tile_idx;
                    }
                    return false;
                }
                _ => return false,
            },
            TileItem::Node(_) => {}
        }
    }
    if st.in_open_item {
        st.last_tile = tile_idx;
    }
    st.prev_quotes = rec.tail_blank_quotes;
    true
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
        prior_items: Vec<Vec<Node>>,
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
            let content_end = finished.nodes.last().map_or(abs_start, Node::end);
            let end = (tile_byte + rel_item_end).max(content_end).max(abs_start);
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
            CloseTail::Directive { rel_end },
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
            let content_end = finished.nodes.last().map_or(abs_start, Node::end);
            let end = (tile_byte + rel_end).max(content_end).max(abs_start);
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
                mut prior_items,
            },
            CloseTail::DefBody { rel_end },
        ) => {
            *node_count += 1;
            let last_end = finished
                .nodes
                .last()
                .map_or(tile_byte + rel_end, Node::end)
                .max(abs_min_end)
                .max(abs_start);
            prior_items.push(finished.nodes);
            let def_node = Node::new(
                Kind::Definition {
                    term,
                    bodies: prior_items,
                    compact,
                },
                Bounds::new(abs_start, last_end),
            );
            parent.push_definition(def_node, node_count);
        }
        (FrameKind::PeerDefBody { abs_min_end }, CloseTail::DefBody { rel_end }) => {
            let end = finished
                .nodes
                .last()
                .map_or(tile_byte + rel_end, Node::end)
                .max(abs_min_end);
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

/// Spliceable subtree unit used by [`BlockTree::collect_tile_range`] and [`BlockTree::assemble`].
#[derive(Clone, Debug)]
pub(crate) enum BlockPiece {
    Node1(Arc<BlockNode1>),
    Leaf(Arc<BlockLeaf>),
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
