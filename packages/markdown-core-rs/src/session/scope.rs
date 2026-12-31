//! Associative scope, tile-border, token-count, lookahead, and seam summaries (`L4`).
//!
//! A scope is the content of one container, or of the document: its peers are
//! the items right in it. Peers side by side make one node when they fuse:
//! list items of a list, definitions of a definition list, rows of a table,
//! pieces of a fenced or raw block, lines of a paragraph, or a block and the
//! identifier line after it ([`peer_fuses`]).
//!
//! Every summary monoid in [`TileStats`] has `type Flow = ()` (strictly
//! context-independent associative `combine`), embedding [`SeamStats`] so one
//! [`crate::sum::SumTree`] drives both `O(log B)` [`crate::kernel::probe::SpanOps`]
//! lookaheads and `O(log B)` tile/block/container/token/unresolved queries.

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{OwnerId, RecTag};
use crate::kernel::probe::{VeilOpaque, SPLIT_CONT_LEAF};
#[cfg(test)]
pub use crate::kernel::seam::{
    AutolinkClose, BraTransfer, DelimTransfer, EscCloseStats, PeerTail, RawDestStats,
    RawUnescapedClose, TickRunStats, UrlStats, UrlTrans, WideTickIndex,
};
use crate::kernel::seam::{HasSeamStats, SeamStats, VEILED_MID_BRA, VEILED_MID_DELIM};
use crate::session::index::OrderKey;
use crate::sum::{TreeStats, View};
use crate::text::CloserMask;

/// Inline veil descriptor projected lazily over interior foldable piece ranges in `TileTree`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VeilSpec {
    pub veiled_owner: OwnerId,
    pub source_owner: OwnerId,
    pub tag: RecTag,
    pub flag: u8,
    pub rule_or_depth: u16,
    pub veil_opaque: VeilOpaque,
}

/// Lazy range tag stored on [`crate::sum::TreeNode`]s in `TileTree`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum VeilTag {
    #[default]
    Keep,
    Set(VeilSpec),
    Clear,
}

impl VeilTag {
    #[inline]
    #[must_use]
    pub const fn as_spec(self) -> Option<VeilSpec> {
        match self {
            Self::Set(spec) => Some(spec),
            Self::Keep | Self::Clear => None,
        }
    }

    #[inline]
    #[must_use]
    pub const fn compose(outer: Self, inner: Self) -> Self {
        match outer {
            Self::Keep => inner,
            Self::Set(_) | Self::Clear => outer,
        }
    }
}

/// The start of a container, in the tile or part that holds its opening bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContainerOpener {
    /// From the start of the container to its first content in the read.
    pub bounds: Bounds,
    /// How many leading nodes of [`crate::session::TileNodes::nodes`] belong to
    /// this container's head (title, label, term, or table head row) rather
    /// than its body content.
    pub head_nodes: u32,
}

/// Ordinal-free enclosing container descriptor in [`crate::session::TileNodes::path`].
#[derive(Clone, Debug, PartialEq)]
pub struct NodeHead {
    /// The container node with its scalar metadata fields and zero child nodes;
    /// `shell.span` is always `Bounds::new(0, 0)` (for `Kind::Table`, `columns`
    /// is empty so interior row parts remain strictly ordinal-free).
    pub shell: Node,
    /// Which child slot of `shell` receives body nodes after [`ContainerOpener::head_nodes`]:
    /// `0` for single-list containers or head parts (`Callout` title, `Table` head row),
    /// `1` for `Callout` / `DirectiveBlock` / `Table` body content, and `1 + body_index`
    /// for `Definition` bodies.
    pub slot: u32,
    /// Whether a closing fence sealed this container (always `true` for non-fenced containers).
    pub closed: bool,
    /// Present in the read where this container begins.
    pub opener: Option<ContainerOpener>,
}

/// Individual shell metadata field flag reported in [`crate::session::ContainerDelta`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum ShellField {
    /// Attached `#id#` or `{#id}` anchor changed (`Node.anchor`).
    Anchor = 1,
    /// Attached `{.cls k=v}` attributes changed (`Node.attributes`).
    Attributes = 2,
    /// Callout header `variant` or `collapsed` changed.
    Callout = 4,
    /// Fenced code block `info` or `language` changed.
    CodeInfo = 8,
    /// Fenced container `closed` status changed.
    Closed = 16,
    /// List `tight` status flipped.
    Tight = 32,
    /// Table column alignment vector changed without changing column count.
    Columns = 64,
    /// Heading level changed.
    Level = 128,
}

impl ShellField {
    pub const ALL: [Self; 8] = [
        Self::Anchor,
        Self::Attributes,
        Self::Callout,
        Self::CodeInfo,
        Self::Closed,
        Self::Tight,
        Self::Columns,
        Self::Level,
    ];
}

/// Bitset of [`ShellField`] values altered on a surviving enclosing container.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ShellFields(u8);

impl ShellFields {
    pub const NONE: Self = Self(0);

    #[must_use]
    pub const fn from_bits(bits: u8) -> Self {
        Self(bits)
    }

    #[must_use]
    pub const fn with(self, field: ShellField) -> Self {
        Self(self.0 | (field as u8))
    }

    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[must_use]
    pub const fn has(self, field: ShellField) -> bool {
        (self.0 & (field as u8)) != 0
    }

    #[must_use]
    pub const fn is_vacant(self) -> bool {
        self.0 == 0
    }

    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }
}

