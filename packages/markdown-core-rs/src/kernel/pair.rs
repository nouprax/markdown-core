//! Coordinate-free `SumTree<BraEntry>` and `SumTree<DelimEntry>` monoids and
//! `O(log K)` online bracket / attention pairing primitives (`L2`).

use super::probe::{BraEntry, BraSpan, DelimEntry, OwnerId, PairToken, StackBra, StackDelim};
use crate::sum::{SumTree, TreeItem, TreeStats, View, Visit, Walk};
use std::sync::Arc;

pub const GROUP_ASTERISK: u8 = 0;
pub const GROUP_UNDERSCORE: u8 = 1;
pub const GROUP_STRIKETHROUGH: u8 = 2;
pub const GROUP_INSERTION: u8 = 3;
pub const GROUP_MARK: u8 = 4;
pub const GROUP_SUBSCRIPT: u8 = 5;
pub const GROUP_SUPERSCRIPT: u8 = 6;

pub const BRA_GROUP_LINK: u8 = 0;
pub const BRA_GROUP_IMAGE: u8 = 1;
pub const BRA_GROUP_FOOTNOTE: u8 = 2;
pub const BRA_GROUP_NOTE: u8 = 3;

pub const DELIM_RULE_OF_THREE: u16 = 1 << 0;
pub const DELIM_WORD_INNER: u16 = 1 << 1;
pub const DELIM_MIN_TWO: u16 = 1 << 2;
pub const DELIM_MAX_TWO: u16 = 1 << 3;
/// Flag bit on [`PairToken::flag`] indicating that an open bracket walls off
/// `in_label` context (e.g. inline note `^[...]` vs link/image label `[...]`).
pub const PAIR_WALLS_LABEL: u16 = 1 << 4;
/// Flag bit on [`PairToken::flag`] indicating a `DelimRun` starting at `rel.start == 0`
/// that continues a contiguous delimiter run from the preceding piece.
pub const DELIM_CONT_RUN: u16 = 1 << 5;
/// Flag bit on [`PairToken::flag`] indicating a `DelimRun` ending at `rel.end == piece_len`
/// that continues onto the following piece.
pub const DELIM_SPLIT_TAIL: u16 = 1 << 6;
/// Flag bit on [`PairToken::flag`] indicating a bracket opener immediately preceded
/// (across optional inline spaces/tabs and at most one line break) by a `fuses_prior_atom` atom.
pub const PAIR_AFTER_FUSABLE_ATOM: u16 = 1 << 7;
/// Flag bit on [`PairToken::flag`] indicating a 1-marker trailing `DELIM_SPLIT_TAIL` slice
/// held across a CDC piece seam so a `max_take == 2` closer can pair across the seam.
pub const DELIM_SEAM_CLOSER: u16 = 1 << 8;

/// Associative summary for [`BraEntry`] in `SumTree<BraEntry>`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BraStats {
    pub is_non_vacant: bool,
    pub bra_count: u32,
    /// Whether the topmost [`BraEntry::Bra`] in this subtree is a label
    /// (`(bra.token.flag & PAIR_WALLS_LABEL) == 0`).
    pub top_is_label: bool,
    pub has_link_barrier: bool,
    pub span: BraSpan,
    pub first_span: Option<BraSpan>,
    pub last_span: Option<BraSpan>,
}

impl TreeStats for BraStats {
    type Flow = ();

    fn combine(&self, right: &Self) -> Self {
        if !self.is_non_vacant {
            return *right;
        }
        if !right.is_non_vacant {
            return *self;
        }
        let span = self.span.combine(right.span);
        Self {
            is_non_vacant: true,
            bra_count: self.bra_count + right.bra_count,
            top_is_label: if right.bra_count > 0 {
                right.top_is_label
            } else {
                self.top_is_label
            },
            has_link_barrier: span.has_link_barrier,
            span,
            first_span: self.first_span,
            last_span: right.last_span,
        }
    }

    fn flow(&self, (): ()) {}
}

