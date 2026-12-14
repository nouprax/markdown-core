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
use crate::construct::citation::CiteScan;
use crate::event::Name;
#[cfg(test)]
pub use crate::kernel::seam::{
    AutolinkClose, BraTransfer, CiteScan as SeamCiteScan, DelimTransfer, EscCloseStats, PeerTail,
    RawDestStats, RawUnescapedClose, SliceAhead, TickRunStats, UrlStats, UrlTrans, WideTickIndex,
};
use crate::session::tree::{CloseTail, LeafLines, OpenHead, TileItem, TileNode};
use crate::sum::View;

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
    /// A leaf that takes lines.
    Leaf,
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
    /// Lines of a leaf.
    LeafLines,
    /// A block identifier line under `quotes` quote markers. `blank` tells
    /// whether a blank line is before it: its tile tells, or else the end
    /// of the tile before, once that is in the stretch.
    Anchor { quotes: u16, blank: Option<bool> },
}

impl LeftBorder {
    /// The peer as it is after a stretch: where a piece ends in that
    /// (`has_pieces`), the tile before the tile of an identifier line
    /// ends in it, on a blank line of `quotes` quote markers when it ends
    /// on one, which tells whether a blank line is before the identifier
    /// line.
    fn after(self, has_pieces: bool, quotes: Option<u16>) -> Self {
        match self {
            LeftBorder::Anchor {
                quotes: own,
                blank: None,
            } if has_pieces => LeftBorder::Anchor {
                quotes: own,
                blank: Some(quotes.is_some_and(|before| before <= own)),
            },
            other => other,
        }
    }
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
        | (RightBorder::Leaf, LeftBorder::LeafLines) => true,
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

const BODY_VACANT: u8 = 0;
const BODY_LEFT_PLAIN: u8 = 1;
const BODY_RIGHT_PLAIN: u8 = 2;
const BODY_DEFS: u8 = 3;
const BODY_TABLE: u8 = 4;
const BODY_LEAF: u8 = 5;

const LOOSE_BIT: u8 = 1 << 0;
const HAS_BLOCK_BIT: u8 = 1 << 1;
const LEAD_BLANK_BIT: u8 = 1 << 2;
const TAIL_BLANK_BIT: u8 = 1 << 3;

const fn encode_left_border(border: LeftBorder) -> u8 {
    match border {
        LeftBorder::Vacant => BODY_VACANT,
        LeftBorder::Plain | LeftBorder::Anchor { .. } => BODY_LEFT_PLAIN,
        LeftBorder::DefTerm | LeftBorder::DefBody => BODY_DEFS,
        LeftBorder::TableRow => BODY_TABLE,
        LeftBorder::LeafLines => BODY_LEAF,
        LeftBorder::List { marker } => 0x80 | (marker & 0x7F),
    }
}

const fn encode_right_border(border: RightBorder) -> u8 {
    match border {
        RightBorder::Vacant => BODY_VACANT,
        RightBorder::Plain { .. } => BODY_RIGHT_PLAIN,
        RightBorder::Defs => BODY_DEFS,
        RightBorder::Table => BODY_TABLE,
        RightBorder::Leaf => BODY_LEAF,
        RightBorder::List { marker } => 0x80 | (marker & 0x7F),
    }
}

/// What the lines of a list item's content do to its list.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BodyRun {
    bits: u8,
    first: u8,
    last: u8,
}

impl BodyRun {
    #[must_use]
    pub const fn blank() -> Self {
        Self {
            bits: LEAD_BLANK_BIT | TAIL_BLANK_BIT,
            first: BODY_VACANT,
            last: BODY_VACANT,
        }
    }

    #[must_use]
    pub const fn block(first: LeftBorder, last: RightBorder) -> Self {
        Self {
            bits: HAS_BLOCK_BIT,
            first: encode_left_border(first),
            last: encode_right_border(last),
        }
    }

    pub const fn mark_tail_blank(&mut self) {
        self.bits |= TAIL_BLANK_BIT;
    }

    /// Whether a complete list item body represented by `self` makes its list loose.
    #[must_use]
    pub const fn is_loose(self) -> bool {
        (self.bits & LOOSE_BIT) != 0
            || (self.bits & (LEAD_BLANK_BIT | HAS_BLOCK_BIT)) == (LEAD_BLANK_BIT | HAS_BLOCK_BIT)
    }

