//! What the peers of one scope make together, as a summary that combines.
//!
//! A scope is the content of one container, or of the document: its peers
//! are the items right in it. Peers side by side make one node when they
//! fuse: the items of a list, the definitions of a definition list, the rows
//! of a table, the pieces of a fenced block, the lines of a paragraph, a
//! block and the identifier line after it. [`peer_fuses`] is the one rule for that, at each depth.
//!
//! A stretch of items goes down to a least depth and up from it.
//! [`ScopeStats`] sums up the peers a stretch has at that depth, so that two
//! stretches side by side combine into the summary of both.

use crate::ast::{Kind, Node};
use crate::session::tree::{CloseTail, OpenHead, TileItem, TileNode};

/// What a peer leaves for the peer after it to fuse with: for a container
/// that is still open, what it leaves once it closes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RightBorder {
    /// No peer.
    #[default]
    Vacant,
    /// A node that takes no further peer, but an identifier line when
    /// `accepts_anchor`.
    Plain { accepts_anchor: bool },
    /// A list item of `marker`.
    List { marker: u8 },
    /// A definition, or one more of its bodies.
    Defs,
    /// A table that takes rows.
    Table,
    /// A fenced block that takes lines.
    Fence,
    /// A paragraph that takes lines.
    Paragraph,
}

/// What a peer is to the peer before it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LeftBorder {
    /// No peer.
    #[default]
    Vacant,
    /// A node of its own.
    Plain,
    /// A list item of `marker`.
    List { marker: u8 },
    /// A definition.
    DefTerm,
    /// One more of the bodies of a definition.
    DefBody,
    /// A row of a table.
    TableRow,
    /// Lines of a fenced block.
    FencePiece,
    /// Lines of a paragraph.
    ParagraphPiece,
    /// A block identifier line under `quotes` quote markers. `blank` tells
    /// whether a blank line is before it: its tile tells, or else the end
    /// of the tile before, once that is in the stretch.
    Anchor { quotes: u16, blank: Option<bool> },
}

impl RightBorder {
    /// Whether a peer after this one can be part of its node.
    #[must_use]
    pub fn can_fuse(self) -> bool {
        !matches!(
            self,
            RightBorder::Vacant
                | RightBorder::Plain {
                    accepts_anchor: false
                }
        )
    }
}

impl LeftBorder {
    /// Whether this peer can be part of the node of a peer before it.
    #[must_use]
    pub fn can_fuse(self) -> bool {
        !matches!(self, LeftBorder::Vacant | LeftBorder::Plain)
    }
}

/// Whether the peer `right` is part of the node that the peer before it,
/// which left `left`, is part of.
#[must_use]
pub fn peer_fuses(left: RightBorder, right: LeftBorder) -> bool {
    match (left, right) {
        (RightBorder::List { marker: one }, LeftBorder::List { marker: other }) => one == other,
        (RightBorder::Defs, LeftBorder::DefTerm | LeftBorder::DefBody)
        | (RightBorder::Table, LeftBorder::TableRow)
        | (RightBorder::Fence, LeftBorder::FencePiece)
        | (RightBorder::Paragraph, LeftBorder::ParagraphPiece) => true,
        (
            RightBorder::Plain {
                accepts_anchor: true,
            }
            | RightBorder::List { .. }
            | RightBorder::Table,
            LeftBorder::Anchor { blank, .. },
        ) => blank == Some(true),
        _ => false,
    }
}

/// What the lines of a list item's content do to its list.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BodyRun {
    /// The item is loose.
    pub loose: bool,
    /// A block is in it.
    pub block: bool,
    /// A blank line is in it.
    pub blank: bool,
}

impl BodyRun {
    /// The lines of `self` and then those of `next`: a block after a blank
    /// line makes the item loose.
    #[must_use]
    pub fn then(self, next: Self) -> Self {
        Self {
            loose: self.loose || next.loose || (self.blank && next.block),
            block: self.block || next.block,
            blank: self.blank || next.blank,
        }
    }
}

/// How many of the peers of a scope are definitions, how many are further
/// bodies of a definition, and how many are neither.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DefRun {
    pub terms: u32,
    pub bodies: u32,
    pub others: u32,
}

impl DefRun {
    #[must_use]
    pub fn combine(self, right: Self) -> Self {
        Self {
            terms: self.terms.saturating_add(right.terms),
            bodies: self.bodies.saturating_add(right.bodies),
            others: self.others.saturating_add(right.others),
        }
    }
}

