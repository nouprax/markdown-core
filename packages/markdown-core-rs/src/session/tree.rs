//! The tiles of a document (`TileTree`): tile-relative syntax fragments in a summarized tree.
//!
//! Separates immutable syntax content (`Arc<TileRecord>`, `Arc<InlineData>`,
//! `Arc<Vec<TileItem>>` with tile-relative `Bounds`) from absolute document byte offsets,
//! supporting both top-level and container-interior incremental splicing in `O(log B)`
//! with zero recursive functions or recursive `Clone`/`Drop` instantiations.

use crate::ast::{
    Attributes, Bounds, Delimiter, Destination, Dimensions, Flavor, Flow, Item, Kind, Node, Note,
    Referent, Scalar, Status, Value,
};
use crate::construct::attention::{Lot, Pair};
use crate::construct::raw_lines;
use crate::event::{Event, Kind as Step, Name, Sort};
use crate::session::index::{DefKey, DefRecord, OrderKey};
use crate::session::scope::{
    Balance, Bares, Blocks, BodyRun, Bytes, Depths, Peers, RowCells, Seal, Seals, Side, TileStats,
    Tiles, TokenRun, Tokens, Width,
};
use crate::session::sum::{SumTree, TreeItem, TreeStats, View, Visit, Walk};
use crate::session::text::TextStore;
use crate::session::{HostId, OwnerId, ProfileId};
use crate::to_ast::raw_held;
use crate::tokenizer::{
    Ask, Brackets, Container, ContainerState, FlowState, LexMode, LinePos, RowSort, SpanEnds,
};
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

/// Active open container descriptor at a tile border.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContainerFrame {
    pub kind: Container,
    pub size: usize,
    pub blank_initial: bool,
    pub closed: bool,
    pub marker: u8,
    /// Whether the header of a callout ended at the border, right in
    /// this container: a lax line after the border is the first content
    /// of the callout.
    pub headed: bool,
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
        h = h.rotate_left(13) ^ u64::from(f.headed);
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
    /// Where in its line the border is.
    pub pos: LinePos,
    pub containers: Arc<[ContainerFrame]>,
    pub containers_hash: u64,
}

impl PartialEq for CheckpointState {
    fn eq(&self, other: &Self) -> bool {
        self.profile_id == other.profile_id
            && self.at_doc_start == other.at_doc_start
            && self.exited == other.exited
            && self.flow == other.flow
            && self.pos == other.pos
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
            pos: LinePos::LineStart,
            containers: vacant_frames(),
            containers_hash: hash_frames(&[]),
        }
    }

    /// Construct a checkpoint state with explicit open container stack
    /// `frames` and `flow`, at `pos` of its line.
    #[must_use]
    pub fn new(
        profile_id: ProfileId,
        at_doc_start: bool,
        exited: Option<Container>,
        (flow, pos): (FlowState, LinePos),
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
            pos,
            containers,
            containers_hash: hash_frames(frames),
        }
    }

    /// Whether a row of a table is open here, in its line: the scope here
    /// is that row, and its peers are its cells.
    #[must_use]
    pub fn in_row(&self) -> bool {
        self.pos == LinePos::MidLine
            && matches!(
                self.flow,
                FlowState::TableRow {
                    sort: RowSort::Head | RowSort::Body,
                    ..
                }
            )
    }

    /// Whether a line is cut here: one of a paragraph, of a heading, or
    /// of a leaf that keeps its lines as written.
    #[must_use]
    pub fn in_line(&self) -> bool {
        self.pos == LinePos::MidLine && (self.flow.text() || matches!(self.flow, FlowState::Raw(_)))
    }

    /// Whether a tile ends here: a piece that ends in a line does not end
    /// the tile of that line.
    #[must_use]
    pub fn ends_tile(&self) -> bool {
        self.pos == LinePos::LineStart
    }

    /// Whether a row of a table goes on here, in its line: a head row, a
    /// delimiter row or a row of the body.
    #[must_use]
    pub fn mid_row(&self) -> bool {
        self.pos == LinePos::MidLine && matches!(self.flow, FlowState::TableRow { .. })
    }

    /// How deep the scope here is: in each container that is open, and in
    /// the row that is.
    #[must_use]
    pub fn depth(&self) -> usize {
        self.containers.len() + usize::from(self.in_row())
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
    /// A row of a table that is cut in its line: its cells are the nodes
    /// in it. `head` tells that it is the head row of its table, which has
    /// `columns` columns: the row has a cell for each, and no more.
    TableRow {
        rel_start: usize,
        head: bool,
        columns: usize,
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
    /// The head row of a table, and its delimiter row as far as the tile
    /// has it: `flows` are the alignments that the cells of the delimiter
    /// row here tell.
    TableStart {
        rel_span: Bounds,
        flows: Arc<[Flow]>,
        head: Node,
    },
    /// The delimiter row of a table whose head row is in a tile before,
    /// or a part of it: it makes no node, and tells the alignments of the
    /// columns that its cells here are of.
    TableRule {
        rel_span: Bounds,
        flows: Arc<[Flow]>,
    },
    TableRow {
        node: Node,
    },
    AnchorLine {
        rel_id_span: Bounds,
        rel_line_span: Bounds,
        id: String,
        quotes_before: u16,
        local_blank_before: Option<bool>,
    },
    /// Lines of a leaf that has lines in other pieces: `node` is the leaf of
    /// these lines alone. `resumed` tells that it started before the
    /// piece, and `open` that lines of it are after; `seam`, that the
    /// piece starts in a line of it, which goes on with what is before.
    Leaf {
        node: Node,
        resumed: bool,
        seam: bool,
        open: bool,
        lines: LeafLines,
    },
}

/// What the lines that a piece holds of a leaf are to the lines of it in
/// other pieces.
#[derive(Debug)]
pub enum LeafLines {
    /// Lines of a paragraph: the node is the paragraph of them, or the
    /// heading when an underline ends them. `lead` tells that its first
    /// node is raw text that goes on from the piece before, of one node
    /// with the last there, and `tail` that the text ends in raw text that
    /// goes on in the piece after. `ends` are the loose ends of the lines:
    /// what ties them to the lines in other tiles. They are those of the
    /// lines read as one and, in a tile that reads lines as one
    /// ([`TileRecord::alone`]), those of each line read alone.
    /// `spans` tells how much nodes of the text that the pieces before
    /// left open end here, and how much that start here are left open:
    /// the first nodes of the node, each in the one before, are what is
    /// here of the first, and its last nodes of the others. `width` is how
    /// much the text holds, and `rest` how much whitespace it ends with
    /// after what its last section holds. `floor` tells that the
    /// outermost node that ends here and the outermost that is left open
    /// are one, a bracket of citations that goes on through the lines:
    /// they hold citations of it, and none of its ends. `mute` tells
    /// whether the innermost node that ends here has none of its
    /// delimiters in the pieces before, and whether the innermost that
    /// is left open has none of them here: the cite of a key that ends
    /// a piece, whose bracket starts the next. `shared` tells
    /// whether raw text that the pieces before left open ends here, and
    /// whether raw text that starts here is left open. `bare` is what the
    /// lines show where raw text that is open before them holds them as
    /// they are written. `host` tells what the lines are text of.
    Text {
        host: TextHost,
        lead: bool,
        tail: bool,
        ends: SpanEnds,
        bare: u64,
        spans: Balance,
        shared: Balance,
        width: Width,
        rest: usize,
        floor: bool,
        mute: (bool, bool),
    },
    /// Lines of a leaf that are kept as written, which `text` is: the
    /// node is the leaf with none of them, and with the fields that its
    /// opening line tells where that is here. `sealed` tells that its
    /// closing line is here.
    Raw { text: String, sealed: bool },
}

/// What the lines of text of a leaf are text of.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextHost {
    /// A leaf of their own: a paragraph, a heading, or a cell.
    Leaf,
    /// The title of the callout that is open around them: they are of
    /// its head, and its header ends with their line.
    Title,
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
    /// The row ends: a cell that it has no text for, of a column of its
    /// table, is an empty cell at its last byte.
    TableRow {
        rel_end: usize,
    },
}

/// Bracketed AST construction operation emitted by a [`TileRecord`].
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

/// What a bracket of no construct is ([`BareBracket`]), or a bracket
/// that walls such brackets off from each other. Each tells what is of
/// itself alone, so that a bracket reads the same whatever the brackets
/// of other tiles are: what a pair is, is told at its `[`, and whether a
/// link formed in its text, by the [`BareRole::Link`] in it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BareRole {
    /// The `[` of a pair: `plain` for `[` alone, not for `![` and `^[`;
    /// `embed` for that of an image, which may hold a link; and `link`
    /// where the pair could be a link or an image at all, which an inline
    /// note or a footnote call is not; `caret` for the `[` of `[^` that
    /// starts no footnote call, whose own label the parser looks up as
    /// `^` and its text with no whitespace before it.
    Open {
        plain: bool,
        embed: bool,
        link: bool,
        caret: bool,
    },
    /// The `]` of a pair.
    Close,
    /// The `^[` of an inline note, in the text that opens it.
    NoteOpen,
    /// The `]` that closes an inline note.
    NoteClose,
    /// The `[` of a link that formed, in the text that opens it: a pair
    /// whose text holds it, and no inline note of that text, is no link.
    Link,
}

/// A bracket of the text that is of no construct, and balances
/// ([`InlineData::bare`]): where it is, in the bytes of the tile, and what
/// it is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BareBracket {
    pub span: Bounds,
    pub role: BareRole,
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
    /// The definitions that a link or an image of this host is of: each
    /// whose node holds the label of one.
    pub(crate) named: Vec<DefKey>,
    /// The loose ends of the text of this host.
    pub(crate) ends: SpanEnds,
    /// Where each outermost construct starts that a scan stopped in at
    /// the end of the text, and what the scan is for: the text after the
    /// tile is asked for it, and not read as one with the tile.
    pub(crate) stops: Vec<(usize, u64)>,
    /// Those of them that the text after refused, which the host was then
    /// read without, and those that it leaves as they were read.
    pub(crate) bars: Vec<(usize, u64)>,
    pub(crate) kept: Vec<usize>,
    /// How much of the text after the tile was read to tell so.
    pub(crate) follows: Asked,
    /// What the text starts in and what it ends in, and where the raw
    /// text starts that goes on from the text before, and that goes on in
    /// the text after.
    pub(crate) lex: (LexMode, LexMode),
    /// Whether the text reads an address where it starts that the text
    /// before could turn
    /// ([`Tokenizer::led`](crate::tokenizer::Tokenizer::led)).
    pub(crate) led: bool,
    pub(crate) shares: (Option<usize>, Option<usize>),
    /// The opener of raw text that the text after closes, which the host
    /// was then read with: where it starts and what closes it.
    pub(crate) opens: Option<(usize, u64)>,
    /// The runs of attention markers in no construct of the text, as they
    /// are written, and how much the text holds: what the runs of the text
    /// around pair with.
    pub(crate) lots: Vec<Lot>,
    pub(crate) width: Width,
    /// The brackets of the text and those of the text around it: what the
    /// host was told and read with, and what it tells.
    pub(crate) brackets: Brackets,
    /// How those runs pair, where the text around tells so, and the text
    /// alone would pair them otherwise: the host was then read with it.
    pub(crate) ties: Option<Vec<Pair>>,
    /// How much events at the start of the text enter nodes that a run of
    /// another piece opened, and how much at its end exit nodes that a
    /// run of another piece closes.
    pub(crate) halves: (usize, usize),
    /// What the bytes of the text show, whatever they are read as.
    pub(crate) shown: u64,
    /// The brackets of the text that are of no construct, but balance:
    /// those that two pairs side by side would make a reference of, were
    /// the label defined (`Snapshot::unresolved_in`), and the brackets of
    /// the inline notes, which wall a link in one off from the brackets
    /// around it: in order, so that one stack pairs them all, over the
    /// texts that they span.
    pub(crate) bare: Vec<BareBracket>,
    /// What raw text that is open before the text, and that it closes
    /// none of, holds of it ([`LexMode::held`]): each part, and what it
    /// is.
    pub(crate) veil: Vec<(Bounds, Name)>,
    /// A number for what raw text holds of the bytes of the text as they
    /// are written, between the line endings: raw text that holds them so
    /// reads other bytes as other text.
    pub(crate) written: u64,
}