    /// The lines of `self` and then those of `next`: a blank line between two
    /// peer blocks makes the item loose unless those two peers fuse into one
    /// wrapper block (`List` or `DefinitionList`).
    #[must_use]
    #[inline]
    pub const fn then(self, next: Self) -> Self {
        let l_block = (self.bits & HAS_BLOCK_BIT) != 0;
        let r_block = (next.bits & HAS_BLOCK_BIT) != 0;
        let base_loose = (self.bits | next.bits) & LOOSE_BIT;
        match (l_block, r_block) {
            (false, false) => {
                let blank = if ((self.bits | next.bits) & LEAD_BLANK_BIT) != 0 {
                    LEAD_BLANK_BIT | TAIL_BLANK_BIT
                } else {
                    0
                };
                Self {
                    bits: base_loose | blank,
                    first: BODY_VACANT,
                    last: BODY_VACANT,
                }
            }
            (true, false) => {
                let lead = self.bits & LEAD_BLANK_BIT;
                let tail = if (self.bits & TAIL_BLANK_BIT) != 0 || (next.bits & LEAD_BLANK_BIT) != 0
                {
                    TAIL_BLANK_BIT
                } else {
                    0
                };
                Self {
                    bits: base_loose | HAS_BLOCK_BIT | lead | tail,
                    first: self.first,
                    last: self.last,
                }
            }
            (false, true) => {
                let lead = if ((self.bits | next.bits) & LEAD_BLANK_BIT) != 0 {
                    LEAD_BLANK_BIT
                } else {
                    0
                };
                let tail = next.bits & TAIL_BLANK_BIT;
                Self {
                    bits: base_loose | HAS_BLOCK_BIT | lead | tail,
                    first: next.first,
                    last: next.last,
                }
            }
            (true, true) => {
                let between_blank =
                    (self.bits & TAIL_BLANK_BIT) != 0 || (next.bits & LEAD_BLANK_BIT) != 0;
                let wraps_as_one = self.last >= BODY_DEFS && self.last == next.first;
                let seam_loose = if between_blank && !wraps_as_one {
                    LOOSE_BIT
                } else {
                    0
                };
                Self {
                    bits: base_loose
                        | seam_loose
                        | HAS_BLOCK_BIT
                        | (self.bits & LEAD_BLANK_BIT)
                        | (next.bits & TAIL_BLANK_BIT),
                    first: self.first,
                    last: next.last,
                }
            }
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
    pub lead: u64,
    /// Each peer here is lines of that paragraph.
    pub lead_whole: bool,
    /// What the lines here offer of the paragraph that has lines after
    /// the stretch.
    pub tail: u64,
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
            OpenHead::TableRow { head: true, .. } => (LeftBorder::Plain, RightBorder::Table),
            OpenHead::TableRow { head: false, .. } => (LeftBorder::TableRow, RightBorder::Table),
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
            outer_body: BodyRun::block(first, last),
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
            | CloseTail::TableRow { rel_end, .. } => (*rel_end, false, false),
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
            TileNode::TableRule { rel_span, .. } => {
                out.first = LeftBorder::TableRow;
                out.last = RightBorder::Table;
                out.end = Some(rel_span.end);
            }
            TileNode::TableRow { node } => {
                out.first = LeftBorder::TableRow;
                out.last = RightBorder::Table;
                out.end = Some(node.span.end);
            }
            TileNode::Leaf {
                node,
                resumed,
                open,
                lines,
                ..
            } => {
                if let LeafLines::Raw { sealed, .. } = lines {
                    out.sealed = *sealed;
                }
                out.first = if *resumed {
                    LeftBorder::LeafLines
                } else {
                    LeftBorder::Plain
                };
                out.last = if *open { RightBorder::Leaf } else { plain };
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
        let mut body = BodyRun::block(out.first, out.last);
        if out.tail_blank {
            body.mark_tail_blank();
        }
        out.outer_body = body;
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

/// The containers that a stretch closes of those open where it starts, and
/// those it opens and leaves open: what its depths are, from the depth
/// where it starts or the one where it ends. A stretch has no depth of its
/// own, so what is around it changes none of this.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Balance {
    /// The containers open where the stretch starts that it closes.
    pub closes: u32,
    /// The containers it opens that are open where it ends.
    pub opens: u32,
}

impl Balance {
    /// The balance of a stretch and then the stretch `right`: what the
    /// first leaves open, the second closes first.
    #[must_use]
    pub fn combine(self, right: Self) -> Self {
        let paired = self.opens.min(right.closes);
        Self {
            closes: self.closes + (right.closes - paired),
            opens: (self.opens - paired) + right.opens,
        }
    }

    /// The least depth of a stretch that starts at the depth `entry`:
    /// none when it closes more than is open there.
    #[must_use]
    pub fn low_from(self, entry: usize) -> Option<usize> {
        entry.checked_sub(self.closes as usize)
    }

    /// The least depth of a stretch that ends at the depth `exit`: none
    /// when it leaves more open than that.
    #[must_use]
    pub fn low_to(self, exit: usize) -> Option<usize> {
        exit.checked_sub(self.opens as usize)
    }

    /// The depth where a stretch ends that starts at the depth `entry`.
    #[must_use]
    pub fn exit_from(self, entry: usize) -> usize {
        entry.saturating_sub(self.closes as usize) + self.opens as usize
    }
}

/// What the pieces of a stretch are cut as and read as, each by its own
/// and in order: two stretches with one seal have pieces of the same
/// sizes, and with the same marks. A sum of the pieces, each times a
/// power of one base, modulo a prime: so the seal of a stretch is that of
/// its first part and that of the rest.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Seal {
    /// The sizes of the pieces.
    cuts: u64,
    /// The marks of the pieces.
    marks: u64,
    /// The base to the power of how much pieces there are.
    power: u64,
}

/// The prime of a seal: `2^61 - 1`.
const SEAL_PRIME: u64 = (1 << 61) - 1;
/// The base of a seal.
const SEAL_BASE: u64 = 0x1F3D_5B79_9A1C_E4D3 % SEAL_PRIME;

/// The sum of two numbers under the prime of a seal, each no more than it.
fn seal_sum(one: u64, other: u64) -> u64 {
    let sum = one + other;
    if sum >= SEAL_PRIME {
        sum - SEAL_PRIME
    } else {
        sum
    }
}

/// The product of two numbers under the prime of a seal.
fn seal_times(one: u64, other: u64) -> u64 {
    // The prime is one less than a power of two: what is over that power
    // counts once more.
    let wide = u128::from(one) * u128::from(other);
    let low = u64::try_from(wide & u128::from(SEAL_PRIME)).unwrap_or(0);
    let top = u64::try_from(wide >> 61).unwrap_or(0);
    seal_sum(low, top)
}

impl Default for Seal {
    fn default() -> Self {
        Self {
            cuts: 0,
            marks: 0,
            power: 1,
        }
    }
}

impl Seal {
    /// The seal of one piece of `size` bytes with the mark `mark`.
    #[must_use]
    pub fn of(size: usize, mark: u64) -> Self {
        Self {
            // No piece is a nought: a run of them is told from a shorter.
            cuts: (size as u64 % (SEAL_PRIME - 1)) + 1,
            marks: (mark % (SEAL_PRIME - 1)) + 1,
            power: SEAL_BASE,
        }
    }

    /// The seal of a stretch and then the stretch `right`.
    #[must_use]
    pub fn combine(self, right: Self) -> Self {
        let sum = |left: u64, next: u64| seal_sum(seal_times(left, right.power), next);
        Self {
            cuts: sum(self.cuts, right.cuts),
            marks: sum(self.marks, right.marks),
            power: seal_times(self.power, right.power),
        }
    }

    /// Whether the pieces are cut as those of `other` are, and whether
    /// each then reads by its own as the one of `other` does.
    #[must_use]
    pub fn same(self, other: Self) -> (bool, bool) {
        let cut = self.cuts == other.cuts && self.power == other.power;
        (cut, cut && self.marks == other.marks)
    }
}

/// How much tokens the pieces of a stretch have, read as one: text that
/// a piece ends in and the next goes on with is one token.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TokenRun {
    /// The tokens of the stretch.
    pub count: usize,
    /// What the first token is, and the last, when it is text that goes
    /// on with text of its sort.
    first: Option<Side>,
    last: Option<Side>,
}

/// What a token at an end of a stretch is, when it is text that goes on
/// with text of its sort in the piece on that side.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Side {
    /// Text of no construct: the name of its event, and whether it is of
    /// the block.
    Text(Name, bool),
    /// What raw text holds, which goes on past that end: raw text is in
    /// no other, so it is of one with what the piece on that side holds
    /// of it, whatever opened it.
    Raw,
}

impl TokenRun {
    /// The tokens of one piece, which has `count` of them: `first` and
    /// `last` tell what its first and its last are, when they are text of
    /// no construct.
    #[must_use]
    pub fn of(count: usize, first: Option<Side>, last: Option<Side>) -> Self {
        Self { count, first, last }
    }

    /// Whether the last token of the stretch and the first of the stretch
    /// `right` are one.
    #[must_use]
    pub fn fuses(self, right: Self) -> bool {
        self.count > 0 && right.count > 0 && self.last.is_some() && self.last == right.first
    }

    /// The tokens of a stretch and then the stretch `right`.
    #[must_use]
    pub fn combine(self, right: Self) -> Self {
        if self.count == 0 {
            return right;
        }
        if right.count == 0 {
            return self;
        }
        Self {
            count: self.count + right.count - usize::from(self.fuses(right)),
            first: self.first,
            last: right.last,
        }
    }
}