impl TreeItem for BraEntry {
    type Stats = BraStats;
    type Tag = ();

    fn stats(&self) -> BraStats {
        match self {
            Self::Bra(bra) => {
                let is_label = (bra.token.flag & PAIR_WALLS_LABEL) == 0;
                BraStats {
                    is_non_vacant: true,
                    bra_count: 1,
                    top_is_label: is_label,
                    has_link_barrier: false,
                    span: BraSpan::VACANT,
                    first_span: None,
                    last_span: None,
                }
            }
            Self::Span(span) => BraStats {
                is_non_vacant: true,
                bra_count: 0,
                top_is_label: false,
                has_link_barrier: span.has_link_barrier,
                span: *span,
                first_span: Some(*span),
                last_span: Some(*span),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct BraCountView(u32);

impl View<BraStats> for BraCountView {
    fn of(stats: &BraStats, (): ()) -> Self {
        Self(stats.bra_count)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0 + right.0)
    }
}

#[inline]
pub fn bra_stats(tree: &SumTree<BraEntry>) -> BraStats {
    tree.stats().copied().unwrap_or_default()
}

/// 2-bit external bracket context: bit 0 = `has_any_bra`, bit 1 = `in_label`.
#[inline]
pub fn bra_ctx_bits(tree: &SumTree<BraEntry>) -> u8 {
    let stats = bra_stats(tree);
    u8::from(stats.bra_count > 0) | (u8::from(stats.top_is_label) << 1)
}

#[inline]
pub fn has_any_bra(tree: &SumTree<BraEntry>) -> bool {
    bra_stats(tree).bra_count > 0
}

#[inline]
pub fn in_label(tree: &SumTree<BraEntry>) -> bool {
    bra_stats(tree).top_is_label
}

/// Returns whether the `(depth_from_top + 1)`-th [`BraEntry::Bra`] from the top
/// of `tree` exists and is a label (`(token.flag & PAIR_WALLS_LABEL) == 0`) in `O(log K)`.
pub fn bra_label_at_top_depth(tree: &SumTree<BraEntry>, depth_from_top: u32) -> bool {
    let total = bra_stats(tree).bra_count;
    if depth_from_top >= total {
        return false;
    }
    let aim_nth = total - depth_from_top;
    let Some(place) = tree.seek::<BraCountView>(|v| v.0 >= aim_nth) else {
        return false;
    };
    matches!(
        tree.item(place.index).map(Arc::as_ref),
        Some(BraEntry::Bra(bra)) if (bra.token.flag & PAIR_WALLS_LABEL) == 0
    )
}

pub fn push_bra(tree: &SumTree<BraEntry>, bra: StackBra) -> SumTree<BraEntry> {
    let one = SumTree::from_items(&[Arc::new(BraEntry::Bra(bra))]);
    tree.concat(&one)
}

/// Appends [`BraEntry::Span`] while coalescing adjacent [`BraEntry::Span`] items
/// so at most one [`BraEntry::Span`] ever sits between consecutive open brackets.
pub fn push_bra_span(tree: &SumTree<BraEntry>, span: BraSpan) -> SumTree<BraEntry> {
    if span.is_vacant() {
        return tree.clone();
    }
    if let Some(prev) = bra_stats(tree).last_span {
        let merged = prev.combine(span);
        if merged == prev {
            return tree.clone();
        }
        let one = SumTree::from_items(&[Arc::new(BraEntry::Span(merged))]);
        return tree.prefix(tree.count() - 1).concat(&one);
    }
    let one = SumTree::from_items(&[Arc::new(BraEntry::Span(span))]);
    tree.concat(&one)
}

/// Appends a link-barrier [`BraEntry::Span`] obeying idempotent `LinkBarrier * LinkBarrier = LinkBarrier`.
pub fn push_idempotent_link_barrier(tree: &SumTree<BraEntry>) -> SumTree<BraEntry> {
    push_bra_span(tree, BraSpan::LINK_BARRIER)
}

/// Concatenates two bracket stacks while coalescing adjacent [`BraEntry::Span`] items
/// across the seam so consecutive tokens never accumulate multiple span entries.
pub fn concat_bra(left: &SumTree<BraEntry>, right: &SumTree<BraEntry>) -> SumTree<BraEntry> {
    if let (Some(l_tail), Some(r_head)) = (bra_stats(left).last_span, bra_stats(right).first_span) {
        let combined = l_tail.combine(r_head);
        if combined == l_tail {
            return if right.count() == 1 {
                left.clone()
            } else {
                left.concat(&right.suffix(1))
            };
        }
        if combined == r_head {
            return if left.count() == 1 {
                right.clone()
            } else {
                left.prefix(left.count() - 1).concat(right)
            };
        }
        let mid = SumTree::from_items(&[Arc::new(BraEntry::Span(combined))]);
        left.prefix(left.count() - 1)
            .concat(&mid)
            .concat(&right.suffix(1))
    } else {
        left.concat(right)
    }
}

/// Drops any depth-0 leading [`BraEntry::Span`] sitting below all open brackets.
pub fn trim_lead_bra_span(tree: &SumTree<BraEntry>) -> SumTree<BraEntry> {
    if bra_stats(tree).first_span.is_some() {
        tree.suffix(1)
    } else {
        tree.clone()
    }
}

/// Visits every [`BraEntry::Bra`] in `tree` from rightmost to leftmost with zero allocations,
/// stopping early when `f(open)` returns `false`.
pub fn for_each_bra_rev(tree: &SumTree<BraEntry>, mut f: impl FnMut(StackBra) -> bool) {
    if bra_stats(tree).bra_count == 0 {
        return;
    }
    tree.walk_back(tree.count(), &mut |visit| match visit {
        Visit::Tree { stats, .. } => {
            if stats.bra_count == 0 {
                Walk::Pass
            } else {
                Walk::Open
            }
        }
        Visit::Item { item, .. } => match **item {
            BraEntry::Bra(open) => {
                if f(open) {
                    Walk::Pass
                } else {
                    Walk::Stop
                }
            }
            BraEntry::Span(_) => Walk::Pass,
        },
    });
}

/// Returns the `piece_owner` of the leftmost (oldest) [`BraEntry::Bra`] in `tree` in `O(log K)`.
pub fn first_bra_owner(tree: &SumTree<BraEntry>) -> Option<OwnerId> {
    if bra_stats(tree).bra_count == 0 {
        return None;
    }
    let mut found = None;
    tree.walk(0, &mut |visit| match visit {
        Visit::Tree { stats, .. } => {
            if stats.bra_count == 0 {
                Walk::Pass
            } else {
                Walk::Open
            }
        }
        Visit::Item { item, .. } => match **item {
            BraEntry::Bra(open) => {
                found = Some(open.piece_owner);
                Walk::Stop
            }
            BraEntry::Span(_) => Walk::Pass,
        },
    });
    found
}

/// Splits `tree` at the rightmost [`BraEntry::Bra`] in `O(log K)`, returning
/// `(before_bra, open_bra, after_bra)`.
#[cfg(test)]
pub fn split_last_bra(
    tree: &SumTree<BraEntry>,
) -> Option<(SumTree<BraEntry>, StackBra, SumTree<BraEntry>)> {
    if bra_stats(tree).bra_count == 0 {
        return None;
    }
    let mut found: Option<(usize, StackBra)> = None;
    tree.walk_back(tree.count(), &mut |visit| match visit {
        Visit::Tree { stats, .. } => {
            if stats.bra_count == 0 {
                Walk::Pass
            } else {
                Walk::Open
            }
        }
        Visit::Item { item, index, .. } => match **item {
            BraEntry::Bra(open) => {
                found = Some((index, open));
                Walk::Stop
            }
            BraEntry::Span(_) => Walk::Pass,
        },
    });
    let (idx, open) = found?;
    Some((tree.prefix(idx), open, tree.suffix(idx + 1)))
}

/// Composes `below` with `(popped_bras, pushed_bras)` in `O(log K)`.
pub fn compose_bra_transfer(
    below: &SumTree<BraEntry>,
    popped_bras: u32,
    pushed_bras: &SumTree<BraEntry>,
) -> Option<SumTree<BraEntry>> {
    let total = bra_stats(below).bra_count;
    if popped_bras > total {
        return None;
    }
    let kept = if popped_bras == 0 {
        below.clone()
    } else {
        let aim_nth = total - popped_bras + 1;
        let place = below.seek::<BraCountView>(|v| v.0 >= aim_nth)?;
        below.prefix(place.index)
    };
    Some(concat_bra(&kept, pushed_bras))
}

/// Computes `(open_mask_bit, word_open_mask_bit)` for an opening [`PairToken`].
#[inline]
pub const fn delim_open_masks(tok: PairToken) -> (u32, u32) {
    if !tok.can_open {
        return (0, 0);
    }
    if (tok.flag & DELIM_WORD_INNER) != 0 {
        let bit = if tok.group < 8 {
            1u32 << (20 + tok.group)
        } else {
            1u32 << 28
        };
        return (0, bit);
    }
    if (tok.flag & DELIM_RULE_OF_THREE) != 0 && tok.group < 2 {
        #[allow(clippy::cast_possible_truncation)]
        let mod3 = (tok.run_len % 3) as u32;
        let close_bit = if tok.can_close { 1u32 } else { 0u32 };
        let slot = (tok.group as u32) * 6 + close_bit * 3 + mod3;
        return (1u32 << slot, 0);
    }
    let slot = if tok.group < 8 {
        12 + (tok.group as u32)
    } else {
        29
    };
    (1u32 << slot, 0)
}

/// Computes `(compat_open_mask, compat_word_mask)` of openers compatible with closer `shut`.
#[inline]
pub const fn delim_close_compat_masks(shut: PairToken) -> (u32, u32) {
    if !shut.can_close {
        return (0, 0);
    }
    if (shut.flag & DELIM_WORD_INNER) != 0 {
        let bit = if shut.group < 8 {
            1u32 << (20 + shut.group)
        } else {
            1u32 << 28
        };
        return (0, bit);
    }
    if (shut.flag & DELIM_RULE_OF_THREE) != 0 && shut.group < 2 {
        #[allow(clippy::cast_possible_truncation)]
        let shut_mod3 = (shut.run_len % 3) as u32;
        let base = (shut.group as u32) * 6;
        let mut mask = 0u32;
        let mut open_close = 0u32;
        while open_close < 2 {
            let mut open_mod3 = 0u32;
            while open_mod3 < 3 {
                let both_side = (open_close != 0) || shut.can_open;
                let blocked =
                    both_side && shut_mod3 != 0 && (open_mod3 + shut_mod3).is_multiple_of(3);
                if !blocked {
                    mask |= 1u32 << (base + open_close * 3 + open_mod3);
                }
                open_mod3 += 1;
            }
            open_close += 1;
        }
        return (mask, 0);
    }
    let slot = if shut.group < 8 {
        12 + (shut.group as u32)
    } else {
        29
    };
    (1u32 << slot, 0)
}

/// Exact pairwise compatibility check between `open` and `shut` (assuming no intervening
/// `ScopeFloor`, and no intervening `WordBreak` for `DELIM_WORD_INNER`).
#[inline]
pub const fn can_pair_tokens(open: PairToken, shut: PairToken) -> bool {
    if !open.can_open || !shut.can_close || open.rule.0 != shut.rule.0 || open.group != shut.group {
        return false;
    }
    if (shut.flag & DELIM_RULE_OF_THREE) != 0
        && (open.can_close || shut.can_open)
        && !shut.run_len.is_multiple_of(3)
        && (open.run_len + shut.run_len).is_multiple_of(3)
    {
        return false;
    }
    true
}

/// Associative summary for [`DelimEntry`] in `SumTree<DelimEntry>`.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DelimStats {
    pub is_non_vacant: bool,
    pub has_floor: bool,
    pub floor_count: u32,
    pub has_word_barrier: bool,
    pub first_is_word_break: bool,
    pub last_is_word_break: bool,
    pub top_delim_count: u32,
    pub top_open_mask: u32,
    pub top_word_open_mask: u32,
}

impl TreeStats for DelimStats {
    type Flow = ();

    fn combine(&self, right: &Self) -> Self {
        if !self.is_non_vacant {
            return *right;
        }
        if !right.is_non_vacant {
            return *self;
        }
        let top_delim_count = if right.has_floor {
            right.top_delim_count
        } else {
            self.top_delim_count + right.top_delim_count
        };
        let top_open_mask = if right.has_floor {
            right.top_open_mask
        } else {
            self.top_open_mask | right.top_open_mask
        };
        let top_word_open_mask = if right.has_floor || right.has_word_barrier {
            right.top_word_open_mask
        } else {
            self.top_word_open_mask | right.top_word_open_mask
        };
        Self {
            is_non_vacant: true,
            has_floor: self.has_floor || right.has_floor,
            floor_count: self.floor_count + right.floor_count,
            has_word_barrier: self.has_word_barrier || right.has_word_barrier,
            first_is_word_break: self.first_is_word_break,
            last_is_word_break: right.last_is_word_break,
            top_delim_count,
            top_open_mask,
            top_word_open_mask,
        }
    }

    fn flow(&self, (): ()) {}
}

impl TreeItem for DelimEntry {
    type Stats = DelimStats;
    type Tag = ();

    fn stats(&self) -> DelimStats {
        match self {
            Self::Delim(delim) => {
                let min_take = if (delim.token.flag & DELIM_MIN_TWO) != 0 {
                    2
                } else {
                    1
                };
                let is_split = (delim.token.flag & (DELIM_CONT_RUN | DELIM_SPLIT_TAIL)) != 0;
                let active = delim.token.can_open
                    && (delim.rem_len >= min_take || (is_split && delim.rem_len > 0));
                let (open_mask, word_mask) = if active {
                    delim_open_masks(delim.token)
                } else {
                    (0, 0)
                };
                DelimStats {
                    is_non_vacant: true,
                    has_floor: false,
                    floor_count: 0,
                    has_word_barrier: false,
                    first_is_word_break: false,
                    last_is_word_break: false,
                    top_delim_count: 1,
                    top_open_mask: open_mask,
                    top_word_open_mask: word_mask,
                }
            }
            Self::ScopeFloor { .. } => DelimStats {
                is_non_vacant: true,
                has_floor: true,
                floor_count: 1,
                has_word_barrier: false,
                first_is_word_break: false,
                last_is_word_break: false,
                top_delim_count: 0,
                top_open_mask: 0,
                top_word_open_mask: 0,
            },
            Self::WordBreak => DelimStats {
                is_non_vacant: true,
                has_floor: false,
                floor_count: 0,
                has_word_barrier: true,
                first_is_word_break: true,
                last_is_word_break: true,
                top_delim_count: 0,
                top_open_mask: 0,
                top_word_open_mask: 0,
            },
        }
    }
}

#[inline]
pub fn delim_stats(tree: &SumTree<DelimEntry>) -> DelimStats {
    tree.stats().copied().unwrap_or_default()
}

#[derive(Clone, Copy, Default)]
struct FloorCountView(u32);

impl View<DelimStats> for FloorCountView {
    fn of(stats: &DelimStats, (): ()) -> Self {
        Self(stats.floor_count)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0 + right.0)
    }
}

/// Pops the rightmost `floors` [`DelimEntry::ScopeFloor`] entries (and everything above them)
/// in `O(log K)`, returning `(surviving_prefix, inner_had_word_break)`.
pub fn pop_scope_floors(
    tree: &SumTree<DelimEntry>,
    floors: u32,
) -> Option<(SumTree<DelimEntry>, bool)> {
    if floors == 0 {
        return Some((tree.clone(), false));
    }
    let total = delim_stats(tree).floor_count;
    if floors > total {
        return None;
    }
    let aim = total - floors + 1;
    let place = tree.seek::<FloorCountView>(|v| v.0 >= aim)?;
    let inner_wb = delim_stats(&tree.suffix(place.index + 1)).has_word_barrier;
    Some((tree.prefix(place.index), inner_wb))
}

pub fn push_delim(tree: &SumTree<DelimEntry>, delim: StackDelim) -> SumTree<DelimEntry> {
    let one = SumTree::from_items(&[Arc::new(DelimEntry::Delim(delim))]);
    tree.concat(&one)
}

pub fn push_scope_floor(
    tree: &SumTree<DelimEntry>,
    piece_owner: OwnerId,
    local_ord: u32,
) -> SumTree<DelimEntry> {
    push_scope_floor_meta(tree, piece_owner, local_ord, (false, false, 0))
}

pub fn push_scope_floor_meta(
    tree: &SumTree<DelimEntry>,
    piece_owner: OwnerId,
    local_ord: u32,
    (splits_on_semi, seen_sec_mark, unpaired_bra_depth): (bool, bool, u32),
) -> SumTree<DelimEntry> {
    let one = SumTree::from_items(&[Arc::new(DelimEntry::ScopeFloor {
        piece_owner,
        local_ord,
        splits_on_semi,
        seen_sec_mark,
        unpaired_bra_depth,
    })]);
    tree.concat(&one)
}

pub fn has_semi_scope_floor(tree: &SumTree<DelimEntry>) -> bool {
    if !delim_stats(tree).has_floor {
        return false;
    }
    let mut hit = false;
    tree.walk(0, &mut |visit| match visit {
        Visit::Tree { stats, .. } => {
            if stats.has_floor {
                Walk::Open
            } else {
                Walk::Pass
            }
        }
        Visit::Item { item, .. } => match **item {
            DelimEntry::ScopeFloor {
                splits_on_semi: true,
                ..
            } => {
                hit = true;
                Walk::Stop
            }
            _ => Walk::Pass,
        },
    });
    hit
}

pub fn peek_last_scope_floor_meta(tree: &SumTree<DelimEntry>) -> Option<(bool, bool, u32)> {
    if !delim_stats(tree).has_floor {
        return None;
    }
    let mut found = None;
    tree.walk_back(tree.count(), &mut |visit| match visit {
        Visit::Tree { stats, .. } => {
            if stats.has_floor {
                Walk::Open
            } else {
                Walk::Pass
            }
        }
        Visit::Item { item, .. } => match **item {
            DelimEntry::ScopeFloor {
                splits_on_semi,
                seen_sec_mark,
                unpaired_bra_depth,
                ..
            } => {
                found = Some((splits_on_semi, seen_sec_mark, unpaired_bra_depth));
                Walk::Stop
            }
            _ => Walk::Pass,
        },
    });
    found
}

pub fn set_last_scope_floor_meta(
    tree: &SumTree<DelimEntry>,
    reset_above: bool,
    new_meta: (bool, bool, u32),
) -> Option<SumTree<DelimEntry>> {
    if !delim_stats(tree).has_floor {
        return None;
    }
    let mut found: Option<(usize, OwnerId, u32)> = None;
    tree.walk_back(tree.count(), &mut |visit| match visit {
        Visit::Tree { stats, .. } => {
            if stats.has_floor {
                Walk::Open
            } else {
                Walk::Pass
            }
        }
        Visit::Item { item, index, .. } => match **item {
            DelimEntry::ScopeFloor {
                piece_owner,
                local_ord,
                ..
            } => {
                found = Some((index, piece_owner, local_ord));
                Walk::Stop
            }
            _ => Walk::Pass,
        },
    });
    let (idx, owner, ord) = found?;
    let above = tree.suffix(idx + 1);
    let mut next = push_scope_floor_meta(&tree.prefix(idx), owner, ord, new_meta);
    if reset_above {
        if delim_stats(&above).has_word_barrier {
            next = push_idempotent_word_break(&next);
        }
    } else {
        next = next.concat(&above);
    }
    Some(next)
}

/// Appends [`DelimEntry::WordBreak`] obeying idempotent `WordBreak * WordBreak = WordBreak`.
pub fn push_idempotent_word_break(tree: &SumTree<DelimEntry>) -> SumTree<DelimEntry> {
    if delim_stats(tree).last_is_word_break {
        return tree.clone();
    }
    let one = SumTree::from_items(&[Arc::new(DelimEntry::WordBreak)]);
    tree.concat(&one)
}

/// Concatenates two delimiter stacks while enforcing `WordBreak * WordBreak = WordBreak` across the seam.
pub fn concat_delim(
    left: &SumTree<DelimEntry>,
    right: &SumTree<DelimEntry>,
) -> SumTree<DelimEntry> {
    if delim_stats(left).last_is_word_break && delim_stats(right).first_is_word_break {
        if right.count() == 1 {
            left.clone()
        } else {
            left.concat(&right.suffix(1))
        }
    } else {
        left.concat(right)
    }
}

/// Pops everything above and including the rightmost [`DelimEntry::ScopeFloor`] in `O(log K)`,
/// discarding unclosed inner delimiters inside that closed bracket construct while reporting
/// whether an inner `WordBreak` occurred inside that scope.
pub fn split_last_scope_floor(
    tree: &SumTree<DelimEntry>,
) -> Option<(SumTree<DelimEntry>, OwnerId, u32, bool)> {
    if !delim_stats(tree).has_floor {
        return None;
    }
    let mut found: Option<(usize, OwnerId, u32)> = None;
    let mut inner_wb = false;
    tree.walk_back(tree.count(), &mut |visit| match visit {
        Visit::Tree { stats, .. } => {
            if stats.has_floor {
                Walk::Open
            } else {
                inner_wb |= stats.has_word_barrier;
                Walk::Pass
            }
        }
        Visit::Item { item, index, .. } => match **item {
            DelimEntry::ScopeFloor {
                piece_owner,
                local_ord,
                ..
            } => {
                found = Some((index, piece_owner, local_ord));
                Walk::Stop
            }
            DelimEntry::WordBreak => {
                inner_wb = true;
                Walk::Pass
            }
            DelimEntry::Delim(_) => Walk::Pass,
        },
    });
    let (idx, owner, ord) = found?;
    Some((tree.prefix(idx), owner, ord, inner_wb))
}

/// Returns `(prefix_before_top, top_delim)` iff the topmost non-vacant entry in `tree` is
/// [`DelimEntry::Delim`] with no intervening `ScopeFloor` or `WordBreak`.
pub fn peek_top_delim(tree: &SumTree<DelimEntry>) -> Option<(SumTree<DelimEntry>, StackDelim)> {
    if !delim_stats(tree).is_non_vacant {
        return None;
    }
    let mut top_found: Option<(usize, StackDelim)> = None;
    tree.walk_back(tree.count(), &mut |visit| match visit {
        Visit::Tree { stats, .. } => {
            if stats.is_non_vacant {
                Walk::Open
            } else {
                Walk::Pass
            }
        }
        Visit::Item { item, index, .. } => match **item {
            DelimEntry::Delim(open) => {
                top_found = Some((index, open));
                Walk::Stop
            }
            DelimEntry::ScopeFloor { .. } | DelimEntry::WordBreak => Walk::Stop,
        },
    });
    let (idx, open) = top_found?;
    Some((tree.prefix(idx), open))
}

/// Result of locating a matching opener on `SumTree<DelimEntry>` in `O(log K)`.
#[derive(Clone, Debug)]
pub struct MatchedDelim {
    pub before_open: SumTree<DelimEntry>,
    pub open: StackDelim,
    pub split_head: Option<StackDelim>,
    pub take: usize,
    pub inner_had_word_break: bool,
}

type DelimMatchHit = (usize, StackDelim, Option<(SumTree<DelimEntry>, StackDelim)>);

/// Searches `tree` backward above the rightmost `ScopeFloor` (and above `WordBreak` for
/// `DELIM_WORD_INNER`) in `O(log K)` for the nearest opener compatible with `shut` (`shut_rem` markers left).
pub fn match_delim_closer(
    tree: &SumTree<DelimEntry>,
    shut: PairToken,
    shut_rem: usize,
) -> Option<MatchedDelim> {
    let min_take = if (shut.flag & DELIM_MIN_TWO) != 0 {
        2
    } else {
        1
    };
    if !shut.can_close || shut_rem < min_take {
        return None;
    }
    let max_take = if (shut.flag & DELIM_MAX_TWO) != 0 {
        2
    } else {
        min_take
    };
    let want_two = max_take == 2 && shut_rem >= 2;
    let (want_open, want_word) = delim_close_compat_masks(shut);
    let root_stats = delim_stats(tree);
    let is_word = (shut.flag & DELIM_WORD_INNER) != 0;
    if is_word {
        if (root_stats.top_word_open_mask & want_word) == 0 {
            return None;
        }
    } else if (root_stats.top_open_mask & want_open) == 0 {
        return None;
    }

    let mut found: Option<DelimMatchHit> = None;
    let mut inner_wb = false;
    tree.walk_back(tree.count(), &mut |visit| match visit {
        Visit::Tree { stats, .. } => {
            if is_word {
                if (stats.top_word_open_mask & want_word) != 0 {
                    Walk::Open
                } else if stats.has_floor || stats.has_word_barrier {
                    Walk::Stop
                } else {
                    inner_wb |= stats.has_word_barrier;
                    Walk::Pass
                }
            } else if (stats.top_open_mask & want_open) != 0 {
                Walk::Open
            } else if stats.has_floor {
                Walk::Stop
            } else {
                inner_wb |= stats.has_word_barrier;
                Walk::Pass
            }
        }
        Visit::Item { item, index, .. } => match **item {
            DelimEntry::ScopeFloor { .. } => Walk::Stop,
            DelimEntry::WordBreak if is_word => Walk::Stop,
            DelimEntry::WordBreak => {
                inner_wb = true;
                Walk::Pass
            }
            DelimEntry::Delim(open) => {
                if open.rem_len == 1
                    && want_two
                    && (open.token.flag & DELIM_CONT_RUN) != 0
                    && can_pair_tokens(open.token, shut)
                {
                    if let Some((before_head, head)) = peek_top_delim(&tree.prefix(index)) {
                        if open.prev_owner == Some(head.piece_owner)
                            && (head.token.flag & DELIM_SPLIT_TAIL) != 0
                            && head.rem_len >= 1
                            && head.token.rule == open.token.rule
                            && head.token.group == open.token.group
                        {
                            found = Some((index, open, Some((before_head, head))));
                            return Walk::Stop;
                        }
                    }
                }
                if open.rem_len >= min_take && can_pair_tokens(open.token, shut) {
                    found = Some((index, open, None));
                    Walk::Stop
                } else {
                    Walk::Pass
                }
            }
        },
    });

    let (idx, open, split_opt) = found?;
    if let Some((before_head, head)) = split_opt {
        return Some(MatchedDelim {
            before_open: before_head,
            open,
            split_head: Some(head),
            take: 2,
            inner_had_word_break: inner_wb,
        });
    }
    let take = if open.rem_len >= max_take && shut_rem >= max_take {
        max_take
    } else {
        min_take
    };
    Some(MatchedDelim {
        before_open: tree.prefix(idx),
        open,
        split_head: None,
        take,
        inner_had_word_break: inner_wb,
    })
}