/// Descriptor and cached result of one inline region (`Text` or `Cell`) inside a [`TileRecord`].
#[derive(Clone, Debug)]
pub struct InlineHostSlot {
    pub host_id: HostId,
    pub head_event_idx: usize,
    pub in_table_cell: bool,
    /// Physical source segments relative to the owning tile's start byte.
    pub rel_pieces: Vec<Bounds>,
    pub data: Arc<InlineData>,
}

/// Immutable, tile-relative syntax unit stored in [`TileTree`].
#[derive(Clone, Debug)]
pub struct TileRecord {
    pub owner_id: OwnerId,
    pub order_key: OrderKey,
    /// Total byte width of this tile (`[tile_start, tile_end)`), including trailing blank lines.
    pub tile_bytes: usize,
    /// Furthest lookahead byte offset past `tile_bytes` inspected when parsing this tile.
    pub read_ahead_bytes: usize,
    /// As much of that as the tile read each byte of: what it read
    /// further is what it asked of the text (`asks`).
    pub firm_ahead_bytes: usize,
    /// What the tile asked of the text past what it read, and what the
    /// text told: the tile is read again where it tells otherwise.
    pub asks: Vec<Ask>,
    pub entry_state: CheckpointState,
    pub exit_state: CheckpointState,
    /// Open containers at the end of this tile's lines right before cut-exit trimming.
    pub pre_cut_containers: Arc<[ContainerFrame]>,
    /// Number of `entry_state.containers` that survived unbroken through this entire tile.
    pub kept_depth: usize,
    /// How many of them each line that starts in the tile goes on in, with
    /// what each puts before a line: a lax line goes on in less than it
    /// leaves open, and a line that is the closing fence of one in none
    /// from that one on.
    pub held_depth: usize,
    /// True if this tile ended on a blank continuation line.
    pub ended_with_blank: bool,
    /// Quote marker count on the final physical line if that line held only spaces/tabs/`>`.
    pub tail_blank_quotes: Option<u16>,
    /// True if this tile ends at document EOF and relied on EOF line-ending trimming.
    pub built_at_eof: bool,
    /// How much cells of the row of a table that the piece is cut in end
    /// in it: the cells of a row before a piece of it are summed up of
    /// those of the pieces before ([`crate::session::scope::RowCells`]).
    pub row_cells: usize,
    pub defs: Vec<DefRecord>,
    /// Unexpanded block-level event stream (tile-relative byte indices).
    pub(crate) block_events: Arc<Vec<Event>>,
    pub hosts: Vec<InlineHostSlot>,
    /// Bracketed tile-relative AST operations (`Node`, `Open`, `ItemStep`, `Close`).
    pub rel_items: Arc<Vec<TileItem>>,
    /// The lines of a paragraph that the tile reads as one: each as it
    /// reads alone, a tile of its own, which it is again where the lines
    /// are read as one no more. What ties the lines is told by these, and
    /// by nothing that the tile kept of when it was read.
    pub alone: Option<Arc<[Arc<TileRecord>]>>,
    /// Cached single-tile summary.
    pub cached_stats: TileStats,
}

impl TileRecord {
    /// Whether a tile ends where the piece does: at the end of a line,
    /// and in no raw text that goes on, which is one node with what the
    /// piece after holds of it. `raw` tells that raw text is open where
    /// the piece starts.
    #[must_use]
    pub fn ends_tile(&self, raw: bool) -> bool {
        self.exit_state.ends_tile() && !self.cached_stats.flows(raw)
    }

    /// The items of the piece, but for cells of the row that it starts in
    /// that the table has no column for: `room` of its cells have one
    /// ([`TileTree::room`]).
    pub(crate) fn kept_items(&self, room: usize) -> impl Iterator<Item = &TileItem> {
        let mut open = self.entry_state.in_row();
        let mut cells = 0;
        self.rel_items.iter().filter(move |item| match item {
            TileItem::Close(_) if open => {
                open = false;
                true
            }
            TileItem::Node(_) if open => {
                cells += 1;
                cells <= room
            }
            _ => true,
        })
    }

    /// Whether the text that `host` reads is in a node of the piece: the
    /// text of a cell that its table has no column for is in none. `room`
    /// cells of the row that the piece starts in have a column.
    #[must_use]
    pub(crate) fn lands(&self, host: &InlineHostSlot, room: usize) -> bool {
        if !host.in_table_cell {
            return true;
        }
        let mut left: Vec<&Node> = Vec::new();
        for item in self.kept_items(room) {
            match item {
                TileItem::Node(
                    TileNode::Block(node)
                    | TileNode::Definition(node)
                    | TileNode::ListItem { node, .. }
                    | TileNode::TableRow { node }
                    | TileNode::TableStart { head: node, .. }
                    | TileNode::Leaf { node, .. },
                ) => left.push(node),
                TileItem::Node(TileNode::PeerDefBody { content, .. }) => left.extend(content),
                _ => {}
            }
        }
        while let Some(node) = left.pop() {
            if matches!(node.kind, Kind::TableCell { .. }) {
                if hosted(node, host) {
                    return true;
                }
            } else {
                left.extend(node.owned());
            }
        }
        false
    }

    /// Whether a tile ends where the piece does, as the tree counts its
    /// tiles, and how much nodes of the text are open there: a line that
    /// ends in a node of the text is of one tile with the lines that the
    /// node is in. `raw` tells that raw text is open where the piece
    /// starts, and `open` how much nodes of the text are.
    #[must_use]
    pub(crate) fn ends_of(&self, raw: bool, open: u32) -> (bool, u32) {
        let lex = if raw {
            self.cached_stats.veil
        } else {
            self.cached_stats.text
        };
        if lex.tiles > 0 && lex.spans.closes >= open {
            (true, 0)
        } else {
            (
                false,
                open.saturating_sub(lex.spans.closes) + lex.spans.opens,
            )
        }
    }

    /// The lines of a paragraph that the piece starts with, when raw text
    /// that is open where it starts holds them as they are written: they
    /// go on from the lines before, and were read as text. Which item they
    /// are, and the paragraph of them.
    #[must_use]
    pub(crate) fn veiled(&self) -> Option<(usize, &Node)> {
        self.rel_items
            .iter()
            .enumerate()
            .find(|(_, item)| !matches!(item, TileItem::ItemStep { .. }))
            .and_then(|(index, item)| match item {
                TileItem::Node(TileNode::Leaf {
                    node,
                    resumed: true,
                    lines: LeafLines::Text { lead: false, .. },
                    ..
                }) => Some((index, node)),
                _ => None,
            })
    }

    /// Whether the innermost node of text that ends in the piece has none
    /// of its delimiters in the pieces before, and whether the innermost
    /// that it leaves open has none of them in it.
    #[must_use]
    pub(crate) fn mute(&self) -> (bool, bool) {
        let mut texts = self.rel_items.iter().filter_map(|item| match item {
            TileItem::Node(TileNode::Leaf {
                lines: LeafLines::Text { mute, .. },
                ..
            }) => Some(*mute),
            _ => None,
        });
        let first = texts.next().unwrap_or_default();
        let last = texts.next_back().unwrap_or(first);
        (first.0, last.1)
    }

    /// A number for what the tile reads as by its own: its size, its nodes
    /// and where its items are, and its events. Two tiles with one mark
    /// read the same where the containers around them are the same. What
    /// an item tells of how it fuses is not in the mark: that is of the
    /// containers.
    #[must_use]
    pub(crate) fn mark(&self) -> u64 {
        own_mark(self, None)
    }

    /// That number where raw text that is open where the piece starts
    /// holds its first lines as they are written ([`TileRecord::veiled`]):
    /// what those lines read as in text is not of it.
    #[must_use]
    pub(crate) fn veil_mark(&self) -> Option<u64> {
        let (item, _) = self.veiled()?;
        Some(own_mark(self, Some(item)))
    }

    /// The leaf events of the tile, which starts at `base`: those of its
    /// block and of each region of text in it, in source order.
    /// They go to `list`, after the leaves of the pieces before this one
    /// in its tile, which hold the constructs that `units` tells of.
    /// `opener` is the piece that opened the raw text which is open where
    /// this one starts, when some is: lines that it holds as written have
    /// what it holds of them ([`TileRecord::veiled`]).
    pub(crate) fn leaves(
        &self,
        base: usize,
        opener: Option<&TileRecord>,
        units: &mut Units,
        list: &mut Vec<Leaf>,
    ) {
        self.leaves_in(base, opener.and_then(TileRecord::raw_tail), units, list);
    }

    /// What raw text that `opener` opened, and that is open where the
    /// piece starts, holds of the lines the piece starts with, as they
    /// are written in `text`: the piece starts at `base`. What the piece
    /// holds of the node of that raw text, from the start of the piece.
    pub(crate) fn veil(&self, opener: &TileRecord, base: usize, text: &TextStore) -> Option<Node> {
        let (_, lines) = self.veiled()?;
        let (mode, shell) = opener.raw_shell()?;
        let parts: Vec<(Bounds, Option<String>)> = self
            .hosts
            .iter()
            .filter(|host| hosted(lines, host))
            .flat_map(|host| &host.data.veil)
            .filter(|(_, name)| *name != Name::SpaceOrTab)
            .map(|(bounds, name)| {
                let held = (*name == Name::Data)
                    .then(|| text.slice_str(Bounds::new(base + bounds.start, base + bounds.end)));
                (*bounds, held)
            })
            .collect();
        let cell = matches!(lines.kind, Kind::TableCell { .. });
        let kind = raw_held(
            &shell.kind,
            (mode, cell),
            parts.iter().map(|(_, held)| held.as_deref()),
        )?;
        let span = Bounds::new(
            self.hosts
                .iter()
                .find(|host| hosted(lines, host))
                .and_then(|host| host.data.veil.first())
                .map_or(lines.span.start, |(bounds, _)| bounds.start),
            parts
                .last()
                .map_or(lines.span.end, |(bounds, _)| bounds.end),
        );
        Some(Node::new(kind, span))
    }