/// The loose ends of the lines of paragraphs that a stretch of peers
/// shares with the peers around it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SpanRun {
    /// What the lines here show of the paragraph that has lines before
    /// the stretch.
    pub lead: u32,
    /// Each peer here is lines of that paragraph.
    pub lead_whole: bool,
    /// What the lines here offer of the paragraph that has lines after
    /// the stretch.
    pub tail: u32,
    /// Each peer here is lines of that paragraph.
    pub tail_whole: bool,
}

impl SpanRun {
    /// The peers of `self` and then those of `next`.
    #[must_use]
    pub fn then(self, next: Self) -> Self {
        Self {
            lead: self.lead | if self.lead_whole { next.lead } else { 0 },
            lead_whole: self.lead_whole && next.lead_whole,
            tail: next.tail | if next.tail_whole { self.tail } else { 0 },
            tail_whole: self.tail_whole && next.tail_whole,
        }
    }
}

/// The peers a stretch of items has in its least deep scope.
///
/// Offsets are from the start of the first tile of the stretch. The fields
/// of a list, a fenced block or a definition are those of the node the
/// peers make when they make one: a reader asks for them over a stretch
/// that is one node.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
pub struct ScopeStats {
    /// How many nodes the peers that start here make, when nothing is
    /// before them.
    pub blocks: usize,
    /// The first peer that starts here.
    pub first: LeftBorder,
    /// What the last peer that starts here leaves.
    pub last: RightBorder,
    /// Where the last peer that ends here ends.
    pub end: Option<usize>,
    /// `end` is where the container that is open where the stretch starts
    /// closes: what opened it may set a later end.
    pub end_leads: bool,
    /// The least end of the container that is open where the stretch ends.
    pub open_least_end: Option<usize>,
    /// An identifier line here gave its identifier to the peer before it.
    pub anchored: bool,
    /// A blank line between two list items, or a loose item.
    pub loose: bool,
    /// The last list item that closed here left a blank line after it.
    pub tail_blank: bool,
    /// The list item that is open where the stretch starts closed here,
    /// before the peers that start here, and left a blank line after it.
    pub lead_blank: bool,
    /// The content lines here of the list item that is open where the
    /// stretch starts.
    pub lead_body: BodyRun,
    /// The content lines here of the list item that is open where the
    /// stretch ends.
    pub tail_body: BodyRun,
    /// The content lines here of the list item that scope is the content of.
    pub outer_body: BodyRun,
    /// A fence closes the fenced block, or the directive, that ends here.
    pub sealed: bool,
    /// The peers that start here, as a definition list sorts them.
    pub defs: DefRun,
    /// The loose ends of the lines of paragraphs here.
    pub span: SpanRun,
}

impl ScopeStats {
    /// Whether a peer starts here.
    #[must_use]
    pub fn has_peers(&self) -> bool {
        self.first != LeftBorder::Vacant
    }

    /// The summary with its offsets moved `shift` on.
    fn shifted(mut self, shift: usize) -> Self {
        self.end = self.end.map(|end| end + shift);
        self.open_least_end = self.open_least_end.map(|end| end + shift);
        self
    }

    /// The peer that `head` opens.
    fn of_open(head: &OpenHead) -> Self {
        let (first, last) = match head {
            OpenHead::Callout { anchor, .. } => (
                LeftBorder::Plain,
                RightBorder::Plain {
                    accepts_anchor: anchor.is_none(),
                },
            ),
            OpenHead::ListItem { marker, .. } => (
                LeftBorder::List { marker: *marker },
                RightBorder::List { marker: *marker },
            ),
            OpenHead::Definition { .. } => (LeftBorder::DefTerm, RightBorder::Defs),
            OpenHead::PeerDefBody { .. } => (LeftBorder::DefBody, RightBorder::Defs),
            OpenHead::Directive { .. } | OpenHead::Footnote { .. } => (
                LeftBorder::Plain,
                RightBorder::Plain {
                    accepts_anchor: false,
                },
            ),
            // The head row starts its table.
            OpenHead::TableRow {
                columns: Some(_), ..
            } => (LeftBorder::Plain, RightBorder::Table),
            OpenHead::TableRow { columns: None, .. } => (LeftBorder::TableRow, RightBorder::Table),
        };
        let open_least_end = match head {
            OpenHead::Definition {
                rel_start,
                rel_min_end,
                ..
            } => Some((*rel_min_end).max(*rel_start)),
            OpenHead::PeerDefBody { rel_min_end, .. } => Some(*rel_min_end),
            _ => None,
        };
        let mut defs = DefRun::default();
        match head {
            OpenHead::Definition { .. } => defs.terms = 1,
            OpenHead::PeerDefBody { .. } => defs.bodies = 1,
            _ => defs.others = 1,
        }
        Self {
            blocks: 1,
            first,
            last,
            open_least_end,
            defs,
            ..Self::default()
        }
    }