/// How much the text of lines of paragraphs holds, from one place of it
/// to another: what tells how the markers at the two places pair.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Width {
    /// Its whitespace: a word cannot pair across some.
    pub spaces: usize,
    /// Its bytes: a label holds no more than so much bytes.
    pub bytes: usize,
    /// What it holds at the level of a bracket around it, where each
    /// bracket of it is closed in it: a group of citations has a key in
    /// each section, and an inline note holds more than spaces and tabs.
    pub cite: CiteScan,
}

impl Width {
    /// That of a text and then of `other`, the text after it.
    #[must_use]
    pub fn with(self, other: Self) -> Self {
        Self {
            spaces: self.spaces + other.spaces,
            bytes: self.bytes + other.bytes,
            cite: self.cite.combine(other.cite),
        }
    }

    /// That of so much `bytes`, with no whitespace and nothing held
    /// told.
    #[must_use]
    pub fn of(bytes: usize) -> Self {
        Self {
            bytes,
            ..Self::default()
        }
    }
}

/// What the text of the lines of paragraphs in a stretch comes to, read
/// from where the stretch starts: in text, or in raw text that is open
/// there.
///
/// Raw text that a piece opens and a later one closes holds each piece
/// between the two as it is written. Such a piece is kept as it reads in
/// text, and is veiled: what it comes to in the raw text is told by its
/// bytes alone, so that raw text which opens or closes reads no piece
/// between its ends again.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Lex {
    /// Whether raw text is open where it ends.
    pub open: bool,
    /// How many pieces of the stretch end a tile, where no node of the
    /// text that the stretch closes or leaves open is open: one is cut in
    /// a line, and the tile of the line ends with the last piece of it,
    /// and a line that ends in such a node is of one tile with the lines
    /// the node is in. A stretch from the first piece of the document
    /// closes none, so this counts its tiles.
    pub tiles: usize,
    /// The nodes of the text of paragraphs that it closes and opens, of
    /// those that are in more than one piece.
    pub spans: Balance,
    /// Those of them that have an end in it: a bracket of citations that
    /// goes on through lines which hold citations of it ends there and
    /// starts again, and has no end in them.
    pub paired: Balance,
    /// The raw text of paragraphs that it closes and opens, of that which
    /// is in more than one piece: no raw text is in another.
    pub shared: Balance,
    /// How much the text of its lines of paragraphs holds.
    pub width: Width,
    /// What the pieces that end in it are cut as and read as.
    pub seal: Seal,
    /// The tokens of the pieces that end in it.
    pub tokens: TokenRun,
    /// The loose ends of the lines of paragraphs in its least deep scope.
    pub span: SpanRun,
    /// How many of its lines were read as starting in raw text where
    /// none is open: each is read again as text.
    pub lost: u32,
    /// The brackets of no construct of its text ([`Bares`]).
    pub bares: Bares,
    /// The nodes right in the text of its lines ([`Roots`]).
    pub roots: Roots,
}

/// Which of two stretches side by side the loose ends of the least deep
/// scope of both are of.
#[derive(Clone, Copy)]
enum Pick {
    Left,
    Right,
    Both,
}

impl Pick {
    /// Which of them: `left` closes and opens the containers `left.0`
    /// and has peers in its least deep scope when `left.1`, and `right`
    /// likewise.
    fn between(left: (Balance, bool), right: (Balance, bool)) -> Self {
        match left.0.opens.cmp(&right.0.closes) {
            // `right` is in the container that is open where `left` ends.
            core::cmp::Ordering::Greater => Pick::Left,
            // `left` is in the container that `right` closes first.
            core::cmp::Ordering::Less => Pick::Right,
            core::cmp::Ordering::Equal => match (left.1, right.1) {
                (false, _) => Pick::Right,
                (_, false) => Pick::Left,
                _ => Pick::Both,
            },
        }
    }

    /// The loose ends of the two.
    fn of(self, left: SpanRun, right: SpanRun) -> SpanRun {
        match self {
            Pick::Left => left,
            Pick::Right => right,
            Pick::Both => left.then(right),
        }
    }
}

impl Lex {
    /// That of a stretch and then of the stretch `right`, as it reads
    /// from where this one ends.
    #[inline]
    fn then(&self, right: &Self, pick: Pick) -> Self {
        Self {
            tiles: Tiles::of_lex(self).then(&Tiles::of_lex(right)).tiles,
            spans: self.spans.combine(right.spans),
            paired: self.paired.combine(right.paired),
            shared: self.shared.combine(right.shared),
            width: self.width.with(right.width),
            seal: self.seal.combine(right.seal),
            tokens: self.tokens.combine(right.tokens),
            span: pick.of(self.span, right.span),
            lost: self.lost + right.lost,
            bares: self.bares.combine(right.bares),
            roots: self.roots.combine(right.roots),
            open: right.open,
        }
    }
}

/// What a stretch of tiles, or of items of one tile, sums up to: its
/// size, its depths, and the peers of its least deep scope, with offsets
/// from the start of its first tile.
///
/// What the text of its lines comes to is told for both that it could
/// start in ([`Lex`]): `text` and `veil`. A subtree does not know what is
/// before it, so its summary holds both; a walk from the first piece of
/// the document does, and takes the one that holds there
/// ([`TileStats::lex`]).
///
/// Two summaries are summed up where a node of the tree is built
/// ([`TileStats::combine`]). A reader sums up the part that it reads
/// (`View`): [`Bytes`], [`Depths`], [`Blocks`], [`Peers`], [`Spans`],
/// [`Tiles`], [`Tokens`], [`Seals`], [`Loose`], [`Bares`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TileStats {
    /// The bytes of the tiles that end in the stretch.
    pub bytes: usize,
    /// How many pieces end in the stretch.
    pub pieces: usize,
    /// How far a tile of the stretch read, from the start of the stretch:
    /// `0` when none read past its end.
    pub max_reach: usize,
    /// Whether the stretch has an item or a tile: the default has none.
    pub live: bool,
    /// The containers that it closes and opens: its depths, from where
    /// it starts or from where it ends.
    pub balance: Balance,
    /// The same, where each line closes the containers that it does not
    /// go on in with what each puts before a line, and opens them again
    /// when it leaves them open: a lax line does, and a line that is the
    /// closing fence of one. A stretch that closes none here has no line
    /// that raw text in those containers ends at. It is summed up of
    /// whole tiles.
    pub firm: Balance,
    /// The count of quote markers on the blank line that the last tile to
    /// end in the stretch ended on, when it ended on one.
    pub last_tail_quotes: Option<u16>,
    /// The peers of the least deep scope.
    pub scope: ScopeStats,
    /// Where the identifier of the first peer ends, when that peer is an
    /// identifier line.
    first_anchor_end: Option<usize>,
    /// How many of its lines were read as starting in raw text.
    pub leads: u32,
    /// What its text comes to where it starts in text.
    pub text: Lex,
    /// What its text comes to where it starts in raw text.
    pub veil: Lex,
    /// The two are told to be the same: a stretch that starts in no
    /// lines of a paragraph reads the same wherever it starts.
    even: bool,
    /// The cells of the row of a table that the stretch ends in.
    pub row: RowCells,
}