    /// The raw text that the text of the piece ends in, where it does,
    /// and the node of it: the last of the text, in each node that the
    /// text leaves open.
    fn raw_shell(&self) -> Option<(LexMode, &Node)> {
        let mode = self.raw_tail()?;
        let Some(TileItem::Node(TileNode::Leaf { node, .. })) = self.rel_items.last() else {
            return None;
        };
        let mut shell = match &node.kind {
            Kind::Paragraph { content }
            | Kind::Heading { content, .. }
            | Kind::TableCell { content } => content.last()?,
            _ => return None,
        };
        while !matches!(
            shell.kind,
            Kind::Code { .. } | Kind::Comment { .. } | Kind::Html { .. } | Kind::Formula { .. }
        ) {
            shell = shell.inner()?.last()?;
        }
        Some((mode, shell))
    }

    /// What the pieces that the raw text the piece ends in holds read of
    /// it ([`TileRecord::veil`]): its sort, and the mode of a formula.
    pub(crate) fn raw_sort(&self) -> Option<(LexMode, Kind)> {
        let (mode, shell) = self.raw_shell()?;
        let kind = match &shell.kind {
            Kind::Code { .. } => Kind::Code {
                literal: String::new(),
            },
            Kind::Comment { .. } => Kind::Comment {
                literal: String::new(),
            },
            Kind::Html { .. } => Kind::Html {
                literal: String::new(),
            },
            Kind::Formula { mode, .. } => Kind::Formula {
                mode: *mode,
                literal: String::new(),
            },
            _ => return None,
        };
        Some((mode, kind))
    }

    /// What the text of the piece ends in, where that is raw text.
    fn raw_tail(&self) -> Option<LexMode> {
        self.hosts
            .last()
            .map(|host| host.data.lex.1)
            .filter(|mode| *mode != LexMode::Text)
    }

    /// [`TileRecord::leaves`], in raw text of the sort `veil` where some
    /// is open.
    fn leaves_in(
        &self,
        base: usize,
        veil: Option<LexMode>,
        units: &mut Units,
        list: &mut Vec<Leaf>,
    ) {
        let from = list.len();
        let veiled = veil.and_then(|mode| Some((mode, self.veiled()?.1)));
        let raw = |state: &CheckpointState| {
            state.pos == LinePos::MidLine && matches!(state.flow, FlowState::Raw(_))
        };
        leaves(
            base,
            (&self.block_events, None),
            (raw(&self.entry_state), raw(&self.exit_state)),
            (None, None),
            units,
            list,
        );
        for host in &self.hosts {
            if let Some((mode, _)) = veiled.filter(|(_, node)| hosted(node, host)) {
                // One raw text holds them, which goes on from the piece
                // before, or from before the stretch.
                let unit = if let Some(open) = units.span {
                    open
                } else {
                    let unit = units.next();
                    units.lead = Some(unit);
                    units.span = Some(unit);
                    unit
                };
                list.extend(host.data.veil.iter().map(|(bounds, name)| Leaf {
                    bounds: Bounds::new(base + bounds.start, base + bounds.end),
                    name: if *name == Name::Data {
                        mode.data()
                    } else {
                        *name
                    },
                    unit,
                    loose: true,
                    sides: (true, true),
                    block: false,
                    fence: false,
                    frames: 0,
                }));
                continue;
            }
            leaves(
                base,
                (&host.data.sub_events, Some(host.data.halves)),
                (false, false),
                host.data.shares,
                units,
                list,
            );
        }
        list[from..].sort_by_key(|leaf| leaf.bounds.start);
        // Text of a region that goes on with text of its sort is one
        // leaf, as it is where a piece is cut between the two.
        let mut kept = from;
        for next in from + 1..list.len() {
            if !list[kept].block && list[kept].meets(&list[next]) {
                list[kept].bounds.end = list[next].bounds.end;
            } else {
                kept += 1;
                list.swap(kept, next);
            }
        }
        list.truncate((kept + 1).max(from).min(list.len()));
    }

    /// How much tokens the tile has: one for each of its leaves. `veil`
    /// tells that raw text is open where it starts.
    fn tokens(&self, veil: bool) -> TokenRun {
        let mut list = vec![];
        let veil = veil.then_some(LexMode::Comment);
        self.leaves_in(0, veil, &mut Units::default(), &mut list);
        let side = |leaf: &Leaf, on: bool| (on && leaf.plain()).then(|| leaf.side());
        TokenRun::of(
            list.len(),
            list.first().and_then(|leaf| side(leaf, leaf.sides.0)),
            list.last().and_then(|leaf| side(leaf, leaf.sides.1)),
        )
    }

    /// What `V` makes of each of the items, where raw text is open where
    /// the tile starts (`raw`), or is not: each as it reads from what it
    /// starts in.
    #[must_use]
    pub(crate) fn views<V: View<TileStats>>(&self, raw: bool) -> Vec<V> {
        let mut raw = raw;
        parts(self.entry_state.depth(), &self.rel_items)
            .iter()
            .map(|(item, body)| {
                let mut view = V::of(item, raw);
                raw = item.flows(raw);
                if let Some(body) = body {
                    // Text goes on through the lines of a list item.
                    view = view.then(&V::of(&TileStats::of_body(*body), raw));
                }
                view
            })
            .collect()
    }

    /// What `V` makes of the end of the tile, with no item: `raw` tells
    /// that raw text is open where the tile starts.
    #[must_use]
    pub(crate) fn tail_as<V: View<TileStats>>(&self, raw: bool) -> V {
        // The end of a tile reads the same whatever it starts in.
        V::of(&self.tail(raw), false)
    }

    /// The summary of the end of the tile, with no item: `raw` tells
    /// that raw text is open where the tile starts.
    #[must_use]
    fn tail(&self, raw: bool) -> TileStats {
        let seen = self.cached_stats.lex(raw);
        TileStats::end(
            (self.tile_bytes, self.exit_state.ends_tile() && !seen.open),
            self.cached_stats.max_reach,
            self.tail_blank_quotes,
            (seen.seal, seen.tokens),
            seen.open,
        )
    }

    /// The tile with its summary, which is kept with it: each field that
    /// the summary is of is set.
    #[must_use]
    pub(crate) fn summed(mut self) -> Self {
        self.cached_stats = TileStats::of_tile(&self);
        self
    }
}

/// How much of the text after a tile what its lines were asked of that
/// text read.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Asked {
    /// The tiles after the first one that was read with the tile.
    pub tiles: usize,
    /// The bytes right after the tile, where each of them was read.
    pub bytes: usize,
}

impl Asked {
    /// This and `other`: as much as the one that read more.
    #[must_use]
    pub(crate) fn with(self, other: Self) -> Self {
        Self {
            tiles: self.tiles.max(other.tiles),
            bytes: self.bytes.max(other.bytes),
        }
    }
}

/// A leaf event of a tile, and where it is in its events.
pub(crate) struct Leaf {
    pub bounds: Bounds,
    pub name: Name,
    /// The construct it is in; `0` for none.
    pub unit: u32,
    /// Whether it is in no construct of the text of its piece alone: in
    /// none, or in one that the text of another piece opens or closes.
    pub loose: bool,
    /// Whether it is in what the text right before its piece ended in,
    /// and in what the text right after its piece starts in: it is loose
    /// in a construct that goes on there, and no other starts or ends
    /// between it and that text.
    pub sides: (bool, bool),
    /// Whether it is of the block, and not of a region of text in it.
    pub block: bool,
    /// Whether it is in a fence of a block.
    pub fence: bool,
    /// How much containers with a prefix of their own it is in.
    pub frames: u16,
}

impl Leaf {
    /// Whether it is text that goes on with text of its sort: a piece
    /// that ends in it and the next, which starts with it, have one leaf.
    pub(crate) fn plain(&self) -> bool {
        matches!(self.name.sort(), Sort::Content | Sort::Space)
    }

    /// Whether it and the leaf `next`, which starts where it ends, are
    /// text of one sort in one construct.
    fn meets(&self, next: &Self) -> bool {
        self.plain()
            && self.name == next.name
            && self.block == next.block
            && self.bounds.end == next.bounds.start
            && self.unit == next.unit
    }

    /// Whether it and the leaf `next`, which starts where it ends in the
    /// piece after its own, are one.
    pub(crate) fn fuses(&self, next: &Self) -> bool {
        self.meets(next) && self.loose && next.loose
    }

    /// What it is to the piece on a side of its own, where it is text
    /// that goes on there.
    fn side(&self) -> Side {
        if matches!(
            self.name,
            Name::CodeTextData | Name::CommentText | Name::FormulaText | Name::HtmlTextData
        ) {
            Side::Raw
        } else {
            Side::Text(self.name, self.block)
        }
    }
}

/// Whether `host` reads text of `node`, lines of a paragraph: the first
/// of its text is in them, after what indents the line.
pub(crate) fn hosted(node: &Node, host: &InlineHostSlot) -> bool {
    host.rel_pieces
        .first()
        .zip(host.rel_pieces.last())
        .is_some_and(|(first, last)| first.start < node.span.end && node.span.start < last.end)
}

/// The constructs that the leaves of a stretch of pieces are in, each a
/// number from `1` on.
#[derive(Default)]
pub(crate) struct Units {
    /// How much of them there are.
    pub count: u32,
    /// Those of the text of a paragraph that are open where the walk is,
    /// the outermost first: each goes on in the text of the next piece.
    /// A node of the text is two of them, the node and then its text.
    pub open: Vec<u32>,
    /// Those that were open where the stretch starts.
    pub before: Vec<u32>,
    /// The fenced block that the walk is in a body line of, where a piece
    /// was cut in that line: it goes on in the next piece.
    raw: Option<u32>,
    /// The raw text of a paragraph that the walk is in, where a piece was
    /// cut in it: it goes on in the text of the next piece.
    pub span: Option<u32>,
    /// The raw text that was open where the stretch starts.
    pub lead: Option<u32>,
}

impl Units {
    /// The constructs of a stretch that starts in `open` nodes of the text
    /// of a paragraph.
    pub(crate) fn within(open: u32) -> Self {
        let list: Vec<u32> = (1..=2 * open).collect();
        Self {
            count: 2 * open,
            open: list.clone(),
            before: list,
            raw: None,
            span: None,
            lead: None,
        }
    }

    fn next(&mut self) -> u32 {
        self.count += 1;
        self.count
    }
}