    /// What `tail` closes, seen from the scope it is a peer of.
    fn of_close(tail: &CloseTail) -> Self {
        let (end, tail_blank, sealed) = match tail {
            CloseTail::Callout { rel_end }
            | CloseTail::Footnote { rel_end }
            | CloseTail::DefBody { rel_end }
            | CloseTail::TableRow { rel_end } => (*rel_end, false, false),
            CloseTail::Directive {
                rel_end,
                fence_closed,
            } => (*rel_end, false, *fence_closed),
            CloseTail::ListItem {
                rel_item_end,
                rel_list_end,
                tail_blank,
            } => ((*rel_item_end).max(*rel_list_end), *tail_blank, false),
        };
        Self {
            end: Some(end),
            end_leads: true,
            tail_blank,
            sealed,
            ..Self::default()
        }
    }

    /// The peer that `node` is.
    fn of_node(node: &TileNode) -> Self {
        let plain = RightBorder::Plain {
            accepts_anchor: false,
        };
        let mut out = Self {
            blocks: 1,
            ..Self::default()
        };
        out.defs.others = 1;
        match node {
            TileNode::Block(node) => {
                out.first = LeftBorder::Plain;
                out.last = RightBorder::Plain {
                    accepts_anchor: node.anchor.is_none()
                        && matches!(
                            node.kind,
                            Kind::List { .. } | Kind::Callout { .. } | Kind::Table { .. }
                        ),
                };
                out.end = Some(node.span.end);
            }
            TileNode::ListItem {
                marker,
                item_loose,
                tail_blank,
                rel_list_end,
                node,
                ..
            } => {
                out.first = LeftBorder::List { marker: *marker };
                out.last = RightBorder::List { marker: *marker };
                out.end = Some(node.span.end.max(*rel_list_end));
                out.loose = *item_loose;
                out.tail_blank = *tail_blank;
            }
            TileNode::Definition(node) => {
                out.first = LeftBorder::DefTerm;
                out.last = RightBorder::Defs;
                out.end = Some(node.span.end);
                out.defs = DefRun {
                    terms: 1,
                    ..DefRun::default()
                };
            }
            TileNode::PeerDefBody {
                rel_end, content, ..
            } => {
                out.first = LeftBorder::DefBody;
                out.last = RightBorder::Defs;
                out.end = Some(content.last().map_or(*rel_end, Node::end).max(*rel_end));
                out.defs = DefRun {
                    bodies: 1,
                    ..DefRun::default()
                };
            }
            TileNode::TableStart { rel_span, .. } => {
                out.first = LeftBorder::Plain;
                out.last = RightBorder::Table;
                out.end = Some(rel_span.end);
            }
            TileNode::TableRule { rel_span } => {
                out.first = LeftBorder::TableRow;
                out.last = RightBorder::Table;
                out.end = Some(rel_span.end);
            }
            TileNode::TableRow { node } => {
                out.first = LeftBorder::TableRow;
                out.last = RightBorder::Table;
                out.end = Some(node.span.end);
            }
            TileNode::CodeFencedStart {
                rel_span,
                finishes,
                fence_closed,
                ..
            } => {
                out.first = LeftBorder::Plain;
                out.last = if *finishes { plain } else { RightBorder::Fence };
                out.end = Some(rel_span.end);
                out.sealed = *fence_closed;
            }
            TileNode::CodeFencedPiece {
                rel_end,
                finishes,
                fence_closed,
                ..
            } => {
                out.first = LeftBorder::FencePiece;
                out.last = if *finishes { plain } else { RightBorder::Fence };
                out.end = *rel_end;
                out.sealed = *fence_closed;
            }
            TileNode::Prose {
                node,
                resumed,
                open,
                ends,
                ..
            } => {
                out.span = SpanRun {
                    lead: if *resumed { ends.shows } else { 0 },
                    lead_whole: *resumed,
                    tail: if *open { ends.offers } else { 0 },
                    tail_whole: *open,
                };
                out.first = if *resumed {
                    LeftBorder::ParagraphPiece
                } else {
                    LeftBorder::Plain
                };
                out.last = if *open { RightBorder::Paragraph } else { plain };
                out.end = Some(node.span.end);
            }
            TileNode::AnchorLine {
                rel_line_span,
                quotes_before,
                local_blank_before,
                ..
            } => {
                out.first = LeftBorder::Anchor {
                    quotes: *quotes_before,
                    blank: *local_blank_before,
                };
                out.last = plain;
                out.end = Some(rel_line_span.end);
            }
        }
        out
    }
}