/// Computes the [`ShellFields`] diff between two [`NodeHead`] shells of the same container kind,
/// plus optional table alignment equality (`same_table_align`).
#[must_use]
pub fn diff_shell_fields(old: &NodeHead, new: &NodeHead, same_table_align: bool) -> ShellFields {
    let mut out = ShellFields::NONE;
    if old.shell.anchor != new.shell.anchor {
        out = out.with(ShellField::Anchor);
    }
    if old.shell.attributes != new.shell.attributes {
        out = out.with(ShellField::Attributes);
    }
    if old.closed != new.closed {
        out = out.with(ShellField::Closed);
    }
    if !same_table_align {
        out = out.with(ShellField::Columns);
    }
    match (&old.shell.kind, &new.shell.kind) {
        (
            Kind::Callout {
                variant: v1,
                collapsed: c1,
                ..
            },
            Kind::Callout {
                variant: v2,
                collapsed: c2,
                ..
            },
        ) if v1 != v2 || c1 != c2 => {
            out = out.with(ShellField::Callout);
        }
        (
            Kind::CodeBlock {
                info: i1,
                language: l1,
                closed: cl1,
                ..
            },
            Kind::CodeBlock {
                info: i2,
                language: l2,
                closed: cl2,
                ..
            },
        ) => {
            if i1 != i2 || l1 != l2 {
                out = out.with(ShellField::CodeInfo);
            }
            if cl1 != cl2 {
                out = out.with(ShellField::Closed);
            }
        }
        (Kind::List { tight: t1, .. }, Kind::List { tight: t2, .. }) if t1 != t2 => {
            out = out.with(ShellField::Tight);
        }
        (Kind::Definition { compact: c1, .. }, Kind::Definition { compact: c2, .. })
            if c1 != c2 =>
        {
            out = out.with(ShellField::Tight);
        }
        (Kind::Heading { level: l1, .. }, Kind::Heading { level: l2, .. }) if l1 != l2 => {
            out = out.with(ShellField::Level);
        }
        (Kind::Table { columns: c1, .. }, Kind::Table { columns: c2, .. }) if c1 != c2 => {
            out = out.with(ShellField::Columns);
        }
        _ => {}
    }
    out
}

/// Returns true iff `old` and `new` share the same structural container shell construct form,
/// differing at most in metadata fields covered by [`ShellFields`].
#[must_use]
pub fn same_shell_form(old: &NodeHead, new: &NodeHead) -> bool {
    match (&old.shell.kind, &new.shell.kind) {
        (Kind::CodeBlock { fenced: f1, .. }, Kind::CodeBlock { fenced: f2, .. }) => {
            f1 == f2 && old.slot == new.slot
        }
        (
            Kind::List {
                flavor: fl1,
                start: s1,
                delimiter: d1,
                ..
            },
            Kind::List {
                flavor: fl2,
                start: s2,
                delimiter: d2,
                ..
            },
        ) => fl1 == fl2 && s1 == s2 && d1 == d2 && old.slot == new.slot,
        (Kind::Callout { .. }, Kind::Callout { .. })
        | (Kind::Definition { .. }, Kind::Definition { .. })
        | (Kind::Heading { .. }, Kind::Heading { .. })
        | (Kind::Table { .. }, Kind::Table { .. }) => old.slot == new.slot,
        (k1, k2) => k1 == k2 && old.slot == new.slot,
    }
}

/// What a peer leaves for the peer after it to fuse with: for a container
/// that is still open, what it leaves once it closes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RightBorder {
    /// No peer.
    #[default]
    Vacant,
    /// A node that takes no further peer, except an identifier line when `accepts_anchor`.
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
    /// whether a blank line precedes it.
    Anchor { quotes: u16, blank: Option<bool> },
}

impl LeftBorder {
    #[must_use]
    pub const fn after(self, has_pieces: bool, quotes: Option<u16>) -> Self {
        match self {
            Self::Anchor {
                quotes: own,
                blank: None,
            } if has_pieces => Self::Anchor {
                quotes: own,
                blank: Some(match quotes {
                    Some(before) => before <= own,
                    None => false,
                }),
            },
            other => other,
        }
    }

    /// Whether this peer can be part of the node of a peer before it.
    #[must_use]
    pub const fn can_fuse(self) -> bool {
        !matches!(
            self,
            Self::Vacant
                | Self::Plain
                | Self::Anchor {
                    blank: Some(false),
                    ..
                }
        )
    }
}

impl RightBorder {
    /// Whether a peer after this one can be part of its node.
    #[must_use]
    pub const fn can_fuse(self) -> bool {
        !matches!(
            self,
            Self::Vacant
                | Self::Plain {
                    accepts_anchor: false
                }
        )
    }
}