/// The leaves of `events`, which are relative to `base`: those of a
/// region of text, whose first constructs a run of another piece opened
/// and whose last ones a run of another piece closes, as much as `halves`
/// tells, or those of the block. `raw` tells whether the piece starts, and
/// whether it ends, in a body line of a fenced block: the chunk of that
/// line here is one leaf with the chunk of it in the piece on that side.
fn leaves(
    base: usize,
    (events, halves): (&[Event], Option<(usize, usize)>),
    raw: (bool, bool),
    shares: (Option<usize>, Option<usize>),
    units: &mut Units,
    list: &mut Vec<Leaf>,
) {
    let from = list.len();
    let block = halves.is_none();
    // Each node that a run of another piece opens or closes is as much
    // constructs as events here enter or exit a whole one for it.
    let (enters, exits) = halves.unwrap_or_default();
    let tail = events.len() - exits;
    let closes = events[..enters]
        .iter()
        .filter(|event| event.name.sort() == Sort::Whole)
        .count();
    // A node that ends here was open before a stretch that shows no
    // start of it.
    while units.open.len() < closes {
        let unit = units.next();
        units.open.insert(0, unit);
        units.before.push(unit);
    }
    // The text is in what stays open of the nodes around it.
    let floor = units.open.len() - closes;
    let around = floor
        .checked_sub(1)
        .filter(|_| !block)
        .map_or(0, |at| units.open[at]);
    let mut level = vec![around];
    level.extend(&units.open[floor..]);
    // What the text before ended in: the innermost of them.
    let head = units.open[floor..].last().copied().unwrap_or(around);
    let mut shut = 0;
    let mut left: Vec<u32> = vec![];
    let mut stack: Vec<(u32, bool, u16)> = vec![];
    let (mut unit, mut fence, mut frames) = (around, false, 0);
    // The fenced block that the piece starts in, and the last one of it.
    let mut resumed = None;
    let mut fenced = None;
    // The raw text that the text starts in, and that it ends in.
    let mut raws = (None, None);
    let mut index = 0;
    while index < events.len() {
        let event = &events[index];
        if event.kind == Step::Exit {
            // A node that a run of a later piece closes ends with the
            // text, the innermost first.
            if index >= tail && event.name.sort() == Sort::Whole {
                left.push(unit);
            }
            if let Some(last) = stack.pop() {
                (unit, fence, frames) = last;
            }
            index += 1;
            continue;
        }
        if let Some(exit) = events.get(index + 1).filter(|next| next.kind == Step::Exit) {
            // A linked leaf of the block events is a share of an inline
            // region, whose own events hold its bytes.
            let linked = block && event.link.is_some();
            // The text of a node that a run of another piece opens or
            // closes is one of its two constructs where it holds nothing.
            if event.name.sort() == Sort::Whole {
                if index < enters && shut < closes {
                    shut += 1;
                } else if index + 1 >= tail {
                    left.push(units.next());
                }
            }
            if !linked && exit.point.index > event.point.index {
                list.push(Leaf {
                    bounds: Bounds::new(base + event.point.index, base + exit.point.index),
                    name: event.name,
                    unit,
                    loose: false,
                    sides: (false, false),
                    block,
                    fence,
                    frames,
                });
            }
            index += 2;
            continue;
        }
        stack.push((unit, fence, frames));
        match event.name.sort() {
            // The first nodes of a text are those that the text before
            // left open, where a run here closes them.
            Sort::Whole if shut < closes => {
                unit = units.open[floor + shut];
                shut += 1;
                fence = false;
            }
            Sort::Whole => {
                unit = units.next();
                fence = false;
                if block && raw_lines::is_leaf(event.name) {
                    if raw.0 && fenced.is_none() {
                        // It goes on from the piece before.
                        unit = units.raw.unwrap_or(unit);
                        resumed = Some(unit);
                    }
                    fenced = Some(unit);
                }
                let start = Some(event.point.index);
                if !block && start == shares.0 && raws.0.is_none() {
                    // It goes on from the text of the piece before, or
                    // from before the stretch.
                    match units.span {
                        Some(open) => unit = open,
                        None => units.lead = Some(unit),
                    }
                    raws.0 = Some(unit);
                }
                // The innermost construct that starts there: the text of a
                // node around it starts there too.
                if !block && start == shares.1 {
                    raws.1 = Some(unit);
                }
            }
            Sort::Part => {
                fence |= matches!(
                    event.name,
                    Name::CodeFencedFence
                        | Name::FormulaFence
                        | Name::DirectiveContainerFence
                        | Name::CommentFence
                        | Name::FrontmatterFence
                );
            }
            _ => {}
        }
        if matches!(
            event.name,
            Name::BlockQuote
                | Name::ListItem
                | Name::FootnoteDefinition
                | Name::DirectiveContainer
                | Name::DefinitionBody
        ) {
            frames += 1;
        }
        index += 1;
    }
    if !block {
        units.open.truncate(floor);
        left.reverse();
        level.extend(&left);
        units.open.append(&mut left);
        level.extend(raws.0);
        level.extend(raws.1);
        units.span = raws.1;
    }
    level.sort_unstable();
    // What the text after starts in: the innermost of what is left open,
    // or raw text that goes on.
    let foot = units
        .open
        .last()
        .copied()
        .filter(|_| !block)
        .unwrap_or(around);
    for leaf in &mut list[from..] {
        leaf.loose = level.binary_search(&leaf.unit).is_ok();
        let unit = Some(leaf.unit);
        leaf.sides = (
            leaf.loose && (leaf.unit == head || unit == raws.0),
            leaf.loose && (leaf.unit == foot || unit == raws.1),
        );
    }
    if block {
        let chunk = |leaf: &Leaf, unit: Option<u32>| {
            Some(leaf.unit) == unit
                && matches!(
                    leaf.name,
                    Name::CodeFlowChunk
                        | Name::FormulaChunk
                        | Name::CommentChunk
                        | Name::FrontmatterChunk
                        | Name::HtmlFlowData
                )
        };
        if let Some(leaf) = list[from..].first_mut().filter(|leaf| chunk(leaf, resumed)) {
            leaf.loose = true;
            leaf.sides.0 = true;
        }
        let open = fenced.filter(|_| raw.1);
        if let Some(leaf) = list[from..].last_mut().filter(|leaf| chunk(leaf, open)) {
            leaf.loose = true;
            leaf.sides.1 = true;
        }
        units.raw = open;
    }
}

/// An item of a tile: spots are in the order of the items.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct Spot {
    pub tile: usize,
    pub item: usize,
}

/// A stretch of items side by side, as a walk over the tiles found it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Run<V> {
    /// What the view of the walk makes of it, with offsets from `base`.
    pub stats: V,
    /// Where the first tile of the stretch starts.
    pub base: usize,
    /// The item that the stretch does not fit with, and what the view
    /// makes of it: none when the tiles ran out.
    pub stop: Option<(Spot, V)>,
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
                | (
                    Chain::Vacant | Chain::Table,
                    TileNode::TableRow { .. } | TileNode::TableRule { .. },
                ) => Some(Chain::Table),
                // The last lines of a leaf of one line end it where its
                // line ends: what is after them is after a complete block.
                (
                    Chain::Vacant,
                    TileNode::Leaf {
                        node,
                        open: false,
                        lines: LeafLines::Text { host, .. },
                        ..
                    },
                ) if *host == TextHost::Title || matches!(node.kind, Kind::Heading { .. }) => {
                    Some(Chain::Plain)
                }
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
                | OpenHead::PeerDefBody { rel_start, .. }
                | OpenHead::TableRow { rel_start, .. },
            )
            | TileItem::Node(TileNode::PeerDefBody { rel_start, .. }) => Some(*rel_start),
            TileItem::Node(
                TileNode::Block(node)
                | TileNode::Definition(node)
                | TileNode::ListItem { node, .. }
                | TileNode::TableRow { node }
                | TileNode::Leaf { node, .. },
            ) => Some(node.span.start),
            TileItem::Node(
                TileNode::TableStart { rel_span, .. } | TileNode::TableRule { rel_span, .. },
            ) => Some(rel_span.start),
            TileItem::Node(TileNode::AnchorLine { rel_line_span, .. }) => Some(rel_line_span.start),
            TileItem::ItemStep { .. } | TileItem::Close(_) => None,
        }
    }
}

/// The summary of each of `items`, the first of which is at depth `entry`,
/// and the lines of a list item that are summed up after it.
///
/// What the lines of a list item do to its list is told by an item step,
/// which comes before the items of the scope it is of: it is summed up
/// where the items are at the depth of that scope, at the step or else
/// after the item that closes down to it.
#[must_use]
fn parts(entry: usize, items: &[TileItem]) -> Vec<(TileStats, Option<BodyRun>)> {
    let mut out = Vec::with_capacity(items.len());
    let mut depth = entry;
    let mut waits: Vec<(usize, BodyRun)> = Vec::new();
    for item in items {
        let mut piece = TileStats::of_item(item);
        let mut after = None;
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
                    piece = TileStats::of_body(body);
                } else {
                    waits.push((item_depth + 1, body));
                }
            }
            TileItem::Open(_) => depth += 1,
            TileItem::Close(_) => {
                depth = depth.saturating_sub(1);
                if let Some(at) = waits.iter().position(|(scope, _)| *scope == depth) {
                    after = Some(waits.swap_remove(at).1);
                }
            }
            TileItem::Node(_) => {}
        }
        out.push((piece, after));
    }
    out
}

