//! Persistent 3-level B-tree sum-tree (`BlockTree`) of tile-relative syntax fragments.
//!
//! Separates immutable syntax content (`Arc<BlockRecord>`, `Arc<InlineData>`,
//! `Arc<Vec<TileItem>>` with tile-relative `Bounds`) from absolute document byte offsets,
//! supporting both top-level and container-interior incremental splicing in `O(log B)`
//! with zero recursive functions or recursive `Clone`/`Drop` instantiations.

use crate::ast::{Attributes, Bounds, Delimiter, Flavor, Kind, Node, Note, Referent, Status};
use crate::event::Event;
use crate::session::index::{DefKey, DefRecord, OrderKey};
use crate::session::{HostId, OwnerId, ProfileId};
use crate::tokenizer::Container;
use std::sync::Arc;

const BLOCK_FANOUT: usize = 64;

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
    pub containers: Arc<[ContainerFrame]>,
    pub containers_hash: u64,
}

impl PartialEq for CheckpointState {
    fn eq(&self, other: &Self) -> bool {
        self.profile_id == other.profile_id
            && self.at_doc_start == other.at_doc_start
            && self.exited == other.exited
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
            containers: vacant_frames(),
            containers_hash: hash_frames(&[]),
        }
    }

    /// Construct a checkpoint state with explicit open container stack `frames`.
    #[must_use]
    pub fn new(
        profile_id: ProfileId,
        at_doc_start: bool,
        exited: Option<Container>,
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
    AnchorLine {
        quotes: u16,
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
    OpenCallout {
        unanchored: bool,
    },
    OpenListItem {
        marker: u8,
    },
    OpenDef,
    OpenPlain,
}

/// Uniform sibling `ListItem` run summary for `O(log B)` `List.tight` & span queries.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ListRun {
    /// `Some((depth, marker))` if this entire subtree consists solely of complete `ListItem`s at `depth` with `marker`.
    pub uniform: Option<(u16, u8)>,
    pub has_loose: bool,
    pub tail_blank: bool,
}