/// Whether `right` fuses into the same AST node as `left`.
#[must_use]
pub const fn peer_fuses(left: RightBorder, right: LeftBorder) -> bool {
    match (left, right) {
        (RightBorder::List { marker: one }, LeftBorder::List { marker: other }) => one == other,
        (RightBorder::Defs, LeftBorder::DefTerm | LeftBorder::DefBody)
        | (RightBorder::Table, LeftBorder::TableRow)
        | (RightBorder::Leaf, LeftBorder::LeafLines)
        | (
            RightBorder::Plain {
                accepts_anchor: true,
            }
            | RightBorder::List { .. }
            | RightBorder::Table,
            LeftBorder::Anchor {
                blank: Some(true), ..
            },
        ) => true,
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

/// Associative summary of list-item body lines for `O(log B)` list `tight` evaluation.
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
        *self = self.then(Self::blank());
    }

    #[must_use]
    pub const fn is_loose(self) -> bool {
        (self.bits & LOOSE_BIT) != 0
            || (self.bits & (LEAD_BLANK_BIT | HAS_BLOCK_BIT)) == (LEAD_BLANK_BIT | HAS_BLOCK_BIT)
    }

    #[must_use]
    #[inline]
    pub const fn then(self, next: Self) -> Self {
        let l_block = (self.bits & HAS_BLOCK_BIT) != 0;
        let r_block = (next.bits & HAS_BLOCK_BIT) != 0;
        let base_loose = (self.bits | next.bits) & LOOSE_BIT;
        match (l_block, r_block) {
            (false, false) => {
                let blank = if ((self.bits | next.bits) & (LEAD_BLANK_BIT | TAIL_BLANK_BIT)) != 0 {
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
                let tail = if (self.bits & TAIL_BLANK_BIT) != 0
                    || (next.bits & (LEAD_BLANK_BIT | TAIL_BLANK_BIT)) != 0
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

/// Counts of definition terms, peer definition bodies, and other peers in a scope.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DefRun {
    pub terms: u32,
    pub bodies: u32,
    pub others: u32,
}

impl DefRun {
    #[must_use]
    pub const fn combine(self, right: Self) -> Self {
        Self {
            terms: self.terms.saturating_add(right.terms),
            bodies: self.bodies.saturating_add(right.bodies),
            others: self.others.saturating_add(right.others),
        }
    }
}

/// Open/close frame balance across a stretch of pieces (`O(1)` associative monoid).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Balance {
    pub closes: u32,
    pub opens: u32,
}

impl Balance {
    #[must_use]
    #[inline]
    pub const fn combine(self, right: Self) -> Self {
        let paired = if self.opens < right.closes {
            self.opens
        } else {
            right.closes
        };
        Self {
            closes: self.closes + (right.closes - paired),
            opens: (self.opens - paired) + right.opens,
        }
    }

    #[must_use]
    #[inline]
    pub const fn low_from(self, entry: usize) -> Option<usize> {
        entry.checked_sub(self.closes as usize)
    }

    #[must_use]
    #[inline]
    pub const fn low_to(self, exit: usize) -> Option<usize> {
        exit.checked_sub(self.opens as usize)
    }

    #[must_use]
    #[inline]
    pub const fn exit_from(self, entry: usize) -> usize {
        entry.saturating_sub(self.closes as usize) + self.opens as usize
    }
}

/// Summary of peers in the least deep scope reached across a stretch of pieces.
///
/// Relative offsets (`end`, `open_least_end`) are measured from the start of the stretch.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
pub struct ScopeStats {
    pub blocks: usize,
    pub first: LeftBorder,
    pub last: RightBorder,
    pub first_end: Option<usize>,
    pub lead_close_end: Option<usize>,
    pub end: Option<usize>,
    pub content_end: Option<usize>,
    pub end_leads: bool,
    pub open_least_end: Option<usize>,
    pub blank_no_eol: Option<usize>,
    pub anchored: bool,
    pub loose: bool,
    pub tail_blank: bool,
    pub lead_blank: bool,
    pub clear_to_least: bool,
    pub clear_to_inner: bool,
    pub all_blank: bool,
    pub lead_body: BodyRun,
    pub tail_body: BodyRun,
    pub outer_body: BodyRun,
    pub sealed: bool,
    pub defs: DefRun,
}

impl ScopeStats {
    #[must_use]
    #[inline]
    pub fn has_peers(&self) -> bool {
        self.first != LeftBorder::Vacant
    }

    #[must_use]
    pub fn shifted(mut self, shift: usize) -> Self {
        self.first_end = self.first_end.map(|e| e + shift);
        self.lead_close_end = self.lead_close_end.map(|e| e + shift);
        self.end = self.end.map(|e| e + shift);
        self.content_end = self.content_end.map(|e| e + shift);
        self.open_least_end = self.open_least_end.map(|e| e + shift);
        self.blank_no_eol = self.blank_no_eol.map(|e| e + shift);
        self
    }
}

/// Exact associative tile-border counter over cross-piece inline span depth (`Flow = ()`).
///
/// A piece ends a syntax tile iff `at_line_end` holds and the cumulative cross-piece
/// inline span depth at the piece's exit is `0`. Because true prefix inline depth is
/// `>= 0` everywhere and `0` at BOF, `count_at_min` when `min_end == 0` counts exact
/// tile borders across any prefix or whole document in `O(1)`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TileSpanStats {
    pub net: i32,
    pub min_end: i32,
    pub count_at_min: usize,
}

impl Default for TileSpanStats {
    fn default() -> Self {
        Self {
            net: 0,
            min_end: i32::MAX,
            count_at_min: 0,
        }
    }
}

impl TileSpanStats {
    #[must_use]
    pub const fn of_piece(inline_net: i32, at_line_end: bool) -> Self {
        if at_line_end {
            Self {
                net: inline_net,
                min_end: inline_net,
                count_at_min: 1,
            }
        } else {
            Self {
                net: inline_net,
                min_end: i32::MAX,
                count_at_min: 0,
            }
        }
    }

    #[must_use]
    #[inline]
    pub const fn combine(self, right: Self) -> Self {
        let net = self.net + right.net;
        match (self.count_at_min > 0, right.count_at_min > 0) {
            (false, false) => Self {
                net,
                min_end: i32::MAX,
                count_at_min: 0,
            },
            (true, false) => Self {
                net,
                min_end: self.min_end,
                count_at_min: self.count_at_min,
            },
            (false, true) => Self {
                net,
                min_end: self.net + right.min_end,
                count_at_min: right.count_at_min,
            },
            (true, true) => {
                let r_min = self.net + right.min_end;
                if self.min_end < r_min {
                    Self {
                        net,
                        min_end: self.min_end,
                        count_at_min: self.count_at_min,
                    }
                } else if r_min < self.min_end {
                    Self {
                        net,
                        min_end: r_min,
                        count_at_min: right.count_at_min,
                    }
                } else {
                    Self {
                        net,
                        min_end: self.min_end,
                        count_at_min: self.count_at_min + right.count_at_min,
                    }
                }
            }
        }
    }

    #[must_use]
    #[inline]
    pub const fn tiles(self) -> usize {
        if self.count_at_min > 0 && self.min_end == 0 {
            self.count_at_min
        } else {
            0
        }
    }
}

/// Polynomial rolling seal `(cuts, marks, power)` over `(piece_bytes, piece_mark)` modulo `2^61 - 1`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Seal {
    cuts: u64,
    marks: u64,
    power: u64,
}

const SEAL_PRIME: u64 = (1 << 61) - 1;
const SEAL_BASE: u64 = 0x1F3D_5B79_9A1C_E4D3 % SEAL_PRIME;

#[inline]
const fn seal_sum(one: u64, other: u64) -> u64 {
    let sum = one + other;
    if sum >= SEAL_PRIME {
        sum - SEAL_PRIME
    } else {
        sum
    }
}

#[inline]
#[allow(clippy::cast_possible_truncation)]
const fn seal_times(one: u64, other: u64) -> u64 {
    let wide = (one as u128) * (other as u128);
    let low = (wide & (SEAL_PRIME as u128)) as u64;
    let top = (wide >> 61) as u64;
    seal_sum(low, top)
}

#[inline]
const fn mix_veil_word(mut h: u64) -> u64 {
    h ^= h >> 30;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^= h >> 31;
    (h % (SEAL_PRIME - 1)) + 1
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
    #[inline]
    #[must_use]
    pub const fn mark(&self) -> u64 {
        self.marks
    }

    #[must_use]
    pub const fn of(size: usize, mark: u64) -> Self {
        Self {
            cuts: ((size as u64) % (SEAL_PRIME - 1)) + 1,
            marks: (mark % (SEAL_PRIME - 1)) + 1,
            power: SEAL_BASE,
        }
    }

    /// Homomorphic veiled seal `m_veil = (alpha(spec) * m_text + beta(spec) * cuts) mod (2^61 - 1)`
    /// shared by both individual veiled-middle pieces and lazy `VeilTag::Set(spec)` subtrees.
    #[must_use]
    pub const fn veiled(text_seal: Self, tag: RecTag, flag: u8, rule_or_depth: u16) -> Self {
        let (eff_flag, eff_rule) = if tag.0 == RecTag::SPACE.0 {
            let split_bit = flag & SPLIT_CONT_LEAF;
            let raw_f = flag & !SPLIT_CONT_LEAF;
            let norm_f = (if raw_f == 2 { 0 } else { raw_f }) | split_bit;
            let norm_r = if split_bit != 0 { rule_or_depth } else { 0 };
            (norm_f, norm_r)
        } else if tag.0 == RecTag::CONTENT.0 {
            (flag, 0)
        } else {
            (flag, rule_or_depth)
        };
        let packed = (tag.0 as u64) | ((eff_flag as u64) << 8) | ((eff_rule as u64) << 16);
        let alpha = mix_veil_word(packed ^ 0x517C_C1B7_2722_0A95);
        let beta = mix_veil_word(packed ^ 0x9E37_79B9_7F4A_7C15);
        Self {
            cuts: text_seal.cuts,
            marks: seal_sum(
                seal_times(alpha, text_seal.marks),
                seal_times(beta, text_seal.cuts),
            ),
            power: text_seal.power,
        }
    }

    #[must_use]
    #[inline]
    pub const fn combine(self, right: Self) -> Self {
        Self {
            cuts: seal_sum(seal_times(self.cuts, right.power), right.cuts),
            marks: seal_sum(seal_times(self.marks, right.power), right.marks),
            power: seal_times(self.power, right.power),
        }
    }

    #[must_use]
    #[inline]
    pub const fn same(self, other: Self) -> (bool, bool) {
        let cut = self.cuts == other.cuts && self.power == other.power;
        (cut, cut && self.marks == other.marks)
    }
}

/// Seam-fusing border token class for cross-piece [`TokenRun`] token counting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Side {
    /// Contiguous leaf run with `(tag_code, effective_rule_or_depth)`.
    Leaf(u8, u16),
}