impl TileStats {
    /// The summary of a stretch with no item.
    #[must_use]
    pub fn level() -> Self {
        Self {
            live: true,
            veil: Lex {
                open: true,
                ..Lex::default()
            },
            ..Self::default()
        }
    }

    /// The summary as it reads where the stretch starts in raw text
    /// (`raw`), or in text.
    #[must_use]
    pub fn seen(mut self, raw: bool) -> Self {
        if raw {
            self.text = self.veil;
        } else {
            self.veil = self.text;
        }
        self.even = true;
        self
    }

    /// What the text of the stretch comes to where it starts in raw
    /// text (`raw`), or in text.
    #[must_use]
    pub fn lex(&self, raw: bool) -> &Lex {
        if raw {
            &self.veil
        } else {
            &self.text
        }
    }

    /// The summary, with whether it reads the same wherever it starts
    /// told of it.
    #[must_use]
    pub fn told(mut self) -> Self {
        self.even = self.veil == self.text;
        self
    }

    /// Whether raw text is open where the stretch ends, when it is where
    /// the stretch starts (`raw`), or is not.
    #[must_use]
    pub fn flows(&self, raw: bool) -> bool {
        if !self.live {
            raw
        } else if raw {
            self.veil.open
        } else {
            self.text.open
        }
    }

    /// The summary of the one item `item`.
    #[must_use]
    pub fn of_item(item: &TileItem) -> Self {
        let mut out = Self::level();
        // Text goes on through an item step, and through no other item
        // but lines of its paragraph.
        if !matches!(item, TileItem::ItemStep { .. }) {
            out.veil.open = false;
        }
        match item {
            TileItem::ItemStep { .. } => {
                out.scope.outer_body = BodyRun::blank();
            }
            TileItem::Open(head) => {
                out.balance.opens = 1;
                out.scope = ScopeStats::of_open(head);
            }
            TileItem::Close(tail) => {
                out.balance.closes = 1;
                out.scope = ScopeStats::of_close(tail);
            }
            TileItem::Node(node) => {
                out.scope = ScopeStats::of_node(node);
                out.first_anchor_end = anchor_end(item);
                if let TileNode::Leaf {
                    node: leaf,
                    resumed,
                    open,
                    lines:
                        LeafLines::Text {
                            lead,
                            tail,
                            ends,
                            bare,
                            spans,
                            shared,
                            width,
                            floor,
                            mute,
                            ..
                        },
                    ..
                } = node
                {
                    out.leads = u32::from(*lead);
                    out.text = Lex {
                        spans: *spans,
                        shared: *shared,
                        paired: Balance {
                            closes: spans.closes - u32::from(*floor) - u32::from(mute.0),
                            opens: spans.opens - u32::from(*floor) - u32::from(mute.1),
                        },
                        width: *width,
                        span: SpanRun {
                            lead: if *resumed { ends.shows } else { 0 },
                            lead_whole: *resumed,
                            tail: if *open { ends.offers } else { 0 },
                            tail_whole: *open,
                        },
                        lost: u32::from(*lead),
                        open: *tail,
                        roots: Roots::of_lines(
                            leaf.inner_lines().map_or(&[][..], Vec::as_slice),
                            (*spans, *shared),
                            *resumed,
                        ),
                        ..Lex::default()
                    };
                    out.veil = if *resumed && !*lead {
                        // The lines are in the raw text, as they are
                        // written: what their bytes show could end it.
                        Lex {
                            width: if width.bytes == 0 {
                                *width
                            } else {
                                Width {
                                    spaces: 0,
                                    bytes: width.bytes,
                                    cite: CiteScan::HELD,
                                }
                            },
                            span: SpanRun {
                                lead: *bare,
                                lead_whole: true,
                                tail: 0,
                                tail_whole: *open,
                            },
                            open: true,
                            roots: Roots::held(),
                            ..Lex::default()
                        }
                    } else {
                        Lex {
                            lost: 0,
                            ..out.text
                        }
                    };
                }
            }
        }
        out.told()
    }

    /// The summary of the end of a tile of `bytes` bytes, with no item:
    /// the tile read `reach` bytes from its start when it read past its
    /// end, and ended on a blank line of `quotes` quote markers when it
    /// ended on one. `whole` tells that a tile ends with it, and `open`
    /// that raw text is open where it ends.
    #[must_use]
    pub fn end(
        (bytes, whole): (usize, bool),
        reach: usize,
        quotes: Option<u16>,
        (seal, tokens): (Seal, TokenRun),
        open: bool,
    ) -> Self {
        let lex = Lex {
            tiles: usize::from(whole),
            seal,
            tokens,
            open,
            ..Lex::default()
        };
        Self {
            bytes,
            pieces: 1,
            max_reach: reach,
            last_tail_quotes: quotes,
            live: true,
            text: lex,
            veil: lex,
            even: true,
            ..Self::default()
        }
    }

    /// The summary of the stretch of `self` and then that of `right`,
    /// which starts where the tiles that end in `self` end.
    #[must_use]
    pub fn combine(&self, right: &Self) -> Self {
        if !self.live {
            return *right;
        }
        if !right.live {
            return *self;
        }
        let shift = self.bytes;
        let (peers, pick) = Peers::of(self, false).with(&Peers::of(right, false));
        // What `right` comes to turns on what `self` ends in.
        let then = |left: &Lex| left.then(if left.open { &right.veil } else { &right.text }, pick);
        let text = then(&self.text);
        Self {
            bytes: peers.bytes,
            pieces: self.pieces + right.pieces,
            max_reach: self.max_reach.max(if right.max_reach > 0 {
                shift + right.max_reach
            } else {
                0
            }),
            live: true,
            balance: peers.balance,
            firm: self.firm.combine(right.firm),
            last_tail_quotes: peers.last_tail_quotes,
            scope: peers.scope,
            first_anchor_end: peers.first_anchor_end,
            leads: self.leads + right.leads,
            text,
            // What reads the same wherever it starts does so with what is
            // after it.
            veil: if self.even { text } else { then(&self.veil) },
            even: self.even,
            row: self.row.then(&right.row),
        }
    }
}

/// The part of a summary that is of the pieces alone: how many bytes
/// they have.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Bytes(pub usize);

impl View<TileStats> for Bytes {
    fn of(stats: &TileStats, _: bool) -> Self {
        Self(stats.bytes)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0 + right.0)
    }
}