/// Uniform interior `ListItem` child slice summary for multi-tile `ListItem`s (`O(log B)`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ItemBodyRun {
    /// `Some(item_depth)` if this entire subtree stays strictly inside an open `ListItem` at `item_depth` (`min_depth > item_depth`).
    pub uniform_item_depth: Option<u16>,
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
    /// Uniform sibling `ListItem` run summary.
    pub list_run: ListRun,
    /// Uniform `DefinitionList` run at depth 0 (`true` when every tile is depth-0 `Definition` / `PeerDefBody`).
    pub uniform_top_def_list: bool,
    /// Uniform multi-tile `ListItem` body summary.
    pub item_body: ItemBodyRun,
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
        (TopRight::DefList, TopLeft::DefList) => true,
        (
            TopRight::Anchorable
            | TopRight::List {
                unanchored: true, ..
            },
            TopLeft::AnchorLine { quotes },
        ) => left_quotes.is_some_and(|pq| pq <= quotes),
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

        // Check uniform `ListRun` and `ItemBodyRun`.
        let list_run = compute_tile_list_run(d_in, d_out, kept_depth, items);
        let item_body = compute_tile_item_body(entry_state, d_in, d_out, kept_depth, items);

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
                item_body,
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
                                if let Some(local_ok) = local_blank_before {
                                    // Preceded by an earlier line inside this same tile (e.g. after `Close`!).
                                    first_top = TopLeft::Plain;
                                    saw_first = true;
                                    let can_attach = *local_ok
                                        && matches!(
                                            state,
                                            TopRight::Anchorable
                                                | TopRight::List {
                                                    unanchored: true,
                                                    ..
                                                }
                                        );
                                    if can_attach {
                                        if closes_open_top && after_close_count == 1 {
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
                                } else {
                                    // Line 0 of this tile: attachment depends on predecessor tile!
                                    first_top = TopLeft::AnchorLine {
                                        quotes: *quotes_before,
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
            item_body,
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
        if let Some((0, m)) = self.list_run.uniform {
            if matches!(eff_left, TopRight::List { marker, .. } if marker == m) {
                return (
                    TopRight::List {
                        marker: m,
                        unanchored: true,
                    },
                    self.last_tail_quotes,
                );
            }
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

        let list_run = combine_list_run(
            self.list_run,
            self.exit_depth,
            right.entry_depth,
            right.list_run,
        );
        let item_body = combine_item_body(self.item_body, right.item_body);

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
                item_body,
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
            out.item_body = item_body;
            return out;
        }
        if !self.touches_top {
            // `self` stayed inside an open container (`min_depth > 0`), and `right` closed to top!
            let mut out = right;
            out.bytes = bytes;
            out.tiles = tiles;
            out.max_reach = max_reach;
            out.entry_depth = entry_depth;
            out.min_depth = min_depth;
            out.list_run = list_run;
            out.item_body = item_body;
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
                TopLeft::AnchorLine { quotes } => {
                    self.last_tail_quotes.is_some_and(|pq| pq <= quotes)
                }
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
            item_body,
        }
    }
}

fn compute_tile_list_run(
    d_in: usize,
    d_out: usize,
    kept_depth: usize,
    items: &[TileItem],
) -> ListRun {
    if d_in != kept_depth || d_out != kept_depth || items.is_empty() {
        return ListRun::default();
    }
    let mut marker_opt: Option<u8> = None;
    let mut has_loose = false;
    let mut last_tail_blank = false;
    for item in items {
        match item {
            TileItem::Node(TileNode::ListItem {
                marker,
                item_loose,
                tail_blank,
                ..
            }) => {
                if let Some(m) = marker_opt {
                    if m != *marker {
                        return ListRun::default();
                    }
                    has_loose |= last_tail_blank || *item_loose;
                } else {
                    marker_opt = Some(*marker);
                    has_loose = *item_loose;
                }
                last_tail_blank = *tail_blank;
            }
            _ => return ListRun::default(),
        }
    }
    match marker_opt {
        Some(m) => ListRun {
            uniform: Some((clamp_depth(kept_depth), m)),
            has_loose,
            tail_blank: last_tail_blank,
        },
        None => ListRun::default(),
    }
}

fn combine_list_run(left: ListRun, l_exit: u16, r_entry: u16, right: ListRun) -> ListRun {
    let (Some((d1, m1)), Some((d2, m2))) = (left.uniform, right.uniform) else {
        return ListRun::default();
    };
    if d1 != d2 || m1 != m2 || l_exit != d1 || r_entry != d1 {
        return ListRun::default();
    }
    ListRun {
        uniform: Some((d1, m1)),
        has_loose: left.has_loose || right.has_loose || left.tail_blank,
        tail_blank: right.tail_blank,
    }
}

fn compute_tile_item_body(
    entry_state: &CheckpointState,
    d_in: usize,
    d_out: usize,
    kept_depth: usize,
    items: &[TileItem],
) -> ItemBodyRun {
    if kept_depth == 0 || d_in != kept_depth || d_out != kept_depth {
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
                    uniform_item_depth: Some(clamp_depth(parent_idx)),
                    local_loose: *local_loose,
                    has_block: *has_block,
                    has_blank: *has_blank,
                };
            }
        }
    }
    ItemBodyRun::default()
}