pub(crate) const fn token_side_of(tag: RecTag, rule_or_depth: u16) -> Option<Side> {
    if tag.0 == RecTag::CONTENT.0
        || tag.0 == RecTag::SPACE.0
        || tag.0 == RecTag::LITERAL.0
        || tag.as_delimiter().is_some()
    {
        Some(Side::Leaf(tag.0, rule_or_depth))
    } else {
        None
    }
}

/// Shared token-leaf fusion predicate and normalized `rule_or_depth` key across `scope`, `tree`, and `part`.
pub(crate) const fn token_leaf_fusion(tag: RecTag, flag: u8, rule_or_depth: u16) -> (bool, u16) {
    let can_fuse = tag.0 == RecTag::CONTENT.0
        || ((tag.0 == RecTag::SPACE.0
            || tag.0 == RecTag::LITERAL.0
            || tag.as_delimiter().is_some())
            && (flag & SPLIT_CONT_LEAF) != 0);
    let norm_rule = if tag.0 == RecTag::CONTENT.0 {
        0
    } else {
        rule_or_depth
    };
    (can_fuse, norm_rule)
}

/// Exact fused token count across pieces (`O(1)` associative monoid).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TokenRun {
    pub count: usize,
    pub first: Option<Side>,
    pub last: Option<Side>,
}