/// Where an identifier line that gives its identifier away ends: at its
/// identifier, not at its line.
fn anchor_end(item: &TileItem) -> Option<usize> {
    match item {
        TileItem::Node(TileNode::AnchorLine { rel_id_span, .. }) => Some(rel_id_span.end),
        _ => None,
    }
}

/// What a stretch of tiles, or of items of one tile, sums up to: its
/// size, its depths, and the peers of its least deep scope, with offsets
/// from the start of its first tile.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TileStats {
    /// The bytes of the tiles that end in the stretch.
    pub bytes: usize,
    /// How many pieces end in the stretch.
    pub pieces: usize,
    /// How many of them end a tile: one is cut in a line, and the tile of
    /// the line ends with the last piece of it.
    pub tiles: usize,
    /// How far a tile of the stretch read, from the start of the stretch:
    /// `0` when none read past its end.
    pub max_reach: usize,
    /// Whether the stretch has an item or a tile: the default has none.
    pub live: bool,
    /// The depth where the stretch starts.
    pub entry_depth: u16,
    /// The depth where it ends.
    pub exit_depth: u16,
    /// The least depth in it.
    pub min_depth: u16,
    /// The count of quote markers on the blank line that the last tile to
    /// end in the stretch ended on, when it ended on one.
    pub last_tail_quotes: Option<u16>,
    /// The peers at `min_depth`.
    pub scope: ScopeStats,
    /// Where the identifier of the first peer ends, when that peer is an
    /// identifier line.
    first_anchor_end: Option<usize>,
}

fn narrow(depth: usize) -> u16 {
    u16::try_from(depth).unwrap_or(u16::MAX)
}

impl TileStats {
    /// The summary of a stretch with no item, at `depth`.
    #[must_use]
    pub fn level(depth: usize) -> Self {
        let depth = narrow(depth);
        Self {
            live: true,
            entry_depth: depth,
            exit_depth: depth,
            min_depth: depth,
            ..Self::default()
        }
    }

    /// The summary of the lines `body` of the list item whose content is
    /// the scope at `depth`.
    #[must_use]
    pub fn of_body(depth: usize, body: BodyRun) -> Self {
        let mut out = Self::level(depth);
        out.scope.outer_body = body;
        out
    }

    /// The summary of the one item `item`, which is at `depth`. What an
    /// item step tells is of the scope it names: [`TileStats::of_body`].
    #[must_use]
    pub fn of_item(depth: usize, item: &TileItem) -> Self {
        let mut out = Self::level(depth);
        match item {
            TileItem::ItemStep { .. } => {}
            TileItem::Open(head) => {
                out.exit_depth = narrow(depth + 1);
                out.scope = ScopeStats::of_open(head);
            }
            TileItem::Close(tail) => {
                let below = narrow(depth.saturating_sub(1));
                out.exit_depth = below;
                out.min_depth = below;
                out.scope = ScopeStats::of_close(tail);
            }
            TileItem::Node(node) => {
                out.scope = ScopeStats::of_node(node);
                out.first_anchor_end = anchor_end(item);
            }
        }
        out
    }

    /// The summary of the end of a tile of `bytes` bytes, at `depth`, with
    /// no item: the tile read `reach` bytes from its start when it read
    /// past its end, and ended on a blank line of `quotes` quote markers
    /// when it ended on one. `whole` tells that a tile ends with it.
    #[must_use]
    pub fn end(
        depth: usize,
        (bytes, whole): (usize, bool),
        reach: usize,
        quotes: Option<u16>,
    ) -> Self {
        Self {
            bytes,
            pieces: 1,
            tiles: usize::from(whole),
            max_reach: reach,
            last_tail_quotes: quotes,
            ..Self::level(depth)
        }
    }

    /// The peers of the scope at `depth`, when that is the least deep one.
    #[must_use]
    pub fn scope_at(&self, depth: usize) -> Option<&ScopeStats> {
        (self.live && self.min_depth == narrow(depth)).then_some(&self.scope)
    }

    /// How many nodes the peers of the scope at `depth` make here: none
    /// when the stretch is all in a container of that scope, and no count
    /// when the scope ends in the stretch.
    #[must_use]
    pub fn blocks_at(&self, depth: usize) -> Option<usize> {
        let depth = narrow(depth);
        if !self.live || self.min_depth > depth {
            Some(0)
        } else if self.min_depth == depth {
            Some(self.scope.blocks)
        } else {
            None
        }
    }