/// The part of a summary that is of the rows of tables: how much cells of
/// the row that the stretch ends in end in it, and whether that row starts
/// in it. Of the pieces before a piece of a row, it tells the column of
/// the first cell of that piece: no piece holds its place in its row, so a
/// cell more or less before it reads no piece after it again.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RowCells {
    /// The cells.
    pub cells: usize,
    /// Whether the row starts in the stretch, or no row is open where the
    /// stretch ends.
    pub fresh: bool,
}

impl RowCells {
    /// That of the stretch of `self` and then that of `right`.
    #[must_use]
    pub fn then(&self, right: &Self) -> Self {
        if right.fresh {
            *right
        } else {
            Self {
                cells: self.cells + right.cells,
                fresh: self.fresh,
            }
        }
    }
}

impl View<TileStats> for RowCells {
    fn of(stats: &TileStats, _: bool) -> Self {
        stats.row
    }

    fn then(&self, right: &Self) -> Self {
        RowCells::then(self, right)
    }
}

/// The part of a summary that is of the containers: those that the
/// stretch closes and opens.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Depths(pub Balance);

impl View<TileStats> for Depths {
    fn of(stats: &TileStats, _: bool) -> Self {
        Self(stats.balance)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0.combine(right.0))
    }
}

/// The part of a summary that counts the nodes which the peers of the
/// least deep scope of the stretch make: what tells where a run of peers
/// that fuse starts and ends. It reads the same whatever the stretch
/// starts in.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Blocks {
    /// Whether the stretch has an item or a tile.
    live: bool,
    /// Whether a piece ends in the stretch.
    has_pieces: bool,
    /// The containers that it closes and opens.
    pub balance: Balance,
    /// The count of quote markers on the blank line that the last tile to
    /// end in the stretch ended on, when it ended on one.
    last_tail_quotes: Option<u16>,
    /// How many nodes the peers that start here make.
    nodes: usize,
    /// The first peer that starts here, and what the last one leaves.
    first: LeftBorder,
    last: RightBorder,
}

impl View<TileStats> for Blocks {
    fn of(stats: &TileStats, _: bool) -> Self {
        Self {
            live: stats.live,
            has_pieces: stats.pieces > 0,
            balance: stats.balance,
            last_tail_quotes: stats.last_tail_quotes,
            nodes: stats.scope.blocks,
            first: stats.scope.first,
            last: stats.scope.last,
        }
    }

    fn then(&self, right: &Self) -> Self {
        if !self.live {
            return *right;
        }
        if !right.live {
            return *self;
        }
        let first = right.first.after(self.has_pieces, self.last_tail_quotes);
        let (has, next) = (self.has_peers(), right.has_peers());
        let (nodes, first, last) = match self.balance.opens.cmp(&right.balance.closes) {
            // `right` is in the container that is open where `self` ends.
            core::cmp::Ordering::Greater => (self.nodes, self.first, self.last),
            // `self` is in the container that `right` closes first.
            core::cmp::Ordering::Less => (right.nodes, first, right.last),
            core::cmp::Ordering::Equal => {
                let fused = has && next && peer_fuses(self.last, first);
                (
                    self.nodes + right.nodes - usize::from(fused),
                    if has { self.first } else { first },
                    if next { right.last } else { self.last },
                )
            }
        };
        Self {
            live: true,
            has_pieces: self.has_pieces || right.has_pieces,
            balance: self.balance.combine(right.balance),
            last_tail_quotes: if right.has_pieces {
                right.last_tail_quotes
            } else {
                self.last_tail_quotes
            },
            nodes,
            first,
            last,
        }
    }
}

impl Blocks {
    /// Whether a peer starts in the least deep scope of the stretch.
    #[must_use]
    pub fn has_peers(&self) -> bool {
        self.first != LeftBorder::Vacant
    }

    /// How many nodes the peers of the scope at `depth` make in a
    /// stretch that has an item or a tile when `live`, and `blocks`
    /// nodes in its least deep scope, at the depth `low` (none where it
    /// closes more than is open): none when the stretch is all in a
    /// container of that scope, and no count when the scope ends in the
    /// stretch.
    fn count_in((live, blocks): (bool, usize), low: Option<usize>, depth: usize) -> Option<usize> {
        if !live {
            return Some(0);
        }
        match low?.cmp(&depth) {
            core::cmp::Ordering::Greater => Some(0),
            core::cmp::Ordering::Equal => Some(blocks),
            core::cmp::Ordering::Less => None,
        }
    }

    /// The count of a stretch that starts at the depth `entry`.
    #[must_use]
    pub fn blocks_from(&self, entry: usize, depth: usize) -> Option<usize> {
        Self::count_in((self.live, self.nodes), self.balance.low_from(entry), depth)
    }

    /// The count of a stretch that ends at the depth `exit`.
    #[must_use]
    pub fn blocks_to(&self, exit: usize, depth: usize) -> Option<usize> {
        Self::count_in((self.live, self.nodes), self.balance.low_to(exit), depth)
    }
}

/// The part of a summary that is of the peers of the least deep scope of
/// the stretch: what tells where a node of that scope starts and ends.
/// It reads the same whatever the stretch starts in.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Peers {
    /// Whether the stretch has an item or a tile.
    pub live: bool,
    /// Whether a piece ends in the stretch.
    has_pieces: bool,
    /// The bytes of the tiles that end in the stretch.
    pub bytes: usize,
    /// The containers that it closes and opens.
    pub balance: Balance,
    /// The count of quote markers on the blank line that the last tile to
    /// end in the stretch ended on, when it ended on one.
    last_tail_quotes: Option<u16>,
    /// Where the identifier of the first peer ends, when that peer is an
    /// identifier line.
    first_anchor_end: Option<usize>,
    /// The peers of the least deep scope.
    pub scope: ScopeStats,
}

impl View<TileStats> for Peers {
    fn of(stats: &TileStats, _: bool) -> Self {
        Self {
            live: stats.live,
            has_pieces: stats.pieces > 0,
            bytes: stats.bytes,
            balance: stats.balance,
            last_tail_quotes: stats.last_tail_quotes,
            first_anchor_end: stats.first_anchor_end,
            scope: stats.scope,
        }
    }

    fn then(&self, right: &Self) -> Self {
        if !self.live {
            return *right;
        }
        if !right.live {
            return *self;
        }
        self.with(right).0
    }
}

impl Peers {
    /// The peers of a stretch and then of the stretch `right`, both with
    /// an item or a tile, and which of the two the least deep scope of
    /// both is of.
    fn with(&self, right: &Self) -> (Self, Pick) {
        let pick = Pick::between(
            (self.balance, self.scope.has_peers()),
            (right.balance, right.scope.has_peers()),
        );
        let (scope, first_anchor_end) = self.scope_with(right);
        let all = Self {
            live: true,
            has_pieces: self.has_pieces || right.has_pieces,
            bytes: self.bytes + right.bytes,
            balance: self.balance.combine(right.balance),
            last_tail_quotes: if right.has_pieces {
                right.last_tail_quotes
            } else {
                self.last_tail_quotes
            },
            first_anchor_end,
            scope,
        };
        (all, pick)
    }