impl TokenRun {
    #[must_use]
    pub const fn of(count: usize, first: Option<Side>, last: Option<Side>) -> Self {
        Self { count, first, last }
    }

    #[must_use]
    #[inline]
    pub fn fuses(self, right: Self) -> bool {
        self.count > 0 && right.count > 0 && self.last.is_some() && self.last == right.first
    }

    #[must_use]
    #[inline]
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

/// Closed table-cell counter across intra-row pieces (`O(1)` associative monoid).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RowCells {
    pub cells: usize,
    pub fresh: bool,
}

impl RowCells {
    #[must_use]
    #[inline]
    pub const fn then(&self, right: &Self) -> Self {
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

/// Bare-bracket summary for `O(k log B)` `Snapshot::unresolved_{in,at,around}`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
pub struct Bares {
    pub live: bool,
    pub balance: Balance,
    pub unresolved: u32,
    pub marks: bool,
    pub notes: bool,
    pub lead_open: bool,
    pub tail_close: bool,
    pub abut: bool,
}

impl Bares {
    #[must_use]
    #[inline]
    pub const fn combine(self, right: Self) -> Self {
        if !self.live {
            return right;
        }
        if !right.live {
            return self;
        }
        Self {
            live: true,
            balance: self.balance.combine(right.balance),
            unresolved: self.unresolved + right.unresolved,
            marks: self.marks || right.marks,
            notes: self.notes || right.notes,
            lead_open: self.lead_open,
            tail_close: right.tail_close,
            abut: self.abut || right.abut || (self.tail_close && right.lead_open),
        }
    }
}

/// Associative container-prefix continuation drop monoid for `O(log B)` `container_run_end`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HeldDrop {
    pub container_balance: Balance,
    pub drop: u32,
}

impl HeldDrop {
    #[must_use]
    #[inline]
    pub const fn combine(self, right: Self) -> Self {
        let right_below =
            self.container_balance.closes + right.drop.saturating_sub(self.container_balance.opens);
        let drop = if self.drop >= right_below {
            self.drop
        } else {
            right_below
        };
        Self {
            container_balance: self.container_balance.combine(right.container_balance),
            drop,
        }
    }
}

/// Shift-invariant bounded lookahead overhang summary (`O(log B)` lookahead invalidation).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReachSpan {
    pub bytes: usize,
    pub max_block_over: usize,
    pub max_over: usize,
}

impl ReachSpan {
    #[must_use]
    #[inline]
    pub const fn combine(self, right: Self) -> Self {
        let carried_block = self.max_block_over.saturating_sub(right.bytes);
        let max_block_over = if right.max_block_over >= carried_block {
            right.max_block_over
        } else {
            carried_block
        };
        let carried = self.max_over.saturating_sub(right.bytes);
        let max_over = if right.max_over >= carried {
            right.max_over
        } else {
            carried
        };
        Self {
            bytes: self.bytes + right.bytes,
            max_block_over,
            max_over,
        }
    }
}

/// Combined single-piece and subtree summary stored in `TileTree` (`Flow = ()`).
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TileStats {
    pub live: bool,
    pub all_mid_chain: bool,
    pub has_line_end: bool,
    pub has_aux_states: bool,
    pub has_host_sidecar: bool,
    pub all_space_tape: bool,
    pub all_soft_raw_blank: bool,
    pub all_plain_prose: bool,
    pub has_veiled_tag: bool,
    pub all_veiled_tag: bool,
    pub all_veiled_mid: bool,
    pub all_veil_foldable: bool,
    pub has_named_defs: bool,
    pub has_cross_bra_opens: bool,
    pub has_cross_inline_frame: bool,
    pub has_live_cell: bool,
    pub has_pruned_cell: bool,
    pub seam: SeamStats,
    pub tiles: TileSpanStats,
    pub inline_frames: Balance,
    pub non_delim_frames: Balance,
    pub balance: Balance,
    pub held: HeldDrop,
    pub last_tail_quotes: Option<u16>,
    pub first_anchor_end: Option<usize>,
    pub scope: ScopeStats,
    pub seal: Seal,
    pub text_seal: Seal,
    pub tokens: TokenRun,
    pub row: RowCells,
    pub bares: Bares,
    pub reach: ReachSpan,
    pub eof_closers: CloserMask,
    pub last_order: Option<OrderKey>,
}

impl TileStats {
    /// Projects an untagged foldable summary `self` under lazy [`VeilSpec`] (`O(1)` monoid homomorphism).
    #[must_use]
    pub fn as_veiled(&self, spec: VeilSpec) -> Self {
        if !self.live {
            return self.clone();
        }
        let mut seam = self.seam.clone();
        seam.has_exhausted_inline = false;
        seam.has_veiled_lead = true;
        seam.has_veiled_tail = false;
        seam.bra = VEILED_MID_BRA;
        seam.delim = VEILED_MID_DELIM;

        let (can_fuse, norm_rule) = token_leaf_fusion(spec.tag, spec.flag, spec.rule_or_depth);
        let side = token_side_of(spec.tag, norm_rule);
        let tokens = if self.seam.bytes == 0 {
            TokenRun::default()
        } else if can_fuse && side.is_some() {
            TokenRun::of(1, side, side)
        } else {
            TokenRun::of(self.seam.pieces, None, None)
        };

        Self {
            live: true,
            all_mid_chain: true,
            has_line_end: false,
            has_aux_states: false,
            has_host_sidecar: false,
            all_space_tape: false,
            all_soft_raw_blank: self.all_soft_raw_blank,
            all_plain_prose: false,
            has_veiled_tag: true,
            all_veiled_tag: true,
            all_veiled_mid: true,
            all_veil_foldable: self.all_veil_foldable,
            has_named_defs: false,
            has_cross_bra_opens: false,
            has_cross_inline_frame: true,
            has_live_cell: self.has_live_cell,
            has_pruned_cell: self.has_pruned_cell,
            seam,
            tiles: self.tiles,
            inline_frames: Balance::default(),
            non_delim_frames: Balance::default(),
            balance: self.balance,
            held: self.held,
            last_tail_quotes: self.last_tail_quotes,
            first_anchor_end: self.first_anchor_end,
            scope: self.scope,
            seal: Seal::veiled(self.text_seal, spec.tag, spec.flag, spec.rule_or_depth),
            text_seal: self.text_seal,
            tokens,
            row: self.row,
            bares: Bares {
                live: self.seam.bytes > 0,
                ..Bares::default()
            },
            reach: ReachSpan {
                bytes: self.reach.bytes,
                max_block_over: self.reach.max_block_over,
                max_over: 0,
            },
            eof_closers: self.eof_closers,
            last_order: self.last_order,
        }
    }
}