impl TileStats {
    /// The summary of the one tile `rec`.
    #[must_use]
    fn of_tile(rec: &TileRecord) -> Self {
        // What the tile read past its end, and what its lines were asked
        // of the text right after it.
        let ahead = rec
            .hosts
            .iter()
            .map(|host| host.data.follows.bytes)
            .fold(rec.read_ahead_bytes, usize::max);
        let reach = if ahead > 0 { rec.tile_bytes + ahead } else { 0 };
        let entry = rec.entry_state.depth();
        let mut stats = TileStats::level();
        for (piece, body) in parts(entry, &rec.rel_items) {
            stats = stats.combine(&piece);
            if let Some(body) = body {
                stats = stats.combine(&TileStats::of_body(body));
            }
        }
        debug_assert_eq!(
            stats.balance.exit_from(entry),
            rec.exit_state.depth(),
            "the items of a tile leave open what the tile leaves open"
        );
        // A row that is open where the tile starts and where it ends is
        // kept, as the containers around it are.
        debug_assert_eq!(
            stats.balance.low_from(entry),
            Some(rec.kept_depth + usize::from(rec.entry_state.in_row() && rec.exit_state.in_row())),
            "the items of a tile close what the tile closes"
        );
        // The least depth that a line of the tile holds, and what the
        // tile leaves open from there.
        let held = rec.held_depth.min(rec.kept_depth);
        stats.firm = Balance {
            closes: u32::try_from(entry - held).unwrap_or(u32::MAX),
            opens: u32::try_from(stats.balance.exit_from(entry) - held).unwrap_or(u32::MAX),
        };
        // What the tile comes to where it starts in text, and where it
        // starts in raw text: lines that the raw text holds as written
        // have the tokens of it, and read as no text.
        let mark = rec.mark();
        let tokens = rec.tokens(false);
        let end = |raw: bool| {
            let seen = stats.seen(raw);
            let read = match rec.veil_mark().filter(|_| raw) {
                Some(mark) => (Seal::of(rec.tile_bytes, mark), rec.tokens(true)),
                None => (Seal::of(rec.tile_bytes, mark), tokens),
            };
            seen.combine(&TileStats::end(
                (
                    rec.tile_bytes,
                    rec.exit_state.ends_tile() && !seen.text.open,
                ),
                reach,
                rec.tail_blank_quotes,
                read,
                seen.text.open,
            ))
        };
        let mut all = end(false);
        all.veil = end(true).text;
        // The brackets of no construct of the hosts, but of the lines that
        // raw text open where the piece starts holds as written, where the
        // piece closes none of it.
        let bares = |veiled: Option<&Node>| {
            rec.hosts
                .iter()
                .filter(|host| !veiled.is_some_and(|node| hosted(node, host)))
                .flat_map(|host| &host.data.bare)
                .fold(Bares::default(), |sum, bracket| {
                    sum.combine(match bracket.role {
                        BareRole::Open { .. } => Bares::one(true),
                        BareRole::Close => Bares::one(false),
                        BareRole::NoteOpen | BareRole::NoteClose | BareRole::Link => Bares::note(),
                    })
                })
        };
        all.text.bares = bares(None);
        all.veil.bares = match rec.veiled() {
            Some((_, node)) if all.veil.open => bares(Some(node)),
            _ => all.text.bares,
        };
        // The cells of a row that goes on after the piece, which starts in
        // it where it is open in none where the piece starts.
        all.row = RowCells {
            cells: rec.row_cells,
            fresh: !rec.entry_state.mid_row(),
        };
        all.told()
    }
}

impl TreeStats for TileStats {
    type Flow = bool;

    fn combine(&self, right: &Self) -> Self {
        TileStats::combine(self, right)
    }

    fn flow(&self, flow: bool) -> bool {
        self.flows(flow)
    }
}

impl TreeItem for TileRecord {
    type Stats = TileStats;

    fn stats(&self) -> TileStats {
        self.cached_stats
    }
}

/// The tiles of a document, in order, with their summaries.
#[derive(Clone, Debug, Default)]
pub struct TileTree {
    tree: SumTree<TileRecord>,
}

impl TileTree {
    #[must_use]
    pub fn from_records(records: &[Arc<TileRecord>]) -> Self {
        Self {
            tree: SumTree::from_items(records),
        }
    }

    /// How many pieces the tree has.
    #[must_use]
    pub fn piece_count(&self) -> usize {
        self.tree.count()
    }

    /// How many tiles the pieces make: a tile is the pieces of its lines.
    #[must_use]
    pub fn tile_count(&self) -> usize {
        self.tree.all::<Tiles>().tiles
    }

    /// The pieces of tile `tile`: the first, and past the last (`O(log B)`).
    #[must_use]
    pub fn tile_pieces(&self, tile: usize) -> Option<Range<usize>> {
        let past = |count: usize| self.tree.seek(|sum: &Tiles| sum.tiles > count);
        let last = past(tile)?.index;
        let first = match tile.checked_sub(1) {
            Some(before) => past(before)?.index + 1,
            None => 0,
        };
        Some(first..last + 1)
    }

    /// How much cells of the row that piece `piece` starts in, in its
    /// line, end in the pieces before (`O(log B)`): the column of the
    /// first cell of the piece. No piece holds it, so a cell more or less
    /// before reads no piece after again.
    #[must_use]
    pub(crate) fn cells_before(&self, piece: usize) -> usize {
        match self.tile_at(piece) {
            Some((_, rec)) if rec.entry_state.mid_row() => self.sum_as::<RowCells>(0..piece).cells,
            _ => 0,
        }
    }

    /// How much cells of the row that piece `piece` starts in, in its
    /// line, its table has a column for: those of the piece after them
    /// are in no row (`O(log B)`). Of a piece that starts in no row, all.
    #[must_use]
    pub(crate) fn room(&self, piece: usize) -> usize {
        match self.tile_at(piece) {
            Some((_, rec)) if rec.entry_state.in_row() => match rec.entry_state.flow {
                FlowState::TableRow { columns, .. } => {
                    columns.saturating_sub(self.cells_before(piece))
                }
                _ => usize::MAX,
            },
            _ => usize::MAX,
        }
    }

    /// What `V` makes of the pieces `pieces`, as they read from what the
    /// first of them starts in (`O(log B)`).
    #[must_use]
    pub(crate) fn sum_as<V: View<TileStats>>(&self, pieces: Range<usize>) -> V {
        let mut sum = V::default();
        self.tree.walk(pieces.start, &mut |visit| {
            let (stats, flow) = match &visit {
                Visit::Tree { stats, first, flow } if first + stats.pieces <= pieces.end => {
                    (*stats, *flow)
                }
                Visit::Tree { first, .. } if *first < pieces.end => return Walk::Open,
                Visit::Item { item, index, flow } if *index < pieces.end => {
                    (&item.cached_stats, *flow)
                }
                _ => return Walk::Stop,
            };
            sum = sum.then(&V::of(stats, flow));
            Walk::Pass
        });
        sum
    }

    /// The pieces of `pieces` whose text has brackets of no construct
    /// ([`Bares`]), each with whether raw text is open where it starts: a
    /// stretch with none is passed by its summary (`O(log B)` a piece).
    #[must_use]
    pub(crate) fn bare_pieces(&self, pieces: Range<usize>) -> Vec<(usize, bool)> {
        let mut out = vec![];
        self.tree.walk(pieces.start, &mut |visit| match visit {
            Visit::Tree { first, .. } if first >= pieces.end => Walk::Stop,
            Visit::Tree { stats, flow, .. } if !stats.lex(flow).bares.marks => Walk::Pass,
            Visit::Tree { .. } => Walk::Open,
            Visit::Item { index, .. } if index >= pieces.end => Walk::Stop,
            Visit::Item { item, index, flow } => {
                if item.cached_stats.lex(flow).bares.marks {
                    out.push((index, flow));
                }
                Walk::Pass
            }
        });
        out
    }

    /// The last piece before piece `before` with which the pieces from
    /// it to `before` leave `need` brackets of no construct open, or more
    /// ([`Bares`]): what the `]` after `before` that close none in them
    /// close. A stretch that leaves fewer open is passed by its summary
    /// (`O(log B)`).
    #[must_use]
    pub(crate) fn bare_back(&self, before: usize, need: u32) -> Option<usize> {
        let (mut sum, mut found) = (Bares::default(), None);
        self.tree.walk_back(before, &mut |visit| {
            let (stats, flow, index) = match &visit {
                Visit::Tree { stats, flow, .. } => (*stats, *flow, None),
                Visit::Item { item, index, flow } => (&item.cached_stats, *flow, Some(*index)),
            };
            let next = Bares::of(stats, flow).combine(sum);
            if next.balance.opens < need {
                sum = next;
                return Walk::Pass;
            }
            match index {
                Some(index) => {
                    found = Some(index);
                    Walk::Stop
                }
                None => Walk::Open,
            }
        });
        found
    }

    /// The first piece from piece `from` on with which the pieces from
    /// `from` to it close `need` brackets of no construct of those before,
    /// or more ([`TileTree::bare_back`], `O(log B)`).
    #[must_use]
    pub(crate) fn bare_ahead(&self, from: usize, need: u32) -> Option<usize> {
        let (mut sum, mut found) = (Bares::default(), None);
        self.tree.walk(from, &mut |visit| {
            let (stats, flow, index) = match &visit {
                Visit::Tree { stats, flow, .. } => (*stats, *flow, None),
                Visit::Item { item, index, flow } => (&item.cached_stats, *flow, Some(*index)),
            };
            let next = sum.combine(Bares::of(stats, flow));
            if next.balance.closes < need {
                sum = next;
                return Walk::Pass;
            }
            match index {
                Some(index) => {
                    found = Some(index);
                    Walk::Stop
                }
                None => Walk::Open,
            }
        });
        found
    }

    /// Whether raw text of a paragraph is open where piece `piece`
    /// starts, or where the pieces end (`O(log B)`).
    #[must_use]
    pub(crate) fn raw_at(&self, piece: usize) -> bool {
        match self.tree.place::<()>(piece) {
            Some(place) => place.flow,
            None => self.tree.stats().is_some_and(|all| all.flows(false)),
        }
    }

    /// How much of the pieces `here`, from the first on or from the last
    /// back, are cut and read each by its own as those of `there` of
    /// `other` are, of `most` at the most (`O(log B)` a step of the
    /// search, and as much steps as `most` has bits).
    #[must_use]
    pub(crate) fn same_run(
        &self,
        here: &Range<usize>,
        (other, there): (&Self, &Range<usize>),
        (most, back): (usize, bool),
    ) -> usize {
        let part = |pieces: &Range<usize>, count: usize| {
            if back {
                pieces.end - count..pieces.end
            } else {
                pieces.start..pieces.start + count
            }
        };
        let same = |count: usize| {
            let Seals(one) = self.sum_as(part(here, count));
            let Seals(two) = other.sum_as(part(there, count));
            one.same(two).1
        };
        let (mut least, mut most) = (0, most);
        while least < most {
            let mid = (least + most).div_ceil(2);
            if same(mid) {
                least = mid;
            } else {
                most = mid - 1;
            }
        }
        least
    }

    /// Piece `piece`, with what `V` makes of the pieces before it and
    /// whether raw text is open where it starts (`O(log B)`).
    #[must_use]
    pub(crate) fn before<V: View<TileStats>>(
        &self,
        piece: usize,
    ) -> Option<(V, bool, &Arc<TileRecord>)> {
        let place = self.tree.place::<V>(piece)?;
        Some((place.before, place.flow, place.item))
    }

    /// The first piece with which the pieces up to and with it have more
    /// than `count` tokens, read as one, with the tokens of the pieces
    /// before it and whether raw text is open where it starts
    /// (`O(log B)`).
    #[must_use]
    pub(crate) fn past_tokens(
        &self,
        count: usize,
    ) -> Option<(usize, TokenRun, bool, &Arc<TileRecord>)> {
        let place = self.tree.seek(|sum: &Tokens| sum.0.count > count)?;
        Some((place.index, place.before.0, place.flow, place.item))
    }

    /// The tile that piece `piece` is of (`O(log B)`).
    #[must_use]
    pub fn tile_of(&self, piece: usize) -> Option<usize> {
        Some(self.tree.place::<Tiles>(piece)?.before.tiles)
    }