    /// The peers of the scope at `depth`, when that is the least deep one
    /// of the stretch, which starts at the depth `entry`.
    #[must_use]
    pub fn scope_from(&self, entry: usize, depth: usize) -> Option<&ScopeStats> {
        self.scope_in(self.balance.low_from(entry), depth)
    }

    /// The peers of the scope at `depth`, when that is the least deep one
    /// of the stretch: `low` is its least depth.
    #[must_use]
    pub fn scope_in(&self, low: Option<usize>, depth: usize) -> Option<&ScopeStats> {
        (self.live && low == Some(depth)).then_some(&self.scope)
    }

    /// How many nodes the peers of the scope at `depth` make in the
    /// stretch, whose least depth is `low` (none where it closes more
    /// than is open): none when the stretch is all in a container of that
    /// scope, and no count when the scope ends in the stretch.
    #[must_use]
    pub fn blocks_in(&self, low: Option<usize>, depth: usize) -> Option<usize> {
        Blocks::count_in((self.live, self.scope.blocks), low, depth)
    }

    /// [`Peers::blocks_in`] of a stretch that starts at the depth
    /// `entry`.
    #[must_use]
    pub fn blocks_from(&self, entry: usize, depth: usize) -> Option<usize> {
        self.blocks_in(self.balance.low_from(entry), depth)
    }

    /// [`Peers::blocks_in`] of a stretch that ends at the depth `exit`.
    #[must_use]
    pub fn blocks_to(&self, exit: usize, depth: usize) -> Option<usize> {
        self.blocks_in(self.balance.low_to(exit), depth)
    }

    /// The peers of the least deep scope of the stretch of `self` and then
    /// that of `right`, and where the identifier of the first ends.
    fn scope_with(&self, right: &Self) -> (ScopeStats, Option<usize>) {
        let shift = self.bytes;
        let (left, mut next) = (self.scope, right.scope.shifted(shift));
        next.first = next.first.after(self.has_pieces, self.last_tail_quotes);
        let (opens, closes) = (self.balance.opens, right.balance.closes);
        if opens > closes {
            // `right` is in the container that is open where `self` ends.
            let mut scope = left;
            if opens == closes + 1 {
                scope.tail_body = left.tail_body.then(next.outer_body);
            }
            return (scope, self.first_anchor_end);
        }
        if opens < closes {
            // `self` is in the container that `right` closes first.
            if closes == opens + 1 {
                next.lead_body = left.outer_body.then(next.lead_body);
            }
            return (next, right.first_anchor_end.map(|end| end + shift));
        }
        let across = opens > 0;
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
            open_least_end: if right.balance.opens > 0 {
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
        };
        let first_anchor_end = if left.has_peers() {
            self.first_anchor_end
        } else {
            right.first_anchor_end.map(|end| end + shift)
        };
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
            scope.loose |= left.tail_body.then(next.lead_body).is_loose();
            // A blank line after the list item that `right` closes first
            // and before the next one of its list.
            scope.loose |=
                fused && next.lead_blank && matches!(next.first, LeftBorder::List { .. });
            scope.lead_blank = left.lead_blank;
            scope.tail_blank = next.tail_blank;
            if next.tail_blank {
                scope.outer_body.mark_tail_blank();
            }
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
        (scope, first_anchor_end)
    }
}

/// The part of a summary that is of the nodes of the text of paragraphs
/// which are in more than one piece, as the stretch reads from what it
/// starts in.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Spans {
    /// The nodes that it closes and opens.
    pub spans: Balance,
    /// Those of them that have an end in it.
    pub paired: Balance,
    /// The raw text that it closes and opens.
    pub shared: Balance,
    /// How many of its lines were read as starting in raw text where
    /// none is open.
    pub lost: u32,
}

impl View<TileStats> for Spans {
    fn of(stats: &TileStats, raw: bool) -> Self {
        let lex = stats.lex(raw);
        Self {
            spans: lex.spans,
            paired: lex.paired,
            shared: lex.shared,
            lost: lex.lost,
        }
    }

    fn then(&self, right: &Self) -> Self {
        Self {
            spans: self.spans.combine(right.spans),
            paired: self.paired.combine(right.paired),
            shared: self.shared.combine(right.shared),
            lost: self.lost + right.lost,
        }
    }
}

/// The part of a summary that is of the brackets of no construct of the
/// text of the stretch, as it reads from what it starts in: those of them
/// that find no partner in it, how much there are, and whether it has any
/// bracket of no construct or of an inline note. A reader passes a
/// stretch with none by its summary, so that it reads the pieces that
/// hold such brackets alone.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Bares {
    /// The `]` that close a `[` before the stretch, and the `[` that it
    /// leaves open: of no construct, and not of notes, which a note holds.
    pub balance: Balance,
    /// How much brackets of no construct it has.
    pub unresolved: u32,
    /// Whether it has a bracket of no construct, or one that walls them
    /// off: the `[` of an inline note or of a link that formed.
    pub marks: bool,
}

impl Bares {
    /// That of one bracket of no construct: one that opens, or one that
    /// closes.
    #[must_use]
    pub fn one(opens: bool) -> Self {
        Self {
            balance: Balance {
                closes: u32::from(!opens),
                opens: u32::from(opens),
            },
            unresolved: 1,
            marks: true,
        }
    }

    /// That of a bracket that walls brackets of no construct off: of an
    /// inline note, or the `[` of a link.
    #[must_use]
    pub fn note() -> Self {
        Self {
            marks: true,
            ..Self::default()
        }
    }

    /// That of the stretch of `self` and then of `right`.
    #[must_use]
    pub fn combine(self, right: Self) -> Self {
        Self {
            balance: self.balance.combine(right.balance),
            unresolved: self.unresolved + right.unresolved,
            marks: self.marks || right.marks,
        }
    }
}

impl View<TileStats> for Bares {
    fn of(stats: &TileStats, raw: bool) -> Self {
        stats.lex(raw).bares
    }

    fn then(&self, right: &Self) -> Self {
        self.combine(*right)
    }
}

/// The nodes right in the text of the lines of a stretch, at the least
/// depth of the nodes of that text in it: how much start there, and how
/// its ends go on with what is around it. A walk that passes pieces of a
/// line by their summary counts the nodes they hold of a title so.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
pub struct Roots {
    /// Whether the stretch has lines of text: the default has none.
    pub live: bool,
    /// The nodes of the text that it closes and opens.
    pub spans: Balance,
    /// How much nodes start at its least depth: not one that a node
    /// before it goes on in.
    pub count: u32,
    /// Where it closes none: whether its first node goes on with raw
    /// text that is open before it, or with text before it.
    pub raw_in: bool,
    pub text_in: bool,
    /// Where it opens none: whether it leaves raw text open, or ends in
    /// text.
    pub raw_out: bool,
    pub text_out: bool,
}