impl HasSeamStats for TileStats {
    #[inline]
    fn seam_stats(&self) -> &SeamStats {
        &self.seam
    }
}

impl TreeStats for TileStats {
    type Flow = ();

    fn combine(&self, right: &Self) -> Self {
        if !self.live {
            return right.clone();
        }
        if !right.live {
            return self.clone();
        }
        let peers = Peers::of(self, ()).then(&Peers::of(right, ()));
        Self {
            live: true,
            all_mid_chain: self.all_mid_chain && right.all_mid_chain,
            has_line_end: self.has_line_end || right.has_line_end,
            has_aux_states: self.has_aux_states || right.has_aux_states,
            has_host_sidecar: self.has_host_sidecar || right.has_host_sidecar,
            all_space_tape: self.all_space_tape && right.all_space_tape,
            all_soft_raw_blank: self.all_soft_raw_blank && right.all_soft_raw_blank,
            all_plain_prose: self.all_plain_prose && right.all_plain_prose,
            has_veiled_tag: self.has_veiled_tag || right.has_veiled_tag,
            all_veiled_tag: self.all_veiled_tag && right.all_veiled_tag,
            all_veiled_mid: self.all_veiled_mid && right.all_veiled_mid,
            all_veil_foldable: self.all_veil_foldable && right.all_veil_foldable,
            has_named_defs: self.has_named_defs || right.has_named_defs,
            has_cross_bra_opens: self.has_cross_bra_opens || right.has_cross_bra_opens,
            has_cross_inline_frame: self.has_cross_inline_frame || right.has_cross_inline_frame,
            has_live_cell: self.has_live_cell || right.has_live_cell,
            has_pruned_cell: self.has_pruned_cell || right.has_pruned_cell,
            seam: self.seam.combine(&right.seam),
            tiles: self.tiles.combine(right.tiles),
            inline_frames: self.inline_frames.combine(right.inline_frames),
            non_delim_frames: self.non_delim_frames.combine(right.non_delim_frames),
            balance: peers.balance,
            held: self.held.combine(right.held),
            last_tail_quotes: peers.last_tail_quotes,
            first_anchor_end: peers.first_anchor_end,
            scope: peers.scope,
            seal: self.seal.combine(right.seal),
            text_seal: self.text_seal.combine(right.text_seal),
            tokens: self.tokens.combine(right.tokens),
            row: self.row.then(&right.row),
            bares: self.bares.combine(right.bares),
            reach: self.reach.combine(right.reach),
            eof_closers: self.eof_closers.union(right.eof_closers),
            last_order: right.last_order.or(self.last_order),
        }
    }

    fn flow(&self, (): ()) {}
}

/// Byte-width view over [`TileStats`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Bytes(pub usize);

impl View<TileStats> for Bytes {
    fn of(stats: &TileStats, (): ()) -> Self {
        Self(stats.seam.bytes)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0 + right.0)
    }
}

/// Tile-border count view over [`TileStats`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Tiles(pub TileSpanStats);

impl Tiles {
    #[must_use]
    #[inline]
    pub const fn count(self) -> usize {
        self.0.tiles()
    }
}

impl View<TileStats> for Tiles {
    fn of(stats: &TileStats, (): ()) -> Self {
        Self(stats.tiles)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0.combine(right.0))
    }
}

/// Cross-piece inline frame balance view over [`TileStats`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InlineFrames(pub Balance);

impl View<TileStats> for InlineFrames {
    fn of(stats: &TileStats, (): ()) -> Self {
        Self(stats.inline_frames)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0.combine(right.0))
    }
}

/// Non-delimiter cross-piece inline frame balance view over [`TileStats`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NonDelimFrames(pub Balance);

impl View<TileStats> for NonDelimFrames {
    fn of(stats: &TileStats, (): ()) -> Self {
        Self(stats.non_delim_frames)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0.combine(right.0))
    }
}

/// Frame balance view over [`TileStats`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Depths(pub Balance);

impl View<TileStats> for Depths {
    fn of(stats: &TileStats, (): ()) -> Self {
        Self(stats.balance)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0.combine(right.0))
    }
}

/// Fused token count view over [`TileStats`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Tokens(pub TokenRun);

impl View<TileStats> for Tokens {
    fn of(stats: &TileStats, (): ()) -> Self {
        Self(stats.tokens)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0.combine(right.0))
    }
}

/// Rolling piece seal view over [`TileStats`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Seals(pub Seal);

impl View<TileStats> for Seals {
    fn of(stats: &TileStats, (): ()) -> Self {
        Self(stats.seal)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0.combine(right.0))
    }
}