    /// How much nodes right in the document are before its blocks: its
    /// metadata, which is the first node of the tiles where it has one.
    fn front(&self) -> usize {
        let first = self.tile_at(0).and_then(|(_, rec)| rec.rel_items.first());
        usize::from(matches!(
            first,
            Some(TileItem::Node(TileNode::Block(node) | TileNode::Leaf { node, .. }))
                if matches!(node.kind, Kind::Metadata { .. })
        ))
    }

    #[must_use]
    pub fn ast_block_count(&self) -> usize {
        self.tree.all::<Blocks>().blocks_from(0, 0).unwrap_or(0) - self.front()
    }

    #[must_use]
    pub fn total_bytes(&self) -> usize {
        self.tree.all::<Bytes>().0
    }

    /// Look up tile `tile_idx` and its absolute start byte in `O(log B)`.
    #[must_use]
    pub fn tile_at(&self, tile_idx: usize) -> Option<(usize, &Arc<TileRecord>)> {
        let place = self.tree.place::<Bytes>(tile_idx)?;
        Some((place.before.0, place.item))
    }

    /// Find `(tile_idx, tile_start_byte, rec)` matching `aim`, by the order of the `OrderKey`s.
    #[must_use]
    pub fn tile_at_order_key(&self, aim: &OrderKey) -> Option<(usize, usize, &Arc<TileRecord>)> {
        let place = self.tree.search::<Bytes>(|rec| rec.order_key.cmp(aim))?;
        Some((place.index, place.before.0, place.item))
    }

    /// Find the tile at `byte_offset` in `O(log B)`, returning `(tile_idx, tile_start, rec)`.
    #[must_use]
    pub fn tile_at_byte(&self, byte_offset: usize) -> Option<(usize, usize, &Arc<TileRecord>)> {
        let clamped = byte_offset.min(self.total_bytes());
        let place = self.tree.seek(|sum: &Bytes| sum.0 > clamped)?;
        Some((place.index, place.before.0, place.item))
    }