impl Roots {
    /// That of lines of a paragraph whose nodes in the piece are
    /// `content`, which close and open `spans` of those of the text and
    /// `shared` of its raw text, and go on from the piece before where
    /// `resumed`.
    #[must_use]
    pub fn of_lines(content: &[Node], (spans, shared): (Balance, Balance), resumed: bool) -> Self {
        if content.is_empty() && spans == Balance::default() && shared == Balance::default() {
            return Self::default();
        }
        let text =
            |node: Option<&Node>| node.is_some_and(|node| matches!(node.kind, Kind::Text { .. }));
        let skip = u32::from(spans.closes > 0);
        Self {
            live: true,
            spans,
            count: u32::try_from(content.len())
                .unwrap_or(u32::MAX)
                .saturating_sub(skip),
            raw_in: spans.closes == 0 && shared.closes > 0,
            text_in: resumed && spans.closes == 0 && shared.closes == 0 && text(content.first()),
            raw_out: spans.opens == 0 && shared.opens > 0,
            text_out: spans.opens == 0 && shared.opens == 0 && text(content.last()),
        }
    }

    /// That of lines that raw text open before them holds as written: of
    /// the one node of that raw text.
    #[must_use]
    pub fn held() -> Self {
        Self {
            live: true,
            count: 1,
            raw_in: true,
            raw_out: true,
            ..Self::default()
        }
    }

    /// That of the stretch of `self` and then of `right`.
    #[must_use]
    pub fn combine(self, right: Self) -> Self {
        if !self.live {
            return right;
        }
        if !right.live {
            return self;
        }
        let spans = self.spans.combine(right.spans);
        match self.spans.opens.cmp(&right.spans.closes) {
            // `right` is in a node that `self` leaves open.
            core::cmp::Ordering::Greater => Self {
                spans,
                raw_out: false,
                text_out: false,
                ..self
            },
            // `right` closes what `self` leaves open, and more.
            core::cmp::Ordering::Less => Self {
                spans,
                raw_in: false,
                text_in: false,
                ..right
            },
            // A side with no node at the least depth is passed through:
            // what goes on over it goes on from the other side's end.
            core::cmp::Ordering::Equal if self.count == 0 || right.count == 0 => Self {
                live: true,
                spans,
                count: self.count + right.count,
                raw_in: if self.count == 0 {
                    self.raw_in && right.raw_in
                } else {
                    self.raw_in
                },
                text_in: if self.count == 0 {
                    self.text_in && right.text_in
                } else {
                    self.text_in
                },
                raw_out: if right.count == 0 {
                    self.raw_out && right.raw_out
                } else {
                    right.raw_out
                },
                text_out: if right.count == 0 {
                    self.text_out && right.text_out
                } else {
                    right.text_out
                },
            },
            core::cmp::Ordering::Equal => {
                // A node that goes on over the seam is counted once, on
                // the left; at the least depth, a node of the left goes
                // on with the first of the right where they fuse.
                let fused = self.spans.opens == 0
                    && ((self.raw_out && right.raw_in) || (self.text_out && right.text_in));
                Self {
                    live: true,
                    spans,
                    count: self.count + right.count - u32::from(fused),
                    raw_in: self.raw_in,
                    text_in: self.text_in,
                    raw_out: right.raw_out,
                    text_out: right.text_out,
                }
            }
        }
    }
}

impl View<TileStats> for Roots {
    fn of(stats: &TileStats, raw: bool) -> Self {
        stats.lex(raw).roots
    }

    fn then(&self, right: &Self) -> Self {
        self.combine(*right)
    }
}

/// The part of a summary that counts tiles, as the stretch reads from
/// what it starts in: the pieces that end a tile, where no node of the
/// text that the stretch closes or leaves open is open.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Tiles {
    pub tiles: usize,
    /// The nodes of the text that it closes and opens.
    pub spans: Balance,
}

impl Tiles {
    fn of_lex(lex: &Lex) -> Self {
        Self {
            tiles: lex.tiles,
            spans: lex.spans,
        }
    }
}

impl View<TileStats> for Tiles {
    fn of(stats: &TileStats, raw: bool) -> Self {
        Self::of_lex(stats.lex(raw))
    }

    fn then(&self, right: &Self) -> Self {
        Self {
            // The ends of tiles where the least nodes of the text are open.
            tiles: match self.spans.opens.cmp(&right.spans.closes) {
                core::cmp::Ordering::Greater => self.tiles,
                core::cmp::Ordering::Less => right.tiles,
                core::cmp::Ordering::Equal => self.tiles + right.tiles,
            },
            spans: self.spans.combine(right.spans),
        }
    }
}

/// The part of a summary that counts the tokens of the pieces, as the
/// stretch reads from what it starts in.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Tokens(pub TokenRun);

impl View<TileStats> for Tokens {
    fn of(stats: &TileStats, raw: bool) -> Self {
        Self(stats.lex(raw).tokens)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0.combine(right.0))
    }
}

/// The part of a summary that tells what the pieces are cut as and read
/// as, as the stretch reads from what it starts in.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Seals(pub Seal);

impl View<TileStats> for Seals {
    fn of(stats: &TileStats, raw: bool) -> Self {
        Self(stats.lex(raw).seal)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0.combine(right.0))
    }
}

/// The part of a summary that is of the lines of paragraphs in the least
/// deep scope of the stretch, as it reads from what it starts in: their
/// loose ends, and how much their text holds.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Loose {
    /// Whether the stretch has an item or a tile.
    live: bool,
    /// The containers that it closes and opens.
    pub balance: Balance,
    /// Whether a peer starts in its least deep scope.
    peers: bool,
    /// How many of its lines were read as starting in raw text.
    pub leads: u32,
    /// How much the text of its lines of paragraphs holds.
    pub width: Width,
    /// The loose ends of the lines of paragraphs in its least deep scope.
    pub span: SpanRun,
}

impl View<TileStats> for Loose {
    fn of(stats: &TileStats, raw: bool) -> Self {
        let lex = stats.lex(raw);
        Self {
            live: stats.live,
            balance: stats.balance,
            peers: stats.scope.has_peers(),
            leads: stats.leads,
            width: lex.width,
            span: lex.span,
        }
    }

    fn then(&self, right: &Self) -> Self {
        if !self.live {
            return *right;
        }
        if !right.live {
            return *self;
        }
        let pick = Pick::between((self.balance, self.peers), (right.balance, right.peers));
        Self {
            live: true,
            balance: self.balance.combine(right.balance),
            // The peers of the least deep scope of the two: a peer of
            // the one that it is of, and of either where it is of both.
            peers: match pick {
                Pick::Left => self.peers,
                Pick::Right => right.peers,
                Pick::Both => true,
            },
            leads: self.leads + right.leads,
            width: self.width.with(right.width),
            span: pick.of(self.span, right.span),
        }
    }
}