/// Rolling piece text-only seal view over [`TileStats`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TextSeals(pub Seal);

impl View<TileStats> for TextSeals {
    fn of(stats: &TileStats, (): ()) -> Self {
        Self(stats.text_seal)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0.combine(right.0))
    }
}

impl View<TileStats> for RowCells {
    fn of(stats: &TileStats, (): ()) -> Self {
        stats.row
    }

    fn then(&self, right: &Self) -> Self {
        Self::then(self, right)
    }
}

impl View<TileStats> for Bares {
    fn of(stats: &TileStats, (): ()) -> Self {
        stats.bares
    }

    fn then(&self, right: &Self) -> Self {
        self.combine(*right)
    }
}

impl View<TileStats> for HeldDrop {
    fn of(stats: &TileStats, (): ()) -> Self {
        stats.held
    }

    fn then(&self, right: &Self) -> Self {
        self.combine(*right)
    }
}

impl View<TileStats> for ReachSpan {
    fn of(stats: &TileStats, (): ()) -> Self {
        stats.reach
    }

    fn then(&self, right: &Self) -> Self {
        self.combine(*right)
    }
}

/// Document-order key view over [`TileStats`] for `O(log B)` `OrderKey` lookup.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Orders(pub Option<OrderKey>);

impl View<TileStats> for Orders {
    fn of(stats: &TileStats, (): ()) -> Self {
        Self(stats.last_order)
    }

    fn then(&self, right: &Self) -> Self {
        Self(right.0.or(self.0))
    }
}

/// Top-level / scope block-count view over [`TileStats`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Blocks {
    pub live: bool,
    pub has_pieces: bool,
    pub balance: Balance,
    pub last_tail_quotes: Option<u16>,
    pub nodes: usize,
    pub first: LeftBorder,
    pub last: RightBorder,
}

impl View<TileStats> for Blocks {
    fn of(stats: &TileStats, (): ()) -> Self {
        Self {
            live: stats.live,
            has_pieces: stats.seam.pieces > 0,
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
            core::cmp::Ordering::Greater => (self.nodes, self.first, self.last),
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
    #[must_use]
    pub fn has_peers(&self) -> bool {
        self.first != LeftBorder::Vacant
    }

    #[must_use]
    pub fn count_in(
        (live, blocks): (bool, usize),
        low: Option<usize>,
        depth: usize,
    ) -> Option<usize> {
        if !live {
            return Some(0);
        }
        match low?.cmp(&depth) {
            core::cmp::Ordering::Greater => Some(0),
            core::cmp::Ordering::Equal => Some(blocks),
            core::cmp::Ordering::Less => None,
        }
    }

    #[must_use]
    pub fn blocks_from(&self, entry: usize, depth: usize) -> Option<usize> {
        Self::count_in((self.live, self.nodes), self.balance.low_from(entry), depth)
    }

    #[must_use]
    pub fn blocks_to(&self, exit: usize, depth: usize) -> Option<usize> {
        Self::count_in((self.live, self.nodes), self.balance.low_to(exit), depth)
    }
}

/// Scope-peer fusion view over [`TileStats`] for `O(log B)` container bounds, list `tight`,
/// definition body ordinals, fence closure, and `#id#` anchor resolution.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Peers {
    pub live: bool,
    pub has_pieces: bool,
    pub bytes: usize,
    pub balance: Balance,
    pub last_tail_quotes: Option<u16>,
    pub first_anchor_end: Option<usize>,
    pub scope: ScopeStats,
}

impl View<TileStats> for Peers {
    fn of(stats: &TileStats, (): ()) -> Self {
        Self {
            live: stats.live,
            has_pieces: stats.seam.pieces > 0,
            bytes: stats.seam.bytes,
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
        let (scope, first_anchor_end) = self.scope_with(right);
        Self {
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
        }
    }
}

impl Peers {
    #[must_use]
    pub fn scope_from(&self, entry: usize, depth: usize) -> Option<&ScopeStats> {
        self.scope_in(self.balance.low_from(entry), depth)
    }

    #[must_use]
    pub fn scope_in(&self, low: Option<usize>, depth: usize) -> Option<&ScopeStats> {
        (self.live && low == Some(depth)).then_some(&self.scope)
    }

    #[must_use]
    pub fn blocks_in(&self, low: Option<usize>, depth: usize) -> Option<usize> {
        Blocks::count_in((self.live, self.scope.blocks), low, depth)
    }

    #[must_use]
    pub fn blocks_from(&self, entry: usize, depth: usize) -> Option<usize> {
        self.blocks_in(self.balance.low_from(entry), depth)
    }

    #[must_use]
    pub fn blocks_to(&self, exit: usize, depth: usize) -> Option<usize> {
        self.blocks_in(self.balance.low_to(exit), depth)
    }