fn combine_item_body(left: ItemBodyRun, right: ItemBodyRun) -> ItemBodyRun {
    let (Some(d1), Some(d2)) = (left.uniform_item_depth, right.uniform_item_depth) else {
        return ItemBodyRun::default();
    };
    if d1 != d2 {
        return ItemBodyRun::default();
    }
    ItemBodyRun {
        uniform_item_depth: Some(d1),
        local_loose: left.local_loose || right.local_loose || (left.has_blank && right.has_block),
        has_block: left.has_block || right.has_block,
        has_blank: left.has_blank || right.has_blank,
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
            if cur_tile >= from_tile && can_skip_top_subtree(&n2.stats, mode) {
                if let Some(last_rec_end) = self.subtree_tail_end_n2(n2, cur_byte, mode) {
                    found_end = found_end.max(last_rec_end);
                }
                prev_quotes = n2.stats.last_tail_quotes;
                cur_tile += n2.stats.tiles;
                cur_byte += n2.stats.bytes;
                continue;
            }
            for n1 in &n2.items {
                if cur_tile + n1.stats.tiles <= from_tile {
                    cur_tile += n1.stats.tiles;
                    cur_byte += n1.stats.bytes;
                    continue;
                }
                if cur_tile >= from_tile && can_skip_top_subtree(&n1.stats, mode) {
                    if let Some(last_rec_end) = self.subtree_tail_end_n1(n1, cur_byte, mode) {
                        found_end = found_end.max(last_rec_end);
                    }
                    prev_quotes = n1.stats.last_tail_quotes;
                    cur_tile += n1.stats.tiles;
                    cur_byte += n1.stats.bytes;
                    continue;
                }
                for leaf in &n1.items {
                    if cur_tile + leaf.stats.tiles <= from_tile {
                        cur_tile += leaf.stats.tiles;
                        cur_byte += leaf.stats.bytes;
                        continue;
                    }
                    if cur_tile >= from_tile && can_skip_top_subtree(&leaf.stats, mode) {
                        if let Some(last_rec_end) = self.subtree_tail_end_leaf(leaf, cur_byte, mode)
                        {
                            found_end = found_end.max(last_rec_end);
                        }
                        prev_quotes = leaf.stats.last_tail_quotes;
                        cur_tile += leaf.stats.tiles;
                        cur_byte += leaf.stats.bytes;
                        continue;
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
        if matches!(mode, TopScanMode::OpenContainer { .. }) {
            return None;
        }
        let last_rec = leaf.items.last()?;
        let rec_byte = leaf_byte + leaf.stats.bytes - last_rec.tile_bytes;
        match mode {
            TopScanMode::OpenDef { .. } => {
                // Track latest block end inside open `DefinitionBody`!
                last_block_end_in_rec(last_rec, rec_byte)
            }
            TopScanMode::ClosedList { marker, .. } => {
                last_list_end_in_rec(last_rec, rec_byte, marker)
            }
            TopScanMode::ClosedDefList => last_def_end_in_rec(last_rec, rec_byte),
            _ => None,
        }
    }

    /// Query the `List` surrounding or containing `tile_idx` in `O(log B)`, if any.
    #[must_use]
    pub fn outer_list_span(&self, tile_idx: usize) -> Option<OuterListSpan> {
        let (_, center_rec) = self.tile_at(tile_idx)?;
        // Determine the `(list_depth, marker)` of the innermost enclosing or sibling `List` at `tile_idx`.
        let (list_depth, marker) = find_list_aim(center_rec)?;

        // Scan backward in `O(log B)` to find `first_tile` of this contiguous `List` at `list_depth` with `marker`.
        let start_tile = self.find_list_first_tile(tile_idx, list_depth, marker);
        let end_tile = self.find_list_last_tile(tile_idx, list_depth, marker);
        self.eval_list_range(start_tile, end_tile, list_depth, marker)
    }

    fn find_list_first_tile(&self, from_tile: usize, list_depth: usize, marker: u8) -> usize {
        let d_u16 = clamp_depth(list_depth);
        let mut cur = from_tile;
        // First, if `cur` is inside an open `ListItem` (`entry_depth > list_depth`), step back to where that `ListItem` opened!
        while cur > 0 {
            let Some((_, rec)) = self.tile_at(cur) else {
                break;
            };
            if rec.entry_state.containers.len() > list_depth {
                cur = self.prev_depth_reach(cur, d_u16);
                continue;
            }
            break;
        }
        // Now `cur` starts at `entry_depth == list_depth`. Step back across preceding sibling `ListItem`s of `(list_depth, marker)`!
        loop {
            if cur == 0 {
                break;
            }
            // Fast skip uniform `(d_u16, marker)` subtrees ending at `cur`!
            let skipped = self.skip_uniform_list_left(cur, d_u16, marker);
            if skipped < cur {
                cur = skipped;
                continue;
            }
            let prev = cur - 1;
            let Some((_, p_rec)) = self.tile_at(prev) else {
                break;
            };
            if p_rec.exit_state.containers.len() != list_depth || p_rec.kept_depth < list_depth {
                break;
            }
            // Check if `p_rec` ended with a `ListItem` of `marker` at `list_depth`!
            if rec_ends_with_list_item(p_rec, list_depth, marker) {
                if p_rec.entry_state.containers.len() > list_depth {
                    cur = self.prev_depth_reach(prev, d_u16);
                } else {
                    cur = prev;
                }
                // If `cur` also had an earlier non-list block before that `ListItem` at `list_depth`, stop at `cur`!
                if let Some((_, c_rec)) = self.tile_at(cur) {
                    if !rec_is_pure_list_at(c_rec, list_depth, marker) {
                        break;
                    }
                }
            } else {
                break;
            }
        }
        cur
    }

    fn find_list_last_tile(&self, from_tile: usize, list_depth: usize, marker: u8) -> usize {
        let d_u16 = clamp_depth(list_depth);
        let mut cur = from_tile;
        // Advance to end of current `ListItem` if open past `cur`.
        while cur + 1 < self.stats.tiles {
            let Some((_, rec)) = self.tile_at(cur) else {
                break;
            };
            if rec.exit_state.containers.len() > list_depth {
                cur = self.next_depth_reach(cur + 1, d_u16);
                continue;
            }
            break;
        }
        // Advance across subsequent sibling `ListItem`s of `(list_depth, marker)`!
        loop {
            if cur + 1 >= self.stats.tiles {
                break;
            }
            if let Some((_, c_rec)) = self.tile_at(cur) {
                if !rec_ends_with_list_item(c_rec, list_depth, marker) {
                    break;
                }
            }
            let skipped = self.skip_uniform_list_right(cur + 1, d_u16, marker);
            if skipped > cur + 1 {
                cur = skipped - 1;
                continue;
            }
            let next = cur + 1;
            let Some((_, n_rec)) = self.tile_at(next) else {
                break;
            };
            if n_rec.entry_state.containers.len() != list_depth || n_rec.kept_depth < list_depth {
                break;
            }
            if rec_starts_with_list_item(n_rec, list_depth, marker) {
                cur = next;
                while cur + 1 < self.stats.tiles {
                    let Some((_, r2)) = self.tile_at(cur) else {
                        break;
                    };
                    if r2.exit_state.containers.len() > list_depth {
                        cur = self.next_depth_reach(cur + 1, d_u16);
                    } else {
                        break;
                    }
                }
                if let Some((_, r_end)) = self.tile_at(cur) {
                    if !rec_is_pure_list_at(r_end, list_depth, marker) {
                        break;
                    }
                }
            } else {
                break;
            }
        }
        cur
    }

    /// Find the largest tile index `< before_tile` whose `min_depth <= aim_depth` in `O(log B)`.
    fn prev_depth_reach(&self, before_tile: usize, aim_depth: u16) -> usize {
        let cap = before_tile.min(self.stats.tiles);
        let mut found = 0usize;
        let mut base = 0usize;
        for n2 in &self.roots {
            if base >= cap {
                break;
            }
            let end2 = base + n2.stats.tiles;
            if end2 <= cap && n2.stats.min_depth > aim_depth {
                base = end2;
                continue;
            }
            for n1 in &n2.items {
                if base >= cap {
                    break;
                }
                let end1 = base + n1.stats.tiles;
                if end1 <= cap && n1.stats.min_depth > aim_depth {
                    base = end1;
                    continue;
                }
                for leaf in &n1.items {
                    if base >= cap {
                        break;
                    }
                    let end0 = base + leaf.stats.tiles;
                    if end0 <= cap && leaf.stats.min_depth > aim_depth {
                        base = end0;
                        continue;
                    }
                    for rec in &leaf.items {
                        if base >= cap {
                            break;
                        }
                        if rec.cached_stats.min_depth <= aim_depth {
                            found = base;
                        }
                        base += 1;
                    }
                }
            }
        }
        found
    }

    /// Find the smallest tile index `>= start_tile` whose `min_depth <= aim_depth` in `O(log B)`.
    fn next_depth_reach(&self, start_tile: usize, aim_depth: u16) -> usize {
        let mut base = 0usize;
        for n2 in &self.roots {
            let end2 = base + n2.stats.tiles;
            if end2 <= start_tile || n2.stats.min_depth > aim_depth {
                base = end2;
                continue;
            }
            for n1 in &n2.items {
                let end1 = base + n1.stats.tiles;
                if end1 <= start_tile || n1.stats.min_depth > aim_depth {
                    base = end1;
                    continue;
                }
                for leaf in &n1.items {
                    let end0 = base + leaf.stats.tiles;
                    if end0 <= start_tile || leaf.stats.min_depth > aim_depth {
                        base = end0;
                        continue;
                    }
                    for rec in &leaf.items {
                        if base >= start_tile && rec.cached_stats.min_depth <= aim_depth {
                            return base;
                        }
                        base += 1;
                    }
                }
            }
        }
        self.stats.tiles.saturating_sub(1)
    }

    fn skip_uniform_list_left(&self, before_tile: usize, depth: u16, marker: u8) -> usize {
        let mut cur = before_tile;
        // Walk subtrees in reverse to jump whole uniform `(depth, marker)` chunks ending at `cur`.
        let mut total = self.stats.tiles;
        for n2 in self.roots.iter().rev() {
            let start2 = total - n2.stats.tiles;
            if start2 >= cur {
                total = start2;
                continue;
            }
            if total == cur && n2.stats.list_run.uniform == Some((depth, marker)) {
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
                if t1 == cur && n1.stats.list_run.uniform == Some((depth, marker)) {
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
                    if t0 == cur && leaf.stats.list_run.uniform == Some((depth, marker)) {
                        cur = start0;
                        t0 = start0;
                        continue;
                    }
                    return cur;
                }
            }
            total = start2;
        }
        cur
    }

    fn skip_uniform_list_right(&self, from_tile: usize, depth: u16, marker: u8) -> usize {
        let mut cur = from_tile;
        let mut base = 0usize;
        for n2 in &self.roots {
            let end2 = base + n2.stats.tiles;
            if end2 <= cur {
                base = end2;
                continue;
            }
            if base == cur && n2.stats.list_run.uniform == Some((depth, marker)) {
                cur = end2;
                base = end2;
                continue;
            }
            for n1 in &n2.items {
                let end1 = base + n1.stats.tiles;
                if end1 <= cur {
                    base = end1;
                    continue;
                }
                if base == cur && n1.stats.list_run.uniform == Some((depth, marker)) {
                    cur = end1;
                    base = end1;
                    continue;
                }
                for leaf in &n1.items {
                    let end0 = base + leaf.stats.tiles;
                    if end0 <= cur {
                        base = end0;
                        continue;
                    }
                    if base == cur && leaf.stats.list_run.uniform == Some((depth, marker)) {
                        cur = end0;
                        base = end0;
                        continue;
                    }
                    return cur;
                }
            }
        }
        cur
    }

    #[allow(clippy::too_many_lines)]
    fn eval_list_range(
        &self,
        start_tile: usize,
        end_tile: usize,
        list_depth: usize,
        marker: u8,
    ) -> Option<OuterListSpan> {
        let d_u16 = clamp_depth(list_depth);
        let mut head_owner: Option<OwnerId> = None;
        let mut list_start = 0usize;
        let mut list_end = 0usize;
        let mut loose = false;
        let mut last_tail_blank = false;
        let mut open_item_seen_blank = false;
        let mut open_item_loose = false;
        let mut in_open_item = false;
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
            if base > end_tile {
                break;
            }
            if started
                && base >= start_tile
                && end2 <= end_tile
                && !in_open_item
                && n2.stats.list_run.uniform == Some((d_u16, marker))
            {
                loose |= last_tail_blank || n2.stats.list_run.has_loose;
                last_tail_blank = n2.stats.list_run.tail_blank;
                base = end2;
                byte_pos += n2.stats.bytes;
                continue;
            }
            if started
                && base >= start_tile
                && end2 <= end_tile
                && in_open_item
                && n2.stats.item_body.uniform_item_depth == Some(d_u16)
            {
                let ib = n2.stats.item_body;
                if ib.local_loose || (open_item_seen_blank && ib.has_block) {
                    open_item_loose = true;
                }
                if ib.has_blank {
                    open_item_seen_blank = true;
                }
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
                if base > end_tile {
                    break;
                }
                if started
                    && base >= start_tile
                    && end1 <= end_tile
                    && !in_open_item
                    && n1.stats.list_run.uniform == Some((d_u16, marker))
                {
                    loose |= last_tail_blank || n1.stats.list_run.has_loose;
                    last_tail_blank = n1.stats.list_run.tail_blank;
                    base = end1;
                    byte_pos += n1.stats.bytes;
                    continue;
                }
                if started
                    && base >= start_tile
                    && end1 <= end_tile
                    && in_open_item
                    && n1.stats.item_body.uniform_item_depth == Some(d_u16)
                {
                    let ib = n1.stats.item_body;
                    if ib.local_loose || (open_item_seen_blank && ib.has_block) {
                        open_item_loose = true;
                    }
                    if ib.has_blank {
                        open_item_seen_blank = true;
                    }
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
                    if base > end_tile {
                        break;
                    }
                    if started
                        && base >= start_tile
                        && end0 <= end_tile
                        && !in_open_item
                        && leaf.stats.list_run.uniform == Some((d_u16, marker))
                    {
                        loose |= last_tail_blank || leaf.stats.list_run.has_loose;
                        last_tail_blank = leaf.stats.list_run.tail_blank;
                        base = end0;
                        byte_pos += leaf.stats.bytes;
                        continue;
                    }
                    if started
                        && base >= start_tile
                        && end0 <= end_tile
                        && in_open_item
                        && leaf.stats.item_body.uniform_item_depth == Some(d_u16)
                    {
                        let ib = leaf.stats.item_body;
                        if ib.local_loose || (open_item_seen_blank && ib.has_block) {
                            open_item_loose = true;
                        }
                        if ib.has_blank {
                            open_item_seen_blank = true;
                        }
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
                        if base > end_tile {
                            break;
                        }
                        let mut cur_d = rec.entry_state.containers.len();
                        for item in rec.rel_items.iter() {
                            match item {
                                TileItem::Open(oh) => {
                                    if cur_d == list_depth {
                                        if let OpenHead::ListItem {
                                            rel_start,
                                            marker: m,
                                            ..
                                        } = oh
                                        {
                                            if *m == marker {
                                                if started {
                                                    loose |= last_tail_blank;
                                                } else {
                                                    started = true;
                                                    head_owner = Some(rec.owner_id);
                                                    list_start = byte_pos + *rel_start;
                                                    list_end = list_start;
                                                }
                                                in_open_item = true;
                                                open_item_seen_blank = false;
                                                open_item_loose = false;
                                            } else if started {
                                                return head_owner.map(|ho| OuterListSpan {
                                                    head_owner: ho,
                                                    start_tile,
                                                    end_tile: base,
                                                    span: Bounds::new(list_start, list_end),
                                                    tight: !loose,
                                                });
                                            }
                                        } else if started {
                                            return head_owner.map(|ho| OuterListSpan {
                                                head_owner: ho,
                                                start_tile,
                                                end_tile: base,
                                                span: Bounds::new(list_start, list_end),
                                                tight: !loose,
                                            });
                                        }
                                    }
                                    cur_d += 1;
                                }
                                TileItem::ItemStep {
                                    item_depth,
                                    local_loose,
                                    has_block,
                                    has_blank,
                                } => {
                                    if in_open_item && *item_depth == list_depth {
                                        if *local_loose || (open_item_seen_blank && *has_block) {
                                            open_item_loose = true;
                                        }
                                        if *has_blank {
                                            open_item_seen_blank = true;
                                        }
                                    }
                                }
                                TileItem::Close(ct) => {
                                    cur_d = cur_d.saturating_sub(1);
                                    if in_open_item && cur_d == list_depth {
                                        if let CloseTail::ListItem {
                                            rel_item_end,
                                            rel_list_end,
                                            tail_blank,
                                        } = ct
                                        {
                                            loose |= open_item_loose;
                                            last_tail_blank = *tail_blank;
                                            list_end = (byte_pos + *rel_item_end)
                                                .max(byte_pos + *rel_list_end);
                                            in_open_item = false;
                                        }
                                    } else if started && cur_d < list_depth {
                                        return head_owner.map(|ho| OuterListSpan {
                                            head_owner: ho,
                                            start_tile,
                                            end_tile: base,
                                            span: Bounds::new(list_start, list_end),
                                            tight: !loose,
                                        });
                                    }
                                }
                                TileItem::Node(tn) if cur_d == list_depth => match tn {
                                    TileNode::ListItem {
                                        marker: m,
                                        item_loose,
                                        tail_blank,
                                        rel_list_end,
                                        node,
                                        ..
                                    } if *m == marker => {
                                        if started {
                                            loose |= last_tail_blank || *item_loose;
                                        } else {
                                            started = true;
                                            head_owner = Some(rec.owner_id);
                                            list_start = byte_pos + node.span.start;
                                            loose = *item_loose;
                                        }
                                        last_tail_blank = *tail_blank;
                                        list_end = (byte_pos + node.span.end)
                                            .max(byte_pos + *rel_list_end);
                                    }
                                    _ => {
                                        if started {
                                            return head_owner.map(|ho| OuterListSpan {
                                                head_owner: ho,
                                                start_tile,
                                                end_tile: base,
                                                span: Bounds::new(list_start, list_end),
                                                tight: !loose,
                                            });
                                        }
                                    }
                                },
                                TileItem::Node(_) => {}
                            }
                        }
                        base += 1;
                        byte_pos += rec.tile_bytes;
                    }
                }
            }
        }

        // If `end_tile` ended with uniform skipped subtrees, refine `list_end` on `end_tile`!
        if let Some((e_byte, e_rec)) = self.tile_at(end_tile) {
            if let Some(tail_e) = last_list_end_in_rec(e_rec, e_byte, marker) {
                list_end = list_end.max(tail_e);
            }
        }

        head_owner.map(|ho| OuterListSpan {
            head_owner: ho,
            start_tile,
            end_tile,
            span: Bounds::new(list_start, list_end.max(list_start)),
            tight: !loose,
        })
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
                                            parent.flush_def_list(&mut node_count);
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
                                            parent.flush_list(&mut node_count);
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
                                            parent.flush_list(&mut node_count);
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
}

fn can_skip_top_subtree(stats: &BlockStats, mode: TopScanMode) -> bool {
    match mode {
        TopScanMode::OpenContainer { .. } | TopScanMode::OpenDef { .. } => !stats.touches_top,
        TopScanMode::ClosedList { marker, .. } => stats.list_run.uniform == Some((0, marker)),
        TopScanMode::ClosedDefList => stats.uniform_top_def_list,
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
                    // Direct child container of `DefinitionBody` closed — track its end!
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
                        (
                            TopScanMode::ClosedAnchorable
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
            let e = match tn {
                TileNode::Block(n) | TileNode::Definition(n) => rec_byte + n.span.end,
                TileNode::ListItem {
                    rel_list_end, node, ..
                } => (rec_byte + node.span.end).max(rec_byte + *rel_list_end),
                TileNode::PeerDefBody { rel_end, .. } => rec_byte + *rel_end,
                TileNode::AnchorLine { rel_line_span, .. } => rec_byte + rel_line_span.end,
            };
            best = Some(best.map_or(e, |b| b.max(e)));
        }
    }
    best
}

fn last_list_end_in_rec(rec: &BlockRecord, rec_byte: usize, marker: u8) -> Option<usize> {
    let mut best: Option<usize> = None;
    for item in rec.rel_items.iter() {
        match item {
            TileItem::Node(TileNode::ListItem {
                marker: m,
                rel_list_end,
                node,
                ..
            }) if *m == marker => {
                best = Some((rec_byte + node.span.end).max(rec_byte + *rel_list_end));
            }
            TileItem::Close(CloseTail::ListItem {
                rel_item_end,
                rel_list_end,
                ..
            }) => {
                best = Some((rec_byte + *rel_item_end).max(rec_byte + *rel_list_end));
            }
            _ => {}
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

fn rec_starts_with_list_item(rec: &BlockRecord, depth: usize, marker: u8) -> bool {
    let mut cur_d = rec.entry_state.containers.len();
    for item in rec.rel_items.iter() {
        match item {
            TileItem::Open(oh) => {
                if cur_d == depth {
                    return matches!(oh, OpenHead::ListItem { marker: m, .. } if *m == marker);
                }
                cur_d += 1;
            }
            TileItem::Close(_) => cur_d = cur_d.saturating_sub(1),
            TileItem::Node(tn) if cur_d == depth => {
                return matches!(tn, TileNode::ListItem { marker: m, .. } if *m == marker);
            }
            TileItem::Node(_) | TileItem::ItemStep { .. } => {}
        }
    }
    false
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
                if cur_d == depth {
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

fn rec_is_pure_list_at(rec: &BlockRecord, depth: usize, marker: u8) -> bool {
    let mut cur_d = rec.entry_state.containers.len();
    let mut any = false;
    for item in rec.rel_items.iter() {
        match item {
            TileItem::Open(oh) => {
                if cur_d == depth {
                    if matches!(oh, OpenHead::ListItem { marker: m, .. } if *m == marker) {
                        any = true;
                    } else {
                        return false;
                    }
                }
                cur_d += 1;
            }
            TileItem::Close(ct) => {
                cur_d = cur_d.saturating_sub(1);
                if cur_d == depth {
                    let m = rec
                        .entry_state
                        .containers
                        .get(depth)
                        .map_or(0, |f| f.marker);
                    if matches!(ct, CloseTail::ListItem { .. }) && m == marker {
                        any = true;
                    } else {
                        return false;
                    }
                } else if cur_d < depth {
                    return false;
                }
            }
            TileItem::Node(tn) if cur_d == depth => {
                if matches!(tn, TileNode::ListItem { marker: m, .. } if *m == marker) {
                    any = true;
                } else {
                    return false;
                }
            }
            TileItem::Node(_) | TileItem::ItemStep { .. } => {}
        }
    }
    any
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
}

impl ScopeFrame {
    fn new(kind: FrameKind, cap: usize) -> Self {
        Self {
            kind,
            nodes: Vec::with_capacity(cap),
            active_list: None,
            active_def_list: None,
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

    fn flush_active(&mut self, node_count: &mut usize) {
        self.flush_list(node_count);
        self.flush_def_list(node_count);
    }

    fn push_block(&mut self, node: Node, node_count: &mut usize) {
        self.flush_active(node_count);
        self.nodes.push(node);
    }

    fn push_list_item(&mut self, item: ListItemPush, node_count: &mut usize) {
        self.flush_def_list(node_count);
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
        self.flush_list(node_count);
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
        self.flush_list(node_count);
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