    /// The summary of the stretch of `self` and then that of `right`,
    /// which starts where the tiles that end in `self` end.
    #[must_use]
    pub fn combine(self, right: Self) -> Self {
        if !self.live {
            return right;
        }
        if !right.live {
            return self;
        }
        let shift = self.bytes;
        let mut out = Self {
            bytes: self.bytes + right.bytes,
            pieces: self.pieces + right.pieces,
            tiles: self.tiles + right.tiles,
            max_reach: self.max_reach.max(if right.max_reach > 0 {
                shift + right.max_reach
            } else {
                0
            }),
            live: true,
            entry_depth: self.entry_depth,
            exit_depth: right.exit_depth,
            min_depth: self.min_depth.min(right.min_depth),
            last_tail_quotes: if right.pieces > 0 {
                right.last_tail_quotes
            } else {
                self.last_tail_quotes
            },
            scope: self.scope,
            first_anchor_end: self.first_anchor_end,
        };
        let (left, mut next) = (self.scope, right.scope.shifted(shift));
        if self.pieces > 0 {
            // The tile before the identifier line's tile ends in `self`.
            if let LeftBorder::Anchor {
                quotes,
                blank: None,
            } = next.first
            {
                let blank = self.last_tail_quotes.is_some_and(|before| before <= quotes);
                next.first = LeftBorder::Anchor {
                    quotes,
                    blank: Some(blank),
                };
            }
        }
        if self.min_depth < right.min_depth {
            // `right` is in the container that is open where `self` ends.
            if right.min_depth == self.min_depth + 1 {
                out.scope.tail_body = left.tail_body.then(next.outer_body);
            }
            return out;
        }
        if self.min_depth > right.min_depth {
            // `self` is in the container that `right` closes first.
            out.scope = next;
            out.first_anchor_end = right.first_anchor_end.map(|end| end + shift);
            if self.min_depth == right.min_depth + 1 {
                out.scope.lead_body = left.outer_body.then(next.lead_body);
            }
            return out;
        }
        let across = self.exit_depth > self.min_depth;
        let fused = left.has_peers() && next.has_peers() && peer_fuses(left.last, next.first);
        let anchors = fused && matches!(next.first, LeftBorder::Anchor { .. });
        let mut scope = ScopeStats {
            blocks: left.blocks + next.blocks - usize::from(fused),
            first: if left.has_peers() {
                left.first
            } else {
                next.first
            },
            last: if next.has_peers() {
                next.last
            } else {
                left.last
            },
            end: left.end,
            end_leads: left.end_leads,
            open_least_end: if right.exit_depth > right.min_depth {
                next.open_least_end
            } else {
                None
            },
            anchored: left.anchored || next.anchored || anchors,
            loose: left.loose || next.loose,
            tail_blank: left.tail_blank,
            lead_blank: if left.has_peers() {
                left.lead_blank
            } else {
                left.tail_blank
            },
            lead_body: left.lead_body,
            tail_body: next.tail_body,
            outer_body: left.outer_body.then(next.outer_body),
            sealed: left.sealed || next.sealed,
            defs: left.defs.combine(next.defs),
            span: match (left.has_peers(), next.has_peers()) {
                (false, _) => next.span,
                (_, false) => left.span,
                _ => left.span.then(next.span),
            },
        };
        if !left.has_peers() {
            out.first_anchor_end = right.first_anchor_end.map(|end| end + shift);
        }
        // The end of an identifier line that fuses is the end of its
        // identifier.
        let next_end = if anchors && next.blocks == 1 {
            right.first_anchor_end.map(|end| end + shift)
        } else {
            next.end
        };
        if across {
            // One container is open from `self` into `right`.
            if next.end_leads {
                scope.end = next_end.max(left.open_least_end).or(left.end);
            } else if next_end.is_some() {
                scope.end = next_end;
            }
            scope.end_leads = false;
            scope.loose |= left.tail_body.then(next.lead_body).loose;
            // A blank line after the list item that `right` closes first
            // and before the next one of its list.
            scope.loose |=
                fused && next.lead_blank && matches!(next.first, LeftBorder::List { .. });
            scope.lead_blank = left.lead_blank;
            scope.tail_blank = next.tail_blank;
        } else {
            if next_end.is_some() {
                scope.end = if fused {
                    next_end.max(left.end)
                } else {
                    next_end
                };
                scope.end_leads = false;
            }
            if next.has_peers() {
                // A blank line after a list item and before the next one
                // of its list.
                scope.loose |=
                    fused && left.tail_blank && matches!(next.first, LeftBorder::List { .. });
                scope.tail_blank = next.tail_blank;
            }
        }
        out.scope = scope;
        out
    }
}