    fn scope_with(&self, right: &Self) -> (ScopeStats, Option<usize>) {
        let shift = self.bytes;
        let (left, mut next) = (self.scope, right.scope.shifted(shift));
        next.first = next.first.after(self.has_pieces, self.last_tail_quotes);
        let (opens, closes) = (self.balance.opens, right.balance.closes);
        if opens > closes {
            let mut scope = left;
            let inner_end = next.end.max(next.blank_no_eol);
            if inner_end.is_some() {
                scope.end = scope.end.max(inner_end);
                scope.content_end = scope.content_end.max(inner_end);
                if left.blocks <= 1 {
                    scope.first_end = scope.first_end.max(inner_end);
                }
                scope.open_least_end = scope.open_least_end.max(inner_end);
            }
            scope.tail_blank = next.tail_blank;
            scope.blank_no_eol = next.blank_no_eol;
            scope.all_blank = false;
            if opens == closes + 1 {
                let seam_next_outer = if left.tail_blank && opens > 1 && next.clear_to_least {
                    BodyRun::blank().then(next.outer_body)
                } else {
                    next.outer_body
                };
                scope.tail_body = left.tail_body.then(seam_next_outer);
                scope.loose |= scope.tail_body.is_loose();
            }
            return (scope, self.first_anchor_end);
        }
        if opens < closes {
            let left_inner_end = left.end.max(left.blank_no_eol);
            next.lead_close_end = next.lead_close_end.max(left_inner_end);
            if next.end_leads {
                next.end = next.end.max(left_inner_end);
                next.content_end = next.end;
                next.first_end = next.end;
            }
            if closes == opens + 1 {
                let seam_lead = if left.tail_blank && opens > 0 && next.clear_to_inner {
                    BodyRun::blank().then(next.lead_body)
                } else {
                    next.lead_body
                };
                next.lead_body = left.outer_body.then(seam_lead);
                next.loose |= next.lead_body.is_loose();
            } else if left.tail_blank && next.clear_to_inner {
                next.lead_body = BodyRun::blank().then(next.lead_body);
                next.loose |= next.lead_body.is_loose();
            }
            if left.tail_blank && next.clear_to_least {
                next.lead_blank = true;
                next.outer_body = BodyRun::blank().then(next.outer_body);
            }
            next.clear_to_inner = if closes == opens + 1 {
                left.clear_to_least
            } else {
                left.all_blank && next.clear_to_inner
            };
            next.clear_to_least = left.all_blank && next.clear_to_least;
            next.all_blank = left.all_blank && next.all_blank;
            return (next, right.first_anchor_end.map(|e| e + shift));
        }
        let across = opens > 0;
        let fused = left.has_peers() && next.has_peers() && peer_fuses(left.last, next.first);
        let anchors = fused && matches!(next.first, LeftBorder::Anchor { .. });
        let left_sole_end = if across {
            next.lead_close_end
                .max(left.open_least_end)
                .or(left.first_end)
        } else {
            left.first_end
        };
        let next_first_end = if anchors {
            right.first_anchor_end.map(|e| e + shift).or(next.first_end)
        } else {
            next.first_end
        };
        let first_end = if left.blocks == 0 {
            if across && next.blocks == 0 {
                left_sole_end
            } else {
                next_first_end.or(left_sole_end)
            }
        } else if left.blocks == 1 {
            if fused {
                next_first_end.max(left_sole_end)
            } else {
                left_sole_end
            }
        } else {
            left.first_end
        };
        let blank_at_seam = (left.tail_blank && next.clear_to_least) || next.lead_blank;
        let seam_next_outer = if across && left.tail_blank && next.clear_to_least {
            BodyRun::blank().then(next.outer_body)
        } else {
            next.outer_body
        };
        let outer_body = left.outer_body.then(seam_next_outer);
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
            first_end,
            lead_close_end: left.lead_close_end,
            end: left.end,
            content_end: left.content_end,
            end_leads: left.end_leads,
            open_least_end: if right.balance.opens > 0 {
                next.open_least_end
            } else {
                None
            },
            blank_no_eol: next.blank_no_eol,
            anchored: left.anchored || next.anchored || anchors,
            loose: left.loose || next.loose,
            tail_blank: next.tail_blank,
            lead_blank: if left.has_peers() {
                left.lead_blank
            } else {
                left.lead_blank || blank_at_seam
            },
            clear_to_least: left.clear_to_least,
            clear_to_inner: left.clear_to_inner,
            all_blank: left.all_blank && next.all_blank,
            lead_body: left.lead_body,
            tail_body: next.tail_body,
            outer_body,
            sealed: left.sealed || next.sealed,
            defs: left.defs.combine(next.defs),
        };
        let first_anchor_end = if left.has_peers() {
            self.first_anchor_end
        } else {
            right.first_anchor_end.map(|e| e + shift)
        };
        let next_end = if anchors && next.blocks == 1 {
            right.first_anchor_end.map(|e| e + shift)
        } else {
            next.end
        };
        let next_content_end = if anchors && next.blocks == 1 {
            right.first_anchor_end.map(|e| e + shift)
        } else {
            next.content_end
        };
        if across {
            if next.end_leads {
                scope.end = next_end.max(left.open_least_end).or(left.end);
                scope.content_end = next_content_end
                    .max(left.open_least_end)
                    .or(left.content_end);
            } else {
                if next_end.is_some() {
                    scope.end = next_end;
                }
                if next_content_end.is_some() {
                    scope.content_end = next_content_end;
                } else if !fused && next.has_peers() {
                    scope.content_end = next_end;
                }
            }
            scope.end_leads = false;
            let seam_lead = if opens > 1 && left.tail_blank && next.clear_to_inner {
                BodyRun::blank().then(next.lead_body)
            } else {
                next.lead_body
            };
            scope.loose |= left.tail_body.then(seam_lead).is_loose();
        } else {
            if next_end.is_some() {
                scope.end = if fused {
                    next_end.max(left.end)
                } else {
                    next_end
                };
                scope.end_leads = false;
            }
            if next_content_end.is_some() {
                scope.content_end = if fused {
                    next_content_end.max(left.content_end)
                } else {
                    next_content_end
                };
            } else if !fused && next.has_peers() {
                scope.content_end = next_end;
            }
        }
        scope.loose |= fused && blank_at_seam && matches!(next.first, LeftBorder::List { .. });
        (scope, first_anchor_end)
    }
}