impl Loose {
    /// Whether the stretch, whose least depth is `low` (none where it
    /// closes more than is open), holds no peer of the scope at `depth`:
    /// it is all in a container of that scope, or of that scope with no
    /// peer.
    #[must_use]
    pub fn rests(&self, low: Option<usize>, depth: usize) -> bool {
        !self.live || low.is_some_and(|low| low > depth || (low == depth && !self.peers))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{DialectProfile, Session};

    /// Documents whose tiles sum up to what the views are of: lines with
    /// no item, identifier lines, containers that close and open across
    /// tiles, nodes of the text and raw text that are open from a piece
    /// into the next, and lines that raw text holds as written.
    fn sources() -> Vec<String> {
        let mut out: Vec<String> = [
            "a\n\n\nb\n",
            "# h\n\npara *one\ntwo* three\n\n- a\n- b\n\n  c\n\n1. x\n",
            "> q\n> - a\n>   - b\n>\n> c\n\n- > x\n\n  y\n- z\n",
            "a\n\n#id#\n\nb\n#k#\n",
            "> ```\n> a\n>\n\n#id#\n",
            "- a\n\n#id#\n- b\n\n- a\n- b\n\n#id#\n- c\n\n#k#\n",
            "> [!note]\n> x\n\n#id#\n- b\n",
            "| a | b |\n| - | - |\n| 1 | 2 |\n\n#id#\n| 3 |\n",
            "term\n: one\n: two\n\n  more\n\nnext\n: body\n",
            "a `b\nc` d **e\nf** [g\nh](u) i\n",
            "a %%b\nc\nd%% e\n\n> x %%y\n> z%% w\n",
            "a `b\n*c*\n[d\ne` f] g\n",
            "```\ncode\n```\n\n:::note\ninner\n:::\n\n[^1]: note\n    more\n",
            "- a `b\n  c` d\n  - e *f\n    g* h\n\n> i\n",
        ]
        .iter()
        .map(|source| (*source).to_string())
        .collect();
        // One long line, which is cut in pieces: nodes of its text and raw
        // text go on from a piece into the next.
        let mut line = String::new();
        for at in 0..160 {
            line.push_str(match at % 8 {
                0 => "*word ",
                3 => "more* ",
                5 => "`raw ",
                6 => "text` ",
                _ => "plain ",
            });
        }
        out.push(format!("{line}\n"));
        out.push(format!("> {line}\n> - {line}\n\n%%{line}\n"));
        // Brackets that no definition resolves, walled by notes and links,
        // on lines and pieces of their own; and a row wider than a piece,
        // whose cells go on from a piece into the next.
        let words = "[a][undef] ^[note [b][c] word] [d\ne][f] [g](u) [h ".repeat(40);
        out.push(format!("{words}\ni][j]\n\n> [k\n> l][m]\n"));
        let row = "| cell ".repeat(300);
        out.push(format!("| a | b |\n| - | - |\n{row}|\n| x `y | z` |\n"));
        out
    }

    /// The summaries of stretches of those documents: each item, each
    /// piece, and each stretch of a few pieces side by side, summed up as
    /// a node of the tree sums them up.
    fn stretches() -> Vec<TileStats> {
        let mut out = vec![TileStats::default(), TileStats::level()];
        for source in sources() {
            let session = Session::open(&source, DialectProfile::core()).expect("a session");
            let snapshot = session.snapshot();
            let pieces: Vec<TileStats> = snapshot
                .state
                .tree
                .records(0)
                .map(|rec| {
                    out.extend(rec.rel_items.iter().map(TileStats::of_item));
                    rec.cached_stats
                })
                .collect();
            for from in 0..pieces.len() {
                let mut sum = TileStats::default();
                for piece in pieces.iter().skip(from).take(3) {
                    sum = sum.combine(piece);
                    out.push(sum);
                }
            }
        }
        out.dedup();
        out
    }

    /// What `V` makes of a stretch and then of another, each as it reads
    /// from what it starts in, is what it makes of the two summed up.
    fn check<V: View<TileStats> + PartialEq + core::fmt::Debug>(all: &[TileStats]) {
        for one in all {
            for two in all {
                for enter in [false, true] {
                    let parts = V::of(one, enter).then(&V::of(two, one.flows(enter)));
                    assert_eq!(
                        parts,
                        V::of(&one.combine(two), enter),
                        "{one:?} then {two:?}, from {enter}"
                    );
                    // A stretch with an item or a tile, told what it
                    // starts in, tells the stretch after it what that
                    // one starts in: one with neither leaves that as it
                    // is, and holds nothing to tell it with.
                    if one.live {
                        assert_eq!(
                            parts,
                            V::of(&one.seen(enter).combine(two), false),
                            "{one:?} then {two:?}, seen from {enter}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn each_view_of_two_stretches_is_that_of_their_sum() {
        let all = stretches();
        assert!(all.iter().any(|stats| stats.veil != stats.text));
        assert!(all.iter().any(|stats| stats.first_anchor_end.is_some()));
        assert!(all.iter().any(|stats| stats.balance.closes > 0));
        assert!(all.iter().any(|stats| stats.text.spans.opens > 0));
        assert!(all.iter().any(|stats| stats.text.shared.opens > 0));
        check::<Bytes>(&all);
        check::<Depths>(&all);
        check::<Blocks>(&all);
        check::<Peers>(&all);
        check::<Spans>(&all);
        check::<Tiles>(&all);
        check::<Tokens>(&all);
        check::<Seals>(&all);
        assert!(all.iter().any(|stats| stats.text.bares.unresolved > 0));
        assert!(all.iter().any(|stats| stats.text.bares.marks));
        assert!(all.iter().any(|stats| stats.text.bares.balance.closes > 0));
        assert!(all.iter().any(|stats| stats.text.bares.balance.opens > 0));
        assert!(all.iter().any(|stats| stats.text.roots.count > 1));
        assert!(all.iter().any(|stats| stats.veil.roots != stats.text.roots));
        assert!(all
            .iter()
            .any(|stats| stats.row.cells > 0 && !stats.row.fresh));
        assert!(all
            .iter()
            .any(|stats| stats.row.cells > 0 && stats.row.fresh));
        check::<Loose>(&all);
        check::<Bares>(&all);
        check::<Roots>(&all);
        check::<RowCells>(&all);
        check::<(Peers, Spans)>(&all);
    }

    #[test]
    fn a_stretch_with_no_peer_of_a_scope_rests_in_it() {
        for stats in stretches() {
            for enter in [false, true] {
                let (loose, peers) = (Loose::of(&stats, enter), Peers::of(&stats, enter));
                for depth in 0..4 {
                    for low in [None, Some(0), Some(1), Some(2), Some(3)] {
                        assert_eq!(
                            loose.rests(low, depth),
                            peers.blocks_in(low, depth) == Some(0),
                            "{stats:?} at {low:?} in {depth}"
                        );
                    }
                }
            }
        }
    }
}