    /// Each tile in `0..limit_tile` that read as far as `mark_offset`
    /// (`read_ahead_bytes > 0`), in order, and how much steps finding them
    /// took: a subtree whose `max_reach` falls short is passed, so a tile
    /// costs `O(log B)`.
    #[must_use]
    pub fn reach_tiles(&self, limit_tile: usize, mark_offset: usize) -> (Vec<usize>, usize) {
        let Some(all) = self.tree.stats() else {
            return (Vec::new(), 1);
        };
        let cap = limit_tile.min(all.pieces);
        if cap == 0 || all.max_reach == 0 || all.max_reach < mark_offset {
            return (Vec::new(), 1);
        }
        let mut steps = 0usize;
        let mut byte_pos = 0usize;
        let mut found = Vec::new();
        self.tree.walk(0, &mut |visit| {
            steps += 1;
            match visit {
                Visit::Tree { stats, first, .. } => {
                    if first >= cap {
                        return Walk::Stop;
                    }
                    if stats.max_reach == 0 || byte_pos + stats.max_reach < mark_offset {
                        byte_pos += stats.bytes;
                        return Walk::Pass;
                    }
                    Walk::Open
                }
                Visit::Item { item, index, .. } => {
                    if index >= cap {
                        return Walk::Stop;
                    }
                    if item.read_ahead_bytes > 0
                        && byte_pos + item.tile_bytes + item.read_ahead_bytes >= mark_offset
                    {
                        found.push(index);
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
    pub(crate) fn block_spot(&self, index: usize) -> Option<(Spot, usize, &Arc<TileRecord>)> {
        let index = index + self.front();
        let past = |scope: &Blocks| scope.blocks_from(0, 0).is_some_and(|blocks| blocks > index);
        if !past(&self.tree.all()) {
            return None;
        }
        let place = self.tree.seek(|(scope, _): &(Blocks, Bytes)| past(scope))?;
        let (mut scope, Bytes(start)) = place.before;
        for (item, piece) in place.item.views::<Blocks>(place.flow).iter().enumerate() {
            scope = scope.then(piece);
            if past(&scope) {
                let spot = Spot {
                    tile: place.index,
                    item,
                };
                return Some((spot, start, place.item));
            }
        }
        None
    }

    /// The bounds of top-level block `index`, in `O(log B)`.
    #[must_use]
    pub fn ast_block_bounds(&self, index: usize) -> Option<Bounds> {
        let (spot, base, rec) = self.block_spot(index)?;
        let start = base + rec.rel_items.get(spot.item)?.start()?;
        let run = self.run_ahead(spot, |scope: &Peers| {
            scope.blocks_from(0, 0).is_some_and(|blocks| blocks <= 1)
        });
        let end = run.stats.scope.end.map_or(start, |end| run.base + end);
        Some(Bounds::new(start, end.max(start)))
    }

    /// The depth at the item at `spot`: how many containers are open
    /// before it. The depth where the tiles end, past the last of them.
    pub(crate) fn depth_at(&self, spot: Spot) -> usize {
        let Some(rec) = self.tree.item(spot.tile) else {
            return self
                .piece_count()
                .checked_sub(1)
                .and_then(|last| self.tree.item(last))
                .map_or(0, |rec| rec.exit_state.depth());
        };
        let entry = rec.entry_state.depth();
        if spot.item == 0 {
            return entry;
        }
        rec.views::<Depths>(false)
            .iter()
            .take(spot.item)
            .fold(Depths::default(), |all, piece| all.then(piece))
            .0
            .exit_from(entry)
    }

    /// The first tile from the tile `from` on that holds a line which
    /// goes on in less containers than are open where the tile `from`
    /// starts, less `slack`, as the tiles tell ([`TileStats::firm`]): the
    /// count of the tiles when none does. A stretch of tiles with no such
    /// line is passed whole: `O(log B)`.
    pub(crate) fn firm_ahead(&self, from: usize, slack: u32) -> usize {
        let mut firm = Balance::default();
        let mut stop = self.piece_count();
        self.tree.walk(from, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                let next = firm.combine(stats.firm);
                if next.closes > slack {
                    return Walk::Open;
                }
                firm = next;
                Walk::Pass
            }
            Visit::Item { item, index, .. } => {
                let next = firm.combine(item.cached_stats.firm);
                if next.closes > slack {
                    stop = index;
                    return Walk::Stop;
                }
                firm = next;
                Walk::Pass
            }
        });
        stop
    }

    /// The longest stretch of items from the item at `from` on that
    /// `fits`, as `V` sees it, where a stretch that fits does so without
    /// its last items too. A stretch of tiles that fits whole is passed
    /// whole, by the part of its summary that `V` takes: `O(log B)`.
    pub(crate) fn run_ahead<V: View<TileStats>>(
        &self,
        from: Spot,
        fits: impl Fn(&V) -> bool,
    ) -> Run<V> {
        let mut stats = V::default();
        let mut base = self.total_bytes();
        let mut first = from.tile;
        if let Some(place) = self.tree.place::<Bytes>(from.tile) {
            base = place.before.0;
            if from.item > 0 {
                let rec = place.item;
                let list = rec.views::<V>(place.flow);
                for (item, piece) in list.iter().enumerate().skip(from.item) {
                    let next = stats.then(piece);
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
                if from.item < list.len() {
                    stats = stats.then(&rec.tail_as(place.flow));
                } else {
                    base += rec.tile_bytes;
                }
                first += 1;
            }
        }
        let mut stop = None;
        self.tree.walk(first, &mut |visit| match visit {
            Visit::Tree {
                stats: all, flow, ..
            } => {
                let next = stats.then(&V::of(all, flow));
                if !fits(&next) {
                    return Walk::Open;
                }
                stats = next;
                Walk::Pass
            }
            Visit::Item {
                item: rec,
                index,
                flow,
            } => {
                let next = stats.then(&V::of(&rec.cached_stats, flow));
                if fits(&next) {
                    stats = next;
                    return Walk::Pass;
                }
                for (item, piece) in rec.views::<V>(flow).iter().enumerate() {
                    let next = stats.then(piece);
                    if !fits(&next) {
                        stop = Some((Spot { tile: index, item }, *piece));
                        return Walk::Stop;
                    }
                    stats = next;
                }
                stats = stats.then(&rec.tail_as(flow));
                Walk::Pass
            }
        });
        let cut = stop.map_or(
            Spot {
                tile: self.piece_count(),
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

    /// The longest stretch of items before the item at `before` that
    /// `fits`, as `V` sees it, where a stretch that fits does so without
    /// its first items too. A stretch of tiles that fits whole is passed
    /// whole, by the part of its summary that `V` takes: `O(log B)`.
    pub(crate) fn run_back<V: View<TileStats>>(
        &self,
        before: Spot,
        fits: impl Fn(&V) -> bool,
    ) -> Run<V> {
        let mut stats = V::default();
        let mut base = self.total_bytes();
        let mut limit = self.piece_count();
        if let Some(place) = self.tree.place::<Bytes>(before.tile) {
            base = place.before.0;
            limit = before.tile;
            if before.item > 0 {
                let rec = place.item;
                let list = rec.views::<V>(place.flow);
                let to = before.item.min(list.len());
                if to == list.len() {
                    stats = rec.tail_as(place.flow);
                }
                for item in (0..to).rev() {
                    let next = list[item].then(&stats);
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
            Visit::Tree {
                stats: all, flow, ..
            } => {
                let next = V::of(all, flow).then(&stats);
                if !fits(&next) {
                    return Walk::Open;
                }
                stats = next;
                base -= all.bytes;
                Walk::Pass
            }
            Visit::Item {
                item: rec,
                index,
                flow,
            } => {
                let next = V::of(&rec.cached_stats, flow).then(&stats);
                if fits(&next) {
                    stats = next;
                    base -= rec.tile_bytes;
                    return Walk::Pass;
                }
                let list = rec.views::<V>(flow);
                let mut part: V = rec.tail_as(flow);
                for item in (0..list.len()).rev() {
                    let next = list[item].then(&part);
                    if !fits(&next.then(&stats)) {
                        stop = Some((Spot { tile: index, item }, list[item]));
                        break;
                    }
                    part = next;
                }
                stats = part.then(&stats);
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
    pub fn replace_tile(&self, tile_idx: usize, replacement: &Arc<TileRecord>) -> Self {
        Self {
            tree: self
                .tree
                .splice(tile_idx, tile_idx + 1, core::slice::from_ref(replacement)),
        }
    }

    /// The tree with `records` where its tiles `tiles` are (`O(log B)`
    /// and the records).
    #[must_use]
    pub(crate) fn splice(&self, tiles: Range<usize>, records: &[Arc<TileRecord>]) -> Self {
        Self {
            tree: self.tree.splice(tiles.start, tiles.end, records),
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
        let limit = end_tile.min(self.piece_count());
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

    /// The tiles from tile `from` on, in order.
    pub(crate) fn records(&self, from: usize) -> impl Iterator<Item = &Arc<TileRecord>> {
        self.tree.items(from)
    }

    /// Iterate all `(tile_start_byte, &Arc<TileRecord>)` pairs in document order.
    #[must_use]
    pub fn iter_tiles(&self) -> Vec<(usize, &Arc<TileRecord>)> {
        let mut out = Vec::with_capacity(self.piece_count());
        let mut pos = 0usize;
        for rec in self.tree.items(0) {
            out.push((pos, rec));
            pos += rec.tile_bytes;
        }
        out
    }
}

/// A run of tiles to build a tree of: tiles of a tree as they are, or
/// records.
#[derive(Clone, Debug)]
pub(crate) enum BlockPiece {
    Tiles(SumTree<TileRecord>),
    Records(Vec<Arc<TileRecord>>),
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

/// The paragraph that a block identifier line `#id#` is when it gives its
/// identifier to no peer: `name` is where the identifier with its markers
/// is, `line` where the line is.
#[must_use]
pub(crate) fn anchor_text(id: &str, name: Bounds, line: Bounds) -> Node {
    let text = Node::new(
        Kind::Text {
            literal: format!("#{id}#"),
        },
        name,
    );
    Node::new(
        Kind::Paragraph {
            content: vec![text],
        },
        line,
    )
}

/// Content summed up to one number.
struct Mark(u64);

impl Mark {
    /// Each bit of `word` reaches each bit of the sum: two words that
    /// differ in turn do not cancel.
    fn word(&mut self, word: u64) {
        let mut sum = (self.0 ^ word).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        sum ^= sum >> 29;
        sum = sum.wrapping_mul(0x94D0_49BB_1331_11EB);
        self.0 = sum ^ (sum >> 32);
    }

    fn size(&mut self, size: usize) {
        self.word(size as u64);
    }

    fn bounds(&mut self, bounds: Bounds) {
        self.size(bounds.start);
        self.size(bounds.end);
    }

    fn flows(&mut self, flows: &[Flow]) {
        self.size(flows.len());
        for flow in flows {
            self.word(*flow as u64);
        }
    }

    fn text(&mut self, text: &str) {
        self.size(text.len());
        for part in text.as_bytes().chunks(8) {
            let mut word = [0u8; 8];
            word[..part.len()].copy_from_slice(part);
            self.word(u64::from_le_bytes(word));
        }
    }

    fn option(&mut self, text: Option<&str>) {
        match text {
            Some(text) => {
                self.word(1);
                self.text(text);
            }
            None => self.word(0),
        }
    }

    fn destination(&mut self, dest: &Destination) {
        match dest {
            Destination::Url(url) => {
                self.word(1);
                self.text(url);
            }
            Destination::Cross { path, anchor } => {
                self.word(2);
                self.text(path);
                self.option(anchor.as_deref());
            }
            Destination::Reference(label) => {
                self.word(3);
                self.text(label);
            }
        }
    }

    fn dimensions(&mut self, dimensions: Option<Dimensions>) {
        match dimensions {
            Some(found) => {
                self.word(1 + u64::from(found.width));
                self.word(found.height.map_or(0, |height| 1 + u64::from(height)));
            }
            None => self.word(0),
        }
    }

    fn value(&mut self, value: Option<&Value>) {
        match value {
            None => self.word(0),
            Some(Value::Scalar(Scalar::Null)) => self.word(1),
            Some(Value::Scalar(Scalar::Bool(flag))) => self.word(2 + u64::from(*flag)),
            Some(Value::Scalar(Scalar::Number(text))) => {
                self.word(4);
                self.text(text);
            }
            Some(Value::Scalar(Scalar::Text(text))) => {
                self.word(5);
                self.text(text);
            }
            Some(Value::List(list)) => {
                self.word(6);
                self.size(list.len());
                for item in list {
                    match item {
                        Item::Number(text) => {
                            self.word(1);
                            self.text(text);
                        }
                        Item::Text(text) => {
                            self.word(2);
                            self.text(text);
                        }
                    }
                }
            }
        }
    }

    /// The fields of `kind` that are not nodes, and how the nodes it owns
    /// are shared out among its fields.
    #[allow(clippy::too_many_lines)]
    fn kind(&mut self, kind: &Kind) {
        match kind {
            Kind::Document { metadata, content } => {
                self.word(1);
                self.word(u64::from(metadata.is_some()));
                self.size(content.len());
            }
            Kind::Callout {
                variant,
                collapsed,
                title,
                content,
            } => {
                self.word(2);
                self.option(variant.as_deref());
                self.word(collapsed.map_or(0, |flag| 1 + u64::from(flag)));
                self.size(title.as_ref().map_or(0, |title| 1 + title.len()));
                self.size(content.len());
            }
            Kind::Paragraph { content } => {
                self.word(3);
                self.size(content.len());
            }
            Kind::Heading { level, content } => {
                self.word(4);
                self.word(u64::from(*level));
                self.size(content.len());
            }
            Kind::ThematicBreak => self.word(5),
            Kind::List {
                flavor,
                start,
                delimiter,
                tight,
                items,
            } => {
                self.word(6);
                self.word(*flavor as u64);
                self.word(start.map_or(0, |start| start.wrapping_add(1)));
                self.word(delimiter.map_or(0, |found| 1 + found as u64));
                self.word(u64::from(*tight));
                self.size(items.len());
            }
            Kind::ListItem { status, content } => {
                self.word(7);
                self.word(status.map_or(0, |found| 1 + found as u64));
                self.size(content.len());
            }
            Kind::CodeBlock {
                info,
                language,
                literal,
                fenced,
                closed,
            } => {
                self.word(8);
                self.option(info.as_deref());
                self.option(language.as_deref());
                self.text(literal);
                self.word(u64::from(*fenced) | u64::from(*closed) << 1);
            }
            Kind::HtmlBlock { literal } => {
                self.word(9);
                self.text(literal);
            }
            Kind::FormulaBlock { literal } => {
                self.word(10);
                self.text(literal);
            }
            Kind::Table {
                columns,
                head,
                content,
            } => {
                self.word(11);
                self.flows(columns);
                self.size(head.len());
                self.size(content.len());
            }
            Kind::TableRow { cells } => {
                self.word(12);
                self.size(cells.len());
            }
            Kind::TableCell { content } => {
                self.word(13);
                self.size(content.len());
            }
            Kind::DirectiveBlock {
                name,
                label,
                content,
            } => {
                self.word(14);
                self.text(name);
                self.word(u64::from(label.is_some()));
                self.size(content.len());
            }
            Kind::DirectiveLabel { content } => {
                self.word(15);
                self.size(content.len());
            }
            Kind::Text { literal } => {
                self.word(16);
                self.text(literal);
            }
            Kind::SoftBreak => self.word(17),
            Kind::LineBreak => self.word(18),
            Kind::Code { literal } => {
                self.word(19);
                self.text(literal);
            }
            Kind::Html { literal } => {
                self.word(20);
                self.text(literal);
            }
            Kind::CrossLink { dest, label } => {
                self.word(21);
                self.destination(dest);
                self.option(label.as_deref());
            }
            Kind::CrossEmbed {
                dest,
                label,
                dimensions,
            } => {
                self.word(22);
                self.destination(dest);
                self.option(label.as_deref());
                self.dimensions(*dimensions);
            }
            Kind::Comment { literal } => {
                self.word(23);
                self.text(literal);
            }
            Kind::Formula { mode, literal } => {
                self.word(24);
                self.word(*mode as u64);
                self.text(literal);
            }
            Kind::Emphasis { content } => {
                self.word(25);
                self.size(content.len());
            }
            Kind::Strong { content } => {
                self.word(26);
                self.size(content.len());
            }
            Kind::Strikethrough { content } => {
                self.word(27);
                self.size(content.len());
            }
            Kind::Mark { content } => {
                self.word(28);
                self.size(content.len());
            }
            Kind::Insertion { content } => {
                self.word(29);
                self.size(content.len());
            }
            Kind::Span { content } => {
                self.word(30);
                self.size(content.len());
            }
            Kind::Superscript { content } => {
                self.word(31);
                self.size(content.len());
            }
            Kind::Subscript { content } => {
                self.word(32);
                self.size(content.len());
            }
            Kind::Link {
                dest,
                title,
                content,
            } => {
                self.word(33);
                self.destination(dest);
                self.option(title.as_deref());
                self.size(content.len());
            }
            Kind::Embed {
                dest,
                title,
                dimensions,
                content,
            } => {
                self.word(34);
                self.destination(dest);
                self.option(title.as_deref());
                self.dimensions(*dimensions);
                self.size(content.len());
            }
            Kind::Directive { name, label } => {
                self.word(35);
                self.text(name);
                self.word(u64::from(label.is_some()));
            }
            Kind::Cite { citations } => {
                self.word(36);
                self.size(citations.len());
            }
            Kind::Topic { name } => {
                self.word(37);
                self.text(name);
            }
            Kind::DefinitionList { definitions } => {
                self.word(38);
                self.size(definitions.len());
            }
            Kind::Definition {
                term,
                bodies,
                compact,
            } => {
                self.word(39);
                self.word(u64::from(*compact));
                self.size(term.len());
                self.size(bodies.len());
                for each in bodies {
                    self.size(each.len());
                }
            }
            Kind::Citation {
                referent,
                prefix,
                suffix,
            } => {
                self.word(40);
                match referent {
                    Referent::Bib { key, mode } => {
                        self.word(1);
                        self.text(key);
                        self.word(*mode as u64);
                    }
                    Referent::Footnote(Note::Label(label)) => {
                        self.word(2);
                        self.text(label);
                    }
                    Referent::Footnote(Note::Inline(_)) => self.word(3),
                }
                self.size(prefix.len());
                self.size(suffix.len());
            }
            Kind::Footnote { label, content } => {
                self.word(41);
                self.option(label.as_deref());
                self.size(content.len());
            }
            Kind::Metadata { fields } => {
                self.word(42);
                for value in [
                    &fields.name,
                    &fields.title,
                    &fields.subtitle,
                    &fields.time,
                    &fields.date,
                    &fields.authors,
                    &fields.keywords,
                    &fields.abstract_,
                    &fields.state,
                    &fields.comment,
                ] {
                    self.value(value.as_ref());
                }
            }
            Kind::Reference { label, dest, title } => {
                self.word(43);
                self.text(label);
                self.destination(dest);
                self.option(title.as_deref());
            }
        }
    }

    /// `nodes` and each node they own, with no recursion.
    fn nodes<'a>(&mut self, nodes: impl IntoIterator<Item = &'a Node>) {
        let mut left: Vec<&Node> = nodes.into_iter().collect();
        self.size(left.len());
        left.reverse();
        while let Some(node) = left.pop() {
            self.bounds(node.span);
            self.option(node.anchor.as_deref());
            self.size(node.attributes.classes.len());
            for class in &node.attributes.classes {
                self.text(class);
            }
            self.size(node.attributes.records.len());
            for record in &node.attributes.records {
                self.text(&record.name);
                self.text(&record.value);
            }
            self.kind(&node.kind);
            left.extend(node.owned().into_iter().rev());
        }
    }

    /// What the tokens of a tile read of its leaves: where each is, its
    /// class, and for a delimiter the construct it pairs in, as the place
    /// of that construct among those that have delimiters.
    fn leaves(&mut self, leaves: &[Leaf]) {
        let mut units: BTreeMap<u32, usize> = BTreeMap::new();
        self.size(leaves.len());
        for leaf in leaves {
            self.bounds(leaf.bounds);
            match leaf.name.sort() {
                Sort::Content | Sort::Whole | Sort::Part => self.word(1),
                Sort::Prefix => {
                    self.word(2);
                    self.word(u64::from(leaf.frames));
                }
                Sort::Space => self.word(3),
                Sort::Literal => self.word(4),
                Sort::Lone => self.word(5),
                Sort::Unclosed => self.word(6),
                Sort::UnclosedInner => self.word(7),
                Sort::Unmatched => self.word(8),
                Sort::UnresolvedOpen => self.word(9),
                Sort::UnresolvedClose => self.word(10),
                Sort::Delimiter => {
                    self.word(11);
                    let next = units.len() + 1;
                    let place = if leaf.unit == 0 {
                        0
                    } else {
                        *units.entry(leaf.unit).or_insert(next)
                    };
                    self.size(place);
                    // The fence of a container pairs with the other fence
                    // of that container.
                    let fence = match leaf.name {
                        Name::CodeFencedFenceSequence | Name::FormulaSequence => 1,
                        Name::DirectiveContainerSequence => 2,
                        _ => 0,
                    };
                    self.word(fence | u64::from(leaf.fence) << 2 | u64::from(leaf.block) << 3);
                }
            }
        }
    }
}

/// What [`TileRecord::mark`] tells of `rec`. The lines of the item
/// `veiled`, when one is told, are held as they are written: what they
/// hold so tells, and not what they read as in text.
fn own_mark(rec: &TileRecord, veiled: Option<usize>) -> u64 {
    let mut mark = Mark(0xCBF2_9CE4_8422_2325);
    mark.size(rec.tile_bytes);
    for (index, item) in rec.rel_items.iter().enumerate() {
        match item {
            TileItem::Node(TileNode::Leaf { node, .. }) if veiled == Some(index) => {
                mark.word(21);
                mark.bounds(node.span);
                // What the lines hold, each stretch of one sort: where
                // the text that they were read as cuts it is not of it.
                let sort = |name: Name| {
                    u64::from(name == Name::Data) | u64::from(name == Name::SpaceOrTab) << 1
                };
                let mut held: Option<(Bounds, u64)> = None;
                let hosts = || rec.hosts.iter().filter(|host| hosted(node, host));
                for host in hosts() {
                    mark.word(host.data.written);
                }
                for (bounds, name) in hosts().flat_map(|host| &host.data.veil) {
                    match &mut held {
                        Some((last, was)) if last.end == bounds.start && *was == sort(*name) => {
                            last.end = bounds.end;
                        }
                        _ => {
                            if let Some((last, was)) = held.replace((*bounds, sort(*name))) {
                                mark.bounds(last);
                                mark.word(was);
                            }
                        }
                    }
                }
                if let Some((last, was)) = held {
                    mark.bounds(last);
                    mark.word(was);
                }
            }
            // A step of an item tells how its list is spaced, which is a
            // field of the list, and where a container ends in the tile
            // is of the containers around it, which the walk tells: the
            // tile reads the same with each.
            TileItem::ItemStep { .. } | TileItem::Close(_) => {}
            TileItem::Node(TileNode::Block(node)) => {
                mark.word(2);
                mark.nodes([node]);
            }
            TileItem::Node(TileNode::ListItem { node, .. }) => {
                mark.word(3);
                mark.nodes([node]);
            }
            // The block whose lines these are is a container around
            // the piece, or a node of its tile: what the piece holds is
            // its content, from where to where.
            TileItem::Node(TileNode::Leaf {
                node,
                lines:
                    LeafLines::Text {
                        host,
                        lead,
                        tail,
                        spans,
                        rest,
                        floor,
                        mute,
                        ..
                    },
                ..
            }) => {
                mark.word(13);
                mark.word(
                    u64::from(*lead)
                        | u64::from(*tail) << 1
                        | u64::from(*floor) << 2
                        | u64::from(*host == TextHost::Title) << 3
                        | u64::from(mute.0) << 4
                        | u64::from(mute.1) << 5
                        | (*rest as u64) << 6,
                );
                mark.word(u64::from(spans.closes) << 32 | u64::from(spans.opens));
                mark.bounds(node.span);
                mark.nodes(node.owned());
            }
            // The lines are kept as written: what leaf they are of is of
            // the containers, as the fields of its opening line are.
            TileItem::Node(TileNode::Leaf {
                node,
                lines: LeafLines::Raw { text, .. },
                ..
            }) => {
                mark.word(8);
                mark.bounds(node.span);
                mark.text(text);
            }
            TileItem::Node(TileNode::Definition(node)) => {
                mark.word(4);
                mark.nodes([node]);
            }
            TileItem::Node(TileNode::PeerDefBody {
                rel_end, content, ..
            }) => {
                mark.word(5);
                mark.size(*rel_end);
                mark.nodes(content);
            }
            // The alignments that a delimiter row tells are fields of its
            // table: what a tile reads of the containers around it.
            TileItem::Node(TileNode::TableStart { rel_span, head, .. }) => {
                mark.word(6);
                mark.bounds(*rel_span);
                mark.nodes([head]);
            }
            TileItem::Node(TileNode::TableRule { rel_span, .. }) => {
                mark.word(17);
                mark.bounds(*rel_span);
            }
            TileItem::Node(TileNode::TableRow { node }) => {
                mark.word(7);
                mark.nodes([node]);
            }
            TileItem::Node(TileNode::AnchorLine {
                rel_id_span,
                rel_line_span,
                id,
                ..
            }) => {
                // The line reads as the paragraph it is when it gives its
                // identifier to no peer: whether it does is of the
                // containers.
                mark.word(2);
                mark.nodes([&anchor_text(id, *rel_id_span, *rel_line_span)]);
            }
            TileItem::Open(OpenHead::Callout {
                rel_start,
                rel_title,
                ..
            }) => {
                mark.word(11);
                mark.size(*rel_start);
                mark.nodes(rel_title.iter().flatten());
            }
            TileItem::Open(OpenHead::ListItem { rel_start, .. }) => {
                mark.word(12);
                mark.size(*rel_start);
            }
            TileItem::Open(OpenHead::Directive {
                rel_start,
                rel_label,
                ..
            }) => {
                mark.word(13);
                mark.size(*rel_start);
                mark.nodes(rel_label.as_deref());
            }
            TileItem::Open(OpenHead::Footnote { rel_start, .. }) => {
                mark.word(14);
                mark.size(*rel_start);
            }
            TileItem::Open(OpenHead::Definition {
                rel_start,
                rel_term,
                ..
            }) => {
                mark.word(15);
                mark.size(*rel_start);
                mark.nodes(rel_term);
            }
            TileItem::Open(OpenHead::PeerDefBody { .. }) => mark.word(16),
            TileItem::Open(OpenHead::TableRow {
                rel_start,
                head,
                columns,
            }) => {
                mark.word(18);
                mark.size(*rel_start);
                mark.word(u64::from(*head));
                mark.size(*columns);
            }
        }
    }
    // The events of lines that are held as they are written are those of
    // raw text, of whatever sort it is.
    let mut list = vec![];
    let veil = veiled.map(|_| LexMode::Comment);
    rec.leaves_in(0, veil, &mut Units::default(), &mut list);
    mark.leaves(&list);
    // The brackets of no construct and of inline notes, of the text that
    // the piece reads as text ([`Bares`]).
    let held = veiled.and_then(|index| match rec.rel_items.get(index) {
        Some(TileItem::Node(TileNode::Leaf { node, .. })) => Some(node),
        _ => None,
    });
    for host in &rec.hosts {
        if held.is_some_and(|node| hosted(node, host)) {
            continue;
        }
        for bracket in &host.data.bare {
            mark.bounds(bracket.span);
            mark.word(match bracket.role {
                BareRole::Open {
                    plain,
                    embed,
                    link,
                    caret,
                } => {
                    1 | u64::from(plain) << 4
                        | u64::from(embed) << 5
                        | u64::from(link) << 6
                        | u64::from(caret) << 7
                }
                BareRole::Close => 2,
                BareRole::NoteOpen => 3,
                BareRole::NoteClose => 4,
                BareRole::Link => 5,
            });
        }
    }
    mark.0
}

/// The tiles of a parse before of a text that ends as the text does now,
/// which tell of its lines still: what is at or after `now` in the text
/// was at or after `then` in that parse, as far on.
#[derive(Clone, Copy, Debug)]
pub struct Prior<'a> {
    pub tree: &'a TileTree,
    pub now: usize,
    pub then: usize,
}

impl<'a> Prior<'a> {
    /// The tiles of `tree`, when the profile `profile` read them: what
    /// is at or after `now` in the text was at or after `then` in them.
    pub fn of(tree: &'a TileTree, profile: ProfileId, (now, then): (usize, usize)) -> Option<Self> {
        let (_, first) = tree.tile_at(0)?;
        (first.entry_state.profile_id == profile).then_some(Self { tree, now, then })
    }

    /// Where the lines from `at` on, where a line starts, go on each in
    /// the containers `stack` up to, with what each container puts
    /// before a line: where a later line starts, or the text ends. None
    /// when the tiles tell of no line there in these containers.
    ///
    /// A tile that starts at the line, in these containers, tells of its
    /// lines and those of the tiles after it: `O(log B)`.
    pub fn holds(&self, at: usize, stack: &[ContainerState]) -> Option<usize> {
        let then = at.checked_sub(self.now)? + self.then;
        let (index, start, rec) = self.tree.tile_at_byte(then)?;
        let entry = &rec.entry_state;
        let same = |(frame, state): (&ContainerFrame, &ContainerState)| {
            frame.kind == state.kind
                && frame.size == state.size
                && frame.blank_initial == state.blank_initial
                && !frame.closed
                && !state.closed
        };
        if start != then
            || entry.pos != LinePos::LineStart
            || entry.containers.len() < stack.len()
            || !entry.containers.iter().zip(stack).all(same)
        {
            return None;
        }
        let spare = u32::try_from(entry.depth() - stack.len()).ok()?;
        let stop = self.tree.firm_ahead(index, spare);
        if stop == index {
            return None;
        }
        let end = self
            .tree
            .tile_at(stop)
            .map_or(self.tree.total_bytes(), |(start, _)| start);
        Some(end - self.then + self.now)
    }
}
