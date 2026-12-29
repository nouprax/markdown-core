//! Unified two-stage `L2` inline lexical, bracket, attention, and post-text
//! engine (`Stage A BraStack -> Stage B DelimStack -> Stage C PostText`).
//!
//! Zero Markdown construct `RuleId`s or construct-specific branches live in this
//! scheduler: all dispatch, pairing, bracket settling, unpaired prefix fallback,
//! and post-text scanning flow through [`PhaseTable`] and [`super::probe::InlineHooks`].

use super::pair::{
    bra_ctx_bits, bra_stats, concat_delim, delim_close_compat_masks, delim_stats, for_each_bra_rev,
    has_any_bra, has_semi_scope_floor, in_label, match_delim_closer, peek_last_scope_floor_meta,
    peek_top_delim, pop_scope_floors, push_bra_span, push_delim, push_idempotent_word_break,
    set_last_scope_floor_meta, split_last_scope_floor, DELIM_CONT_RUN, DELIM_MIN_TWO,
    DELIM_SPLIT_TAIL, PAIR_AFTER_FUSABLE_ATOM, PAIR_WALLS_LABEL,
};
use super::probe::{
    BarrenCache, BraFlow, BraItemInfo, BraSpan, BraState, ByteMask, CiteScan, DefLookup,
    DelimEntry, DelimFlow, DelimState, DraftEvent, ElemState, EmailStats, InlineOutcome,
    InlineProbe, InlineSink, Miss, PairCheck, PairToken, PairVerdict, PostTextHit, PostTextMode,
    SettledBra, SpanAhead, SpanOps, StackBra, StackDelim, UrlExtent,
};
use super::seam::{delim_prefix_item_count, BraTransfer, DelimTransfer, SliceAhead};
pub use super::seam::{
    is_atext_byte, is_email_run_byte, scan_colon_email_in_store, scan_url_extent_in_store,
    StoreAhead, ESC_MODE_ATTR_BRACE, ESC_MODE_FORMULA_ONE, ESC_MODE_FORMULA_PAREN,
    ESC_MODE_FORMULA_SQUARE, ESC_MODE_FORMULA_TWO, ESC_MODE_PAREN_CLOSE, ESC_MODE_QUOTE_DOUBLE,
    ESC_MODE_QUOTE_ONE, RAW_CLOSE_HTML_CDATA, RAW_CLOSE_HTML_COMMENT, RAW_CLOSE_HTML_PI,
    RAW_CLOSE_PERCENT,
};
use super::table::PhaseTable;
use crate::ast::{Attributes, Bounds};
use crate::contract::{
    DefKey, MarkRole, MarkState, OwnerId, Phase, RecTag, RuleId, TapeAux, NONE_LINK,
};
use crate::sum::SumTree;
use crate::text::{HoleSlice, RopeCursor, TextStore};
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
enum LexItem {
    Atom {
        bounds: Bounds,
        state: ElemState,
        events: Vec<DraftEvent>,
        has_word_break: bool,
        splits_section_scope: bool,
    },
    PlainText {
        bounds: Bounds,
        has_word_space: bool,
    },
    MarkerLeaf {
        bounds: Bounds,
        tag: RecTag,
        rule_or_depth: u16,
        has_word_space: bool,
    },
    LineBreak {
        bounds: Bounds,
    },
    BracketOpen {
        ord: u32,
        bounds: Bounds,
        rule: RuleId,
        token_flag: u16,
    },
    BracketClose {
        ord: u32,
        bounds: Bounds,
        rule: RuleId,
    },
    DelimRun {
        ord: u32,
        bounds: Bounds,
        token: PairToken,
    },
}

#[derive(Clone, Debug)]
struct FormedBracket {
    open_ord: u32,
    close_ord: u32,
    open_bounds: Bounds,
    open_take: usize,
    close_bounds: Bounds,
    suffix_end: usize,
    state: ElemState,
    lone_close: bool,
    suffix_events: Vec<DraftEvent>,
}

#[derive(Clone, Copy, Debug)]
struct DelimUse {
    delim_ord: u32,
    take: usize,
    is_open: bool,
    pair_id: usize,
    rule: RuleId,
    state: ElemState,
}

/// Complete output of running [`run_inline_host`] on an inline host slice.
#[derive(Clone, Debug, Default)]
pub struct InlineHostOut {
    pub events: Vec<DraftEvent>,
    pub texts: Vec<Box<str>>,
    pub attrs: Vec<Attributes>,
    pub unresolved_defs: Vec<(DefKey, Bounds)>,
    pub probed_defs: Vec<DefKey>,
    pub named_defs: Vec<DefKey>,
    pub bra_flow: BraFlow,
    pub delim_flow: DelimFlow,
    pub email_stats: EmailStats,
    pub exit_bras: BraState,
    pub exit_delims: DelimState,
    pub max_read_to: usize,
}

struct InlineCtx<'a> {
    text: &'a TextStore,
    table: &'a PhaseTable,
    piece_owner: OwnerId,
    host: Bounds,
    host_delim: Option<u8>,
    holes: HoleSlice<'a>,
    defs: DefLookup<'a>,
    barren: &'a mut BarrenCache,
}

struct LexPass {
    out: InlineHostOut,
    items: Vec<LexItem>,
    formed: Vec<FormedBracket>,
    unresolved_bits: Vec<bool>,
    unclosed_inner_bits: Vec<bool>,
    next_ord: u32,
    host: Bounds,
    host_delim: Option<u8>,
    is_root: bool,
}

#[inline]
fn set_ord_bit(bits: &mut Vec<bool>, ord: u32) {
    let idx = ord as usize;
    if idx >= bits.len() {
        bits.resize(idx + 1, false);
    }
    bits[idx] = true;
}

#[inline]
fn has_ord_bit(bits: &[bool], ord: u32) -> bool {
    bits.get(ord as usize).copied().unwrap_or(false)
}

struct HostWorkFrame {
    pass: LexPass,
    await_slot: Option<(usize, usize)>,
    scan_item_from: usize,
}

fn find_next_nested_host(
    items: &[LexItem],
    from_item: usize,
) -> Option<(usize, usize, Bounds, Option<u8>)> {
    for (offset, item) in items[from_item..].iter().enumerate() {
        if let LexItem::Atom { events, .. } = item {
            for (ev_idx, ev) in events.iter().enumerate() {
                if let DraftEvent::Host(sub_host) = ev {
                    return Some((
                        from_item + offset,
                        ev_idx,
                        sub_host.bounds,
                        sub_host.host_delim,
                    ));
                }
            }
        }
    }
    None
}

/// Executes the unified `L2` two-stage inline engine + Stage-C decoded post-text pass
/// over `host`, skipping any continuation container prefix `holes` zero-copy.
pub fn run_inline_host(
    text: &TextStore,
    table: &PhaseTable,
    piece_owner: OwnerId,
    (host, host_delim, holes): (Bounds, Option<u8>, HoleSlice<'_>),
    defs: DefLookup<'_>,
    ahead_opt: Option<SpanAhead<'_>>,
    barren: &mut BarrenCache,
) -> InlineHostOut {
    run_inline_host_with_cuts(
        text,
        table,
        piece_owner,
        (host, host_delim, true, holes),
        defs,
        (ahead_opt, None),
        barren,
    )
}

fn clamp_cuts_to_host(cuts: &[usize], host: Bounds) -> Vec<usize> {
    let lo = cuts.partition_point(|&c| c <= host.start);
    let hi = lo + cuts[lo..].partition_point(|&c| c < host.end);
    let mut out = Vec::with_capacity(hi.saturating_sub(lo) + 2);
    out.push(host.start);
    for &c in &cuts[lo..hi] {
        if out.last() != Some(&c) {
            out.push(c);
        }
    }
    if out.last() != Some(&host.end) {
        out.push(host.end);
    }
    out
}

/// Executes [`run_inline_host`] while partitioning `host` (and any nested inline sub-hosts)
/// across forced UTF-8 boundaries `cuts_opt` via hole-skipping [`SliceAhead`] (`SumTree<SeamPiece>`).
#[allow(clippy::cast_possible_truncation)]
pub fn run_inline_host_with_cuts(
    text: &TextStore,
    table: &PhaseTable,
    piece_owner: OwnerId,
    (host, host_delim, trim_outer_ws, holes): (Bounds, Option<u8>, bool, HoleSlice<'_>),
    defs: DefLookup<'_>,
    (ahead_opt, cuts_opt): (Option<SpanAhead<'_>>, Option<&[usize]>),
    barren: &mut BarrenCache,
) -> InlineHostOut {
    run_inline_host_with_word_break(
        (text, table),
        piece_owner,
        (host, host_delim, holes),
        defs,
        (ahead_opt, cuts_opt),
        trim_outer_ws,
        barren,
    )
    .0
}

const ONE_SPEC_IDX: &[u16] = &[0];

#[allow(clippy::cast_possible_truncation)]
fn run_inline_host_with_word_break(
    (text, table): (&TextStore, &PhaseTable),
    piece_owner: OwnerId,
    (host, host_delim, holes): (Bounds, Option<u8>, HoleSlice<'_>),
    defs: DefLookup<'_>,
    (ahead_opt, cuts_opt): (Option<SpanAhead<'_>>, Option<&[usize]>),
    is_root: bool,
    barren: &mut BarrenCache,
) -> (InlineHostOut, bool) {
    barren.clear();
    if host.start >= host.end {
        return (
            InlineHostOut {
                max_read_to: host.end,
                ..InlineHostOut::default()
            },
            false,
        );
    }

    let first_non_hole = text.cursor_in_with_holes(host, holes).pos();
    if first_non_hole >= host.end {
        return (
            InlineHostOut {
                max_read_to: host.end,
                ..InlineHostOut::default()
            },
            false,
        );
    }

    let work_cuts = cuts_opt.map(|cuts| clamp_cuts_to_host(cuts, host));
    let mut root_slice_ahead = work_cuts
        .as_ref()
        .filter(|wc| wc.len() >= 3)
        .map(|wc| SliceAhead::from_cuts_with_holes(text, wc, holes));

    let root_pass = {
        let mut local_store_ahead = StoreAhead::with_holes(text, holes);
        let mut ctx = InlineCtx {
            text,
            table,
            piece_owner,
            host,
            host_delim,
            holes,
            defs,
            barren,
        };
        if let (Some(ref mut sa), Some(ref wc)) = (&mut root_slice_ahead, &work_cuts) {
            lex_inline_pass_sliced(&mut ctx, sa, wc, is_root)
        } else {
            lex_inline_pass(&mut ctx, ahead_opt, &mut local_store_ahead, is_root)
        }
    };

    let mut work_frames: Vec<HostWorkFrame> = vec![HostWorkFrame {
        pass: root_pass,
        await_slot: None,
        scan_item_from: 0,
    }];

    let mut root_out = InlineHostOut::default();
    let mut root_wb = false;

    // Iteratively lex & resolve nested inline `DraftEvent::Host` spans in post-order
    // with zero recursion in the call graph so inner word breaks propagate to outer Stage B.
    while let Some(top_idx) = work_frames.len().checked_sub(1) {
        let from_item = work_frames[top_idx].scan_item_from;
        if let Some((item_idx, ev_idx, sub_bounds, sub_host_delim)) =
            find_next_nested_host(&work_frames[top_idx].pass.items, from_item)
        {
            work_frames[top_idx].scan_item_from = item_idx;
            work_frames[top_idx].await_slot = Some((item_idx, ev_idx));
            let mut sub_barren = BarrenCache::default();
            let mut sub_ahead = StoreAhead::with_holes(text, holes);
            let mut sub_ctx = InlineCtx {
                text,
                table,
                piece_owner,
                host: sub_bounds,
                host_delim: sub_host_delim,
                holes,
                defs,
                barren: &mut sub_barren,
            };
            let sub_cuts = work_cuts
                .as_ref()
                .map(|wc| clamp_cuts_to_host(wc, sub_bounds));
            let sub_pass = if let Some(sc) = sub_cuts.as_ref().filter(|sc| sc.len() >= 3) {
                let mut sub_sa = SliceAhead::from_cuts_with_holes(text, sc, holes);
                lex_inline_pass_sliced(&mut sub_ctx, &mut sub_sa, sc, false)
            } else {
                lex_inline_pass(&mut sub_ctx, None, &mut sub_ahead, false)
            };
            work_frames.push(HostWorkFrame {
                pass: sub_pass,
                await_slot: None,
                scan_item_from: 0,
            });
            continue;
        }

        let done = work_frames.pop().expect("non-vacant work_frames");
        let done_ahead = StoreAhead::with_holes(text, holes);
        let mut done_barren = BarrenCache::default();
        let done_ctx = InlineCtx {
            text,
            table,
            piece_owner,
            host: done.pass.host,
            host_delim: done.pass.host_delim,
            holes,
            defs,
            barren: &mut done_barren,
        };
        let is_root = done.pass.is_root;
        let (sub_out, sub_word_break) = if is_root {
            if let (Some(ref mut sa), Some(ref wc)) = (&mut root_slice_ahead, &work_cuts) {
                finish_inline_pass_with_slice(
                    &done_ctx,
                    Some((sa, wc.as_slice())),
                    &done_ahead,
                    done.pass,
                )
            } else {
                finish_inline_pass(&done_ctx, ahead_opt, &done_ahead, done.pass)
            }
        } else {
            finish_inline_pass(&done_ctx, None, &done_ahead, done.pass)
        };

        if let Some(parent) = work_frames.last_mut() {
            let (item_idx, ev_idx) = parent.await_slot.take().expect("await_slot");
            let mut sub_sink = InlineSink {
                events: sub_out.events,
                texts: sub_out.texts,
                attrs: sub_out.attrs,
                unresolved_defs: Vec::new(),
                probed_defs: Vec::new(),
                post_marks: Vec::new(),
                open_read_to: 0,
            };
            let mut stub_state = ElemState {
                aux: NONE_LINK,
                ..ElemState::default()
            };
            let mapped_events = remap_sink_slots(
                &mut stub_state,
                &mut sub_sink,
                &mut parent.pass.out.texts,
                &mut parent.pass.out.attrs,
            );
            parent.pass.out.max_read_to = parent.pass.out.max_read_to.max(sub_out.max_read_to);
            parent
                .pass
                .out
                .unresolved_defs
                .extend(sub_out.unresolved_defs);
            for key in sub_out.probed_defs {
                if !parent.pass.out.probed_defs.contains(&key) {
                    parent.pass.out.probed_defs.push(key);
                }
            }
            for key in sub_out.named_defs {
                if !parent.pass.out.named_defs.contains(&key) {
                    parent.pass.out.named_defs.push(key);
                }
            }
            if let LexItem::Atom {
                events,
                has_word_break,
                ..
            } = &mut parent.pass.items[item_idx]
            {
                events.splice(ev_idx..=ev_idx, mapped_events);
                *has_word_break = *has_word_break || sub_word_break;
            }
        } else {
            root_out = sub_out;
            root_wb = sub_word_break;
            break;
        }
    }

    (root_out, root_wb)
}

/// Builds and populates a [`SliceAhead`] (`BraTransfer`, `DelimTransfer`, `EmailStats`)
/// across forced UTF-8 `cuts` on a single hole-free inline host `store` (`[0..store.len_bytes())`)
/// for Stage 3 subtree-skip tests (`step_kept_bra_subtree` & `step_kept_delim_subtree`).
pub fn build_host_slice_ahead<'a>(
    store: &'a TextStore,
    table: &PhaseTable,
    cuts: &[usize],
    defs: DefLookup<'_>,
) -> (SliceAhead<'a>, InlineHostOut) {
    let host = Bounds::new(0, store.len_bytes());
    let work_cuts = clamp_cuts_to_host(cuts, host);
    let mut sa = SliceAhead::from_cuts(store, &work_cuts);
    let mut barren = BarrenCache::default();
    let pass = {
        let mut ctx = InlineCtx {
            text: store,
            table,
            piece_owner: OwnerId(1),
            host,
            host_delim: None,
            holes: HoleSlice::NONE,
            defs,
            barren: &mut barren,
        };
        lex_inline_pass_sliced(&mut ctx, &mut sa, &work_cuts, true)
    };
    let done_ahead = StoreAhead::new(store);
    let mut done_barren = BarrenCache::default();
    let done_ctx = InlineCtx {
        text: store,
        table,
        piece_owner: OwnerId(1),
        host,
        host_delim: None,
        holes: HoleSlice::NONE,
        defs,
        barren: &mut done_barren,
    };
    let (out, _) = finish_inline_pass_with_slice(
        &done_ctx,
        Some((&mut sa, work_cuts.as_slice())),
        &done_ahead,
        pass,
    );
    (sa, out)
}

/// Checks whether a non-prose inline lexical token in `host` (skipping container `holes` zero-copy)
/// starts strictly before `cut` and ends strictly past `cut`, returning trailing `{attrs}`
/// at `cut` back to heading or callout title prose unless the token merely absorbed a
/// `peel_line_tail` attribute child starting at `cut`.
pub fn inline_crosses_cut(
    text: &TextStore,
    table: &PhaseTable,
    host: Bounds,
    holes: HoleSlice<'_>,
    cut: usize,
) -> bool {
    if cut <= host.start || cut >= host.end {
        return false;
    }
    let mut barren = BarrenCache::default();
    let mut store_ahead = StoreAhead::with_holes(text, holes);
    let mut ctx = InlineCtx {
        text,
        table,
        piece_owner: OwnerId(0),
        host,
        host_delim: None,
        holes,
        defs: DefLookup::none(),
        barren: &mut barren,
    };
    let pass = lex_inline_pass(&mut ctx, None, &mut store_ahead, true);
    let is_tail_attrs_at_cut = |events: &[DraftEvent]| {
        events.iter().any(|ev| {
            matches!(
                ev,
                DraftEvent::Enter { start, state: s }
                    if *start == cut
                        && table
                            .spec_of(s.rule)
                            .and_then(|sp| sp.inline)
                            .is_some_and(|ih| ih.peel_line_tail.is_some())
            )
        })
    };
    for item in &pass.items {
        if let LexItem::Atom { bounds, events, .. } = item {
            if bounds.start < cut && bounds.end > cut && !is_tail_attrs_at_cut(events) {
                return true;
            }
        }
    }
    for fb in &pass.formed {
        if fb.close_bounds.start < cut
            && fb.suffix_end > cut
            && !is_tail_attrs_at_cut(&fb.suffix_events)
        {
            return true;
        }
    }
    false
}

fn one_word_break() -> SumTree<super::probe::DelimEntry> {
    push_idempotent_word_break(&SumTree::default())
}

fn scan_bra_span_cur(
    mut cur: RopeCursor<'_>,
    end: usize,
    sec_split_mask: ByteMask,
    fusable_ws: &mut u8,
) -> BraSpan {
    let mut out = BraSpan::VACANT;
    while cur.pos() < end {
        let Some(b) = cur.peek() else {
            break;
        };
        let tok = if sec_split_mask.has(b) {
            *fusable_ws = 0;
            BraSpan::SEMI
        } else {
            match b {
                b' ' | b'\t' => BraSpan::SPACE_TAB,
                b'\r' => {
                    *fusable_ws = if *fusable_ws == 1 { 2 } else { 0 };
                    if cur.pos() + 1 < end && cur.peek_rel(1) == Some(b'\n') {
                        cur.step(2);
                        out = out.combine(BraSpan::LINE_BREAK);
                        continue;
                    }
                    BraSpan::LINE_BREAK
                }
                b'\n' => {
                    *fusable_ws = if *fusable_ws == 1 { 2 } else { 0 };
                    BraSpan::LINE_BREAK
                }
                _ => {
                    *fusable_ws = 0;
                    BraSpan::INK
                }
            }
        };
        out = out.combine(tok);
        cur.step(1);
    }
    out
}

fn lex_inline_pass(
    ctx: &mut InlineCtx<'_>,
    ahead_opt: Option<SpanAhead<'_>>,
    local_ahead: &mut StoreAhead<'_>,
    is_root: bool,
) -> LexPass {
    lex_inline_pass_core(ctx, ahead_opt, None, local_ahead, is_root)
}

fn lex_inline_pass_sliced(
    ctx: &mut InlineCtx<'_>,
    sa: &mut SliceAhead<'_>,
    work_cuts: &[usize],
    is_root: bool,
) -> LexPass {
    let mut local_ahead = StoreAhead::with_holes(ctx.text, ctx.holes);
    lex_inline_pass_core(ctx, None, Some((sa, work_cuts)), &mut local_ahead, is_root)
}

#[inline]
const fn missed_rank(pos: usize, opened_end: Option<(usize, bool)>, miss: Miss) -> (u8, usize) {
    match (opened_end, miss) {
        (Some((end, true)), Miss::Exhausted { .. }) if end > pos => (3, end),
        (Some((end, true)), Miss::Refused { .. }) if end > pos => (2, end),
        (Some((end, false)), _) if end > pos => (1, end),
        _ => (0, 0),
    }
}

fn clamp_before_eol(cur: &RopeCursor<'_>, aim_end: usize, next_hole_start: usize) -> usize {
    let lim = aim_end.min(next_hole_start).min(cur.limit());
    let mut mc = *cur;
    while mc.pos() < lim && !matches!(mc.peek(), None | Some(b'\n' | b'\r')) {
        mc.step(1);
    }
    mc.pos().min(lim)
}

#[inline]
fn step_plain_run(plain_run: &mut (u8, usize), code: u8) {
    if plain_run.0 == code && plain_run.1 > 0 {
        plain_run.1 += 1;
    } else {
        *plain_run = (code, 1);
    }
}

fn update_plain_run_cur(mut cur: RopeCursor<'_>, end: usize, plain_run: &mut (u8, usize)) {
    while cur.pos() < end {
        let Some(code) = cur.peek() else {
            break;
        };
        step_plain_run(plain_run, code);
        cur.step(1);
    }
}

fn plain_has_word_space_cur(
    mut cur: RopeCursor<'_>,
    end: usize,
    prev_slash_at_start: bool,
    esc_mask: ByteMask,
) -> bool {
    let mut prev_slash = prev_slash_at_start;
    while cur.pos() < end {
        let Some(b) = cur.peek() else {
            break;
        };
        if b == b'\t' || (b == b' ' && !prev_slash) {
            return true;
        }
        prev_slash = esc_mask.has(b);
        cur.step(1);
    }
    false
}

#[inline]
fn is_plain_or_literal_ending_at(item: &LexItem, end_pos: usize) -> bool {
    matches!(
        item,
        LexItem::PlainText { bounds, .. } | LexItem::MarkerLeaf { bounds, .. }
            if bounds.end == end_pos
    )
}

struct LocalBraSlot {
    bra: StackBra,
    after: BraSpan,
}

struct LocalBraStack {
    base: SumTree<super::probe::BraEntry>,
    base_keep: usize,
    base_bra_rem: u32,
    base_tail: BraSpan,
    local: Vec<LocalBraSlot>,
}

impl LocalBraStack {
    fn from_tree(base: SumTree<super::probe::BraEntry>) -> Self {
        let base_keep = base.count();
        let base_bra_rem = bra_stats(&base).bra_count;
        Self {
            base,
            base_keep,
            base_bra_rem,
            base_tail: BraSpan::VACANT,
            local: Vec::new(),
        }
    }

    fn refill_from_base(&mut self) {
        while self.local.is_empty() && self.base_bra_rem > 0 && self.base_keep > 0 {
            let take_n = self.base_keep.min(128);
            let chunk_lo = self.base_keep - take_n;
            let saved_tail = core::mem::replace(&mut self.base_tail, BraSpan::VACANT);
            let mut lead_span = BraSpan::VACANT;
            for item in self.base.items(chunk_lo).take(take_n) {
                match **item {
                    super::probe::BraEntry::Bra(b) => {
                        self.base_bra_rem -= 1;
                        self.local.push(LocalBraSlot {
                            bra: b,
                            after: BraSpan::VACANT,
                        });
                    }
                    super::probe::BraEntry::Span(sp) => {
                        if let Some(top) = self.local.last_mut() {
                            top.after = top.after.combine(sp);
                        } else {
                            lead_span = lead_span.combine(sp);
                        }
                    }
                }
            }
            self.base_keep = chunk_lo;
            if self.base_bra_rem > 0 {
                self.base_tail = lead_span;
            }
            if let Some(top) = self.local.last_mut() {
                top.after = top.after.combine(saved_tail);
            } else if self.base_bra_rem > 0 {
                self.base_tail = self.base_tail.combine(saved_tail);
            }
        }
    }

    #[inline]
    fn has_bra(&self) -> bool {
        !self.local.is_empty() || self.base_bra_rem > 0
    }

    #[inline]
    fn in_label(&mut self) -> bool {
        if let Some(top) = self.local.last() {
            (top.bra.token.flag & PAIR_WALLS_LABEL) == 0
        } else if self.base_bra_rem == 0 {
            false
        } else if self.base_keep == self.base.count() {
            in_label(&self.base)
        } else {
            self.refill_from_base();
            self.local
                .last()
                .is_some_and(|top| (top.bra.token.flag & PAIR_WALLS_LABEL) == 0)
        }
    }

    #[inline]
    fn top_bra(&mut self) -> Option<StackBra> {
        if let Some(top) = self.local.last() {
            Some(top.bra)
        } else if self.base_bra_rem == 0 {
            None
        } else if self.base_keep == self.base.count() {
            let mut found = None;
            for_each_bra_rev(&self.base, |open| {
                found = Some(open);
                false
            });
            found
        } else {
            self.refill_from_base();
            self.local.last().map(|top| top.bra)
        }
    }

    #[inline]
    fn push_bra(&mut self, bra: StackBra) {
        self.local.push(LocalBraSlot {
            bra,
            after: BraSpan::VACANT,
        });
    }

    #[inline]
    fn push_span(&mut self, span: BraSpan) {
        if span.is_vacant() {
            return;
        }
        if let Some(top) = self.local.last_mut() {
            top.after = top.after.combine(span);
        } else if self.base_bra_rem > 0 {
            self.base_tail = self.base_tail.combine(span);
        }
    }

    fn pop_last_bra(&mut self) -> Option<(StackBra, BraSpan)> {
        if let Some(top) = self.local.pop() {
            return Some((top.bra, top.after));
        }
        if self.base_bra_rem == 0 {
            return None;
        }
        self.refill_from_base();
        self.local.pop().map(|top| (top.bra, top.after))
    }

    fn into_tree(self) -> SumTree<super::probe::BraEntry> {
        let mut out = if self.base_bra_rem == 0 {
            SumTree::default()
        } else if self.base_keep == self.base.count() {
            self.base
        } else {
            self.base.prefix(self.base_keep)
        };
        if self.base_bra_rem > 0 && !self.base_tail.is_vacant() {
            out = push_bra_span(&out, self.base_tail);
        }
        if self.local.is_empty() {
            return out;
        }
        let mut tail_items = Vec::with_capacity(self.local.len() * 2);
        for slot in self.local {
            tail_items.push(std::sync::Arc::new(super::probe::BraEntry::Bra(slot.bra)));
            if !slot.after.is_vacant() {
                tail_items.push(std::sync::Arc::new(super::probe::BraEntry::Span(
                    slot.after,
                )));
            }
        }
        out.concat(&SumTree::from_items(&tail_items))
    }
}

struct LocalPushedBra {
    lead_span: BraSpan,
    local: Vec<LocalBraSlot>,
}

impl LocalPushedBra {
    const fn new() -> Self {
        Self {
            lead_span: BraSpan::VACANT,
            local: Vec::new(),
        }
    }

    #[inline]
    fn has_bra(&self) -> bool {
        !self.local.is_empty()
    }

    #[inline]
    fn push_bra(&mut self, bra: StackBra) {
        self.local.push(LocalBraSlot {
            bra,
            after: BraSpan::VACANT,
        });
    }

    #[inline]
    fn push_span(&mut self, span: BraSpan) {
        if span.is_vacant() {
            return;
        }
        if let Some(top) = self.local.last_mut() {
            top.after = top.after.combine(span);
        } else {
            self.lead_span = self.lead_span.combine(span);
        }
    }

    #[inline]
    fn close_one(&mut self, closed_span: BraSpan, popped_bras: &mut u32) {
        if self.local.pop().is_some() {
            self.push_span(closed_span);
        } else {
            *popped_bras += 1;
            self.lead_span = closed_span;
        }
    }

    fn into_tree(self) -> SumTree<super::probe::BraEntry> {
        if self.lead_span.is_vacant() && self.local.is_empty() {
            return SumTree::default();
        }
        let mut items = Vec::with_capacity(self.local.len() * 2 + 1);
        if !self.lead_span.is_vacant() {
            items.push(std::sync::Arc::new(super::probe::BraEntry::Span(
                self.lead_span,
            )));
        }
        for slot in self.local {
            items.push(std::sync::Arc::new(super::probe::BraEntry::Bra(slot.bra)));
            if !slot.after.is_vacant() {
                items.push(std::sync::Arc::new(super::probe::BraEntry::Span(
                    slot.after,
                )));
            }
        }
        SumTree::from_items(&items)
    }
}

#[allow(clippy::cast_possible_truncation, clippy::too_many_lines)]
fn lex_inline_pass_core(
    ctx: &mut InlineCtx<'_>,
    ahead_opt: Option<SpanAhead<'_>>,
    mut slice_opt: Option<(&mut SliceAhead<'_>, &[usize])>,
    local_ahead: &mut StoreAhead<'_>,
    is_root: bool,
) -> LexPass {
    let mut out = InlineHostOut {
        max_read_to: ctx.host.end,
        ..InlineHostOut::default()
    };
    let entry_bras = if let Some(ahead) = ahead_opt {
        let (_, state) = ahead.load_bra_state(ctx.host);
        state
    } else {
        BraState::default()
    };
    let entry_bra_ctx = bra_ctx_bits(&entry_bras.entries);
    let mut bra_lex_mode = entry_bras.lex_mode;
    let mut bra_stack = LocalBraStack::from_tree(entry_bras.entries);
    let mut popped_from_entry = 0u32;
    let mut open_above_entry = 0u32;
    let mut unmatched_ket = false;
    let mut depends_on_bra_ctx = false;

    let mut items: Vec<LexItem> = Vec::new();
    let mut formed: Vec<FormedBracket> = Vec::new();
    let mut forced_marks: BTreeMap<usize, (usize, RecTag, u16)> = BTreeMap::new();
    let mut plain_run = (0u8, 0usize);
    let mut fusable_ws = 0u8;
    let mut unresolved_bits: Vec<bool> = Vec::new();
    let mut unclosed_inner_bits: Vec<bool> = Vec::new();
    let mut next_ord = 0u32;
    let mut sink = InlineSink::default();

    let stop_mask = ctx.table.inline_stop_mask();
    let sec_split_mask = ctx.table.section_split_mask();
    let esc_mask = ctx.table.escape_mask();
    let bra_ctx_mask = ctx.table.bra_ctx_dep_mask();
    let mut cur = ctx.text.cursor_in_with_holes(ctx.host, ctx.holes);
    let mut hole_idx = ctx.holes.partition_end_le(ctx.host.start);

    let track_slice = slice_opt.is_some();
    let cuts_buf = [ctx.host.start, ctx.host.end];
    let piece_count = slice_opt
        .as_ref()
        .map_or(1, |(_, wc)| wc.len().saturating_sub(1));

    for p_idx in 0..piece_count {
        let w_bounds = if let Some((_, wc)) = slice_opt.as_ref() {
            Bounds::new(wc[p_idx], wc[p_idx + 1])
        } else {
            Bounds::new(cuts_buf[0], cuts_buf[1])
        };
        let p_owner = if track_slice {
            OwnerId((p_idx + 1) as u64)
        } else {
            ctx.piece_owner
        };
        let text_entry = if track_slice {
            let piece_non_hole_start = ctx.text.cursor_in_with_holes(w_bounds, ctx.holes).pos();
            cur.pos() == w_bounds.start || cur.pos() == piece_non_hole_start
        } else {
            true
        };
        if text_entry && p_idx > 0 {
            if let Some((ref sa, _)) = slice_opt {
                let (_, loaded) = sa.load_bra_state(Bounds::new(w_bounds.start, ctx.host.end));
                bra_lex_mode = loaded.lex_mode;
                bra_stack = LocalBraStack::from_tree(loaded.entries);
            }
        }
        let mut p_popped = 0u32;
        let mut p_pushed = LocalPushedBra::new();
        let mut p_unmatched_ket = false;
        let mut p_bra_tr = BraTransfer {
            is_non_vacant: true,
            ..BraTransfer::default()
        };

        while !cur.at_end() && cur.pos() < w_bounds.end {
            let pos = cur.pos();
            while forced_marks
                .first_key_value()
                .is_some_and(|(&m_start, _)| m_start < pos)
            {
                forced_marks.pop_first();
            }
            while let Some(hole) = ctx.holes.get(hole_idx) {
                if hole.end <= pos {
                    hole_idx += 1;
                } else {
                    break;
                }
            }
            if let Some(hole) = ctx.holes.get(hole_idx) {
                if hole.start <= pos && pos < hole.end {
                    cur.advance_to(hole.end);
                    continue;
                }
            }
            let next_hole_start = ctx
                .holes
                .get(hole_idx)
                .map_or(ctx.host.end, |h| h.start.min(ctx.host.end));
            let next_forced_start = forced_marks
                .range((pos + 1)..)
                .next()
                .map_or(ctx.host.end, |(&k, _)| k);
            let plain_limit = next_hole_start.min(w_bounds.end).min(next_forced_start);

            let Some(byte) = cur.peek() else {
                break;
            };

            let mut tail_space_end: Option<(usize, bool)> = None;
            if !stop_mask.has(byte) {
                if let Some((m_end, m_tag, m_rule)) = forced_marks.remove(&pos) {
                    let end = clamp_before_eol(&cur, m_end, next_hole_start);
                    if end > pos {
                        let mb = Bounds::new(pos, end);
                        let m_span = scan_bra_span_cur(cur, end, sec_split_mask, &mut fusable_ws);
                        bra_stack.push_span(m_span);
                        if track_slice {
                            p_pushed.push_span(m_span);
                        }
                        update_plain_run_cur(cur, end, &mut plain_run);
                        let prev_slash = items
                            .last()
                            .is_some_and(|it| is_plain_or_literal_ending_at(it, pos))
                            && cur
                                .prev_pos_before(ctx.host.start, pos)
                                .is_some_and(|(_, b)| esc_mask.has(b));
                        let has_ws = plain_has_word_space_cur(cur, end, prev_slash, esc_mask);
                        items.push(LexItem::MarkerLeaf {
                            bounds: mb,
                            tag: m_tag,
                            rule_or_depth: m_rule,
                            has_word_space: has_ws,
                        });
                        cur.advance_to(end);
                        continue;
                    }
                }

                let run_start = pos;
                let mut prev_slash = items
                    .last()
                    .is_some_and(|it| is_plain_or_literal_ending_at(it, run_start))
                    && cur
                        .prev_pos_before(ctx.host.start, run_start)
                        .is_some_and(|(_, b)| esc_mask.has(b));
                let mut has_word_space = false;
                let mut ws_run_start: Option<usize> = None;
                let mut has_ws_before_tail = false;
                let mut plain_run_before_tail = plain_run;
                let mut run_span = BraSpan::VACANT;
                let mut span_before_tail = BraSpan::VACANT;
                let mut fusable_before_tail = fusable_ws;
                while cur.pos() < plain_limit {
                    let cur_at = cur.pos();
                    let Some(b) = cur.peek() else {
                        break;
                    };
                    if stop_mask.has(b) {
                        break;
                    }
                    if b == b' ' || b == b'\t' {
                        if ws_run_start.is_none() {
                            ws_run_start = Some(cur_at);
                            has_ws_before_tail = has_word_space;
                            plain_run_before_tail = plain_run;
                            span_before_tail = run_span;
                            fusable_before_tail = fusable_ws;
                        }
                        run_span = run_span.combine(BraSpan::SPACE_TAB);
                    } else {
                        ws_run_start = None;
                        fusable_ws = 0;
                        let tok_span = if sec_split_mask.has(b) {
                            BraSpan::SEMI
                        } else {
                            BraSpan::INK
                        };
                        run_span = run_span.combine(tok_span);
                    }
                    if b == b'\t' || (b == b' ' && !prev_slash) {
                        has_word_space = true;
                    }
                    step_plain_run(&mut plain_run, b);
                    prev_slash = esc_mask.has(b);
                    cur.step(1);
                }
                let run_end = cur.pos();
                if let Some(ws_start) = ws_run_start {
                    if ctx.table.tail_space_break_rule().is_some() && run_end < ctx.host.end {
                        let next_b = cur.peek();
                        if matches!(next_b, Some(b' ' | b'\t' | b'\n' | b'\r')) {
                            if ws_start > run_start {
                                plain_run = plain_run_before_tail;
                                fusable_ws = fusable_before_tail;
                                bra_stack.push_span(span_before_tail);
                                if track_slice {
                                    p_pushed.push_span(span_before_tail);
                                }
                                items.push(LexItem::PlainText {
                                    bounds: Bounds::new(run_start, ws_start),
                                    has_word_space: has_ws_before_tail,
                                });
                                cur.advance_to(ws_start);
                                continue;
                            }
                            fusable_ws = fusable_before_tail;
                            cur.advance_to(ws_start);
                            tail_space_end = Some((run_end, has_word_space));
                        } else if run_end == w_bounds.end {
                            let next_at = if next_b.is_some() {
                                (cur.pos() + 1).min(ctx.host.end)
                            } else {
                                ctx.host.end
                            };
                            out.max_read_to = out.max_read_to.max(next_at);
                        }
                    }
                }
                if tail_space_end.is_none() {
                    bra_stack.push_span(run_span);
                    if track_slice {
                        p_pushed.push_span(run_span);
                    }
                    items.push(LexItem::PlainText {
                        bounds: Bounds::new(run_start, run_end),
                        has_word_space,
                    });
                    continue;
                }
            }

            // Line endings become Space leaves (`flag = 1`) and act as `WordBreak` in Stage B.
            if byte == b'\n' || byte == b'\r' {
                plain_run = (0, 0);
                fusable_ws = if fusable_ws == 1 { 2 } else { 0 };
                bra_stack.push_span(BraSpan::LINE_BREAK);
                if track_slice {
                    p_pushed.push_span(BraSpan::LINE_BREAK);
                }
                let mut end_cur = cur;
                if byte == b'\r' && cur.peek_rel(1) == Some(b'\n') {
                    end_cur.step(2);
                } else {
                    end_cur.step(1);
                }
                let end = end_cur.pos().min(ctx.host.end);
                items.push(LexItem::LineBreak {
                    bounds: Bounds::new(pos, end),
                });
                cur.advance_to(end);
                continue;
            }

            let cur_in_label = bra_stack.in_label();
            let cur_in_bra = bra_stack.has_bra();
            let _ = bra_ctx_mask;

            let prev_scalar = cur.prev_char_at(ctx.host.start, pos);
            let (prev_atom, prev_atom_state) = match items.last() {
                Some(LexItem::Atom { bounds, state, .. }) if bounds.end == pos => {
                    (Some(state.rule), Some(*state))
                }
                Some(LexItem::BracketClose { ord, .. }) => formed
                    .last()
                    .filter(|fb| fb.close_ord == *ord && fb.suffix_end == pos)
                    .map_or((None, None), |fb| (Some(fb.state.rule), Some(fb.state))),
                _ => (None, None),
            };
            let prev_attaches_attrs = prev_atom_state.is_some_and(|st| {
                ctx.table
                    .spec_of(st.rule)
                    .and_then(|s| s.inline)
                    .is_some_and(|ih| (ih.attaches_inline_attrs)(st))
            });
            let prev_is_escape = matches!(items.last(), Some(LexItem::Atom { bounds, .. }) if {
                bounds.end == pos
                    && prev_atom_state.is_some_and(|st| {
                        ctx.table
                            .spec_of(st.rule)
                            .and_then(|s| s.inline)
                            .is_some_and(|ih| {
                                ih.is_escape_prefix
                                    && (ih.post_text_mode)(st) == PostTextMode::DecodedInline
                            })
                    })
            });

            let after_note_open = match items.last() {
                Some(LexItem::BracketOpen {
                    bounds, token_flag, ..
                }) => (*token_flag & PAIR_WALLS_LABEL) != 0 && bounds.end == pos,
                None if cur_in_bra => bra_stack.top_bra().is_some_and(|open| {
                    (open.token.flag & PAIR_WALLS_LABEL) != 0
                        && (if let Some((ref sa, _)) = slice_opt {
                            sa.bra_open_bounds(open.piece_owner, open.local_ord)
                        } else if open.piece_owner == ctx.piece_owner {
                            local_ahead.bra_open_bounds(open.piece_owner, open.local_ord)
                        } else if let Some(ahead) = ahead_opt {
                            ahead.bra_open_bounds(open.piece_owner, open.local_ord)
                        } else {
                            None
                        })
                        .is_some_and(|ob| ob.end == pos)
                }),
                _ => false,
            };

            let mut matched_step = false;
            let mut best_missed: Option<(u8, usize, RuleId)> = None;

            let record_missed = |best: &mut Option<(u8, usize, RuleId)>,
                                 marks: &mut BTreeMap<usize, (usize, RecTag, u16)>,
                                 rule: RuleId,
                                 opened_end: Option<(usize, bool)>,
                                 miss: Miss| {
                let (n_tier, n_end) = missed_rank(pos, opened_end, miss);
                if let Some((k_tier, k_end, _)) = *best {
                    let stands = (k_tier, k_end) >= (n_tier, n_end);
                    if n_tier >= 2 && k_tier >= 2 {
                        let (first_end, other_end) = if stands {
                            (k_end, n_end)
                        } else {
                            (n_end, k_end)
                        };
                        if byte.is_ascii_punctuation() && first_end < other_end {
                            marks.insert(first_end, (other_end, RecTag::LITERAL, 0));
                        }
                    }
                    if !stands {
                        *best = Some((n_tier, n_end, rule));
                    }
                } else if n_tier > 0 {
                    *best = Some((n_tier, n_end, rule));
                }
            };

            for phase in [Phase::InlineLexical, Phase::Bracket, Phase::Delimiter] {
                let (specs, cand_indices): (&[crate::kernel::probe::ElementSpec], &[u16]) =
                    if tail_space_end.is_some() {
                        if phase == Phase::InlineLexical {
                            if let Some(hb_spec) = ctx
                                .table
                                .tail_space_break_rule()
                                .and_then(|r| ctx.table.spec_of(r))
                            {
                                (core::slice::from_ref(hb_spec), ONE_SPEC_IDX)
                            } else {
                                (&[], &[])
                            }
                        } else {
                            (&[], &[])
                        }
                    } else {
                        ctx.table.candidates_at(phase, byte)
                    };
                for &spec_idx in cand_indices {
                    let spec = &specs[spec_idx as usize];
                    let Some(hooks) = spec.inline else {
                        continue;
                    };
                    if let Some((cached_miss, cached_opened)) = ctx.barren.lookup(spec.id, pos) {
                        if let Miss::Exhausted { read_to } = cached_miss {
                            out.max_read_to = out.max_read_to.max(read_to);
                        }
                        record_missed(
                            &mut best_missed,
                            &mut forced_marks,
                            spec.id,
                            cached_opened,
                            cached_miss,
                        );
                        continue;
                    }

                    sink.clear();
                    let (outcome, opened_end) = {
                        let ahead = if let Some((ref sa, _)) = slice_opt {
                            SpanAhead::of(&**sa)
                        } else {
                            ahead_opt.unwrap_or_else(|| SpanAhead::of(&*local_ahead))
                        };
                        let mut probe = InlineProbe {
                            rule: spec.id,
                            features: ctx.table.features_mask(),
                            cursor: cur,
                            host_bounds: ctx.host,
                            escape_code: ctx.table.escape_code(),
                            host_delim: ctx.host_delim,
                            in_label_val: cur_in_label,
                            in_bra_val: cur_in_bra,
                            probed_bra_ctx: false,
                            after_note_open,
                            prev_attaches_attrs,
                            prev_is_escape,
                            prev_scalar,
                            prev_atom,
                            prev_plain_run: plain_run,
                            opened_end: None,
                            custom_fn: hooks.custom_fn,
                            ahead,
                            defs: ctx.defs,
                            barren: ctx.barren,
                            sink: &mut sink,
                        };
                        let res = (hooks.scan)(&mut probe);
                        if probe.probed_bra_ctx {
                            if open_above_entry == 0 {
                                depends_on_bra_ctx = true;
                            }
                            if track_slice {
                                p_bra_tr.record_ctx_probe(
                                    p_popped,
                                    p_pushed.has_bra(),
                                    cur_in_bra,
                                    cur_in_label,
                                );
                            }
                        }
                        (res, probe.opened_end)
                    };

                    match outcome {
                        InlineOutcome::Miss(miss) => {
                            if let Miss::Exhausted { read_to } = miss {
                                out.max_read_to = out.max_read_to.max(read_to);
                            }
                            ctx.barren.insert(spec.id, pos, miss, opened_end);
                            record_missed(
                                &mut best_missed,
                                &mut forced_marks,
                                spec.id,
                                opened_end,
                                miss,
                            );
                        }
                        InlineOutcome::Plain { next_pos, read_to } => {
                            out.max_read_to = out.max_read_to.max(read_to);
                            let pb = Bounds::new(pos, next_pos);
                            let p_span =
                                scan_bra_span_cur(cur, next_pos, sec_split_mask, &mut fusable_ws);
                            bra_stack.push_span(p_span);
                            if track_slice {
                                p_pushed.push_span(p_span);
                            }
                            update_plain_run_cur(cur, next_pos, &mut plain_run);
                            let prev_slash = items
                                .last()
                                .is_some_and(|it| is_plain_or_literal_ending_at(it, pos))
                                && cur
                                    .prev_pos_before(ctx.host.start, pos)
                                    .is_some_and(|(_, b)| esc_mask.has(b));
                            let has_ws =
                                plain_has_word_space_cur(cur, next_pos, prev_slash, esc_mask);
                            items.push(LexItem::PlainText {
                                bounds: pb,
                                has_word_space: has_ws,
                            });
                            cur.advance_to(next_pos);
                            matched_step = true;
                            break;
                        }
                        InlineOutcome::Atom {
                            next_pos,
                            read_to,
                            mut state,
                        } => {
                            out.max_read_to = out.max_read_to.max(read_to);
                            let events = remap_sink_slots(
                                &mut state,
                                &mut sink,
                                &mut out.texts,
                                &mut out.attrs,
                            );
                            let atom_hooks = ctx.table.spec_of(state.rule).and_then(|sp| sp.inline);
                            let is_break = atom_hooks.is_some_and(|ih| ih.is_word_break);
                            let splits_sec = atom_hooks.is_some_and(|ih| ih.splits_section_scope);
                            let is_tail_space = atom_hooks.is_some_and(|ih| ih.is_tail_space_break);
                            let atom_span = if is_tail_space {
                                BraSpan::SPACE_TAB
                            } else {
                                fusable_ws = u8::from(
                                    atom_hooks.is_some_and(|ih| ih.fuses_prior_atom.is_some()),
                                );
                                if atom_hooks.is_some_and(|ih| ih.is_section_key) {
                                    BraSpan::KEY
                                } else {
                                    BraSpan::INK
                                }
                            };
                            bra_stack.push_span(atom_span);
                            if track_slice {
                                p_pushed.push_span(atom_span);
                            }
                            items.push(LexItem::Atom {
                                bounds: Bounds::new(pos, next_pos),
                                state,
                                events,
                                has_word_break: is_break,
                                splits_section_scope: splits_sec,
                            });
                            plain_run = (0, 0);
                            cur.advance_to(next_pos);
                            matched_step = true;
                            break;
                        }
                        InlineOutcome::Candidate {
                            next_pos,
                            read_to,
                            token,
                        } => {
                            plain_run = (0, 0);
                            out.max_read_to = out.max_read_to.max(read_to);
                            let ord = next_ord;
                            next_ord += 1;
                            let cand_bounds = Bounds::new(pos, next_pos);
                            if phase == Phase::Bracket {
                                if token.can_close {
                                    fusable_ws = 0;
                                    let mut advance_end = next_pos;
                                    items.push(LexItem::BracketClose {
                                        ord,
                                        bounds: cand_bounds,
                                        rule: spec.id,
                                    });
                                    if let Some((open, inner_span)) = bra_stack.pop_last_bra() {
                                        let has_inner_link = inner_span.has_link_barrier;
                                        if open_above_entry > 0 {
                                            open_above_entry -= 1;
                                        } else {
                                            popped_from_entry += 1;
                                        }
                                        let open_bounds = if let Some((ref sa, _)) = slice_opt {
                                            sa.bra_open_bounds(open.piece_owner, open.local_ord)
                                        } else if open.piece_owner == ctx.piece_owner {
                                            local_ahead
                                                .bra_open_bounds(open.piece_owner, open.local_ord)
                                        } else if let Some(ahead) = ahead_opt {
                                            ahead.bra_open_bounds(open.piece_owner, open.local_ord)
                                        } else {
                                            None
                                        };

                                        sink.clear();
                                        let verdict = if let Some(pair_fn) = hooks.pair {
                                            let ahead = if let Some((ref sa, _)) = slice_opt {
                                                SpanAhead::of(&**sa)
                                            } else {
                                                ahead_opt
                                                    .unwrap_or_else(|| SpanAhead::of(&*local_ahead))
                                            };
                                            let open_start = open_bounds
                                                .map_or(cand_bounds.start, |ob| ob.start);
                                            let mut check = PairCheck {
                                                features: ctx.table.features_mask(),
                                                table_opt: Some(ctx.table),
                                                cursor: ctx.text.cursor_in_with_holes(
                                                    Bounds::new(next_pos, ctx.host.end),
                                                    ctx.holes,
                                                ),
                                                open_cursor: ctx.text.cursor_in_with_holes(
                                                    Bounds::new(open_start, cand_bounds.start),
                                                    ctx.holes,
                                                ),
                                                host_bounds: ctx.host,
                                                open_bounds,
                                                close_bounds: cand_bounds,
                                                has_inner_link,
                                                inner_span,
                                                piece_start: w_bounds.start,
                                                ahead,
                                                defs: ctx.defs,
                                                sink: &mut sink,
                                            };
                                            pair_fn(&mut check, open.token, token)
                                        } else {
                                            PairVerdict::Pass
                                        };
                                        for key in sink.probed_defs.drain(..) {
                                            if !out.probed_defs.contains(&key) {
                                                out.probed_defs.push(key);
                                            }
                                        }

                                        match verdict {
                                            PairVerdict::Paired {
                                                mut state,
                                                open_take,
                                                suffix_end,
                                                read_to: pair_read,
                                                forms_link,
                                                lone_close,
                                                ..
                                            } => {
                                                out.max_read_to = out.max_read_to.max(pair_read);
                                                let paired_hooks = ctx
                                                    .table
                                                    .spec_of(state.rule)
                                                    .and_then(|sp| sp.inline);
                                                let rule_forms_link = forms_link
                                                    || paired_hooks.is_some_and(|ih| ih.forms_link);
                                                let walls_label =
                                                    (open.token.flag & PAIR_WALLS_LABEL) != 0;
                                                let want_barrier = rule_forms_link
                                                    || (!walls_label && has_inner_link);
                                                let closed_span = BraSpan {
                                                    has_link_barrier: want_barrier,
                                                    has_non_space_tab: true,
                                                    cite: CiteScan::INK_TOKEN,
                                                };
                                                bra_stack.push_span(closed_span);
                                                if track_slice {
                                                    p_pushed.close_one(closed_span, &mut p_popped);
                                                }
                                                let resume_at = suffix_end.unwrap_or(next_pos);
                                                for (mb, mark_code, mrule) in
                                                    sink.post_marks.drain(..)
                                                {
                                                    if mb.start >= resume_at {
                                                        forced_marks.insert(
                                                            mb.start,
                                                            (mb.end, mark_code, mrule),
                                                        );
                                                    }
                                                }
                                                out.unresolved_defs
                                                    .append(&mut sink.unresolved_defs);
                                                let suffix_events = remap_sink_slots(
                                                    &mut state,
                                                    &mut sink,
                                                    &mut out.texts,
                                                    &mut out.attrs,
                                                );
                                                if let Some(ob) = open_bounds {
                                                    formed.push(FormedBracket {
                                                        open_ord: open.local_ord,
                                                        close_ord: ord,
                                                        open_bounds: ob,
                                                        open_take,
                                                        close_bounds: cand_bounds,
                                                        suffix_end: resume_at,
                                                        state,
                                                        lone_close,
                                                        suffix_events,
                                                    });
                                                }
                                                cur.advance_to(resume_at);
                                                matched_step = true;
                                                break;
                                            }
                                            PairVerdict::UnclosedSuffix {
                                                extra_close_len,
                                                quote_marks,
                                                read_to: pair_read,
                                            } => {
                                                out.max_read_to = out.max_read_to.max(pair_read);
                                                set_ord_bit(&mut unclosed_inner_bits, ord);
                                                if extra_close_len > 0 {
                                                    let mut ec = cur;
                                                    ec.advance_to(next_pos);
                                                    ec.step(extra_close_len);
                                                    let ext_end = ec.pos().min(ctx.host.end);
                                                    if let Some(LexItem::BracketClose {
                                                        bounds: cb,
                                                        ..
                                                    }) = items.last_mut()
                                                    {
                                                        cb.end = ext_end;
                                                    }
                                                    advance_end = ext_end;
                                                }
                                                for q_at in quote_marks {
                                                    forced_marks.insert(
                                                        q_at,
                                                        (
                                                            q_at + 1,
                                                            RecTag::delimiter(
                                                                MarkRole::Inner,
                                                                MarkState::Unclosed,
                                                            ),
                                                            0,
                                                        ),
                                                    );
                                                }
                                                let closed_span = BraSpan {
                                                    has_link_barrier: has_inner_link,
                                                    has_non_space_tab: true,
                                                    cite: CiteScan::INK_TOKEN,
                                                };
                                                bra_stack.push_span(closed_span);
                                                if track_slice {
                                                    p_pushed.close_one(closed_span, &mut p_popped);
                                                }
                                            }
                                            PairVerdict::Unresolved {
                                                probed_def,
                                                literal_marks,
                                                read_to: pair_read,
                                            } => {
                                                out.max_read_to = out.max_read_to.max(pair_read);
                                                if let Some(def_pair) = probed_def {
                                                    out.unresolved_defs.push(def_pair);
                                                }
                                                if track_slice
                                                    || open.piece_owner == ctx.piece_owner
                                                {
                                                    set_ord_bit(
                                                        &mut unresolved_bits,
                                                        open.local_ord,
                                                    );
                                                }
                                                set_ord_bit(&mut unresolved_bits, ord);
                                                for l_at in literal_marks {
                                                    forced_marks.insert(
                                                        l_at,
                                                        (l_at + 1, RecTag::LITERAL, 0),
                                                    );
                                                }
                                                let closed_span = BraSpan {
                                                    has_link_barrier: has_inner_link,
                                                    has_non_space_tab: true,
                                                    cite: CiteScan::INK_TOKEN,
                                                };
                                                bra_stack.push_span(closed_span);
                                                if track_slice {
                                                    p_pushed.close_one(closed_span, &mut p_popped);
                                                }
                                            }
                                            PairVerdict::Pass => {
                                                if track_slice
                                                    || open.piece_owner == ctx.piece_owner
                                                {
                                                    set_ord_bit(
                                                        &mut unresolved_bits,
                                                        open.local_ord,
                                                    );
                                                }
                                                set_ord_bit(&mut unresolved_bits, ord);
                                                let closed_span = BraSpan {
                                                    has_link_barrier: has_inner_link,
                                                    has_non_space_tab: true,
                                                    cite: CiteScan::INK_TOKEN,
                                                };
                                                bra_stack.push_span(closed_span);
                                                if track_slice {
                                                    p_pushed.close_one(closed_span, &mut p_popped);
                                                }
                                            }
                                        }
                                    } else {
                                        unmatched_ket = true;
                                        p_unmatched_ket = true;
                                    }
                                    cur.advance_to(advance_end);
                                    matched_step = true;
                                    break;
                                } else if token.can_open {
                                    let mut open_tok = token;
                                    if fusable_ws != 0 {
                                        open_tok.flag |= PAIR_AFTER_FUSABLE_ATOM;
                                    }
                                    fusable_ws = 0;
                                    if let Some((ref mut sa, _)) = slice_opt {
                                        sa.record_bra(p_owner, ord, cand_bounds);
                                    } else {
                                        local_ahead.record_bra(p_owner, ord, cand_bounds);
                                    }
                                    items.push(LexItem::BracketOpen {
                                        ord,
                                        bounds: cand_bounds,
                                        rule: spec.id,
                                        token_flag: open_tok.flag,
                                    });
                                    let sb = StackBra {
                                        piece_owner: p_owner,
                                        local_ord: ord,
                                        rule: spec.id,
                                        token: open_tok,
                                    };
                                    bra_stack.push_bra(sb);
                                    if track_slice {
                                        p_pushed.push_bra(sb);
                                    }
                                    open_above_entry += 1;
                                    cur.advance_to(next_pos);
                                    matched_step = true;
                                    break;
                                }
                            }

                            fusable_ws = 0;
                            bra_stack.push_span(BraSpan::INK);
                            if track_slice {
                                p_pushed.push_span(BraSpan::INK);
                            }
                            items.push(LexItem::DelimRun {
                                ord,
                                bounds: cand_bounds,
                                token,
                            });
                            cur.advance_to(next_pos);
                            matched_step = true;
                            break;
                        }
                    }
                }
                if matched_step {
                    break;
                }
            }

            if !matched_step {
                if let Some((ts_end, ts_has_ws)) = tail_space_end {
                    bra_stack.push_span(BraSpan::SPACE_TAB);
                    if track_slice {
                        p_pushed.push_span(BraSpan::SPACE_TAB);
                    }
                    items.push(LexItem::PlainText {
                        bounds: Bounds::new(pos, ts_end),
                        has_word_space: ts_has_ws,
                    });
                    cur.advance_to(ts_end);
                    continue;
                }
                let marker_choice = forced_marks.remove(&pos).or_else(|| {
                    if !byte.is_ascii_punctuation() {
                        return None;
                    }
                    best_missed.and_then(|(tier, m_end, m_rule)| match tier {
                        3 => Some((
                            m_end,
                            RecTag::delimiter(MarkRole::Open, MarkState::Unclosed),
                            m_rule.0,
                        )),
                        1 | 2 => Some((m_end, RecTag::LITERAL, m_rule.0)),
                        _ => None,
                    })
                });

                if let Some((m_end, m_tag, m_rule)) = marker_choice {
                    let end = clamp_before_eol(&cur, m_end, next_hole_start);
                    if end > pos {
                        let mb = Bounds::new(pos, end);
                        let m_span = scan_bra_span_cur(cur, end, sec_split_mask, &mut fusable_ws);
                        bra_stack.push_span(m_span);
                        if track_slice {
                            p_pushed.push_span(m_span);
                        }
                        update_plain_run_cur(cur, end, &mut plain_run);
                        let prev_slash = items
                            .last()
                            .is_some_and(|it| is_plain_or_literal_ending_at(it, pos))
                            && cur
                                .prev_pos_before(ctx.host.start, pos)
                                .is_some_and(|(_, b)| esc_mask.has(b));
                        let has_ws = plain_has_word_space_cur(cur, end, prev_slash, esc_mask);
                        items.push(LexItem::MarkerLeaf {
                            bounds: mb,
                            tag: m_tag,
                            rule_or_depth: m_rule,
                            has_word_space: has_ws,
                        });
                        cur.advance_to(end);
                        continue;
                    }
                }

                step_plain_run(&mut plain_run, byte);
                let step = cur.peek_char().map_or(1, char::len_utf8);
                let mut sc = cur;
                sc.step(step);
                let end = sc.pos().min(ctx.host.end);
                let s_span = if sec_split_mask.has(byte) {
                    fusable_ws = 0;
                    BraSpan::SEMI
                } else if byte == b' ' || byte == b'\t' {
                    BraSpan::SPACE_TAB
                } else {
                    fusable_ws = 0;
                    BraSpan::INK
                };
                bra_stack.push_span(s_span);
                if track_slice {
                    p_pushed.push_span(s_span);
                }
                let has_space = byte == b'\t'
                    || (byte == b' '
                        && !(items
                            .last()
                            .is_some_and(|it| is_plain_or_literal_ending_at(it, pos))
                            && cur
                                .prev_pos_before(ctx.host.start, pos)
                                .is_some_and(|(_, b)| esc_mask.has(b))));
                if end <= w_bounds.end && end <= next_hole_start {
                    if let Some(LexItem::PlainText {
                        bounds,
                        has_word_space,
                    }) = items.last_mut()
                    {
                        if bounds.end == pos && bounds.start >= w_bounds.start {
                            bounds.end = end;
                            *has_word_space = *has_word_space || has_space;
                            cur.advance_to(end);
                            continue;
                        }
                    }
                }
                items.push(LexItem::PlainText {
                    bounds: Bounds::new(pos, end),
                    has_word_space: has_space,
                });
                cur.advance_to(end);
            }
        }

        if let Some((ref mut sa, _)) = slice_opt {
            let piece_after_start = ctx
                .text
                .cursor_in_with_holes(Bounds::new(w_bounds.end, ctx.host.end), ctx.holes)
                .pos();
            let text_exit = cur.pos() == w_bounds.end || cur.pos() == piece_after_start;
            p_bra_tr.flow.text_entry_and_exit = text_entry && text_exit;
            p_bra_tr.flow.has_unmatched_ket_past_popped = p_unmatched_ket;
            p_bra_tr.flow.popped_bras = p_popped;
            p_bra_tr.pushed = p_pushed.into_tree();
            p_bra_tr.refresh_flow_ctx();
            sa.set_piece_transfers(p_idx, Some(p_bra_tr), None, None);
        }
    }

    out.bra_flow = BraFlow {
        text_entry_and_exit: bra_lex_mode == 0,
        has_unmatched_ket_past_popped: unmatched_ket,
        depends_on_bra_ctx,
        recorded_bra_ctx: entry_bra_ctx,
        popped_bras: popped_from_entry,
    };
    out.exit_bras = BraState {
        lex_mode: bra_lex_mode,
        entries: bra_stack.into_tree(),
    };

    LexPass {
        out,
        items,
        formed,
        unresolved_bits,
        unclosed_inner_bits,
        next_ord,
        host: ctx.host,
        host_delim: ctx.host_delim,
        is_root,
    }
}

fn finish_inline_pass(
    ctx: &InlineCtx<'_>,
    ahead_opt: Option<SpanAhead<'_>>,
    local_ahead: &StoreAhead<'_>,
    pass: LexPass,
) -> (InlineHostOut, bool) {
    finish_inline_pass_core(ctx, ahead_opt, None, local_ahead, pass)
}

fn finish_inline_pass_with_slice(
    ctx: &InlineCtx<'_>,
    slice_opt: Option<(&mut SliceAhead<'_>, &[usize])>,
    local_ahead: &StoreAhead<'_>,
    pass: LexPass,
) -> (InlineHostOut, bool) {
    finish_inline_pass_core(ctx, None, slice_opt, local_ahead, pass)
}

struct ActiveScope {
    outer_stack: SumTree<DelimEntry>,
    splits_on_semi: bool,
    seen_sec_key: bool,
    unpaired_bra_depth: usize,
}

fn scan_unpaired_suffix_as_delim(
    ctx: &InlineCtx<'_>,
    rem_bounds: Bounds,
    next_ord: &mut u32,
    sink: &mut InlineSink,
) -> LexItem {
    let cur = ctx.text.cursor_in_with_holes(rem_bounds, ctx.holes);
    if let Some(byte) = cur.peek() {
        let (specs, cand_indices) = ctx.table.candidates_at(Phase::Delimiter, byte);
        let local_ahead = StoreAhead::with_holes(ctx.text, ctx.holes);
        let ahead = SpanAhead::of(&local_ahead);
        let prev_scalar = ctx
            .text
            .cursor_in_with_holes(ctx.host, ctx.holes)
            .prev_char_at(ctx.host.start, rem_bounds.start);
        for &spec_idx in cand_indices {
            let spec = &specs[spec_idx as usize];
            let Some(hooks) = spec.inline else {
                continue;
            };
            sink.clear();
            let mut barren = BarrenCache::default();
            let mut probe = InlineProbe {
                rule: spec.id,
                features: ctx.table.features_mask(),
                cursor: ctx
                    .text
                    .cursor_in_with_holes(Bounds::new(rem_bounds.start, ctx.host.end), ctx.holes),
                host_bounds: ctx.host,
                escape_code: ctx.table.escape_code(),
                host_delim: ctx.host_delim,
                in_label_val: false,
                in_bra_val: false,
                probed_bra_ctx: false,
                after_note_open: false,
                prev_attaches_attrs: false,
                prev_is_escape: false,
                prev_scalar,
                prev_atom: None,
                prev_plain_run: (0, 0),
                opened_end: None,
                custom_fn: hooks.custom_fn,
                ahead,
                defs: ctx.defs,
                barren: &mut barren,
                sink,
            };
            if let InlineOutcome::Candidate {
                next_pos, token, ..
            } = (hooks.scan)(&mut probe)
            {
                if next_pos == rem_bounds.end {
                    let ord = *next_ord;
                    *next_ord += 1;
                    return LexItem::DelimRun {
                        ord,
                        bounds: rem_bounds,
                        token,
                    };
                }
            }
        }
    }
    LexItem::PlainText {
        bounds: rem_bounds,
        has_word_space: false,
    }
}

#[allow(clippy::cast_possible_truncation, clippy::too_many_lines)]
fn finish_inline_pass_core(
    ctx: &InlineCtx<'_>,
    ahead_opt: Option<SpanAhead<'_>>,
    mut slice_opt: Option<(&mut SliceAhead<'_>, &[usize])>,
    local_ahead: &StoreAhead<'_>,
    pass: LexPass,
) -> (InlineHostOut, bool) {
    let is_root = pass.is_root;
    let mut out = pass.out;
    let mut items = pass.items;
    let mut formed = pass.formed;
    let mut unresolved_bits = pass.unresolved_bits;
    let unclosed_inner_bits = pass.unclosed_inner_bits;
    let mut next_ord = pass.next_ord;
    let mut sink = InlineSink::default();
    let sec_split_mask = ctx.table.section_split_mask();
    let esc_mask = ctx.table.escape_mask();

    // Dispatch post-Stage-A nested bracket settling hooks registered on active elements.
    if !formed.is_empty() {
        let mut settle_fns = Vec::new();
        for phase in [Phase::InlineLexical, Phase::Bracket] {
            for spec in ctx.table.rules_in(phase) {
                if let Some(f) = spec.inline.and_then(|ih| ih.settle_brackets) {
                    settle_fns.push(f);
                }
            }
        }
        if !settle_fns.is_empty() {
            let mut atom_aux_slots: Vec<u32> = Vec::with_capacity(items.len());
            let summaries: Vec<BraItemInfo> = items
                .iter()
                .map(|it| match it {
                    LexItem::BracketOpen { ord, bounds, .. } => {
                        atom_aux_slots.push(NONE_LINK);
                        BraItemInfo {
                            bounds: *bounds,
                            open_ord: Some(*ord),
                            close_ord: None,
                            atom_rule: None,
                            atom_flag: 0,
                            is_plain_text: false,
                        }
                    }
                    LexItem::BracketClose { ord, bounds, .. } => {
                        atom_aux_slots.push(NONE_LINK);
                        BraItemInfo {
                            bounds: *bounds,
                            open_ord: None,
                            close_ord: Some(*ord),
                            atom_rule: None,
                            atom_flag: 0,
                            is_plain_text: false,
                        }
                    }
                    LexItem::Atom { bounds, state, .. } => {
                        atom_aux_slots.push(state.aux);
                        BraItemInfo {
                            bounds: *bounds,
                            open_ord: None,
                            close_ord: None,
                            atom_rule: Some(state.rule),
                            atom_flag: state.flag,
                            is_plain_text: false,
                        }
                    }
                    LexItem::PlainText { bounds, .. } | LexItem::MarkerLeaf { bounds, .. } => {
                        atom_aux_slots.push(NONE_LINK);
                        BraItemInfo {
                            bounds: *bounds,
                            open_ord: None,
                            close_ord: None,
                            atom_rule: None,
                            atom_flag: 0,
                            is_plain_text: true,
                        }
                    }
                    LexItem::LineBreak { bounds, .. } | LexItem::DelimRun { bounds, .. } => {
                        atom_aux_slots.push(NONE_LINK);
                        BraItemInfo {
                            bounds: *bounds,
                            open_ord: None,
                            close_ord: None,
                            atom_rule: None,
                            atom_flag: 0,
                            is_plain_text: false,
                        }
                    }
                })
                .collect();
            let mut settled: Vec<SettledBra> = formed
                .iter()
                .map(|fb| SettledBra {
                    open_ord: fb.open_ord,
                    close_ord: fb.close_ord,
                    open_bounds: fb.open_bounds,
                    close_bounds: fb.close_bounds,
                    suffix_end: fb.suffix_end,
                    state: fb.state,
                    lone_close: fb.lone_close,
                    alive: true,
                    head_atom_item: None,
                })
                .collect();
            for settle_fn in settle_fns {
                settle_fn(ctx.text, ctx.holes, &summaries, &mut settled);
            }
            let mut retained = Vec::with_capacity(formed.len());
            for (mut fb, sb) in formed.into_iter().zip(settled) {
                if sb.alive {
                    fb.state = sb.state;
                    if let Some(item_i) = sb.head_atom_item {
                        if let Some(&slot) = atom_aux_slots.get(item_i as usize) {
                            if slot != NONE_LINK {
                                fb.state.aux = slot;
                            }
                        }
                    }
                    fb.lone_close = sb.lone_close;
                    retained.push(fb);
                } else {
                    set_ord_bit(&mut unresolved_bits, sb.open_ord);
                    set_ord_bit(&mut unresolved_bits, sb.close_ord);
                }
            }
            formed = retained;
        }
    }

    // Index confirmed `FormedBracket`s by `open_ord` and `close_ord`, and check whether any
    // formed bracket splits attention scopes on `;`.
    let ord_slots = next_ord as usize;
    let mut formed_at_open: Vec<usize> = if formed.is_empty() {
        Vec::new()
    } else {
        vec![usize::MAX; ord_slots]
    };
    let mut formed_at_close: Vec<usize> = if formed.is_empty() {
        Vec::new()
    } else {
        vec![usize::MAX; ord_slots]
    };
    let mut any_splits_on_semi = false;
    for (idx, fb) in formed.iter().enumerate() {
        let open_pos = fb.open_ord as usize;
        if open_pos < formed_at_open.len() {
            formed_at_open[open_pos] = idx;
        }
        let close_pos = fb.close_ord as usize;
        if close_pos < formed_at_close.len() {
            formed_at_close[close_pos] = idx;
        }
        if !any_splits_on_semi
            && ctx
                .table
                .spec_of(fb.state.rule)
                .and_then(|sp| sp.inline)
                .and_then(|ih| ih.splits_scope_on_semi)
                .is_some_and(|pred| pred(fb.state))
        {
            any_splits_on_semi = true;
        }
        if let Some(ref_fn) = ctx
            .table
            .spec_of(fb.state.rule)
            .and_then(|sp| sp.inline)
            .and_then(|ih| ih.ref_def_of_state)
        {
            if let Some(key) = ref_fn(fb.state, &out.texts) {
                if !out.named_defs.contains(&key) {
                    out.named_defs.push(key);
                }
            }
        }
    }

    // Expand any `unpaired_prefix_len > 0` bracket opener that did not pair as its own rule
    // (e.g. `[^` -> `[` + `^` re-probed through `Phase::Delimiter`) and split `;` when active.
    let host_cur = ctx.text.cursor_in_with_holes(ctx.host, ctx.holes);
    let mut expanded_items: Vec<LexItem> = Vec::with_capacity(items.len() + 2);
    for item in items {
        if let LexItem::BracketOpen {
            ord,
            bounds,
            rule,
            token_flag,
        } = item
        {
            let prefix_len = ctx
                .table
                .spec_of(rule)
                .and_then(|sp| sp.inline)
                .map_or(0, |ih| usize::from(ih.unpaired_prefix_len));
            if prefix_len > 0 && bounds.end > bounds.start + prefix_len {
                let open_idx = formed_at_open
                    .get(ord as usize)
                    .copied()
                    .filter(|&i| i != usize::MAX);
                let paired_as_self = open_idx.is_some_and(|idx| formed[idx].state.rule == rule);
                if !paired_as_self {
                    let mut pcur = ctx.text.cursor_in_with_holes(bounds, ctx.holes);
                    pcur.step(prefix_len);
                    let split_pos = pcur.pos().min(bounds.end);
                    let ket_start = Bounds::new(bounds.start, split_pos);
                    let rem_bounds = Bounds::new(split_pos, bounds.end);
                    if let Some(idx) = open_idx {
                        formed[idx].open_bounds = ket_start;
                    }
                    expanded_items.push(LexItem::BracketOpen {
                        ord,
                        bounds: ket_start,
                        rule,
                        token_flag,
                    });
                    if rem_bounds.start < rem_bounds.end {
                        let rem_item = scan_unpaired_suffix_as_delim(
                            ctx,
                            rem_bounds,
                            &mut next_ord,
                            &mut sink,
                        );
                        expanded_items.push(rem_item);
                    }
                    continue;
                }
            }
        }
        if any_splits_on_semi {
            if let LexItem::PlainText { bounds, .. } = item {
                let mut c = ctx.text.cursor_in_with_holes(bounds, ctx.holes);
                let mut has_semi = false;
                while let Some(b) = c.peek() {
                    if sec_split_mask.has(b) {
                        has_semi = true;
                        break;
                    }
                    c.step(1);
                }
                if has_semi {
                    let prev_slash_at_start = expanded_items
                        .last()
                        .is_some_and(|it| is_plain_or_literal_ending_at(it, bounds.start))
                        && host_cur
                            .prev_pos_before(ctx.host.start, bounds.start)
                            .is_some_and(|(_, b)| esc_mask.has(b));
                    let mut part_start = bounds.start;
                    let mut pcur = ctx.text.cursor_in_with_holes(bounds, ctx.holes);
                    while let Some(b) = pcur.peek() {
                        let p = pcur.pos();
                        if sec_split_mask.has(b) {
                            if part_start < p {
                                let sb = Bounds::new(part_start, p);
                                let lead_slash = part_start == bounds.start && prev_slash_at_start;
                                expanded_items.push(LexItem::PlainText {
                                    bounds: sb,
                                    has_word_space: plain_range_has_word_space(
                                        ctx.text, ctx.holes, sb, lead_slash, esc_mask,
                                    ),
                                });
                            }
                            expanded_items.push(LexItem::PlainText {
                                bounds: Bounds::new(p, p + 1),
                                has_word_space: false,
                            });
                            pcur.step(1);
                            part_start = pcur.pos();
                        } else {
                            pcur.step(1);
                        }
                    }
                    if part_start < bounds.end {
                        let sb = Bounds::new(part_start, bounds.end);
                        let lead_slash = part_start == bounds.start && prev_slash_at_start;
                        expanded_items.push(LexItem::PlainText {
                            bounds: sb,
                            has_word_space: plain_range_has_word_space(
                                ctx.text, ctx.holes, sb, lead_slash, esc_mask,
                            ),
                        });
                    }
                    continue;
                }
            }
        }
        expanded_items.push(item);
    }
    items = expanded_items;

    // Stage B: Confirmed-scope online attention pairing (`SumTree<DelimEntry>`, zero deferred closers!).
    let mut delim_state = if let Some(ahead) = ahead_opt {
        ahead.load_delim_state(ctx.host, ctx.host.start)
    } else {
        DelimState::default()
    };
    let mut scope_depth = 0usize;
    let mut active_scopes: Vec<ActiveScope> = Vec::new();
    let mut popped_delims_from_entry = 0u32;
    let mut local_delims_above_entry = 0u32;
    let mut exposed_delim_mask = 0u32;
    let mut exposed_word_mask = 0u32;
    let mut past_delim_mask = 0u32;
    let mut past_word_mask = 0u32;
    let mut word_broken_since_entry = false;
    let mut saw_word_break = false;

    let mut delim_uses: Vec<DelimUse> = Vec::new();
    let mut next_pair_id = 0usize;

    let mut cur_p_idx = 0usize;
    let mut p_clean_entry = true;
    let mut all_prefix_clean = true;
    let mut p_entry_stack = delim_state.entries.clone();
    let mut p_entry_delims = delim_stats(&p_entry_stack).top_delim_count;
    let mut p_untouched_delims = p_entry_delims;
    let mut p_exposed_delim = 0u32;
    let mut p_exposed_word = 0u32;
    let mut p_past_delim = 0u32;
    let mut p_past_word = 0u32;
    let mut p_word_broken = false;
    let mut p_lead_word_break = false;
    let mut last_item_end = ctx.host.start;

    for item in &items {
        let item_bounds = lex_item_bounds(item);

        if let Some((ref mut sa, wc)) = slice_opt {
            while cur_p_idx + 1 < wc.len().saturating_sub(1)
                && item_bounds.start >= wc[cur_p_idx + 1]
            {
                let seam_pos = wc[cur_p_idx + 1];
                let clean_exit = p_clean_entry && scope_depth == 0 && last_item_end <= seam_pos;
                if clean_exit {
                    let p_popped = p_entry_delims.saturating_sub(p_untouched_delims);
                    let cut_idx = if p_popped == 0 {
                        p_entry_stack.count()
                    } else {
                        delim_prefix_item_count(&p_entry_stack, p_untouched_delims)
                    };
                    let mut p_pushed = delim_state.entries.suffix(cut_idx);
                    if p_lead_word_break {
                        p_pushed = concat_delim(&one_word_break(), &p_pushed);
                    }
                    let d_tr = DelimTransfer {
                        is_non_vacant: true,
                        flow: DelimFlow {
                            popped_delims: p_popped,
                            exposed_delim_close_mask: p_exposed_delim,
                            exposed_word_close_mask: p_exposed_word,
                            past_popped_delim_close_mask: p_past_delim,
                            past_popped_word_close_mask: p_past_word,
                        },
                        pushed: p_pushed,
                        ..DelimTransfer::default()
                    };
                    sa.set_piece_transfers(cur_p_idx, None, Some(d_tr), None);
                } else {
                    all_prefix_clean = false;
                }

                cur_p_idx += 1;
                p_clean_entry = scope_depth == 0 && last_item_end <= seam_pos;
                if p_clean_entry && all_prefix_clean {
                    delim_state = sa.load_delim_state(ctx.host, seam_pos);
                }
                p_entry_stack = delim_state.entries.clone();
                p_entry_delims = delim_stats(&p_entry_stack).top_delim_count;
                p_untouched_delims = p_entry_delims;
                p_exposed_delim = 0;
                p_exposed_word = 0;
                p_past_delim = 0;
                p_past_word = 0;
                p_word_broken = false;
                p_lead_word_break = false;
            }
        }

        let item_owner = if slice_opt.is_some() {
            OwnerId((cur_p_idx + 1) as u64)
        } else {
            ctx.piece_owner
        };

        match item {
            LexItem::PlainText {
                bounds,
                has_word_space,
            } => {
                if bounds.end == bounds.start + 1
                    && ctx
                        .text
                        .byte_at(bounds.start)
                        .is_some_and(|b| sec_split_mask.has(b))
                    && active_scopes
                        .last()
                        .is_some_and(|s| s.splits_on_semi && s.unpaired_bra_depth == 0)
                {
                    delim_state.entries = reset_top_scope(&delim_state.entries);
                    if let Some(top) = active_scopes.last_mut() {
                        top.seen_sec_key = false;
                    }
                }
                if *has_word_space {
                    delim_state.entries = push_idempotent_word_break(&delim_state.entries);
                    saw_word_break = true;
                    if scope_depth == 0 {
                        word_broken_since_entry = true;
                        p_word_broken = true;
                        if delim_stats(&delim_state.entries).top_delim_count == p_untouched_delims {
                            p_lead_word_break = true;
                        }
                    }
                }
            }
            LexItem::MarkerLeaf { has_word_space, .. } => {
                if *has_word_space {
                    delim_state.entries = push_idempotent_word_break(&delim_state.entries);
                    saw_word_break = true;
                    if scope_depth == 0 {
                        word_broken_since_entry = true;
                        p_word_broken = true;
                        if delim_stats(&delim_state.entries).top_delim_count == p_untouched_delims {
                            p_lead_word_break = true;
                        }
                    }
                }
            }
            LexItem::LineBreak { .. } => {
                delim_state.entries = push_idempotent_word_break(&delim_state.entries);
                saw_word_break = true;
                if scope_depth == 0 {
                    word_broken_since_entry = true;
                    p_word_broken = true;
                    if delim_stats(&delim_state.entries).top_delim_count == p_untouched_delims {
                        p_lead_word_break = true;
                    }
                }
            }
            LexItem::Atom {
                has_word_break,
                splits_section_scope,
                ..
            } => {
                if *splits_section_scope
                    && active_scopes.last().is_some_and(|s| {
                        s.splits_on_semi && s.unpaired_bra_depth == 0 && !s.seen_sec_key
                    })
                {
                    delim_state.entries = reset_top_scope(&delim_state.entries);
                    if let Some(top) = active_scopes.last_mut() {
                        top.seen_sec_key = true;
                    }
                }
                if *has_word_break {
                    delim_state.entries = push_idempotent_word_break(&delim_state.entries);
                    saw_word_break = true;
                    if scope_depth == 0 {
                        word_broken_since_entry = true;
                        p_word_broken = true;
                        if delim_stats(&delim_state.entries).top_delim_count == p_untouched_delims {
                            p_lead_word_break = true;
                        }
                    }
                }
            }
            LexItem::BracketOpen { ord, .. } => {
                if let Some(f_idx) = formed_at_open
                    .get(*ord as usize)
                    .copied()
                    .filter(|&i| i != usize::MAX)
                {
                    let f_state = formed[f_idx].state;
                    let splits_on_semi = ctx
                        .table
                        .spec_of(f_state.rule)
                        .and_then(|sp| sp.inline)
                        .and_then(|ih| ih.splits_scope_on_semi)
                        .is_some_and(|pred| pred(f_state));
                    let outer_stack = core::mem::take(&mut delim_state.entries);
                    scope_depth += 1;
                    active_scopes.push(ActiveScope {
                        outer_stack,
                        splits_on_semi,
                        seen_sec_key: false,
                        unpaired_bra_depth: 0,
                    });
                } else if let Some(top) = active_scopes.last_mut() {
                    top.unpaired_bra_depth += 1;
                }
            }
            LexItem::BracketClose { ord, .. } => {
                if let Some(f_idx) = formed_at_close
                    .get(*ord as usize)
                    .copied()
                    .filter(|&i| i != usize::MAX)
                {
                    last_item_end = last_item_end.max(formed[f_idx].suffix_end);
                    let had_wb = delim_stats(&delim_state.entries).has_word_barrier;
                    scope_depth = scope_depth.saturating_sub(1);
                    delim_state.entries = active_scopes
                        .pop()
                        .map_or_else(SumTree::default, |popped| popped.outer_stack);
                    if had_wb {
                        delim_state.entries = push_idempotent_word_break(&delim_state.entries);
                        saw_word_break = true;
                        if scope_depth == 0 {
                            word_broken_since_entry = true;
                            p_word_broken = true;
                            if delim_stats(&delim_state.entries).top_delim_count
                                == p_untouched_delims
                            {
                                p_lead_word_break = true;
                            }
                        }
                    }
                } else if let Some(top) = active_scopes.last_mut() {
                    top.unpaired_bra_depth = top.unpaired_bra_depth.saturating_sub(1);
                }
            }
            LexItem::DelimRun { ord, bounds, token } => {
                let mut rem = bounds.end.saturating_sub(bounds.start);
                let min_take = if (token.flag & DELIM_MIN_TWO) != 0 {
                    2
                } else {
                    1
                };
                if token.can_close && scope_depth == 0 && local_delims_above_entry == 0 {
                    let (want_open, want_word) = delim_close_compat_masks(*token);
                    exposed_delim_mask |= want_open;
                    if !word_broken_since_entry {
                        exposed_word_mask |= want_word;
                    }
                }

                while token.can_close && rem >= min_take {
                    if let Some(matched) = match_delim_closer(&delim_state.entries, *token, rem) {
                        let open = matched.open;
                        let take = matched.take;
                        rem -= take;
                        let open_left = open.rem_len - take;

                        if scope_depth == 0 {
                            let before_count = delim_stats(&matched.before_open).top_delim_count;
                            if before_count < p_untouched_delims {
                                let (want_open, want_word) = delim_close_compat_masks(*token);
                                p_exposed_delim |= want_open;
                                if !p_word_broken {
                                    p_exposed_word |= want_word;
                                }
                                p_untouched_delims = before_count;
                            }
                        }

                        let pair_ahead = if let Some((ref sa, _)) = slice_opt {
                            Some(SpanAhead::of(&**sa))
                        } else {
                            ahead_opt
                        };
                        let pair_state = resolve_delim_pair_state(
                            ctx,
                            pair_ahead,
                            local_ahead,
                            open.token,
                            *token,
                            take,
                            &mut sink,
                        );
                        let pair_id = next_pair_id;
                        next_pair_id += 1;
                        delim_uses.push(DelimUse {
                            delim_ord: open.local_ord,
                            take,
                            is_open: true,
                            pair_id,
                            rule: pair_state.rule,
                            state: pair_state,
                        });
                        delim_uses.push(DelimUse {
                            delim_ord: *ord,
                            take,
                            is_open: false,
                            pair_id,
                            rule: pair_state.rule,
                            state: pair_state,
                        });

                        let mut next_tree = matched.before_open;
                        let touched_piece_entry = scope_depth == 0
                            && delim_stats(&next_tree).top_delim_count < p_entry_delims;
                        if open_left >= min_take && open.token.can_open {
                            next_tree = push_delim(
                                &next_tree,
                                StackDelim {
                                    rem_len: open_left,
                                    ..open
                                },
                            );
                        } else if scope_depth == 0 {
                            if local_delims_above_entry > 0 {
                                local_delims_above_entry -= 1;
                            } else {
                                popped_delims_from_entry += 1;
                            }
                        }
                        if matched.inner_had_word_break {
                            next_tree = push_idempotent_word_break(&next_tree);
                            saw_word_break = true;
                            if scope_depth == 0 {
                                word_broken_since_entry = true;
                                if !touched_piece_entry {
                                    p_word_broken = true;
                                    if delim_stats(&next_tree).top_delim_count == p_untouched_delims
                                    {
                                        p_lead_word_break = true;
                                    }
                                }
                            }
                        }
                        delim_state.entries = next_tree;
                    } else {
                        if scope_depth == 0 {
                            let (want_open, want_word) = delim_close_compat_masks(*token);
                            exposed_delim_mask |= want_open;
                            past_delim_mask |= want_open;
                            if !word_broken_since_entry {
                                exposed_word_mask |= want_word;
                                past_word_mask |= want_word;
                            }
                            p_exposed_delim |= want_open;
                            p_past_delim |= want_open;
                            if !p_word_broken {
                                p_exposed_word |= want_word;
                                p_past_word |= want_word;
                            }
                        }
                        break;
                    }
                }

                if token.can_open && rem >= min_take {
                    delim_state.entries = push_delim(
                        &delim_state.entries,
                        StackDelim {
                            piece_owner: item_owner,
                            local_ord: *ord,
                            rem_len: rem,
                            token: *token,
                        },
                    );
                    if scope_depth == 0 {
                        local_delims_above_entry += 1;
                    }
                }
            }
        }
        last_item_end = last_item_end.max(item_bounds.end);
    }

    // Finalize trailing piece(s) in `slice_opt` after the last `LexItem`.
    if let Some((ref mut sa, wc)) = slice_opt {
        while cur_p_idx < wc.len().saturating_sub(1) {
            let seam_pos = wc[cur_p_idx + 1];
            let clean_exit = p_clean_entry && scope_depth == 0 && last_item_end <= seam_pos;
            if clean_exit {
                let p_popped = p_entry_delims.saturating_sub(p_untouched_delims);
                let cut_idx = if p_popped == 0 {
                    p_entry_stack.count()
                } else {
                    delim_prefix_item_count(&p_entry_stack, p_untouched_delims)
                };
                let mut p_pushed = delim_state.entries.suffix(cut_idx);
                if p_lead_word_break {
                    p_pushed = concat_delim(&one_word_break(), &p_pushed);
                }
                let d_tr = DelimTransfer {
                    is_non_vacant: true,
                    flow: DelimFlow {
                        popped_delims: p_popped,
                        exposed_delim_close_mask: p_exposed_delim,
                        exposed_word_close_mask: p_exposed_word,
                        past_popped_delim_close_mask: p_past_delim,
                        past_popped_word_close_mask: p_past_word,
                    },
                    pushed: p_pushed,
                    ..DelimTransfer::default()
                };
                sa.set_piece_transfers(cur_p_idx, None, Some(d_tr), None);
            } else {
                all_prefix_clean = false;
            }

            cur_p_idx += 1;
            if cur_p_idx < wc.len().saturating_sub(1) {
                p_clean_entry = scope_depth == 0 && last_item_end <= seam_pos;
                if p_clean_entry && all_prefix_clean {
                    delim_state = sa.load_delim_state(ctx.host, seam_pos);
                }
                p_entry_stack = delim_state.entries.clone();
                p_entry_delims = delim_stats(&p_entry_stack).top_delim_count;
                p_untouched_delims = p_entry_delims;
                p_exposed_delim = 0;
                p_exposed_word = 0;
                p_past_delim = 0;
                p_past_word = 0;
                p_lead_word_break = false;
            }
        }
    }

    out.delim_flow = DelimFlow {
        popped_delims: popped_delims_from_entry,
        exposed_delim_close_mask: exposed_delim_mask,
        exposed_word_close_mask: exposed_word_mask,
        past_popped_delim_close_mask: past_delim_mask,
        past_popped_word_close_mask: past_word_mask,
    };
    out.exit_delims = delim_state;

    // Assemble ordered `DraftEvent` stream from Stage A + Stage B pairs, then run Stage C post-text pass.
    let mut uses_per_ord: Vec<Vec<DelimUse>> = if delim_uses.is_empty() {
        Vec::new()
    } else {
        vec![Vec::new(); next_ord as usize]
    };
    for u in delim_uses {
        let idx = u.delim_ord as usize;
        if idx >= uses_per_ord.len() {
            uses_per_ord.resize_with(idx + 1, Vec::new);
        }
        uses_per_ord[idx].push(u);
    }

    for item in items {
        match item {
            LexItem::PlainText { bounds, .. } => {
                out.events.push(DraftEvent::Leaf {
                    bounds,
                    tag: RecTag::CONTENT,
                    flag: 0,
                    rule_or_depth: 0,
                    text_slot: NONE_LINK,
                });
            }
            LexItem::MarkerLeaf {
                bounds,
                tag,
                rule_or_depth,
                ..
            } => {
                out.events.push(DraftEvent::Leaf {
                    bounds,
                    tag,
                    flag: 0,
                    rule_or_depth,
                    text_slot: NONE_LINK,
                });
            }
            LexItem::LineBreak { bounds } => {
                out.events.push(DraftEvent::Leaf {
                    bounds,
                    tag: RecTag::SPACE,
                    flag: 1,
                    rule_or_depth: 0,
                    text_slot: NONE_LINK,
                });
            }
            LexItem::Atom {
                bounds,
                state,
                events,
                ..
            } => {
                out.events.push(DraftEvent::Enter {
                    start: bounds.start,
                    state,
                });
                out.events.extend(events);
                out.events.push(DraftEvent::Exit {
                    end: bounds.end,
                    rule: state.rule,
                });
            }
            LexItem::BracketOpen {
                ord, bounds, rule, ..
            } => {
                if let Some(fb_idx) = formed_at_open
                    .get(ord as usize)
                    .copied()
                    .filter(|&i| i != usize::MAX)
                {
                    let fb = &formed[fb_idx];
                    let open_len = bounds.end.saturating_sub(bounds.start);
                    let take = if fb.open_take == 0 || fb.open_take > open_len {
                        open_len
                    } else {
                        fb.open_take
                    };
                    let pair_open_start = bounds.end - take;
                    if bounds.start < pair_open_start {
                        out.events.push(DraftEvent::Leaf {
                            bounds: Bounds::new(bounds.start, pair_open_start),
                            tag: RecTag::LITERAL,
                            flag: 0,
                            rule_or_depth: rule.0,
                            text_slot: NONE_LINK,
                        });
                    }
                    out.events.push(DraftEvent::Enter {
                        start: pair_open_start,
                        state: fb.state,
                    });
                    if take >= 2 {
                        let mid = if bounds.end.saturating_sub(pair_open_start) == take {
                            pair_open_start + 1
                        } else {
                            let mut oc = ctx.text.cursor_in_with_holes(
                                Bounds::new(pair_open_start, bounds.end),
                                ctx.holes,
                            );
                            oc.step(1);
                            oc.pos()
                        };
                        out.events.push(DraftEvent::Leaf {
                            bounds: Bounds::new(pair_open_start, mid),
                            tag: RecTag::delimiter(MarkRole::Open, MarkState::Paired),
                            flag: if fb.lone_close {
                                super::probe::LONE_DELIM_LEAF
                            } else {
                                0
                            },
                            rule_or_depth: fb.state.rule.0,
                            text_slot: NONE_LINK,
                        });
                        if mid < bounds.end {
                            out.events.push(DraftEvent::Leaf {
                                bounds: Bounds::new(mid, bounds.end),
                                tag: RecTag::delimiter(MarkRole::Inner, MarkState::Paired),
                                flag: 0,
                                rule_or_depth: fb.state.rule.0,
                                text_slot: NONE_LINK,
                            });
                        }
                    } else {
                        out.events.push(DraftEvent::Leaf {
                            bounds: Bounds::new(pair_open_start, bounds.end),
                            tag: RecTag::delimiter(MarkRole::Open, MarkState::Paired),
                            flag: if fb.lone_close {
                                super::probe::LONE_DELIM_LEAF
                            } else {
                                0
                            },
                            rule_or_depth: fb.state.rule.0,
                            text_slot: NONE_LINK,
                        });
                    }
                } else {
                    let state = if has_ord_bit(&unresolved_bits, ord) {
                        MarkState::Unresolved
                    } else {
                        MarkState::Unclosed
                    };
                    out.events.push(DraftEvent::Leaf {
                        bounds,
                        tag: RecTag::delimiter(MarkRole::Open, state),
                        flag: 0,
                        rule_or_depth: rule.0,
                        text_slot: NONE_LINK,
                    });
                }
            }
            LexItem::BracketClose {
                ord, bounds, rule, ..
            } => {
                if let Some(fb_idx) = formed_at_close
                    .get(ord as usize)
                    .copied()
                    .filter(|&i| i != usize::MAX)
                {
                    let fb = &formed[fb_idx];
                    let has_direct_suffix_delim = {
                        let mut depth = 0usize;
                        fb.suffix_events.iter().any(|ev| match ev {
                            DraftEvent::Enter { .. } => {
                                depth += 1;
                                false
                            }
                            DraftEvent::Exit { .. } => {
                                depth = depth.saturating_sub(1);
                                false
                            }
                            DraftEvent::Leaf { tag, .. } => {
                                depth == 0 && tag.as_delimiter().is_some()
                            }
                            DraftEvent::Host(_) => false,
                        })
                    };
                    let role = if has_direct_suffix_delim {
                        MarkRole::Inner
                    } else if fb.lone_close {
                        MarkRole::Open
                    } else {
                        MarkRole::Close
                    };
                    out.events.push(DraftEvent::Leaf {
                        bounds,
                        tag: RecTag::delimiter(role, MarkState::Paired),
                        flag: 1 | if fb.lone_close {
                            super::probe::LONE_DELIM_LEAF
                        } else {
                            0
                        },
                        rule_or_depth: fb.state.rule.0,
                        text_slot: NONE_LINK,
                    });
                    out.events.extend(fb.suffix_events.iter().copied());
                    out.events.push(DraftEvent::Exit {
                        end: fb.suffix_end,
                        rule: fb.state.rule,
                    });
                } else if has_ord_bit(&unclosed_inner_bits, ord) {
                    out.events.push(DraftEvent::Leaf {
                        bounds,
                        tag: RecTag::delimiter(MarkRole::Inner, MarkState::Unclosed),
                        flag: 0,
                        rule_or_depth: rule.0,
                        text_slot: NONE_LINK,
                    });
                } else {
                    let state = if has_ord_bit(&unresolved_bits, ord) {
                        MarkState::Unresolved
                    } else {
                        MarkState::Unmatched
                    };
                    out.events.push(DraftEvent::Leaf {
                        bounds,
                        tag: RecTag::delimiter(MarkRole::Close, state),
                        flag: 0,
                        rule_or_depth: rule.0,
                        text_slot: NONE_LINK,
                    });
                }
            }
            LexItem::DelimRun { ord, bounds, token } => {
                emit_resolved_delim_run(ord, bounds, token, &mut uses_per_ord, &mut out.events);
            }
        }
    }

    trim_inline_whitespace(
        ctx.text,
        ctx.holes,
        (is_root, is_root, false),
        &mut out.events,
    );

    // Stage C: Decoded post-text pass driven by active `Phase::PostText` rules.
    let post_specs = ctx.table.rules_in(Phase::PostText);
    if !post_specs.is_empty() {
        let cross_post_mask = ctx.table.cross_seam_post_mask();
        let all_at_starters = cross_post_mask != ByteMask::NONE
            && post_specs.iter().all(|sp| sp.starts == cross_post_mask);
        if let Some((ref mut sa, wc)) = slice_opt {
            let piece_stats = compute_piece_decoded_email_stats(
                (ctx.text, ctx.table, ctx.holes),
                &[],
                (&out.events, &out.texts, &out.attrs),
                wc,
            );
            for (p_idx, e_stats) in piece_stats.into_iter().enumerate() {
                sa.set_piece_transfers(p_idx, None, None, Some(e_stats));
            }
            let has_starter = !all_at_starters || sa.tree().stats().is_some_and(|s| s.email.has_at);
            if has_starter {
                let mut local_opaque = Vec::new();
                out.email_stats = resolve_post_text(
                    ctx.text,
                    ctx.table,
                    ctx.holes,
                    &mut local_opaque,
                    &mut out.events,
                    &mut out.texts,
                    &out.attrs,
                );
            } else {
                out.email_stats = sa.tree().stats().map(|s| s.email).unwrap_or_default();
            }
        } else {
            let mut local_opaque = Vec::new();
            out.email_stats = resolve_post_text(
                ctx.text,
                ctx.table,
                ctx.holes,
                &mut local_opaque,
                &mut out.events,
                &mut out.texts,
                &out.attrs,
            );
        }
    }

    let _ = formed.first().map(|f| (f.open_bounds, f.close_bounds));
    (out, saw_word_break)
}

#[inline]
fn is_bare_eol_leaf(ev: &DraftEvent) -> bool {
    matches!(
        *ev,
        DraftEvent::Leaf {
            tag: RecTag::SPACE,
            flag: 1,
            rule_or_depth: 0,
            ..
        }
    )
}

#[inline]
fn is_any_eol_before(events: &[DraftEvent], idx: usize) -> bool {
    if idx == 0 {
        return false;
    }
    match events[idx - 1] {
        DraftEvent::Leaf {
            tag: RecTag::SPACE,
            flag: 1,
            ..
        } => true,
        DraftEvent::Exit { .. } if idx >= 2 => matches!(
            events[idx - 2],
            DraftEvent::Leaf {
                tag: RecTag::SPACE,
                flag: 1,
                ..
            }
        ),
        _ => false,
    }
}

/// Splits leading and trailing horizontal whitespace (`' ' | '\t'`) on plain-text leaves at
/// host boundaries (`flag = 2`) and before line endings (`flag = 4`) into `RecTag::SPACE` leaves.
fn trim_inline_whitespace(
    store: &TextStore,
    holes: HoleSlice<'_>,
    (trim_first_start, trim_last_end, trim_last_is_eol): (bool, bool, bool),
    events: &mut Vec<DraftEvent>,
) {
    if events.is_empty() {
        return;
    }
    let len = events.len();
    let mut out = Vec::with_capacity(len + 4);
    for idx in 0..len {
        let ev = events[idx];
        if let DraftEvent::Leaf {
            bounds,
            tag: RecTag::CONTENT,
            flag: 0,
            rule_or_depth: 0,
            text_slot: NONE_LINK,
        } = ev
        {
            let trim_start = (trim_first_start && idx == 0) || is_any_eol_before(events, idx);
            let before_eol = (idx + 1 < len && is_bare_eol_leaf(&events[idx + 1]))
                || (trim_last_is_eol && idx + 1 == len);
            let trim_end = before_eol || (trim_last_end && idx + 1 == len);
            let end_flag = if before_eol {
                super::probe::LINE_TAIL_SPACE_LEAF
            } else {
                2
            };
            if trim_start || trim_end {
                let mut cur = store.cursor_in_with_holes(bounds, holes);
                let actual_start = cur.pos().min(bounds.end);
                let mut content_end = bounds.end;
                if trim_end {
                    while content_end > actual_start
                        && matches!(store.byte_at(content_end - 1), Some(b' ' | b'\t'))
                    {
                        content_end -= 1;
                    }
                    if content_end <= actual_start {
                        if actual_start < bounds.end {
                            out.push(DraftEvent::Leaf {
                                bounds: Bounds::new(actual_start, bounds.end),
                                tag: RecTag::SPACE,
                                flag: if trim_start { 2 } else { end_flag },
                                rule_or_depth: 0,
                                text_slot: NONE_LINK,
                            });
                        }
                        continue;
                    }
                }
                let mut content_start = actual_start;
                if trim_start {
                    while cur.pos() < content_end && matches!(cur.peek(), Some(b' ' | b'\t')) {
                        cur.step(1);
                    }
                    content_start = cur.pos().min(content_end);
                    if content_start >= content_end {
                        if actual_start < content_end {
                            out.push(DraftEvent::Leaf {
                                bounds: Bounds::new(actual_start, content_end),
                                tag: RecTag::SPACE,
                                flag: 2,
                                rule_or_depth: 0,
                                text_slot: NONE_LINK,
                            });
                        }
                        if content_end < bounds.end {
                            out.push(DraftEvent::Leaf {
                                bounds: Bounds::new(content_end, bounds.end),
                                tag: RecTag::SPACE,
                                flag: end_flag,
                                rule_or_depth: 0,
                                text_slot: NONE_LINK,
                            });
                        }
                        continue;
                    }
                    if actual_start < content_start {
                        out.push(DraftEvent::Leaf {
                            bounds: Bounds::new(actual_start, content_start),
                            tag: RecTag::SPACE,
                            flag: 2,
                            rule_or_depth: 0,
                            text_slot: NONE_LINK,
                        });
                    }
                }
                if content_start < content_end {
                    out.push(DraftEvent::Leaf {
                        bounds: Bounds::new(content_start, content_end),
                        tag: RecTag::CONTENT,
                        flag: 0,
                        rule_or_depth: 0,
                        text_slot: NONE_LINK,
                    });
                }
                if content_end < bounds.end {
                    out.push(DraftEvent::Leaf {
                        bounds: Bounds::new(content_end, bounds.end),
                        tag: RecTag::SPACE,
                        flag: end_flag,
                        rule_or_depth: 0,
                        text_slot: NONE_LINK,
                    });
                }
                continue;
            }
        }
        out.push(ev);
    }
    *events = out;
}

#[inline]
fn state_post_text_mode(table: &PhaseTable, state: ElemState) -> PostTextMode {
    table
        .spec_of(state.rule)
        .and_then(|sp| sp.inline)
        .map_or(PostTextMode::Opaque, |ih| (ih.post_text_mode)(state))
}

#[inline]
fn is_decoded_inline_rule(table: &PhaseTable, rule: RuleId) -> bool {
    table
        .spec_of(rule)
        .and_then(|sp| sp.inline)
        .is_some_and(|ih| ih.decode_for_post_text.is_some())
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy)]
struct DecodedEmailShape {
    can_lead: bool,
    can_tail: bool,
    has_decoded: bool,
    veils_prev: bool,
    veils_next: bool,
    is_mid: bool,
}

fn lex_decoded_email_shape(table: &PhaseTable, lx: &PieceInlineLex) -> DecodedEmailShape {
    let veils_prev = lx.lead_veiled_events.iter().any(
        |ev| matches!(ev, DraftEvent::Exit { rule, .. } if is_decoded_inline_rule(table, *rule)),
    );
    let veils_next = lx.tail_veiled_events.iter().any(|ev| {
        matches!(
            ev,
            DraftEvent::Enter { state, .. }
                if state_post_text_mode(table, *state) == PostTextMode::DecodedInline
        )
    });
    let is_mid = lx.is_veiled_middle
        && lx
            .veiled_mid_rule
            .is_some_and(|r| is_decoded_inline_rule(table, r));
    let can_lead = veils_prev
        || matches!(
            lx.items.first(),
            Some(RelLexItem::Atom { rel, state, .. })
                if rel.start == 0
                    && state_post_text_mode(table, *state) == PostTextMode::DecodedInline
        )
        || (lx.items.is_empty()
            && matches!(
                lx.tail_veiled_events.first(),
                Some(DraftEvent::Enter { start: 0, state })
                    if state_post_text_mode(table, *state) == PostTextMode::DecodedInline
            ));
    let can_tail = veils_next
        || matches!(
            lx.items.last(),
            Some(RelLexItem::Atom { rel, state, .. })
                if rel.end == lx.piece_len
                    && state_post_text_mode(table, *state) == PostTextMode::DecodedInline
        )
        || (lx.items.is_empty()
            && matches!(
                lx.lead_veiled_events.last(),
                Some(DraftEvent::Exit { end, rule })
                    if *end == lx.piece_len && is_decoded_inline_rule(table, *rule)
            ));
    let has_decoded = veils_prev
        || veils_next
        || is_mid
        || lx.items.iter().any(|it| {
            matches!(
                it,
                RelLexItem::Atom { state, .. }
                    if state_post_text_mode(table, *state) == PostTextMode::DecodedInline
            )
        });
    DecodedEmailShape {
        can_lead,
        can_tail,
        has_decoded,
        veils_prev,
        veils_next,
        is_mid,
    }
}

fn compute_piece_decoded_email_stats(
    (store, table, holes): (&TextStore, &PhaseTable, HoleSlice<'_>),
    init_opaque: &[(RuleId, PostTextMode, bool)],
    (events, texts, attrs): (&[DraftEvent], &[Box<str>], &[Attributes]),
    work_cuts: &[usize],
) -> Vec<EmailStats> {
    let piece_count = work_cuts.len().saturating_sub(1);
    let mut per_piece = vec![
        EmailStats {
            all_email_chars: true,
            ..EmailStats::default()
        };
        piece_count
    ];
    if piece_count == 0 {
        return per_piece;
    }

    let piece_of = |offset: usize| -> usize {
        let idx = work_cuts.partition_point(|&c| c <= offset);
        idx.saturating_sub(1).min(piece_count - 1)
    };

    let temp_aux = TapeAux {
        states: Box::new([]),
        mates: Box::new([]),
        texts: texts.to_vec().into_boxed_slice(),
        attrs: attrs.to_vec().into_boxed_slice(),
    };

    let mut opaque_depth = init_opaque.iter().filter(|&&(_, _, o)| o).count();
    let mut opaque_stack: Vec<(RuleId, PostTextMode, bool)> = init_opaque.to_vec();
    let mut idx = 0usize;

    while idx < events.len() {
        if step_opaque_event(table, &mut opaque_stack, &mut opaque_depth, &events[idx]) {
            let ev_pos = match &events[idx] {
                DraftEvent::Enter { start, .. } => *start,
                DraftEvent::Exit { end, .. } => end.saturating_sub(1),
                DraftEvent::Leaf { bounds, .. } => bounds.start,
                DraftEvent::Host(h) => h.bounds.start,
            };
            let p_idx = piece_of(ev_pos);
            per_piece[p_idx] = per_piece[p_idx].combine(EmailStats::NON_EMAIL_WALL);
            idx += 1;
            continue;
        }

        if opaque_depth == 0 {
            if let Some((pieces, decoded, next_idx)) =
                collect_post_text_run(store, table, holes, events, &temp_aux, idx)
            {
                for (k, ep) in pieces.iter().enumerate() {
                    let dec_end = pieces.get(k + 1).map_or(decoded.len(), |n| n.decoded_start);
                    let p_idx = piece_of(ep.bounds.start);
                    let chunk_stats = EmailStats::from_decoded(&decoded[ep.decoded_start..dec_end]);
                    per_piece[p_idx] = per_piece[p_idx].combine(chunk_stats);
                }
                idx = next_idx;
                continue;
            }
        }

        let ev_pos = match &events[idx] {
            DraftEvent::Enter { start, .. } => *start,
            DraftEvent::Exit { end, .. } => end.saturating_sub(1),
            DraftEvent::Leaf { bounds, .. } => bounds.start,
            DraftEvent::Host(h) => h.bounds.start,
        };
        let p_idx = piece_of(ev_pos);
        per_piece[p_idx] = per_piece[p_idx].combine(EmailStats::NON_EMAIL_WALL);
        idx += 1;
    }

    per_piece
}

fn resolve_delim_pair_state(
    ctx: &InlineCtx<'_>,
    ahead_opt: Option<SpanAhead<'_>>,
    local_ahead: &StoreAhead<'_>,
    open_tok: PairToken,
    close_tok: PairToken,
    take: usize,
    sink: &mut InlineSink,
) -> ElemState {
    if let Some(spec) = ctx.table.spec_of(open_tok.rule) {
        if let Some(hooks) = spec.inline {
            if let Some(pair_fn) = hooks.pair {
                sink.clear();
                let ahead = ahead_opt.unwrap_or_else(|| SpanAhead::of(local_ahead));
                let mut open_in = open_tok;
                let mut close_in = close_tok;
                open_in.run_len = take;
                close_in.run_len = take;
                let end_bounds = Bounds::new(ctx.host.end, ctx.host.end);
                let mut check = PairCheck {
                    features: ctx.table.features_mask(),
                    table_opt: Some(ctx.table),
                    cursor: ctx.text.cursor_in_with_holes(end_bounds, ctx.holes),
                    open_cursor: ctx.text.cursor_in_with_holes(end_bounds, ctx.holes),
                    host_bounds: ctx.host,
                    open_bounds: None,
                    close_bounds: end_bounds,
                    has_inner_link: false,
                    inner_span: BraSpan::VACANT,
                    piece_start: ctx.host.end,
                    ahead,
                    defs: ctx.defs,
                    sink,
                };
                if let PairVerdict::Paired { state, .. } = pair_fn(&mut check, open_in, close_in) {
                    return state;
                }
            }
        }
    }
    ElemState {
        rule: open_tok.rule,
        flag: u16::try_from(take).unwrap_or(1),
        word_a: u32::from(open_tok.group),
        word_b: 0,
        aux: NONE_LINK,
    }
}

fn emit_resolved_delim_run(
    ord: u32,
    bounds: Bounds,
    token: PairToken,
    uses_per_ord: &mut [Vec<DelimUse>],
    out: &mut Vec<DraftEvent>,
) {
    let ord_idx = ord as usize;
    let uses_opt = if ord_idx < uses_per_ord.len() && !uses_per_ord[ord_idx].is_empty() {
        Some(core::mem::take(&mut uses_per_ord[ord_idx]))
    } else {
        None
    };
    let Some(mut uses) = uses_opt else {
        emit_leftover_delim(bounds, token, out);
        return;
    };

    let mut closers: Vec<DelimUse> = uses.iter().copied().filter(|u| !u.is_open).collect();
    let mut openers: Vec<DelimUse> = uses.drain(..).filter(|u| u.is_open).collect();
    closers.sort_by_key(|u| u.pair_id);
    openers.sort_by_key(|b| core::cmp::Reverse(b.pair_id));

    let mut left_pos = bounds.start;
    for c in closers {
        let end = (left_pos + c.take).min(bounds.end);
        out.push(DraftEvent::Leaf {
            bounds: Bounds::new(left_pos, end),
            tag: RecTag::delimiter(MarkRole::Close, MarkState::Paired),
            flag: 0,
            rule_or_depth: c.rule.0,
            text_slot: NONE_LINK,
        });
        out.push(DraftEvent::Exit { end, rule: c.rule });
        left_pos = end;
    }

    let total_open_take: usize = openers.iter().map(|o| o.take).sum();
    let open_start = bounds.end.saturating_sub(total_open_take).max(left_pos);
    if left_pos < open_start {
        emit_leftover_delim(Bounds::new(left_pos, open_start), token, out);
    }

    let mut cur_open = open_start;
    for o in openers {
        let end = (cur_open + o.take).min(bounds.end);
        out.push(DraftEvent::Enter {
            start: cur_open,
            state: o.state,
        });
        out.push(DraftEvent::Leaf {
            bounds: Bounds::new(cur_open, end),
            tag: RecTag::delimiter(MarkRole::Open, MarkState::Paired),
            flag: 0,
            rule_or_depth: o.rule.0,
            text_slot: NONE_LINK,
        });
        cur_open = end;
    }
}

fn emit_leftover_delim(bounds: Bounds, token: PairToken, out: &mut Vec<DraftEvent>) {
    emit_leftover_delim_ext(
        bounds,
        token,
        bounds.end.saturating_sub(bounds.start),
        false,
        out,
    );
}

fn emit_leftover_delim_ext(
    bounds: Bounds,
    token: PairToken,
    eff_rem: usize,
    split_cont: bool,
    out: &mut Vec<DraftEvent>,
) {
    if bounds.start >= bounds.end {
        return;
    }
    let min_take = if (token.flag & DELIM_MIN_TWO) != 0 {
        2
    } else {
        1
    };
    let tag = if eff_rem >= min_take && token.can_open {
        RecTag::delimiter(MarkRole::Open, MarkState::Unclosed)
    } else if eff_rem >= min_take && token.can_close {
        RecTag::delimiter(MarkRole::Close, MarkState::Unmatched)
    } else {
        RecTag::LITERAL
    };
    let leaf_flag = if split_cont {
        super::probe::SPLIT_CONT_LEAF
    } else {
        0
    };
    out.push(DraftEvent::Leaf {
        bounds,
        tag,
        flag: leaf_flag,
        rule_or_depth: token.rule.0,
        text_slot: NONE_LINK,
    });
}

#[inline]
fn shift_aux_slot(aux: u32, text_base: u32, attr_base: u32) -> u32 {
    if aux == NONE_LINK {
        NONE_LINK
    } else if (aux & (1u32 << 31)) != 0 {
        let raw = aux & !(1u32 << 31);
        (1u32 << 31) | (attr_base + raw)
    } else {
        aux + text_base
    }
}

#[allow(clippy::cast_possible_truncation)]
fn remap_sink_slots(
    outer_state: &mut ElemState,
    sink: &mut InlineSink,
    out_texts: &mut Vec<Box<str>>,
    out_attrs: &mut Vec<Attributes>,
) -> Vec<DraftEvent> {
    let text_base = out_texts.len() as u32;
    let attr_base = out_attrs.len() as u32;
    out_texts.append(&mut sink.texts);
    out_attrs.append(&mut sink.attrs);
    outer_state.aux = shift_aux_slot(outer_state.aux, text_base, attr_base);

    let mut mapped = core::mem::take(&mut sink.events);
    for ev in &mut mapped {
        match ev {
            DraftEvent::Enter { state, .. } => {
                state.aux = shift_aux_slot(state.aux, text_base, attr_base);
            }
            DraftEvent::Leaf { text_slot, .. } if *text_slot != NONE_LINK => {
                *text_slot += text_base;
            }
            _ => {}
        }
    }
    mapped
}

fn plain_range_has_word_space(
    store: &TextStore,
    holes: HoleSlice<'_>,
    bounds: Bounds,
    prev_slash_at_start: bool,
    esc_mask: ByteMask,
) -> bool {
    plain_has_word_space_cur(
        store.cursor_in_with_holes(bounds, holes),
        bounds.end,
        prev_slash_at_start,
        esc_mask,
    )
}

#[derive(Clone, Debug)]
struct PostTextPiece {
    event_start: usize,
    event_end: usize,
    bounds: Bounds,
    decoded_start: usize,
    is_plain_data: bool,
}

fn reset_top_scope(tree: &SumTree<DelimEntry>) -> SumTree<DelimEntry> {
    if delim_stats(tree).has_word_barrier {
        one_word_break()
    } else {
        SumTree::default()
    }
}

fn step_opaque_event(
    table: &PhaseTable,
    opaque_stack: &mut Vec<(RuleId, PostTextMode, bool)>,
    opaque_depth: &mut usize,
    ev: &DraftEvent,
) -> bool {
    match ev {
        DraftEvent::Enter { state, .. } => {
            let mode = state_post_text_mode(table, *state);
            if mode != PostTextMode::DecodedInline {
                let is_opaque = mode == PostTextMode::Opaque;
                if is_opaque {
                    *opaque_depth += 1;
                }
                opaque_stack.push((state.rule, mode, is_opaque));
                return true;
            }
        }
        DraftEvent::Exit { rule, .. } if !is_decoded_inline_rule(table, *rule) => {
            let popped = if opaque_stack.last().is_some_and(|(r, _, _)| r == rule) {
                opaque_stack.pop()
            } else {
                opaque_stack
                    .iter()
                    .rposition(|(r, _, _)| r == rule)
                    .map(|pos| opaque_stack.remove(pos))
            };
            if let Some((_, _, true)) = popped {
                *opaque_depth = opaque_depth.saturating_sub(1);
            }
            return true;
        }
        DraftEvent::Leaf {
            tag,
            flag,
            rule_or_depth,
            ..
        } if tag.as_delimiter().is_some_and(|(role, st)| {
            st == MarkState::Paired && (*flag == 1 || role == MarkRole::Close)
        }) && opaque_stack.last().is_some_and(|(r, mode, _)| {
            r.0 == *rule_or_depth && *mode == PostTextMode::OpaqueAfterInner
        }) =>
        {
            if let Some((_, _, ref mut was_opaque)) = opaque_stack.last_mut() {
                if !*was_opaque {
                    *was_opaque = true;
                    *opaque_depth += 1;
                }
            }
            return true;
        }
        _ => {}
    }
    false
}

fn advance_opaque_stack(
    table: &PhaseTable,
    opaque_stack: &mut Vec<(RuleId, PostTextMode, bool)>,
    events: &[DraftEvent],
) {
    let mut opaque_depth = opaque_stack.iter().filter(|&&(_, _, o)| o).count();
    for ev in events {
        let _ = step_opaque_event(table, opaque_stack, &mut opaque_depth, ev);
    }
}

/// Decodes post-Stage-B data and [`PostTextMode::DecodedInline`] runs outside opaque constructs,
/// computes [`EmailStats`], and dispatches active `Phase::PostText` [`super::probe::InlineHooks::scan_post_text`]
/// callbacks in topological order.
#[allow(clippy::cast_possible_truncation)]
fn resolve_post_text(
    store: &TextStore,
    table: &PhaseTable,
    holes: HoleSlice<'_>,
    opaque_stack: &mut Vec<(RuleId, PostTextMode, bool)>,
    events: &mut Vec<DraftEvent>,
    out_texts: &mut Vec<Box<str>>,
    attrs: &[Attributes],
) -> EmailStats {
    let temp_aux = TapeAux {
        states: Box::new([]),
        mates: Box::new([]),
        texts: out_texts.clone().into_boxed_slice(),
        attrs: attrs.to_vec().into_boxed_slice(),
    };

    let cross_post_mask = table.cross_seam_post_mask();
    let post_specs = table.rules_in(Phase::PostText);
    let features = table.features_mask();

    let mut stats = EmailStats {
        all_email_chars: true,
        ..EmailStats::default()
    };
    let mut out: Vec<DraftEvent> = Vec::with_capacity(events.len());
    let mut opaque_depth = opaque_stack.iter().filter(|&&(_, _, o)| o).count();
    let mut hits: Vec<(RuleId, PostTextHit)> = Vec::new();
    let mut rule_hits: Vec<PostTextHit> = Vec::new();
    let mut idx = 0usize;

    while idx < events.len() {
        if step_opaque_event(table, opaque_stack, &mut opaque_depth, &events[idx]) {
            stats = stats.combine(EmailStats::NON_EMAIL_WALL);
            out.push(events[idx]);
            idx += 1;
            continue;
        }

        if opaque_depth == 0 {
            if let Some((pieces, decoded, next_idx)) =
                collect_post_text_run(store, table, holes, events, &temp_aux, idx)
            {
                let run_stats = EmailStats::from_decoded(&decoded);
                stats = stats.combine(run_stats);
                hits.clear();
                for spec in post_specs {
                    let Some(scan_fn) = spec.inline.and_then(|ih| ih.scan_post_text) else {
                        continue;
                    };
                    let can_match =
                        if cross_post_mask != ByteMask::NONE && spec.starts == cross_post_mask {
                            run_stats.has_at
                        } else {
                            decoded.iter().any(|&b| spec.starts.has(b))
                        };
                    if !can_match {
                        continue;
                    }
                    rule_hits.clear();
                    scan_fn(features, &decoded, &mut rule_hits);
                    for hit in rule_hits.drain(..) {
                        if hit.decoded_bounds.start < hit.decoded_bounds.end
                            && hit.decoded_bounds.end <= decoded.len()
                            && !hits.iter().any(|(_, prev)| {
                                hit.decoded_bounds.start < prev.decoded_bounds.end
                                    && prev.decoded_bounds.start < hit.decoded_bounds.end
                            })
                        {
                            hits.push((spec.id, hit));
                        }
                    }
                }
                if !hits.is_empty() {
                    hits.sort_by_key(|(_, h)| h.decoded_bounds.start);
                    splice_post_text_hits(
                        (store, holes),
                        events,
                        out_texts,
                        &pieces,
                        &decoded,
                        &hits,
                        &mut out,
                    );
                    idx = next_idx;
                    continue;
                }
                out.extend_from_slice(&events[idx..next_idx]);
                idx = next_idx;
                continue;
            }
        }

        stats = stats.combine(EmailStats::NON_EMAIL_WALL);
        out.push(events[idx]);
        idx += 1;
    }

    *events = out;
    stats
}

fn collect_post_text_run(
    store: &TextStore,
    table: &PhaseTable,
    holes: HoleSlice<'_>,
    events: &[DraftEvent],
    aux: &TapeAux,
    start_idx: usize,
) -> Option<(Vec<PostTextPiece>, Vec<u8>, usize)> {
    let doc_len = store.len_bytes();
    let mut read_cur: Option<RopeCursor<'_>> = None;
    let mut pieces = Vec::new();
    let mut decoded = Vec::new();
    let mut idx = start_idx;

    while idx < events.len() {
        match &events[idx] {
            DraftEvent::Leaf {
                bounds,
                tag,
                text_slot,
                ..
            } => {
                let is_data = *tag == RecTag::CONTENT
                    || *tag == RecTag::LITERAL
                    || tag
                        .as_delimiter()
                        .is_some_and(|(_, st)| st != MarkState::Paired);
                if !is_data {
                    break;
                }
                let dec_at = decoded.len();
                if *text_slot == NONE_LINK {
                    let cur = match read_cur {
                        Some(ref mut c) if bounds.start >= c.pos() => c,
                        _ => read_cur.insert(
                            store.cursor_in_with_holes(Bounds::new(bounds.start, doc_len), holes),
                        ),
                    };
                    cur.advance_to(bounds.start);
                    cur.read_into(*bounds, &mut decoded);
                    pieces.push(PostTextPiece {
                        event_start: idx,
                        event_end: idx + 1,
                        bounds: *bounds,
                        decoded_start: dec_at,
                        is_plain_data: true,
                    });
                } else {
                    if let Some(val) = aux.texts.get(*text_slot as usize) {
                        decoded.extend_from_slice(val.as_bytes());
                    }
                    pieces.push(PostTextPiece {
                        event_start: idx,
                        event_end: idx + 1,
                        bounds: *bounds,
                        decoded_start: dec_at,
                        is_plain_data: false,
                    });
                }
                idx += 1;
            }
            DraftEvent::Enter { state, .. }
                if state_post_text_mode(table, *state) == PostTextMode::DecodedInline =>
            {
                let Some(decode_fn) = table
                    .spec_of(state.rule)
                    .and_then(|sp| sp.inline)
                    .and_then(|ih| ih.decode_for_post_text)
                else {
                    break;
                };
                let rule = state.rule;
                let mut close_idx = idx + 1;
                let mut span_start = usize::MAX;
                let mut span_end = 0usize;
                while close_idx < events.len() {
                    match &events[close_idx] {
                        DraftEvent::Leaf { bounds, .. } => {
                            span_start = span_start.min(bounds.start);
                            span_end = span_end.max(bounds.end);
                        }
                        DraftEvent::Exit { rule: r, end } if *r == rule => {
                            span_end = span_end.max(*end);
                            break;
                        }
                        _ => {}
                    }
                    close_idx += 1;
                }
                if close_idx >= events.len() || span_start > span_end {
                    break;
                }
                let dec_at = decoded.len();
                let bounds = Bounds::new(span_start, span_end);
                decode_fn(store, aux, *state, bounds, &mut decoded);
                pieces.push(PostTextPiece {
                    event_start: idx,
                    event_end: close_idx + 1,
                    bounds,
                    decoded_start: dec_at,
                    is_plain_data: false,
                });
                idx = close_idx + 1;
            }
            _ => break,
        }
    }

    if pieces.is_empty() {
        None
    } else {
        Some((pieces, decoded, idx))
    }
}

#[allow(clippy::cast_possible_truncation)]
fn splice_post_text_hits(
    (store, holes): (&TextStore, HoleSlice<'_>),
    events: &[DraftEvent],
    out_texts: &mut Vec<Box<str>>,
    pieces: &[PostTextPiece],
    decoded: &[u8],
    hits: &[(RuleId, PostTextHit)],
    out: &mut Vec<DraftEvent>,
) {
    let mut owner_of = vec![0usize; decoded.len()];
    for (p_idx, p) in pieces.iter().enumerate() {
        let next_dec = pieces
            .get(p_idx + 1)
            .map_or(decoded.len(), |n| n.decoded_start);
        for slot in &mut owner_of[p.decoded_start..next_dec] {
            *slot = p_idx;
        }
    }

    let map_rel = |bounds: Bounds, rel: usize| -> usize {
        let mut cur = store.cursor_in_with_holes(bounds, holes);
        cur.step(rel);
        cur.pos()
    };

    let mut cuts: Vec<(usize, bool, RuleId, u16, u32)> = Vec::with_capacity(hits.len() * 2);
    for (hit_rule, hit) in hits {
        let dec_start = hit.decoded_bounds.start;
        let dec_end = hit.decoded_bounds.end;
        let head = &pieces[owner_of[dec_start]];
        let tail = &pieces[owner_of[dec_end - 1]];
        let src_from = if head.is_plain_data {
            map_rel(head.bounds, dec_start - head.decoded_start)
        } else {
            head.bounds.start
        };
        let src_to = if tail.is_plain_data {
            map_rel(tail.bounds, dec_end - tail.decoded_start)
        } else {
            tail.bounds.end
        };
        let aux_slot = if let Some(ref text) = hit.aux_text {
            let slot = out_texts.len() as u32;
            out_texts.push(text.clone());
            slot
        } else {
            NONE_LINK
        };
        cuts.push((src_from, true, *hit_rule, hit.flag, aux_slot));
        cuts.push((src_to, false, *hit_rule, hit.flag, aux_slot));
    }

    let mut cut_idx = 0usize;
    let mut open_posts = 0usize;

    for piece in pieces {
        let mut cur_src = piece.bounds.start;
        while cut_idx < cuts.len() && cuts[cut_idx].0 <= piece.bounds.end {
            let (place, is_enter, hit_rule, hit_flag, aux_slot) = cuts[cut_idx];
            if !is_enter && place > cur_src && piece.is_plain_data && place <= piece.bounds.end {
                out.push(DraftEvent::Leaf {
                    bounds: Bounds::new(cur_src, place),
                    tag: RecTag::CONTENT,
                    flag: 0,
                    rule_or_depth: 0,
                    text_slot: NONE_LINK,
                });
                cur_src = place;
            } else if is_enter && place > cur_src && piece.is_plain_data {
                let prior_ev = &events[piece.event_start];
                if let DraftEvent::Leaf {
                    tag,
                    flag,
                    rule_or_depth,
                    ..
                } = *prior_ev
                {
                    let emit_tag = if open_posts > 0 { RecTag::CONTENT } else { tag };
                    out.push(DraftEvent::Leaf {
                        bounds: Bounds::new(cur_src, place),
                        tag: emit_tag,
                        flag,
                        rule_or_depth,
                        text_slot: NONE_LINK,
                    });
                }
                cur_src = place;
            }
            if !is_enter && !piece.is_plain_data && place == piece.bounds.end && cur_src < place {
                out.extend_from_slice(&events[piece.event_start..piece.event_end]);
                cur_src = place;
            }
            if is_enter && place == piece.bounds.end {
                break;
            }
            if is_enter {
                open_posts += 1;
                out.push(DraftEvent::Enter {
                    start: place,
                    state: ElemState {
                        rule: hit_rule,
                        flag: hit_flag,
                        word_a: 0,
                        word_b: 0,
                        aux: aux_slot,
                    },
                });
            } else {
                open_posts = open_posts.saturating_sub(1);
                out.push(DraftEvent::Exit {
                    end: place,
                    rule: hit_rule,
                });
            }
            cut_idx += 1;
        }

        if cur_src < piece.bounds.end {
            if piece.is_plain_data {
                let prior_ev = &events[piece.event_start];
                if let DraftEvent::Leaf {
                    tag,
                    flag,
                    rule_or_depth,
                    ..
                } = *prior_ev
                {
                    let emit_tag = if open_posts > 0 { RecTag::CONTENT } else { tag };
                    out.push(DraftEvent::Leaf {
                        bounds: Bounds::new(cur_src, piece.bounds.end),
                        tag: emit_tag,
                        flag,
                        rule_or_depth,
                        text_slot: NONE_LINK,
                    });
                }
            } else {
                out.extend_from_slice(&events[piece.event_start..piece.event_end]);
            }
        }
    }

    while cut_idx < cuts.len() {
        let (place, is_enter, hit_rule, hit_flag, aux_slot) = cuts[cut_idx];
        if is_enter {
            out.push(DraftEvent::Enter {
                start: place,
                state: ElemState {
                    rule: hit_rule,
                    flag: hit_flag,
                    word_a: 0,
                    word_b: 0,
                    aux: aux_slot,
                },
            });
        } else {
            out.push(DraftEvent::Exit {
                end: place,
                rule: hit_rule,
            });
        }
        cut_idx += 1;
    }
}

const fn lex_item_bounds(item: &LexItem) -> Bounds {
    match item {
        LexItem::PlainText { bounds, .. }
        | LexItem::MarkerLeaf { bounds, .. }
        | LexItem::LineBreak { bounds, .. }
        | LexItem::Atom { bounds, .. }
        | LexItem::BracketOpen { bounds, .. }
        | LexItem::BracketClose { bounds, .. }
        | LexItem::DelimRun { bounds, .. } => *bounds,
    }
}

/// Coordinate-free classification of balanced non-construct brackets and link walls
/// for `Snapshot::unresolved_*` (`L4`/`L5`), computed without construct `RuleId`s.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BareMark {
    Open {
        plain: bool,
        embed: bool,
        link: bool,
        caret: bool,
    },
    Close,
    NoteOpen,
    NoteClose,
    Link,
}

/// Piece-relative bare-bracket record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BareSpan {
    pub rel: Bounds,
    pub mark: BareMark,
}

/// Symmetric cross-piece pair identity shared by both endpoints of a cross-piece delimiter pair.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CrossPairId {
    Veiled(u16),
    Bracket {
        open_ord: u32,
        close_ord: u32,
    },
    Delim {
        open_ord: u32,
        close_ord: u32,
        close_sub: u32,
    },
}

/// Cross-piece paired delimiter partner descriptor (`local_tok_ord` among paired inline
/// delimiters of this piece <-> `(far_owner, !is_open, pair_id)`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CrossPeer {
    pub local_tok_ord: u32,
    pub far_owner: OwnerId,
    pub is_open: bool,
    pub pair_id: CrossPairId,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RelLexItem {
    PlainText {
        rel: Bounds,
        has_word_space: bool,
    },
    MarkerLeaf {
        rel: Bounds,
        tag: RecTag,
        flag: u8,
        rule_or_depth: u16,
        has_word_space: bool,
    },
    LineBreak {
        rel: Bounds,
    },
    Atom {
        rel: Bounds,
        state: ElemState,
        rel_events: Vec<DraftEvent>,
        has_word_break: bool,
        splits_section_scope: bool,
    },
    BracketOpen {
        ord: u32,
        rel: Bounds,
        rule: RuleId,
        token: PairToken,
    },
    BracketClose {
        ord: u32,
        rel: Bounds,
        rule: RuleId,
    },
    DelimRun {
        ord: u32,
        rel: Bounds,
        token: PairToken,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RelFormedBra {
    pub open_ord: u32,
    pub close_ord: u32,
    pub open_rel: Bounds,
    pub open_take: usize,
    pub close_rel: Bounds,
    pub suffix_end_rel: usize,
    pub state: ElemState,
    pub lone_close: bool,
    pub has_direct_sfx: bool,
    pub forms_link: bool,
    pub rel_suffix_events: Vec<DraftEvent>,
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CrossBraClose {
    pub close_ord: u32,
    pub open_owner: OwnerId,
    pub open_ord: u32,
    pub open_take: usize,
    pub close_rel: Bounds,
    pub suffix_end_rel: usize,
    pub state: ElemState,
    pub lone_close: bool,
    pub has_direct_sfx: bool,
    pub forms_link: bool,
    pub splits_on_semi: bool,
    pub aux_texts: Vec<Box<str>>,
    pub aux_attr: Option<Attributes>,
    pub rel_suffix_events: Vec<DraftEvent>,
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CrossBraOpen {
    pub local_ord: u32,
    pub close_owner: OwnerId,
    pub end_owner: Option<OwnerId>,
    pub close_ord: u32,
    pub open_take: usize,
    pub state: ElemState,
    pub lone_close: bool,
    pub has_direct_sfx: bool,
    pub forms_link: bool,
    pub splits_on_semi: bool,
    pub aux_texts: Vec<Box<str>>,
    pub aux_attr: Option<Attributes>,
}

fn dedup_keep_last<T>(list: &mut Vec<T>, ord_of: fn(&T) -> u32) {
    if list.len() <= 1 {
        return;
    }
    let mut write_pos = 0usize;
    for read_pos in 1..list.len() {
        if ord_of(&list[write_pos]) == ord_of(&list[read_pos]) {
            list.swap(write_pos, read_pos);
        } else {
            write_pos += 1;
            if write_pos != read_pos {
                list.swap(write_pos, read_pos);
            }
        }
    }
    list.truncate(write_pos + 1);
}

#[inline]
fn find_cross_open(list: &[CrossBraOpen], ord: u32) -> Option<&CrossBraOpen> {
    let pos = list.partition_point(|c| c.local_ord < ord);
    list[pos..].first().filter(|c| c.local_ord == ord)
}

#[inline]
fn has_cross_ord(list: &[(u32, OwnerId)], ord: u32) -> bool {
    let pos = list.partition_point(|&(u, _)| u < ord);
    list[pos..].first().is_some_and(|&(u, _)| u == ord)
}

#[inline]
fn find_local_close(list: &[RelFormedBra], close_ord: u32) -> Option<&RelFormedBra> {
    let pos = list.partition_point(|f| f.close_ord < close_ord);
    list[pos..].first().filter(|f| f.close_ord == close_ord)
}

#[inline]
fn find_cross_close(list: &[CrossBraClose], close_ord: u32) -> Option<&CrossBraClose> {
    let pos = list.partition_point(|c| c.close_ord < close_ord);
    list[pos..].first().filter(|c| c.close_ord == close_ord)
}

#[allow(clippy::cast_possible_truncation)]
fn build_local_open_slots(list: &[RelFormedBra], next_ord: u32) -> Vec<u32> {
    if list.is_empty() {
        return Vec::new();
    }
    let mut slots = vec![u32::MAX; next_ord as usize];
    for (idx, fb) in list.iter().enumerate() {
        let pos = fb.open_ord as usize;
        if pos < slots.len() {
            slots[pos] = idx as u32;
        }
    }
    slots
}

#[inline]
fn find_local_open<'a>(
    list: &'a [RelFormedBra],
    slots: &[u32],
    open_ord: u32,
) -> Option<&'a RelFormedBra> {
    let pos = open_ord as usize;
    if pos >= slots.len() {
        return None;
    }
    let idx = slots[pos];
    (idx != u32::MAX).then(|| &list[idx as usize])
}

#[inline]
fn push_buffered_word_break(
    cur_entries: &SumTree<DelimEntry>,
    delim_tail: &mut Vec<std::sync::Arc<DelimEntry>>,
) {
    let ends_wb = match delim_tail.last().map(std::sync::Arc::as_ref) {
        Some(DelimEntry::WordBreak) => true,
        Some(_) => false,
        None => delim_stats(cur_entries).last_is_word_break,
    };
    if !ends_wb {
        delim_tail.push(std::sync::Arc::new(DelimEntry::WordBreak));
    }
}

#[inline]
fn flush_delim_tail(
    cur_entries: &mut SumTree<DelimEntry>,
    delim_tail: &mut Vec<std::sync::Arc<DelimEntry>>,
    delim_tail_count: &mut u32,
) {
    if !delim_tail.is_empty() {
        let add = SumTree::from_items(delim_tail);
        *cur_entries = concat_delim(cur_entries, &add);
        delim_tail.clear();
        *delim_tail_count = 0;
    }
}

fn pull_base_delim_tail(
    cur_entries: &mut SumTree<DelimEntry>,
    delim_tail: &mut Vec<std::sync::Arc<DelimEntry>>,
    delim_tail_count: &mut u32,
) -> bool {
    const CAP: usize = 128;
    let total = cur_entries.count();
    if total == 0 {
        return false;
    }
    let mut rev_items: Vec<std::sync::Arc<DelimEntry>> = Vec::with_capacity(CAP);
    let mut add_delims = 0u32;
    let mut cut_idx = total;
    cur_entries.walk_back(total, &mut |visit| match visit {
        crate::sum::Visit::Tree { .. } => crate::sum::Walk::Open,
        crate::sum::Visit::Item { item, index, .. } => {
            if matches!(**item, DelimEntry::ScopeFloor { .. }) {
                return crate::sum::Walk::Stop;
            }
            if matches!(**item, DelimEntry::Delim(_)) {
                add_delims += 1;
            }
            rev_items.push(item.clone());
            cut_idx = index;
            if rev_items.len() >= CAP {
                crate::sum::Walk::Stop
            } else {
                crate::sum::Walk::Pass
            }
        }
    });
    if rev_items.is_empty() {
        return false;
    }
    *cur_entries = cur_entries.prefix(cut_idx);
    if matches!(*rev_items[0], DelimEntry::WordBreak)
        && delim_tail
            .first()
            .is_some_and(|first| matches!(**first, DelimEntry::WordBreak))
    {
        rev_items.remove(0);
    }
    rev_items.reverse();
    rev_items.append(delim_tail);
    *delim_tail = rev_items;
    *delim_tail_count += add_delims;
    true
}

enum TailMatch {
    Hit {
        idx: usize,
        open: StackDelim,
        take: usize,
        inner_had_word_break: bool,
    },
    Blocked,
    NeedBase {
        must_flush: bool,
        tail_had_word_break: bool,
    },
}

fn match_tail_delim(
    delim_tail: &[std::sync::Arc<DelimEntry>],
    shut: PairToken,
    shut_rem: usize,
) -> TailMatch {
    if delim_tail.is_empty() {
        return TailMatch::NeedBase {
            must_flush: false,
            tail_had_word_break: false,
        };
    }
    let min_take = if (shut.flag & DELIM_MIN_TWO) != 0 {
        2
    } else {
        1
    };
    let max_take = if (shut.flag & super::pair::DELIM_MAX_TWO) != 0 {
        2
    } else {
        min_take
    };
    let want_two = max_take == 2 && shut_rem >= 2;
    let is_word = (shut.flag & super::pair::DELIM_WORD_INNER) != 0;
    let mut inner_wb = false;
    let mut pos = delim_tail.len();
    while pos > 0 {
        pos -= 1;
        match *delim_tail[pos] {
            DelimEntry::ScopeFloor { .. } => return TailMatch::Blocked,
            DelimEntry::WordBreak if is_word => return TailMatch::Blocked,
            DelimEntry::WordBreak => {
                inner_wb = true;
            }
            DelimEntry::Delim(open) => {
                if open.rem_len == 1
                    && want_two
                    && (open.token.flag & DELIM_CONT_RUN) != 0
                    && super::pair::can_pair_tokens(open.token, shut)
                {
                    return TailMatch::NeedBase {
                        must_flush: true,
                        tail_had_word_break: inner_wb,
                    };
                }
                if open.rem_len >= min_take && super::pair::can_pair_tokens(open.token, shut) {
                    let take = if open.rem_len >= max_take && shut_rem >= max_take {
                        max_take
                    } else {
                        min_take
                    };
                    return TailMatch::Hit {
                        idx: pos,
                        open,
                        take,
                        inner_had_word_break: inner_wb,
                    };
                }
            }
        }
    }
    TailMatch::NeedBase {
        must_flush: false,
        tail_had_word_break: inner_wb,
    }
}

type BufferedFloor = (OwnerId, u32, (bool, bool, u32), bool);

fn flush_floor_buf(cur_entries: &mut SumTree<DelimEntry>, floor_buf: &mut Vec<BufferedFloor>) {
    if floor_buf.is_empty() {
        return;
    }
    let mut items = Vec::with_capacity(floor_buf.len() * 2);
    for (ow, ord, (sp_s, seen_m, depth), has_wb) in floor_buf.drain(..) {
        items.push(std::sync::Arc::new(DelimEntry::ScopeFloor {
            piece_owner: ow,
            local_ord: ord,
            splits_on_semi: sp_s,
            seen_sec_mark: seen_m,
            unpaired_bra_depth: depth,
        }));
        if has_wb {
            items.push(std::sync::Arc::new(DelimEntry::WordBreak));
        }
    }
    *cur_entries = concat_delim(cur_entries, &SumTree::from_items(&items));
}

fn flush_deferred_pops(
    deferred_pops: &mut u32,
    (cur_entries, base_scope_stack): (&mut SumTree<DelimEntry>, &mut SumTree<DelimEntry>),
    (
        popped_floors,
        base_entry_delims,
        base_untouched_delims,
        exposed_delim,
        exposed_word,
        past_exposed_delim,
        past_exposed_word,
    ): (
        &mut u32,
        &mut u32,
        &mut u32,
        &mut u32,
        &mut u32,
        &mut u32,
        &mut u32,
    ),
    (scope_wb, lead_wb, had_any_wb): (&mut bool, &mut bool, &mut bool),
) {
    let pops = *deferred_pops;
    *deferred_pops = 0;
    if let Some((mut below, inner_wb)) = pop_scope_floors(cur_entries, pops) {
        *popped_floors += pops;
        *base_scope_stack = below.clone();
        *base_entry_delims = delim_stats(base_scope_stack).top_delim_count;
        *base_untouched_delims = *base_entry_delims;
        *exposed_delim = 0;
        *exposed_word = 0;
        *past_exposed_delim = 0;
        *past_exposed_word = 0;
        *lead_wb = inner_wb || *had_any_wb;
        *scope_wb = *lead_wb;
        if *lead_wb {
            below = push_idempotent_word_break(&below);
            *had_any_wb = true;
        }
        *cur_entries = below;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PieceDelimUse {
    pub delim_ord: u32,
    pub sub_rank: usize,
    pub take: usize,
    pub is_open: bool,
    pub split_part: u8,
    pub rule: RuleId,
    pub state: ElemState,
    pub far_peer: Option<(OwnerId, u32, usize)>,
    pub cause_owner: Option<OwnerId>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UnsettledBras {
    pub local_formed: Vec<RelFormedBra>,
    pub cross_closes: Vec<CrossBraClose>,
    pub cross_unres_aims: Vec<(OwnerId, u32)>,
    pub unresolved_bits: Vec<bool>,
    pub texts_len: usize,
}

/// Coordinate-free Stage-A lexical cache of one piece inside an inline host.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PieceInlineLex {
    pub piece_len: usize,
    pub items: Vec<RelLexItem>,
    pub bra_open_rel: Vec<Option<Bounds>>,
    pub local_formed: Vec<RelFormedBra>,
    pub cross_closes: Vec<CrossBraClose>,
    pub cross_unres_aims: Vec<(OwnerId, u32)>,
    pub cross_unclosed_aims: Vec<(OwnerId, u32)>,
    pub cross_forced_mark_owners: Vec<OwnerId>,
    pub forced_mark_source_owners: Vec<OwnerId>,
    pub unresolved_bits: Vec<bool>,
    pub unclosed_open_bits: Vec<bool>,
    pub unclosed_inner_bits: Vec<bool>,
    pub unsettled_bras: Option<Box<UnsettledBras>>,
    pub next_ord: u32,
    pub texts: Vec<Box<str>>,
    pub attrs: Vec<Attributes>,
    pub probed_defs: Vec<DefKey>,
    pub sub_named_defs: Vec<DefKey>,
    pub unresolved_defs: Vec<(DefKey, Bounds)>,
    pub bra_transfer: BraTransfer,
    pub entry_bras: BraState,
    pub exit_bras: BraState,
    pub entry_fusable_atom: u8,
    pub entry_attr_base: Option<ElemState>,
    pub rel_max_read_to: usize,
    pub exhausted_to_end: bool,
    pub ends_with_fusable_atom: u8,
    pub ends_with_attr_base: Option<ElemState>,
    pub veiled_to_rel: usize,
    pub veiled_owner: Option<OwnerId>,
    pub veil_source_owner: Option<OwnerId>,
    pub veiled_end_owner: Option<OwnerId>,
    pub veiled_skips_mid: bool,
    pub veiled_peers: Vec<(usize, OwnerId, bool, u16)>,
    pub is_veiled_middle: bool,
    pub veiled_mid_rule: Option<RuleId>,
    pub has_non_content_veil: bool,
    pub lead_veiled_events: Vec<DraftEvent>,
    pub tail_veiled_events: Vec<DraftEvent>,
    pub tail_veiled_word_break: bool,
    pub tail_veiled_splits_sec: bool,
}

/// Complete shift-invariant inline artifact cached on a `PieceRecord` (`L4`).
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PieceInlineCache {
    pub lex: std::sync::Arc<PieceInlineLex>,
    pub cross_bra_opens: Vec<CrossBraOpen>,
    pub cross_bra_unres: Vec<(u32, OwnerId)>,
    pub cross_bra_unclosed: Vec<(u32, OwnerId)>,
    pub delim_uses: Vec<PieceDelimUse>,
    pub cross_delim_closes: Vec<(u32, usize, OwnerId, u32)>,
    pub delim_transfer: DelimTransfer,
    pub entry_delims: DelimState,
    pub exit_delims: DelimState,
    pub has_delim_checkpoint: bool,
    pub email_stats: EmailStats,
    pub rel_events: Box<[DraftEvent]>,
    pub out_texts: Box<[Box<str>]>,
    pub out_attrs: Box<[Attributes]>,
    pub named_defs: Box<[DefKey]>,
    pub bares: Box<[BareSpan]>,
    pub cross_peers: Box<[CrossPeer]>,
    pub inline_opens: u32,
    pub inline_closes: u32,
    pub non_delim_closes: u32,
    pub non_delim_opens: u32,
    pub fused_next: bool,
    pub in_cross_email: bool,
    pub was_pruned: bool,
}

impl PieceInlineCache {
    #[inline]
    pub fn bra_open_rel(&self, local_ord: u32) -> Option<Bounds> {
        self.lex
            .bra_open_rel
            .get(local_ord as usize)
            .copied()
            .flatten()
    }
}

#[must_use]
pub fn veiled_mid_bra_transfer() -> BraTransfer {
    BraTransfer {
        is_non_vacant: true,
        flow: BraFlow {
            text_entry_and_exit: true,
            has_unmatched_ket_past_popped: false,
            depends_on_bra_ctx: false,
            recorded_bra_ctx: 0,
            popped_bras: 0,
        },
        min_entry_bras: 0,
        max_entry_bras: u32::MAX,
        depth_labels: super::seam::DepthLabels::VACANT,
        pushed: SumTree::default(),
    }
}

#[must_use]
pub fn pure_plain_bra_transfer(piece_len: usize) -> BraTransfer {
    let pushed = if piece_len > 0 {
        push_bra_span(&SumTree::default(), BraSpan::INK)
    } else {
        SumTree::default()
    };
    BraTransfer {
        is_non_vacant: true,
        flow: BraFlow {
            text_entry_and_exit: true,
            has_unmatched_ket_past_popped: false,
            depends_on_bra_ctx: false,
            recorded_bra_ctx: 0,
            popped_bras: 0,
        },
        min_entry_bras: 0,
        max_entry_bras: u32::MAX,
        depth_labels: super::seam::DepthLabels::VACANT,
        pushed,
    }
}

#[must_use]
pub fn pure_plain_delim_transfer(has_word_space: bool) -> DelimTransfer {
    let pushed = if has_word_space {
        one_word_break()
    } else {
        SumTree::default()
    };
    DelimTransfer {
        is_non_vacant: true,
        mutates_floor_meta: false,
        popped_floors: 0,
        lead_wb: has_word_space,
        had_wb: has_word_space,
        flow: DelimFlow::default(),
        pushed,
    }
}

/// Constructs the exact [`PieceInlineCache`] for a pure-plain piece (zero `inline_stop_mask`
/// bytes and no cross-seam `@` autolink) in `O(1)` without scanning bytes.
#[must_use]
pub fn pure_plain_piece_cache(
    piece_len: usize,
    has_word_space: bool,
    email_stats: EmailStats,
) -> PieceInlineCache {
    let rel_bounds = Bounds::new(0, piece_len);
    let bra_transfer = pure_plain_bra_transfer(piece_len);
    let delim_transfer = pure_plain_delim_transfer(has_word_space);
    let lex = PieceInlineLex {
        piece_len,
        items: if piece_len > 0 {
            vec![RelLexItem::PlainText {
                rel: rel_bounds,
                has_word_space,
            }]
        } else {
            Vec::new()
        },
        bra_transfer,
        rel_max_read_to: piece_len,
        ..PieceInlineLex::default()
    };
    let rel_events: Box<[DraftEvent]> = if piece_len > 0 {
        Box::new([DraftEvent::Leaf {
            bounds: rel_bounds,
            tag: RecTag::CONTENT,
            flag: 0,
            rule_or_depth: 0,
            text_slot: NONE_LINK,
        }])
    } else {
        Box::new([])
    };
    PieceInlineCache {
        lex: std::sync::Arc::new(lex),
        delim_transfer,
        email_stats,
        rel_events,
        ..PieceInlineCache::default()
    }
}

/// Constructs a placeholder [`PieceInlineCache`] for an unlexed pruned host slot
/// (such as an excess GFM table cell beyond the table header's column count).
#[must_use]
pub fn pruned_piece_cache(
    piece_len: usize,
    has_word_space: bool,
    email_stats: EmailStats,
) -> PieceInlineCache {
    let mut c = pure_plain_piece_cache(piece_len, has_word_space, email_stats);
    c.was_pruned = true;
    c
}

/// Borrowed descriptor of one piece inside a multi-piece inline host.
#[allow(clippy::struct_excessive_bools)]
pub struct HostPieceRef {
    pub owner: OwnerId,
    pub bounds: Bounds,
    pub piece_mask: ByteMask,
    pub at_line_start: bool,
    pub trim_outer_ws: bool,
    pub is_pure_plain: bool,
    pub has_word_space: bool,
    pub has_folded_veil: bool,
    pub raw_email: EmailStats,
    pub rel_holes: Vec<Bounds>,
    pub prior: Option<std::sync::Arc<PieceInlineCache>>,
}

/// Request from [`update_inline_host_pieces`] for `L4`/`L5` to fold a contiguous,
/// self-contained unveiled interior span `rel_span` into one persistent veiled subtree piece.
#[derive(Clone, Debug)]
pub struct VeilFoldPlan {
    pub rel_span: core::ops::Range<usize>,
    pub veiled_owner: OwnerId,
    pub source_owner: OwnerId,
    pub tag: RecTag,
    pub flag: u8,
    pub rule_or_depth: u16,
    pub mid_rule: Option<RuleId>,
    pub init_unveiled: bool,
}

/// Outcome of [`update_inline_host_pieces`]: either request `L4`/`L5` to unfold a previously
/// folded veiled subtree at `rel_idx` and re-run, or commit `caches` + `folds`.
#[derive(Clone, Debug)]
pub enum InlineHostUpdate {
    UnfoldPiece(usize),
    Done {
        caches: Vec<(usize, std::sync::Arc<PieceInlineCache>)>,
        folds: Vec<VeilFoldPlan>,
    },
}

/// Constructs a complete veiled-middle [`PieceInlineCache`] covering `0..piece_len` (`L2` helper
/// used by `L5` when creating a single folded veiled-middle piece).
#[must_use]
pub fn build_veiled_mid_piece_cache(
    piece_len: usize,
    raw_email: EmailStats,
    veiled_owner: OwnerId,
    source_owner: OwnerId,
    (tag, flag, rule_or_depth): (RecTag, u8, u16),
    mid_rule: Option<RuleId>,
) -> PieceInlineCache {
    let rel_bounds = Bounds::new(0, piece_len);
    let lex = PieceInlineLex {
        piece_len,
        items: if piece_len > 0 {
            vec![RelLexItem::MarkerLeaf {
                rel: rel_bounds,
                tag,
                flag,
                rule_or_depth,
                has_word_space: false,
            }]
        } else {
            Vec::new()
        },
        veiled_owner: Some(veiled_owner),
        veil_source_owner: Some(source_owner),
        is_veiled_middle: true,
        veiled_mid_rule: mid_rule,
        has_non_content_veil: tag != RecTag::CONTENT,
        bra_transfer: veiled_mid_bra_transfer(),
        rel_max_read_to: piece_len,
        ..PieceInlineLex::default()
    };
    let rel_events: Box<[DraftEvent]> = if piece_len > 0 {
        Box::new([DraftEvent::Leaf {
            bounds: rel_bounds,
            tag,
            flag,
            rule_or_depth,
            text_slot: NONE_LINK,
        }])
    } else {
        Box::new([])
    };
    PieceInlineCache {
        lex: std::sync::Arc::new(lex),
        delim_transfer: pure_plain_delim_transfer(false),
        has_delim_checkpoint: true,
        email_stats: raw_email,
        rel_events,
        ..PieceInlineCache::default()
    }
}

/// Random-access `O(log B)` host piece adapter implemented over `TileTree` (`L4`) so
/// [`update_inline_host_pieces`] never materializes an `O(P)` piece vector.
pub trait HostPieceAccess {
    fn piece_count(&self) -> usize;
    fn piece_at(&self, rel_idx: usize) -> HostPieceRef;
    fn piece_index_of_offset(&self, offset: usize) -> usize;
    fn piece_index_of_owner(&self, owner: OwnerId) -> Option<usize>;
    fn stale_spans(&self) -> &[core::ops::Range<usize>];
    fn seam_word_has_at(&self, rel_idx: usize) -> bool;
    fn is_initial_open(&self) -> bool {
        false
    }
    fn collect_prior_cross_delim_openers(&self, _rel_idx: usize, _out: &mut Vec<OwnerId>) {}
    fn all_veiled_in(&self, span: core::ops::Range<usize>) -> bool {
        let mut idx = span.start;
        while idx < span.end {
            if !self
                .piece_at(idx)
                .prior
                .as_ref()
                .is_some_and(|pr| pr.lex.is_veiled_middle)
            {
                return false;
            }
            idx += 1;
        }
        true
    }
    fn collect_foldable_veil_spans(
        &self,
        span: core::ops::Range<usize>,
        _folds: &mut Vec<core::ops::Range<usize>>,
        stamps: &mut Vec<usize>,
    ) {
        stamps.extend(span);
    }
    fn collect_piece_holes(
        &self,
        span: core::ops::Range<usize>,
        prev_end: &mut usize,
        out: &mut crate::text::HoleList,
    ) {
        for idx in span {
            let next_p = self.piece_at(idx);
            if *prev_end < next_p.bounds.start {
                out.push_merged(Bounds::new(*prev_end, next_p.bounds.start));
            }
            for rh in &next_p.rel_holes {
                out.push_merged(Bounds::new(
                    next_p.bounds.start + rh.start,
                    next_p.bounds.start + rh.end,
                ));
            }
            *prev_end = next_p.bounds.end.max(*prev_end);
        }
    }
    fn collect_token_pieces(
        &self,
        span: core::ops::Range<usize>,
        mask: ByteMask,
        out: &mut Vec<usize>,
    );
    fn collect_veiled_pieces(&self, span: core::ops::Range<usize>, out: &mut Vec<usize>) {
        out.extend(span);
    }
    fn collect_exhausted_pieces(&self, _span: core::ops::Range<usize>, _out: &mut Vec<usize>) {}
    fn collect_cross_bra_open_pieces(&self, end_rel: usize, out: &mut Vec<usize>) {
        let hi = end_rel.min(self.piece_count());
        for idx in 0..hi {
            if self
                .piece_at(idx)
                .prior
                .as_ref()
                .is_some_and(|p| !p.cross_bra_opens.is_empty())
            {
                out.push(idx);
            }
        }
    }
    fn load_prior_bra_state(&self, host: Bounds, rel_idx: usize) -> BraState;
    fn prior_entry_bra_state(&self, _host: Bounds, _rel_idx: usize) -> Option<BraState> {
        None
    }
    fn prior_entry_bra_state_with(
        &self,
        host: Bounds,
        rel_idx: usize,
        _cur: &mut Option<(usize, BraState)>,
    ) -> Option<BraState> {
        self.prior_entry_bra_state(host, rel_idx)
    }
    fn compose_bra_range(&self, span: core::ops::Range<usize>, state: &mut BraState) {
        for idx in span {
            if let Some(pr) = self.piece_at(idx).prior {
                state.entries = pr
                    .lex
                    .bra_transfer
                    .compose_on(&state.entries)
                    .unwrap_or_default();
                state.lex_mode = pr.lex.exit_bras.lex_mode;
            }
        }
    }
    fn seed_prior_bra_cursor(
        &self,
        _rel_idx: usize,
        _state: &BraState,
        _cur: &mut Option<(usize, BraState)>,
    ) {
    }
    fn step_unpopped_bra(
        &self,
        from_rel: usize,
        limit_rel: usize,
        state: &mut BraState,
        common_bras: &mut u32,
    ) -> Option<usize>;
    fn load_prior_delim_state(&self, host: Bounds, rel_idx: usize) -> DelimState;
    fn prior_entry_delim_state(&self, _host: Bounds, _rel_idx: usize) -> Option<DelimState> {
        None
    }
    fn prior_entry_delim_state_with(
        &self,
        host: Bounds,
        rel_idx: usize,
        _cur: &mut Option<(usize, DelimState)>,
    ) -> Option<DelimState> {
        self.prior_entry_delim_state(host, rel_idx)
    }
    fn seed_prior_delim_cursor(
        &self,
        _rel_idx: usize,
        _state: &DelimState,
        _cur: &mut Option<(usize, DelimState)>,
    ) {
    }
    fn compose_delim_range(&self, span: core::ops::Range<usize>, state: &mut DelimState) {
        let mut idx = span.start;
        while idx < span.end {
            if let Some(pr) = self.piece_at(idx).prior {
                state.entries = pr
                    .delim_transfer
                    .compose_on(&state.entries)
                    .unwrap_or_default();
                if pr.lex.veiled_to_rel > pr.lex.piece_len {
                    if let Some(end_idx) = pr
                        .lex
                        .veiled_end_owner
                        .and_then(|eo| self.piece_index_of_owner(eo))
                        .filter(|&ei| ei > idx)
                    {
                        idx = end_idx.min(span.end);
                        continue;
                    }
                }
            }
            idx += 1;
        }
    }
    fn step_unpopped_delim(
        &self,
        from_rel: usize,
        limit_rel: usize,
        state: &mut DelimState,
        common_counts: (&mut u32, &mut u32),
    ) -> Option<usize>;
    fn last_floor_mutator_before(&self, rel_end: usize) -> Option<usize> {
        let clamped = rel_end.min(self.piece_count());
        (0..clamped).rev().find(|&idx| {
            self.piece_at(idx)
                .prior
                .as_ref()
                .is_some_and(|p| p.delim_transfer.mutates_floor_meta)
        })
    }
}

struct FreshAhead<'a> {
    base: SpanAhead<'a>,
    fresh_bras: BTreeMap<(OwnerId, u32), Bounds>,
}

impl SpanOps for FreshAhead<'_> {
    fn find_tick_run(&self, from: usize, open_ticks: usize, host_end: usize) -> Option<Bounds> {
        self.base.find_tick_run(from, open_ticks, host_end)
    }

    fn find_raw_close(&self, from: usize, kind: u8, host_end: usize) -> Option<Bounds> {
        self.base.find_raw_close(from, kind, host_end)
    }

    fn find_autolink_stop(&self, from: usize, host_end: usize) -> Option<(usize, u8)> {
        self.base.find_autolink_stop(from, host_end)
    }

    fn find_esc_close(
        &self,
        from: usize,
        mode: u8,
        entry_escaped: bool,
        host_end: usize,
    ) -> Option<Bounds> {
        self.base
            .find_esc_close(from, mode, entry_escaped, host_end)
    }

    fn find_raw_dest_stop(
        &self,
        from: usize,
        entry_escaped: bool,
        host_end: usize,
    ) -> Result<usize, Miss> {
        self.base.find_raw_dest_stop(from, entry_escaped, host_end)
    }

    fn find_url_extent(&self, from: usize, stop_on_ket: bool, host_end: usize) -> UrlExtent {
        self.base.find_url_extent(from, stop_on_ket, host_end)
    }

    fn scan_colon_email(&self, after_colon: usize, limit: usize) -> (bool, usize) {
        self.base.scan_colon_email(after_colon, limit)
    }

    fn bra_open_bounds(&self, piece_owner: OwnerId, local_ord: u32) -> Option<Bounds> {
        if let Some(&b) = self.fresh_bras.get(&(piece_owner, local_ord)) {
            return Some(b);
        }
        self.base.bra_open_bounds(piece_owner, local_ord)
    }

    fn load_bra_state(&self, host: Bounds) -> (usize, BraState) {
        self.base.load_bra_state(host)
    }

    fn step_kept_bra_subtree(
        &self,
        at: usize,
        host_end: usize,
        state: &mut BraState,
    ) -> Option<usize> {
        self.base.step_kept_bra_subtree(at, host_end, state)
    }

    fn load_delim_state(&self, host: Bounds, from: usize) -> DelimState {
        self.base.load_delim_state(host, from)
    }

    fn step_kept_delim_subtree(
        &self,
        at: usize,
        host_end: usize,
        state: &mut DelimState,
    ) -> Option<usize> {
        self.base.step_kept_delim_subtree(at, host_end, state)
    }

    fn find_attr_close(&self, from: usize, host_end: usize) -> Option<Result<(usize, bool), Miss>> {
        self.base.find_attr_close(from, host_end)
    }

    fn collect_str_delims(
        &self,
        bounds: Bounds,
        allow_esc: bool,
        allow_ref: bool,
    ) -> Option<Vec<crate::util::parts::StrMark>> {
        self.base.collect_str_delims(bounds, allow_esc, allow_ref)
    }

    fn has_esc_or_amp(&self, bounds: Bounds) -> Option<bool> {
        self.base.has_esc_or_amp(bounds)
    }
}

fn shift_draft_event_rel(ev: &DraftEvent, base: usize, piece_len: usize) -> Option<DraftEvent> {
    let hi = base + piece_len;
    match *ev {
        DraftEvent::Enter { start, state } => {
            (start >= base && start < hi).then(|| DraftEvent::Enter {
                start: start - base,
                state,
            })
        }
        DraftEvent::Exit { end, rule } => (end > base && end <= hi).then(|| DraftEvent::Exit {
            end: end - base,
            rule,
        }),
        DraftEvent::Leaf {
            bounds,
            tag,
            flag,
            rule_or_depth,
            text_slot,
        } => {
            if text_slot != NONE_LINK && tag == RecTag::CONTENT && bounds.start == bounds.end {
                return (bounds.start >= base && bounds.start < hi).then(|| DraftEvent::Leaf {
                    bounds: Bounds::new(bounds.start - base, bounds.start - base),
                    tag,
                    flag,
                    rule_or_depth,
                    text_slot,
                });
            }
            let s = bounds.start.max(base);
            let e = bounds.end.min(hi);
            (s < e).then(|| {
                if text_slot != NONE_LINK && bounds.start < base {
                    DraftEvent::Leaf {
                        bounds: Bounds::new(s - base, e - base),
                        tag: RecTag::SPACE,
                        flag: 2,
                        rule_or_depth: 0,
                        text_slot: NONE_LINK,
                    }
                } else {
                    let mut f = flag;
                    if bounds.start < base && (tag.as_delimiter().is_some() || tag == RecTag::SPACE)
                    {
                        f |= super::probe::SPLIT_CONT_LEAF;
                    }
                    DraftEvent::Leaf {
                        bounds: Bounds::new(s - base, e - base),
                        tag,
                        flag: f,
                        rule_or_depth,
                        text_slot,
                    }
                }
            })
        }
        DraftEvent::Host(_) => None,
    }
}

fn slice_draft_events_for_piece(
    events: &[DraftEvent],
    base: usize,
    piece_len: usize,
) -> Vec<DraftEvent> {
    let hi = base + piece_len;
    let mut out = Vec::new();
    let mut open_starts: Vec<usize> = Vec::new();
    for ev in events {
        match *ev {
            DraftEvent::Enter { start, state } => {
                open_starts.push(start);
                if start >= base && start < hi {
                    out.push(DraftEvent::Enter {
                        start: start - base,
                        state,
                    });
                }
            }
            DraftEvent::Exit { end, rule } => {
                let keep = if let Some(open_at) = open_starts.pop() {
                    if end > open_at {
                        end > base && end <= hi
                    } else {
                        end >= base && end < hi
                    }
                } else {
                    end > base && end <= hi
                };
                if keep {
                    out.push(DraftEvent::Exit {
                        end: end - base,
                        rule,
                    });
                }
            }
            _ => {
                if let Some(rel_ev) = shift_draft_event_rel(ev, base, piece_len) {
                    out.push(rel_ev);
                }
            }
        }
    }
    out
}

fn bare_mid_leaf_in(
    events: &[DraftEvent],
    span_lo: usize,
    span_hi: usize,
) -> Option<(usize, RecTag, u8, u16)> {
    if span_lo >= span_hi {
        return None;
    }
    let mut found = None;
    let mut open_starts: Vec<usize> = Vec::new();
    for ev in events {
        match *ev {
            DraftEvent::Enter { start, .. } => {
                open_starts.push(start);
                if start >= span_lo && start < span_hi {
                    return None;
                }
            }
            DraftEvent::Exit { end, .. } => {
                let in_span = if let Some(open_at) = open_starts.pop() {
                    if end > open_at {
                        end > span_lo && end <= span_hi
                    } else {
                        end >= span_lo && end < span_hi
                    }
                } else {
                    end > span_lo && end <= span_hi
                };
                if in_span {
                    return None;
                }
            }
            DraftEvent::Leaf {
                bounds,
                tag,
                flag,
                rule_or_depth,
                text_slot,
            } => {
                if text_slot != NONE_LINK {
                    if bounds.start < span_hi && bounds.end >= span_lo {
                        return None;
                    }
                } else if bounds.start <= span_lo && bounds.end >= span_hi {
                    found = Some((bounds.start, tag, flag, rule_or_depth));
                }
            }
            DraftEvent::Host(_) => return None,
        }
    }
    found
}

fn rel_is_plain_or_literal_ending_at(item: &RelLexItem, rel_pos: usize) -> bool {
    match *item {
        RelLexItem::PlainText { rel, .. } => rel.end == rel_pos,
        RelLexItem::MarkerLeaf { rel, tag, .. } => tag == RecTag::LITERAL && rel.end == rel_pos,
        _ => false,
    }
}

fn rel_prev_is_plain_or_literal(
    rel_items: &[RelLexItem],
    b_lo: usize,
    pos: usize,
    prev_ended_plain: bool,
) -> bool {
    if let Some(last) = rel_items.last() {
        pos >= b_lo && rel_is_plain_or_literal_ending_at(last, pos - b_lo)
    } else {
        pos == b_lo && prev_ended_plain
    }
}

fn shift_draft_event_abs(ev: &DraftEvent, base: usize) -> DraftEvent {
    match *ev {
        DraftEvent::Enter { start, state } => DraftEvent::Enter {
            start: base + start,
            state,
        },
        DraftEvent::Exit { end, rule } => DraftEvent::Exit {
            end: base + end,
            rule,
        },
        DraftEvent::Leaf {
            bounds,
            tag,
            flag,
            rule_or_depth,
            text_slot,
        } => DraftEvent::Leaf {
            bounds: Bounds::new(base + bounds.start, base + bounds.end),
            tag,
            flag,
            rule_or_depth,
            text_slot,
        },
        DraftEvent::Host(h) => DraftEvent::Host(h),
    }
}

fn extract_side_meta(
    state: ElemState,
    texts: &[Box<str>],
    attrs: &[Attributes],
) -> (Vec<Box<str>>, Option<Attributes>) {
    if state.aux == NONE_LINK {
        (Vec::new(), None)
    } else if (state.aux & (1u32 << 31)) != 0 {
        let idx = (state.aux & !(1u32 << 31)) as usize;
        (Vec::new(), attrs.get(idx).cloned())
    } else {
        let start = state.aux as usize;
        let slice = if start < texts.len() {
            texts[start..].to_vec()
        } else {
            Vec::new()
        };
        (slice, None)
    }
}

#[allow(clippy::cast_possible_truncation)]
fn bind_side_meta(
    mut state: ElemState,
    aux_texts: &[Box<str>],
    aux_attr: Option<&Attributes>,
    texts: &mut Vec<Box<str>>,
    attrs: &mut Vec<Attributes>,
) -> ElemState {
    if !aux_texts.is_empty() {
        let slot = texts.len() as u32;
        texts.extend_from_slice(aux_texts);
        state.aux = slot;
    } else if let Some(at) = aux_attr {
        let slot = attrs.len() as u32;
        attrs.push(at.clone());
        state.aux = (1u32 << 31) | slot;
    } else {
        state.aux = NONE_LINK;
    }
    state
}

type QueuedVeiledLead = (
    usize,
    OwnerId,
    OwnerId,
    Option<ElemState>,
    Vec<DraftEvent>,
    Vec<Box<str>>,
    Vec<Attributes>,
);
type ForcedMark = (OwnerId, usize, usize, RecTag, u8, u16);
type SettledBraItem = (
    SettledBra,
    usize,
    bool,
    u32,
    OwnerId,
    u32,
    ElemState,
    bool,
    Option<Box<str>>,
);

struct PrePost {
    info: HostPieceRef,
    lex: std::sync::Arc<PieceInlineLex>,
    c_opens: Vec<CrossBraOpen>,
    c_unres: Vec<(u32, OwnerId)>,
    c_unclosed: Vec<(u32, OwnerId)>,
    d_uses: Vec<PieceDelimUse>,
    c_d_closes: Vec<(u32, usize, OwnerId, u32)>,
    d_tr: DelimTransfer,
    d_entry: DelimState,
    d_exit: DelimState,
    has_d_cp: bool,
    abs_events: Vec<DraftEvent>,
    texts: Vec<Box<str>>,
    attrs: Vec<Attributes>,
    named_defs: Vec<DefKey>,
    bares: Vec<BareSpan>,
    raw_peers: Vec<CrossPeer>,
    fused_next: bool,
}

fn build_local_hole_list(base: usize, rel_holes: &[Bounds]) -> crate::text::HoleList {
    let mut list = crate::text::HoleList::new();
    for h in rel_holes {
        list.push_merged(Bounds::new(base + h.start, base + h.end));
    }
    list
}

fn is_stale_piece(
    spans: &[core::ops::Range<usize>],
    woken: &std::collections::BTreeSet<usize>,
    idx: usize,
) -> bool {
    if woken.contains(&idx) {
        return true;
    }
    let pos = spans.partition_point(|r| r.end <= idx);
    spans
        .get(pos)
        .is_some_and(|r| r.start <= idx && idx < r.end)
}

fn next_stale_from(
    spans: &[core::ops::Range<usize>],
    woken: &std::collections::BTreeSet<usize>,
    from: usize,
) -> Option<usize> {
    let s1 = {
        let pos = spans.partition_point(|r| r.end <= from);
        spans.get(pos).map(|r| r.start.max(from))
    };
    let s2 = woken.range(from..).next().copied();
    match (s1, s2) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn push_external_owner(external_owners: &mut Vec<OwnerId>, owner: OwnerId) {
    if !external_owners.contains(&owner) {
        external_owners.push(owner);
    }
}

fn has_direct_suffix_delim(events: &[DraftEvent]) -> bool {
    let mut depth = 0usize;
    events.iter().any(|ev| match ev {
        DraftEvent::Enter { .. } => {
            depth += 1;
            false
        }
        DraftEvent::Exit { .. } => {
            depth = depth.saturating_sub(1);
            false
        }
        DraftEvent::Leaf { tag, .. } => depth == 0 && tag.as_delimiter().is_some(),
        DraftEvent::Host(_) => false,
    })
}

type ForcedVeiledMid = (OwnerId, OwnerId, RecTag, u8, u16, Option<RuleId>);

fn collect_queued_in<A, B, C>(
    span: core::ops::Range<usize>,
    leads: &BTreeMap<usize, A>,
    peers: &BTreeMap<usize, B>,
    marks: &BTreeMap<usize, C>,
) -> Vec<usize> {
    if span.start >= span.end {
        return Vec::new();
    }
    let has_lead = leads.range(span.clone()).next().is_some();
    let has_peer = peers.range(span.clone()).next().is_some();
    let has_mark = marks.range(span.clone()).next().is_some();
    if !has_lead && !has_peer && !has_mark {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (&k, _) in leads.range(span.clone()) {
        out.push(k);
    }
    for (&k, _) in peers.range(span.clone()) {
        out.push(k);
    }
    for (&k, _) in marks.range(span) {
        out.push(k);
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn plan_veiled_middle_pieces(
    (pieces, stale_spans): (&dyn HostPieceAccess, &[core::ops::Range<usize>]),
    (woken_a, forced_veiled_mids, out_folds): (
        &mut std::collections::BTreeSet<usize>,
        &mut BTreeMap<usize, ForcedVeiledMid>,
        &mut Vec<VeilFoldPlan>,
    ),
    mid_range: core::ops::Range<usize>,
    (veiled_owner, source_owner): (OwnerId, OwnerId),
    (v_start, v_tag, v_flag, v_rule): (usize, RecTag, u8, u16),
    mid_rule: Option<RuleId>,
    queued_hits: &[usize],
) {
    if mid_range.start >= mid_range.end {
        return;
    }
    let stamp_one = |mid_idx: usize,
                     woken: &mut std::collections::BTreeSet<usize>,
                     forced: &mut BTreeMap<usize, ForcedVeiledMid>| {
        let mid_p = pieces.piece_at(mid_idx);
        let mid_f = v_flag
            | if v_start < mid_p.bounds.start {
                super::probe::SPLIT_CONT_LEAF
            } else {
                0
            };
        let same_veiled_mid = mid_p.prior.as_ref().is_some_and(|pr| {
            pr.lex.is_veiled_middle
                && pr.lex.veiled_mid_rule == mid_rule
                && pr.lex.has_non_content_veil == (v_tag != RecTag::CONTENT)
                && pr.lex.veiled_owner == Some(veiled_owner)
                && pr.lex.veil_source_owner == Some(source_owner)
        }) && !is_stale_piece(stale_spans, woken, mid_idx);
        if !same_veiled_mid {
            forced.insert(
                mid_idx,
                (veiled_owner, source_owner, v_tag, mid_f, v_rule, mid_rule),
            );
            woken.insert(mid_idx);
        }
    };

    let first_b = pieces.piece_at(mid_range.start).bounds.start;
    let can_fold = mid_range.len() >= 6
        && v_start <= first_b
        && matches!(v_tag, RecTag::CONTENT | RecTag::LITERAL);
    if !can_fold {
        for mid_idx in mid_range {
            stamp_one(mid_idx, woken_a, forced_veiled_mids);
        }
        return;
    }

    // Always keep 1 cushion piece on each side of the interior foldable sub-spans.
    stamp_one(mid_range.start, woken_a, forced_veiled_mids);
    stamp_one(mid_range.end - 1, woken_a, forced_veiled_mids);

    let inner_lo = mid_range.start + 1;
    let inner_hi = mid_range.end - 1;
    let fold_flag = v_flag | super::probe::SPLIT_CONT_LEAF;
    if pieces.is_initial_open() {
        let mut sub_s = inner_lo;
        for &q_idx in queued_hits {
            if q_idx < inner_lo || q_idx >= inner_hi {
                continue;
            }
            if sub_s < q_idx {
                out_folds.push(VeilFoldPlan {
                    rel_span: sub_s..q_idx,
                    veiled_owner,
                    source_owner,
                    tag: v_tag,
                    flag: fold_flag,
                    rule_or_depth: v_rule,
                    mid_rule,
                    init_unveiled: true,
                });
            }
            stamp_one(q_idx, woken_a, forced_veiled_mids);
            sub_s = q_idx + 1;
        }
        if sub_s < inner_hi {
            out_folds.push(VeilFoldPlan {
                rel_span: sub_s..inner_hi,
                veiled_owner,
                source_owner,
                tag: v_tag,
                flag: fold_flag,
                rule_or_depth: v_rule,
                mid_rule,
                init_unveiled: true,
            });
        }
        return;
    }

    let mut raw_folds: Vec<core::ops::Range<usize>> = Vec::new();
    let mut raw_stamps: Vec<usize> = Vec::new();
    let mut cur = inner_lo;
    while cur < inner_hi {
        let next_s = next_stale_from(stale_spans, woken_a, cur)
            .unwrap_or(inner_hi)
            .min(inner_hi);
        if cur + 4 <= next_s {
            pieces.collect_foldable_veil_spans(cur..next_s, &mut raw_folds, &mut raw_stamps);
        } else {
            raw_stamps.extend(cur..next_s);
        }
        if next_s < inner_hi {
            raw_stamps.push(next_s);
            cur = next_s + 1;
        } else {
            break;
        }
    }
    for m in raw_stamps {
        stamp_one(m, woken_a, forced_veiled_mids);
    }
    for rel_span in raw_folds {
        out_folds.push(VeilFoldPlan {
            rel_span,
            veiled_owner,
            source_owner,
            tag: v_tag,
            flag: fold_flag,
            rule_or_depth: v_rule,
            mid_rule,
            init_unveiled: false,
        });
    }
}

type OpaqueItem = (RuleId, PostTextMode, bool);

/// Incrementally updates an inline host spanning `0..pieces.piece_count()` in
/// `O(log P + |Δpieces|)`, returning [`InlineHostUpdate`].
#[allow(clippy::too_many_lines, clippy::cast_possible_truncation)]
pub fn update_inline_host_pieces(
    text: &TextStore,
    table: &PhaseTable,
    (host, host_delim): (Bounds, Option<u8>),
    defs: DefLookup<'_>,
    ahead: SpanAhead<'_>,
    pieces: &dyn HostPieceAccess,
    external_owners: &mut Vec<OwnerId>,
) -> InlineHostUpdate {
    let count = pieces.piece_count();
    if count == 0 {
        return InlineHostUpdate::Done {
            caches: Vec::new(),
            folds: Vec::new(),
        };
    }
    if host.start >= host.end {
        let mut vacant_out = Vec::new();
        for span in pieces.stale_spans() {
            for idx in span.clone() {
                if idx < count {
                    let info = pieces.piece_at(idx);
                    vacant_out.push((
                        idx,
                        std::sync::Arc::new(pure_plain_piece_cache(
                            0,
                            info.has_word_space,
                            info.raw_email,
                        )),
                    ));
                }
            }
        }
        return InlineHostUpdate::Done {
            caches: vacant_out,
            folds: Vec::new(),
        };
    }

    let sec_split_mask = table.section_split_mask();
    let esc_mask = table.escape_mask();
    let cross_post_mask = table.cross_seam_post_mask();
    let stale_spans = pieces.stale_spans();

    let mut woken_a: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
    let mut seen_veil: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
    let mut veil_todo: Vec<usize> = Vec::new();

    // Seed pre-wakeups for stale pieces, trailing-trimmed-space predecessors, and pre-stale
    // exhausted pieces, then compute the transitive multi-piece veil closure.
    for span in stale_spans {
        if span.start > 0 {
            let prev_idx = span.start - 1;
            let prev_info = pieces.piece_at(prev_idx);
            let hb_opt = table.tail_space_break_rule();
            let prev_had_trimmed_end =
                prev_info
                    .prior
                    .as_ref()
                    .is_some_and(|pr| match pr.rel_events.last() {
                        Some(DraftEvent::Leaf {
                            tag: RecTag::SPACE,
                            flag: 2 | super::probe::LINE_TAIL_SPACE_LEAF,
                            ..
                        }) => true,
                        Some(DraftEvent::Exit { rule, .. }) => Some(*rule) == hb_opt,
                        _ => false,
                    });
            let prev_now_at_end_ws = (prev_info.bounds.end == host.end
                || (prev_info.bounds.end < host.end
                    && matches!(
                        text.byte_at(prev_info.bounds.end),
                        Some(b' ' | b'\t' | b'\n' | b'\r')
                    )))
                && prev_info.bounds.start < prev_info.bounds.end
                && matches!(text.byte_at(prev_info.bounds.end - 1), Some(b' ' | b'\t'));
            let prev_veils_into_span = prev_info.prior.as_ref().is_some_and(|pr| {
                pr.lex.is_veiled_middle || pr.lex.veiled_to_rel > pr.lex.piece_len
            });
            if prev_had_trimmed_end
                || prev_now_at_end_ws
                || prev_veils_into_span
                || prev_info.prior.is_none()
            {
                woken_a.insert(prev_idx);
                if seen_veil.insert(prev_idx) {
                    veil_todo.push(prev_idx);
                }
            }
            let span_s = if span.start < count {
                pieces.piece_at(span.start).bounds.start
            } else {
                host.end
            };
            let filt_starts = table.filtered_starter_mask();
            if filt_starts != super::probe::ByteMask::NONE {
                let mut back_i = span.start;
                while back_i > 0 {
                    back_i -= 1;
                    let bi = pieces.piece_at(back_i);
                    if bi.piece_mask.first_shared(&filt_starts).is_some() {
                        woken_a.insert(back_i);
                        if seen_veil.insert(back_i) {
                            veil_todo.push(back_i);
                        }
                    }
                    if span_s.saturating_sub(bi.bounds.start) >= 8 {
                        break;
                    }
                }
            }
        }
        if span.end < count {
            let mut scan_i = span.end;
            while scan_i < count {
                let next_p = pieces.piece_at(scan_i);
                let n_holes = build_local_hole_list(next_p.bounds.start, &next_p.rel_holes);
                if let Some(first_ch) = text
                    .cursor_in_with_holes(next_p.bounds, n_holes.as_slice())
                    .peek()
                {
                    if table.inline_stop_mask().has(first_ch) {
                        woken_a.insert(scan_i);
                        if seen_veil.insert(scan_i) {
                            veil_todo.push(scan_i);
                        }
                    }
                    break;
                }
                scan_i += 1;
            }
        }
        for idx in span.start..span.end.min(count) {
            if seen_veil.insert(idx) {
                veil_todo.push(idx);
            }
        }
    }
    if let Some(last_stale) = stale_spans.last().map(|s| s.end.min(count)) {
        if last_stale > 0 {
            let mut exhausted_pre = Vec::new();
            pieces.collect_exhausted_pieces(0..last_stale, &mut exhausted_pre);
            for ex in exhausted_pre {
                woken_a.insert(ex);
                if seen_veil.insert(ex) {
                    veil_todo.push(ex);
                }
            }
        }
    }
    while let Some(idx) = veil_todo.pop() {
        let info = pieces.piece_at(idx);
        if let Some(ref prior) = info.prior {
            for owner in [prior.lex.veil_source_owner, prior.lex.veiled_owner]
                .into_iter()
                .flatten()
                .chain(prior.lex.veiled_peers.iter().map(|&(_, fo, _, _)| fo))
                .chain(prior.lex.cross_forced_mark_owners.iter().copied())
                .chain(prior.lex.forced_mark_source_owners.iter().copied())
            {
                if let Some(o_idx) = pieces.piece_index_of_owner(owner) {
                    woken_a.insert(o_idx);
                    if seen_veil.insert(o_idx) {
                        veil_todo.push(o_idx);
                    }
                } else {
                    push_external_owner(external_owners, owner);
                }
            }
            if prior.lex.veiled_to_rel > prior.lex.piece_len {
                let old_end = (info.bounds.start + prior.lex.veiled_to_rel).min(host.end);
                let end_idx = pieces
                    .piece_index_of_offset(old_end.saturating_sub(1))
                    .min(count - 1);
                woken_a.insert(end_idx);
                if seen_veil.insert(end_idx) {
                    veil_todo.push(end_idx);
                }
            }
        }
    }

    let mut fresh_ahead = FreshAhead {
        base: ahead,
        fresh_bras: BTreeMap::new(),
    };
    let mut lexed: BTreeMap<usize, std::sync::Arc<PieceInlineLex>> = BTreeMap::new();
    let mut queued_veiled_leads: BTreeMap<usize, QueuedVeiledLead> = BTreeMap::new();
    let mut forced_veiled_mids: BTreeMap<usize, ForcedVeiledMid> = BTreeMap::new();
    let mut queued_forced_marks: BTreeMap<usize, Vec<ForcedMark>> = BTreeMap::new();
    let mut queued_veiled_peers: BTreeMap<usize, Vec<(usize, OwnerId, bool, u16)>> =
        BTreeMap::new();

    let collect_cross_veiled_pairs =
        |init_open: Option<(usize, usize, OwnerId)>,
         events: &[DraftEvent]|
         -> Vec<(usize, usize, OwnerId, usize, usize, OwnerId, u16)> {
            let mut out = Vec::new();
            let mut open_stack: Vec<(usize, usize, OwnerId)> = Vec::new();
            if let Some(first) = init_open {
                open_stack.push(first);
            }
            let mut next_pair_ord = 0u16;
            for ev in events {
                if let DraftEvent::Leaf {
                    bounds, tag, flag, ..
                } = *ev
                {
                    if (flag & super::probe::LONE_DELIM_LEAF) == 0 {
                        if let Some((role, MarkState::Paired)) = tag.as_delimiter() {
                            match role {
                                MarkRole::Open => {
                                    let oi = pieces.piece_index_of_offset(bounds.start);
                                    open_stack.push((bounds.start, oi, pieces.piece_at(oi).owner));
                                }
                                MarkRole::Close => {
                                    if let Some((o_pos, oi, o_owner)) = open_stack.pop() {
                                        let is_init = init_open.is_some() && open_stack.is_empty();
                                        let ci = pieces.piece_index_of_offset(bounds.start);
                                        if oi != ci {
                                            let c_owner = pieces.piece_at(ci).owner;
                                            let pair_ord = if is_init {
                                                0
                                            } else {
                                                next_pair_ord = next_pair_ord.wrapping_add(1);
                                                next_pair_ord
                                            };
                                            out.push((
                                                oi,
                                                o_pos - pieces.piece_at(oi).bounds.start,
                                                o_owner,
                                                ci,
                                                bounds.start - pieces.piece_at(ci).bounds.start,
                                                c_owner,
                                                pair_ord,
                                            ));
                                        }
                                    }
                                }
                                MarkRole::Inner => {}
                            }
                        }
                    }
                }
            }
            out
        };

    let is_raw_stale = |idx: usize| -> bool {
        let p = stale_spans.partition_point(|r| r.end <= idx);
        stale_spans.get(p).is_some_and(|r| r.start <= idx)
    };
    let mut woken_top_opens: std::collections::BTreeSet<(OwnerId, u32)> =
        std::collections::BTreeSet::new();

    let mut wake_top_open_closer =
        |cur_idx: usize,
         cur_owner: OwnerId,
         cur_bra: &BraState,
         woken: &mut std::collections::BTreeSet<usize>| {
            let raw_stale = is_raw_stale(cur_idx);
            let mut top_opt = None;
            super::pair::for_each_bra_rev(&cur_bra.entries, |sb| {
                top_opt = Some(sb);
                false
            });
            let Some(top_sb) = top_opt else {
                return;
            };
            if top_sb.piece_owner != cur_owner && !raw_stale {
                return;
            }
            if !woken_top_opens.insert((top_sb.piece_owner, top_sb.local_ord)) {
                return;
            }
            if let Some(open_idx) = pieces.piece_index_of_owner(top_sb.piece_owner) {
                if let Some(ref open_pr) = pieces.piece_at(open_idx).prior {
                    let mut pos = open_pr
                        .cross_bra_opens
                        .partition_point(|o| o.local_ord < top_sb.local_ord);
                    while let Some(old_open) = open_pr.cross_bra_opens.get(pos) {
                        if old_open.local_ord != top_sb.local_ord {
                            break;
                        }
                        if !(old_open.forms_link && old_open.aux_texts.len() >= 2) {
                            if let Some(ci) = pieces.piece_index_of_owner(old_open.close_owner) {
                                if ci > cur_idx {
                                    woken.insert(ci);
                                }
                            }
                        }
                        pos += 1;
                    }
                    let mut unres_pos = open_pr
                        .cross_bra_unres
                        .partition_point(|&(ord, _)| ord < top_sb.local_ord);
                    while let Some(&(old_u, old_close_owner)) =
                        open_pr.cross_bra_unres.get(unres_pos)
                    {
                        if old_u != top_sb.local_ord {
                            break;
                        }
                        if let Some(ci) = pieces.piece_index_of_owner(old_close_owner) {
                            if ci > cur_idx {
                                woken.insert(ci);
                            }
                        }
                        unres_pos += 1;
                    }
                    let mut unclosed_pos = open_pr
                        .cross_bra_unclosed
                        .partition_point(|&(ord, _)| ord < top_sb.local_ord);
                    while let Some(&(old_u, old_close_owner)) =
                        open_pr.cross_bra_unclosed.get(unclosed_pos)
                    {
                        if old_u != top_sb.local_ord {
                            break;
                        }
                        if let Some(ci) = pieces.piece_index_of_owner(old_close_owner) {
                            if ci > cur_idx {
                                woken.insert(ci);
                            }
                        }
                        unclosed_pos += 1;
                    }
                }
            }
        };

    let wake_unveiled_span =
        |lo: usize, hi_incl: usize, woken: &mut std::collections::BTreeSet<usize>| {
            let clamped_hi = hi_incl.min(count.saturating_sub(1));
            if lo > clamped_hi || count == 0 {
                return;
            }
            woken.insert(clamped_hi);
            if clamped_hi > lo {
                let end_s = pieces.piece_at(clamped_hi).bounds.start;
                if text.byte_at(end_s).is_some_and(|b| {
                    matches!(b, b' ' | b'\t' | b'\r' | b'\n') || cross_post_mask.has(b)
                }) {
                    woken.insert(clamped_hi - 1);
                }
                let mut v_hits = Vec::new();
                pieces.collect_veiled_pieces(lo..clamped_hi, &mut v_hits);
                for m in v_hits {
                    woken.insert(m);
                    if m > lo {
                        let m_s = pieces.piece_at(m).bounds.start;
                        if text.byte_at(m_s).is_some_and(|b| {
                            matches!(b, b' ' | b'\t' | b'\r' | b'\n') || cross_post_mask.has(b)
                        }) {
                            woken.insert(m - 1);
                        }
                    }
                }
            }
        };

    let load_entry_bra =
        |aim_idx: usize, lexed_map: &BTreeMap<usize, std::sync::Arc<PieceInlineLex>>| -> BraState {
            let mut st = BraState::default();
            let mut cur = 0usize;
            for (&k, lx) in lexed_map.range(..aim_idx) {
                if cur < k {
                    pieces.compose_bra_range(cur..k, &mut st);
                }
                st.entries = lx.bra_transfer.compose_on(&st.entries).unwrap_or_default();
                st.lex_mode = lx.exit_bras.lex_mode;
                cur = k + 1;
            }
            if cur < aim_idx {
                pieces.compose_bra_range(cur..aim_idx, &mut st);
            }
            st
        };

    let mut rescanned_veil_ends: BTreeMap<usize, usize> = BTreeMap::new();
    for sp_item in stale_spans {
        for s_idx in sp_item.start..sp_item.end.min(count) {
            if let Some(ref pr) = pieces.piece_at(s_idx).prior {
                if let Some(src_ow) = pr.lex.veil_source_owner {
                    if let Some(src_i) = pieces.piece_index_of_owner(src_ow) {
                        if src_i < s_idx {
                            let slot = rescanned_veil_ends.entry(src_i).or_insert(s_idx);
                            *slot = (*slot).max(s_idx);
                        }
                    } else {
                        wake_unveiled_span(0, s_idx, &mut woken_a);
                    }
                }
            }
        }
        if sp_item.start > 0 {
            let prev_rec = pieces.piece_at(sp_item.start - 1);
            if let Some(ref pr) = prev_rec.prior {
                if pr.lex.veiled_to_rel > pr.lex.piece_len {
                    woken_a.insert(sp_item.start - 1);
                }
                if let Some(src_ow) = pr.lex.veil_source_owner.or(pr.lex.veiled_owner) {
                    if let Some(src_i) = pieces.piece_index_of_owner(src_ow) {
                        woken_a.insert(src_i);
                    } else {
                        woken_a.insert(sp_item.start - 1);
                    }
                }
            }
        }
        if sp_item.end < count {
            let next_rec = pieces.piece_at(sp_item.end);
            if let Some(ref pr) = next_rec.prior {
                if let Some(src_ow) = pr.lex.veil_source_owner.or(pr.lex.veiled_owner) {
                    if let Some(src_i) = pieces.piece_index_of_owner(src_ow) {
                        if src_i < sp_item.end {
                            woken_a.insert(src_i);
                        }
                    } else {
                        wake_unveiled_span(sp_item.end, count - 1, &mut woken_a);
                    }
                }
            }
        }
    }

    let Some(mut p_idx) = next_stale_from(stale_spans, &woken_a, 0) else {
        return InlineHostUpdate::Done {
            caches: Vec::new(),
            folds: Vec::new(),
        };
    };
    let mut bra_state = load_entry_bra(p_idx, &lexed);
    let mut split_a = false;
    let mut barren = BarrenCache::new();
    let mut leaf_cache = crate::text::LeafCache::new();
    let mut hole_span_loaded = false;
    let mut hole_lo_idx = 0usize;
    let mut hole_hi_idx = 0usize;
    let mut hole_prev_end = host.start;
    let mut hole_list = crate::text::HoleList::new();
    let mut active_split_delim: Option<(usize, usize, usize, PairToken)> = None;
    let mut veiled_skip_until = 0usize;
    let mut common_bras = 0u32;
    let mut veil_folds: BTreeMap<usize, Vec<VeilFoldPlan>> = BTreeMap::new();
    let mut prior_bra_cur: Option<(usize, BraState)> = None;
    if p_idx > 0 && lexed.is_empty() {
        pieces.seed_prior_bra_cursor(p_idx, &bra_state, &mut prior_bra_cur);
    }

    // === Pass A: Incremental per-piece lexical & bracket pairing ===
    while p_idx < count {
        let has_queued_lead =
            queued_veiled_leads.contains_key(&p_idx) || queued_veiled_peers.contains_key(&p_idx);
        let has_forced_mid = forced_veiled_mids.contains_key(&p_idx);
        let has_queued_marks = queued_forced_marks.contains_key(&p_idx);

        if p_idx < veiled_skip_until && !has_queued_lead && !has_forced_mid && !has_queued_marks {
            active_split_delim = None;
            common_bras = 0;
            let mut next_map_idx = veiled_skip_until;
            if let Some((&k, _)) = forced_veiled_mids.range((p_idx + 1)..).next() {
                next_map_idx = next_map_idx.min(k);
            }
            if let Some((&k, _)) = queued_veiled_leads.range((p_idx + 1)..).next() {
                next_map_idx = next_map_idx.min(k);
            }
            if let Some((&k, _)) = queued_veiled_peers.range((p_idx + 1)..).next() {
                next_map_idx = next_map_idx.min(k);
            }
            if let Some((&k, _)) = queued_forced_marks.range((p_idx + 1)..).next() {
                next_map_idx = next_map_idx.min(k);
            }
            p_idx = next_map_idx;
            continue;
        }

        let is_stale = is_stale_piece(stale_spans, &woken_a, p_idx)
            || has_queued_lead
            || has_forced_mid
            || has_queued_marks;

        if !is_stale {
            active_split_delim = None;
            if !split_a {
                common_bras = 0;
                if let Some(next_s) = next_stale_from(stale_spans, &woken_a, p_idx + 1) {
                    p_idx = next_s;
                    bra_state = load_entry_bra(p_idx, &lexed);
                    continue;
                }
                break;
            }
            let cur_info = pieces.piece_at(p_idx);
            let still_veiled_mid = cur_info.prior.as_ref().is_some_and(|pr| {
                pr.lex.is_veiled_middle
                    && pr
                        .lex
                        .veil_source_owner
                        .and_then(|v_src| pieces.piece_index_of_owner(v_src))
                        .is_some_and(|src_i| {
                            src_i < p_idx
                                && lexed.get(&src_i).is_some_and(|src_lx| {
                                    pieces.piece_at(src_i).bounds.start + src_lx.veiled_to_rel
                                        >= cur_info.bounds.end
                                })
                        })
            });
            if still_veiled_mid {
                common_bras = 0;
                if let Some(ref pr) = cur_info.prior {
                    if pr.lex.entry_bras != bra_state || pr.lex.exit_bras != bra_state {
                        let mut kept_lx = (*pr.lex).clone();
                        kept_lx.entry_bras = bra_state.clone();
                        kept_lx.exit_bras = bra_state.clone();
                        lexed.insert(p_idx, std::sync::Arc::new(kept_lx));
                    }
                }
                p_idx += 1;
                if p_idx < count {
                    if pieces
                        .prior_entry_bra_state_with(host, p_idx, &mut prior_bra_cur)
                        .as_ref()
                        == Some(&bra_state)
                    {
                        split_a = false;
                    }
                } else {
                    split_a = false;
                }
                continue;
            }
            if cur_info.has_folded_veil {
                return InlineHostUpdate::UnfoldPiece(p_idx);
            }
            let limit_idx = next_stale_from(stale_spans, &woken_a, p_idx + 1).unwrap_or(count);
            if let Some(stepped_idx) =
                pieces.step_unpopped_bra(p_idx, limit_idx, &mut bra_state, &mut common_bras)
            {
                if stepped_idx >= count {
                    break;
                }
                p_idx = stepped_idx;
                if pieces
                    .prior_entry_bra_state_with(host, p_idx, &mut prior_bra_cur)
                    .as_ref()
                    == Some(&bra_state)
                {
                    split_a = false;
                    common_bras = 0;
                }
                continue;
            }
        }
        common_bras = 0;
        veil_folds.remove(&p_idx);

        let info = pieces.piece_at(p_idx);
        if info.has_folded_veil && !has_forced_mid {
            return InlineHostUpdate::UnfoldPiece(p_idx);
        }
        let old_veiled_end: Option<usize> = info
            .prior
            .as_ref()
            .and_then(|pr| {
                (pr.lex.veiled_to_rel > pr.lex.piece_len).then(|| {
                    let old_end = (info.bounds.start + pr.lex.veiled_to_rel).min(host.end);
                    let mut end_i = pieces
                        .piece_index_of_offset(old_end.saturating_sub(1))
                        .min(count - 1);
                    while end_i + 1 < count
                        && pieces
                            .piece_at(end_i + 1)
                            .prior
                            .as_ref()
                            .is_some_and(|pr_n| pr_n.lex.veil_source_owner == Some(info.owner))
                    {
                        end_i += 1;
                    }
                    end_i
                })
            })
            .or_else(|| rescanned_veil_ends.get(&p_idx).copied());
        if seen_veil.insert(p_idx) {
            if let Some(ref prior) = info.prior {
                for owner in [
                    prior.lex.veil_source_owner,
                    prior.lex.veiled_owner,
                    prior.lex.veiled_end_owner,
                ]
                .into_iter()
                .flatten()
                .chain(prior.lex.forced_mark_source_owners.iter().copied())
                {
                    if pieces.piece_index_of_owner(owner).is_none() {
                        push_external_owner(external_owners, owner);
                    }
                }
                for owner in prior
                    .lex
                    .cross_forced_mark_owners
                    .iter()
                    .copied()
                    .chain(prior.lex.veiled_peers.iter().map(|&(_, fo, _, _)| fo))
                {
                    if let Some(u_idx) = pieces.piece_index_of_owner(owner) {
                        if u_idx > p_idx {
                            woken_a.insert(u_idx);
                        }
                    } else {
                        push_external_owner(external_owners, owner);
                    }
                }
                for cp in &prior.cross_peers {
                    if pieces.piece_index_of_owner(cp.far_owner).is_none() {
                        push_external_owner(external_owners, cp.far_owner);
                    }
                }
                let mut min_src: Option<usize> = None;
                for &f_src in &prior.lex.forced_mark_source_owners {
                    if let Some(fi) = pieces.piece_index_of_owner(f_src) {
                        if fi < p_idx && !lexed.contains_key(&fi) {
                            min_src = Some(min_src.map_or(fi, |cur| cur.min(fi)));
                        }
                    }
                }
                if !has_queued_lead && !has_forced_mid {
                    if let Some(v_src) = prior.lex.veil_source_owner.or(prior.lex.veiled_owner) {
                        if let Some(vi) = pieces.piece_index_of_owner(v_src) {
                            if vi < p_idx && !lexed.contains_key(&vi) {
                                min_src = Some(min_src.map_or(vi, |cur| cur.min(vi)));
                            }
                        } else {
                            let mut scan_k = p_idx + 1;
                            while scan_k < count {
                                let still_from_dead = pieces
                                    .piece_at(scan_k)
                                    .prior
                                    .as_ref()
                                    .is_some_and(|prior_k| {
                                        prior_k.lex.veil_source_owner == Some(v_src)
                                            || prior_k.lex.veiled_owner == Some(v_src)
                                    });
                                if !still_from_dead {
                                    break;
                                }
                                woken_a.insert(scan_k);
                                scan_k += 1;
                            }
                        }
                    }
                }
                if let Some(src_idx) = min_src {
                    let rewound: Vec<usize> =
                        lexed.range(src_idx..p_idx).map(|(&rk, _)| rk).collect();
                    if !rewound.is_empty() {
                        veiled_skip_until = 0;
                        for rk in rewound {
                            let r_owner = pieces.piece_at(rk).owner;
                            if let Some(prev_lx) = lexed.remove(&rk) {
                                for &ow in &prev_lx.cross_forced_mark_owners {
                                    if let Some(u_idx) = pieces.piece_index_of_owner(ow) {
                                        woken_a.insert(u_idx);
                                    }
                                }
                            }
                            veil_folds.remove(&rk);
                            fresh_ahead.fresh_bras.retain(|&(ow, _), _| ow != r_owner);
                            woken_a.insert(rk);
                            queued_forced_marks.retain(|_, list| {
                                list.retain(|fm| fm.0 != r_owner);
                                !list.is_empty()
                            });
                            forced_veiled_mids.retain(|_, fm| fm.1 != r_owner);
                            queued_veiled_leads.retain(|_, ql| ql.2 != r_owner);
                            queued_veiled_peers.retain(|_, list| {
                                list.retain(|vp| vp.1 != r_owner);
                                !list.is_empty()
                            });
                        }
                    }
                    active_split_delim = None;
                    woken_a.insert(src_idx);
                    p_idx = src_idx;
                    bra_state = load_entry_bra(src_idx, &lexed);
                    split_a = false;
                    continue;
                }
                if let Some(end_idx) = old_veiled_end {
                    woken_a.insert(end_idx);
                }
            }
        }

        if info.has_folded_veil && (!has_forced_mid || has_queued_lead || has_queued_marks) {
            return InlineHostUpdate::UnfoldPiece(p_idx);
        }

        let b_lo = info.bounds.start;
        let b_hi = info.bounds.end;
        let p_len = b_hi.saturating_sub(b_lo);
        let (cur_entry_fusable, cur_entry_attr) = if p_idx > 0 {
            if let Some(lx) = lexed.get(&(p_idx - 1)) {
                (lx.ends_with_fusable_atom, lx.ends_with_attr_base)
            } else if let Some(ref pr) = pieces.piece_at(p_idx - 1).prior {
                (pr.lex.ends_with_fusable_atom, pr.lex.ends_with_attr_base)
            } else {
                (0, None)
            }
        } else {
            (0, None)
        };

        if let Some((v_owner, v_src, v_tag, v_flag, v_rule, v_mid_rule)) =
            forced_veiled_mids.remove(&p_idx)
        {
            active_split_delim = None;
            let carried_vp = queued_veiled_peers.remove(&p_idx).unwrap_or_default();
            let mut fm_sources: Vec<OwnerId> = Vec::new();
            if let Some(carried_marks) = queued_forced_marks.remove(&p_idx) {
                for (src_ow, _, _, _, _, _) in carried_marks {
                    if !fm_sources.contains(&src_ow) {
                        fm_sources.push(src_ow);
                    }
                }
            }
            if let Some(old_end_idx) = old_veiled_end {
                wake_unveiled_span(p_idx + 1, old_end_idx, &mut woken_a);
            }
            if v_tag == RecTag::CONTENT && info.is_pure_plain && info.rel_holes.is_empty() {
                let mut pl = pure_plain_piece_cache(p_len, false, info.raw_email)
                    .lex
                    .as_ref()
                    .clone();
                pl.bra_transfer = veiled_mid_bra_transfer();
                pl.veiled_owner = Some(v_owner);
                pl.veil_source_owner = Some(v_src);
                pl.veiled_peers = carried_vp;
                pl.forced_mark_source_owners = fm_sources;
                pl.is_veiled_middle = true;
                pl.veiled_mid_rule = v_mid_rule;
                pl.entry_bras = bra_state.clone();
                pl.exit_bras = bra_state.clone();
                pl.entry_fusable_atom = cur_entry_fusable;
                pl.entry_attr_base = cur_entry_attr;
                lexed.insert(p_idx, std::sync::Arc::new(pl));
            } else {
                let mut v_lex = PieceInlineLex {
                    piece_len: p_len,
                    items: vec![RelLexItem::MarkerLeaf {
                        rel: Bounds::new(0, p_len),
                        tag: v_tag,
                        flag: v_flag,
                        rule_or_depth: v_rule,
                        has_word_space: false,
                    }],
                    veiled_owner: Some(v_owner),
                    veil_source_owner: Some(v_src),
                    veiled_peers: carried_vp,
                    forced_mark_source_owners: fm_sources,
                    is_veiled_middle: true,
                    veiled_mid_rule: v_mid_rule,
                    has_non_content_veil: v_tag != RecTag::CONTENT,
                    bra_transfer: veiled_mid_bra_transfer(),
                    entry_bras: bra_state.clone(),
                    exit_bras: bra_state.clone(),
                    entry_fusable_atom: cur_entry_fusable,
                    entry_attr_base: cur_entry_attr,
                    rel_max_read_to: p_len,
                    ..PieceInlineLex::default()
                };
                if v_tag == RecTag::CONTENT {
                    v_lex.items = vec![RelLexItem::PlainText {
                        rel: Bounds::new(0, p_len),
                        has_word_space: false,
                    }];
                }
                lexed.insert(p_idx, std::sync::Arc::new(v_lex));
            }
            if p_idx + 1 < count {
                if let Some(ref next_pr) = pieces.piece_at(p_idx + 1).prior {
                    if next_pr.lex.entry_fusable_atom != 0 || next_pr.lex.entry_attr_base.is_some()
                    {
                        woken_a.insert(p_idx + 1);
                    }
                }
                split_a = pieces
                    .prior_entry_bra_state_with(host, p_idx + 1, &mut prior_bra_cur)
                    .as_ref()
                    != Some(&bra_state);
            } else {
                split_a = false;
            }
            p_idx += 1;
            continue;
        }

        // Fast O(1) pure-plain piece path when entering cleanly at `b_lo` with no cross-seam `@`.
        let safe_tail_ws = b_lo >= b_hi
            || !matches!(text.byte_at(b_hi - 1), Some(b' ' | b'\t'))
            || (b_hi < host.end
                && !matches!(text.byte_at(b_hi), Some(b' ' | b'\t' | b'\r' | b'\n')));
        if !has_queued_lead
            && !has_queued_marks
            && cur_entry_fusable == 0
            && bra_state.lex_mode == 0
            && info.is_pure_plain
            && info.rel_holes.is_empty()
            && !pieces.seam_word_has_at(p_idx)
            && safe_tail_ws
        {
            active_split_delim = None;
            if let Some(old_end_idx) = old_veiled_end {
                wake_unveiled_span(p_idx + 1, old_end_idx, &mut woken_a);
            }
            let mut pl = pure_plain_piece_cache(p_len, info.has_word_space, info.raw_email)
                .lex
                .as_ref()
                .clone();
            let mut next_bra_state = bra_state.clone();
            next_bra_state.entries = pl
                .bra_transfer
                .compose_on(&bra_state.entries)
                .unwrap_or_default();
            pl.entry_bras = bra_state;
            pl.exit_bras = next_bra_state.clone();
            bra_state = next_bra_state;
            pl.entry_fusable_atom = cur_entry_fusable;
            pl.ends_with_fusable_atom = if p_len == 0 { cur_entry_fusable } else { 0 };
            pl.entry_attr_base = cur_entry_attr;
            wake_top_open_closer(p_idx, info.owner, &bra_state, &mut woken_a);
            if p_idx + 1 < count {
                if let Some(ref next_pr) = pieces.piece_at(p_idx + 1).prior {
                    if next_pr.lex.entry_fusable_atom != pl.ends_with_fusable_atom
                        || next_pr.lex.entry_attr_base.is_some()
                    {
                        woken_a.insert(p_idx + 1);
                    }
                }
                split_a = pieces
                    .prior_entry_bra_state_with(host, p_idx + 1, &mut prior_bra_cur)
                    .as_ref()
                    != Some(&bra_state);
            } else {
                split_a = false;
            }
            lexed.insert(p_idx, std::sync::Arc::new(pl));
            p_idx += 1;
            continue;
        }

        // General Stage-A piece lexing over `[resume_pos .. b_hi)`.
        let piece_entry_bras = bra_state.clone();
        let mut p_texts: Vec<Box<str>> = Vec::new();
        let mut p_attrs: Vec<Attributes> = Vec::new();
        let mut lead_veiled_events: Vec<DraftEvent> = Vec::new();
        let mut lead_veiled_state: Option<ElemState> = None;
        let mut veiled_owner: Option<OwnerId> = None;
        let mut veil_source_owner: Option<OwnerId> = None;
        let mut veiled_end_owner: Option<OwnerId> = None;
        let mut veiled_skips_mid = false;
        let mut local_veiled_peers: Vec<(usize, OwnerId, bool, u16)> =
            queued_veiled_peers.remove(&p_idx).unwrap_or_default();
        let mut start_pos = b_lo;
        let mut text_entry = true;
        if let Some((resume_at, v_owner, v_src, l_st, mut l_evs, mut l_txts, mut l_ats)) =
            queued_veiled_leads.remove(&p_idx)
        {
            start_pos = resume_at.max(b_lo);
            text_entry = resume_at == b_lo;
            veiled_owner = Some(v_owner);
            veil_source_owner = Some(v_src);
            lead_veiled_state = l_st;
            p_texts.append(&mut l_txts);
            p_attrs.append(&mut l_ats);
            lead_veiled_events.append(&mut l_evs);
        }

        let ensure_holes_to = |reach: usize,
                               (cur_hi, prev_end): (&mut usize, &mut usize),
                               h_list: &mut crate::text::HoleList| {
            if reach > *prev_end && *cur_hi + 1 < count && host.end > 0 {
                let aim_idx =
                    pieces.piece_index_of_offset(reach.saturating_sub(1).min(host.end - 1));
                if *cur_hi < aim_idx {
                    pieces.collect_piece_holes((*cur_hi + 1)..(aim_idx + 1), prev_end, h_list);
                    *cur_hi = aim_idx;
                }
            }
        };

        let ensure_holes_back_to =
            |aim_lo: usize, cur_lo: &mut usize, h_list: &mut crate::text::HoleList| {
                if aim_lo < *cur_lo {
                    let first_loaded_start = pieces.piece_at(*cur_lo).bounds.start;
                    let mut prefix_holes = crate::text::HoleList::new();
                    let mut p_end = if aim_lo == 0 {
                        host.start
                    } else {
                        pieces.piece_at(aim_lo).bounds.start
                    };
                    pieces.collect_piece_holes(aim_lo..*cur_lo, &mut p_end, &mut prefix_holes);
                    if p_end < first_loaded_start {
                        prefix_holes.push_merged(Bounds::new(p_end, first_loaded_start));
                    }
                    prefix_holes.extend_from_slice(h_list.as_slice());
                    *h_list = prefix_holes;
                    *cur_lo = aim_lo;
                }
            };

        let aim_hole_lo = p_idx.saturating_sub(1);
        let aim_hole_hi = (p_idx + 1).min(count.saturating_sub(1));
        if !hole_span_loaded || aim_hole_lo > hole_hi_idx + 1 || aim_hole_hi + 1 < hole_lo_idx {
            hole_lo_idx = aim_hole_lo;
            hole_hi_idx = aim_hole_hi;
            hole_list = crate::text::HoleList::new();
            hole_prev_end = if hole_lo_idx == 0 {
                host.start
            } else {
                pieces.piece_at(hole_lo_idx).bounds.start
            };
            pieces.collect_piece_holes(
                hole_lo_idx..(hole_hi_idx + 1),
                &mut hole_prev_end,
                &mut hole_list,
            );
            hole_span_loaded = true;
            barren.clear();
        } else {
            if aim_hole_lo < hole_lo_idx {
                ensure_holes_back_to(aim_hole_lo, &mut hole_lo_idx, &mut hole_list);
            }
            if aim_hole_hi > hole_hi_idx {
                pieces.collect_piece_holes(
                    (hole_hi_idx + 1)..(aim_hole_hi + 1),
                    &mut hole_prev_end,
                    &mut hole_list,
                );
                hole_hi_idx = aim_hole_hi;
            }
            barren.clear_entries();
        }
        let mut bra_stack = LocalBraStack::from_tree(bra_state.entries.clone());
        let mut p_popped = 0u32;
        let mut p_pushed = LocalPushedBra::new();
        let mut p_unmatched_ket = false;
        let mut p_bra_tr = BraTransfer {
            is_non_vacant: true,
            ..BraTransfer::default()
        };

        let mut rel_items: Vec<RelLexItem> = Vec::new();
        let mut bra_open_rel: Vec<Option<Bounds>> = Vec::new();
        let mut local_formed: Vec<RelFormedBra> = Vec::new();
        let mut cross_closes: Vec<CrossBraClose> = Vec::new();
        let mut cross_unres_aims: Vec<(OwnerId, u32)> = Vec::new();
        let mut cross_unclosed_aims: Vec<(OwnerId, u32)> = Vec::new();
        let mut cross_forced_mark_owners: Vec<OwnerId> = Vec::new();
        let mut forced_mark_source_owners: Vec<OwnerId> = Vec::new();
        let mut fusable_ws: u8 = if start_pos > b_lo {
            match lead_veiled_events.last().copied() {
                Some(DraftEvent::Exit { end, rule })
                    if b_lo + end == start_pos
                        && table
                            .spec_of(rule)
                            .and_then(|s| s.inline)
                            .is_some_and(|ih| ih.fuses_prior_atom.is_some()) =>
                {
                    1
                }
                _ => 0,
            }
        } else {
            cur_entry_fusable
        };
        let prev_ended_plain = if p_idx > 0 {
            let prev_p = pieces.piece_at(p_idx - 1);
            let prev_len = prev_p.bounds.end.saturating_sub(prev_p.bounds.start);
            lexed
                .get(&(p_idx - 1))
                .or_else(|| prev_p.prior.as_ref().map(|pr| &pr.lex))
                .map_or(prev_p.is_pure_plain, |lx| {
                    lx.items
                        .last()
                        .is_some_and(|it| rel_is_plain_or_literal_ending_at(it, prev_len))
                })
        } else {
            true
        };
        let mut forced_marks: BTreeMap<usize, (usize, RecTag, u8, u16)> = BTreeMap::new();
        if let Some(carried_marks) = queued_forced_marks.remove(&p_idx) {
            for (src_ow, m_s, m_e, m_t, m_f, m_r) in carried_marks {
                if !forced_mark_source_owners.contains(&src_ow) {
                    forced_mark_source_owners.push(src_ow);
                }
                forced_marks.insert(m_s, (m_e, m_t, m_f, m_r));
            }
        }
        let mut unresolved_bits: Vec<bool> = Vec::new();
        let mut unclosed_open_bits: Vec<bool> = Vec::new();
        let mut unclosed_inner_bits: Vec<bool> = Vec::new();
        let mut probed_defs: Vec<DefKey> = Vec::new();
        let mut sub_named_defs: Vec<DefKey> = Vec::new();
        let mut unresolved_defs: Vec<(DefKey, Bounds)> = Vec::new();
        let mut tail_veiled_events: Vec<DraftEvent> = Vec::new();
        let mut tail_veiled_word_break = false;
        let mut tail_veiled_splits_sec = false;
        let mut veiled_to_rel = p_len;
        let mut max_read_to = b_hi;
        let mut exhausted_to_end = false;
        let mut plain_run = (0u8, 0usize);
        let mut next_ord = 0u32;
        let mut sink = InlineSink::default();

        let mut pos = text
            .cursor_cached(
                Bounds::new(start_pos, host.end),
                hole_list.as_slice(),
                &mut leaf_cache,
            )
            .pos();
        let first_non_hole_pos = pos;
        let piece_split_delim = active_split_delim
            .take()
            .filter(|&(prev_i, _, _, _)| prev_i + 1 == p_idx && text_entry);

        while pos < b_hi && pos < host.end {
            while forced_marks
                .first_key_value()
                .is_some_and(|(&m_start, _)| m_start < pos)
            {
                forced_marks.pop_first();
            }
            let h_slice = hole_list.as_slice();
            let h_idx = h_slice.partition_end_le(pos);
            if let Some(hole) = h_slice.get(h_idx) {
                if hole.start <= pos && pos < hole.end {
                    pos = hole.end;
                    continue;
                }
            }
            let next_hole_start = h_slice
                .get(h_idx)
                .map_or(host.end, |h| h.start.min(host.end));
            let next_forced_start = forced_marks
                .range((pos + 1)..)
                .next()
                .map_or(host.end, |(&k, _)| k);
            let plain_limit = next_hole_start.min(b_hi).min(next_forced_start);

            let cur = text.cursor_cached(Bounds::new(pos, host.end), h_slice, &mut leaf_cache);
            let Some(byte) = cur.peek() else {
                break;
            };

            if forced_marks
                .get(&pos)
                .is_some_and(|&(_, _, mf, _)| (mf & super::probe::SPLIT_CONT_LEAF) != 0)
            {
                if let Some((m_end, m_tag, m_flag, m_rule)) = forced_marks.remove(&pos) {
                    let raw_end = clamp_before_eol(&cur, m_end, next_hole_start);
                    let end = raw_end.min(b_hi);
                    if raw_end > b_hi && b_hi < host.end {
                        let dst_idx = pieces.piece_index_of_offset(b_hi);
                        if dst_idx > p_idx {
                            let dst_owner = pieces.piece_at(dst_idx).owner;
                            if !cross_forced_mark_owners.contains(&dst_owner) {
                                cross_forced_mark_owners.push(dst_owner);
                            }
                            queued_forced_marks.entry(dst_idx).or_default().push((
                                info.owner,
                                b_hi,
                                raw_end,
                                m_tag,
                                super::probe::SPLIT_CONT_LEAF,
                                m_rule,
                            ));
                            woken_a.insert(dst_idx);
                        }
                    }
                    if end > pos {
                        let m_span = scan_bra_span_cur(cur, end, sec_split_mask, &mut fusable_ws);
                        bra_stack.push_span(m_span);
                        p_pushed.push_span(m_span);
                        update_plain_run_cur(cur, end, &mut plain_run);
                        let prev_slash =
                            rel_prev_is_plain_or_literal(&rel_items, b_lo, pos, prev_ended_plain)
                                && cur
                                    .prev_pos_before(host.start, pos)
                                    .is_some_and(|(_, b)| esc_mask.has(b));
                        let has_ws = plain_has_word_space_cur(cur, end, prev_slash, esc_mask);
                        rel_items.push(RelLexItem::MarkerLeaf {
                            rel: Bounds::new(pos - b_lo, end - b_lo),
                            tag: m_tag,
                            flag: m_flag,
                            rule_or_depth: m_rule,
                            has_word_space: has_ws,
                        });
                        pos = end;
                        continue;
                    }
                }
            }

            let piece_stop_mask = table.stop_mask_for_piece(info.piece_mask);
            let mut tail_space_end: Option<(usize, bool)> = None;
            if !piece_stop_mask.has(byte) {
                if let Some((m_end, m_tag, m_flag, m_rule)) = forced_marks.remove(&pos) {
                    let raw_end = clamp_before_eol(&cur, m_end, next_hole_start);
                    let end = raw_end.min(b_hi);
                    if raw_end > b_hi && b_hi < host.end {
                        let dst_idx = pieces.piece_index_of_offset(b_hi);
                        if dst_idx > p_idx {
                            let dst_owner = pieces.piece_at(dst_idx).owner;
                            if !cross_forced_mark_owners.contains(&dst_owner) {
                                cross_forced_mark_owners.push(dst_owner);
                            }
                            queued_forced_marks.entry(dst_idx).or_default().push((
                                info.owner,
                                b_hi,
                                raw_end,
                                m_tag,
                                super::probe::SPLIT_CONT_LEAF,
                                m_rule,
                            ));
                            woken_a.insert(dst_idx);
                        }
                    }
                    if end > pos {
                        let m_span = scan_bra_span_cur(cur, end, sec_split_mask, &mut fusable_ws);
                        bra_stack.push_span(m_span);
                        p_pushed.push_span(m_span);
                        update_plain_run_cur(cur, end, &mut plain_run);
                        let prev_slash =
                            rel_prev_is_plain_or_literal(&rel_items, b_lo, pos, prev_ended_plain)
                                && cur
                                    .prev_pos_before(host.start, pos)
                                    .is_some_and(|(_, b)| esc_mask.has(b));
                        let has_ws = plain_has_word_space_cur(cur, end, prev_slash, esc_mask);
                        rel_items.push(RelLexItem::MarkerLeaf {
                            rel: Bounds::new(pos - b_lo, end - b_lo),
                            tag: m_tag,
                            flag: m_flag,
                            rule_or_depth: m_rule,
                            has_word_space: has_ws,
                        });
                        pos = end;
                        continue;
                    }
                }

                let run_start = pos;
                let mut step_cur = cur;
                let mut prev_slash =
                    rel_prev_is_plain_or_literal(&rel_items, b_lo, run_start, prev_ended_plain)
                        && step_cur
                            .prev_pos_before(host.start, run_start)
                            .is_some_and(|(_, b)| esc_mask.has(b));
                let mut has_word_space = false;
                let mut ws_run_start: Option<usize> = None;
                let mut has_ws_before_tail = false;
                let mut plain_run_before_tail = plain_run;
                let mut run_span = BraSpan::VACANT;
                let mut span_before_tail = BraSpan::VACANT;
                let mut fusable_before_tail = fusable_ws;
                while step_cur.pos() < plain_limit {
                    let cur_at = step_cur.pos();
                    let Some(b) = step_cur.peek() else {
                        break;
                    };
                    if piece_stop_mask.has(b) {
                        break;
                    }
                    if b == b' ' || b == b'\t' {
                        if ws_run_start.is_none() {
                            ws_run_start = Some(cur_at);
                            has_ws_before_tail = has_word_space;
                            plain_run_before_tail = plain_run;
                            span_before_tail = run_span;
                            fusable_before_tail = fusable_ws;
                        }
                        run_span = run_span.combine(BraSpan::SPACE_TAB);
                    } else {
                        ws_run_start = None;
                        fusable_ws = 0;
                        let tok_span = if sec_split_mask.has(b) {
                            BraSpan::SEMI
                        } else {
                            BraSpan::INK
                        };
                        run_span = run_span.combine(tok_span);
                    }
                    if b == b'\t' || (b == b' ' && !prev_slash) {
                        has_word_space = true;
                    }
                    step_plain_run(&mut plain_run, b);
                    prev_slash = esc_mask.has(b);
                    step_cur.step(1);
                }
                let run_end = step_cur.pos();
                if let Some(ws_start) = ws_run_start {
                    if table.tail_space_break_rule().is_some() {
                        if run_end < host.end {
                            let next_b = step_cur.peek();
                            if matches!(next_b, Some(b' ' | b'\t' | b'\n' | b'\r')) {
                                if ws_start > run_start {
                                    plain_run = plain_run_before_tail;
                                    fusable_ws = fusable_before_tail;
                                    bra_stack.push_span(span_before_tail);
                                    p_pushed.push_span(span_before_tail);
                                    rel_items.push(RelLexItem::PlainText {
                                        rel: Bounds::new(run_start - b_lo, ws_start - b_lo),
                                        has_word_space: has_ws_before_tail,
                                    });
                                    pos = ws_start;
                                    continue;
                                }
                                fusable_ws = fusable_before_tail;
                                tail_space_end = Some((run_end, has_word_space));
                            } else if run_end == b_hi {
                                let next_at = if next_b.is_some() {
                                    (step_cur.pos() + 1).min(host.end)
                                } else {
                                    exhausted_to_end = true;
                                    host.end
                                };
                                max_read_to = max_read_to.max(next_at);
                            }
                        } else {
                            exhausted_to_end = true;
                            max_read_to = max_read_to.max(host.end);
                        }
                    }
                }
                if tail_space_end.is_none() {
                    bra_stack.push_span(run_span);
                    p_pushed.push_span(run_span);
                    rel_items.push(RelLexItem::PlainText {
                        rel: Bounds::new(run_start - b_lo, run_end - b_lo),
                        has_word_space,
                    });
                    pos = run_end;
                    continue;
                }
            }

            if byte == b'\n' || byte == b'\r' {
                plain_run = (0, 0);
                fusable_ws = if fusable_ws == 1 { 2 } else { 0 };
                bra_stack.push_span(BraSpan::LINE_BREAK);
                p_pushed.push_span(BraSpan::LINE_BREAK);
                let mut end_cur = cur;
                if byte == b'\r' && cur.peek_rel(1) == Some(b'\n') {
                    end_cur.step(2);
                } else {
                    end_cur.step(1);
                }
                let end = end_cur.pos().min(b_hi);
                rel_items.push(RelLexItem::LineBreak {
                    rel: Bounds::new(pos - b_lo, end - b_lo),
                });
                pos = end;
                continue;
            }

            let cur_in_label = bra_stack.in_label();
            let cur_in_bra = bra_stack.has_bra();

            let prev_scalar = cur.prev_char_at(host.start, pos);
            let (prev_atom, prev_atom_state) = match rel_items.last() {
                Some(RelLexItem::Atom { rel, state, .. }) if b_lo + rel.end == pos => {
                    (Some(state.rule), Some(*state))
                }
                Some(RelLexItem::BracketClose { ord, .. }) => local_formed
                    .last()
                    .filter(|fb| fb.close_ord == *ord && b_lo + fb.suffix_end_rel == pos)
                    .map(|fb| (Some(fb.state.rule), Some(fb.state)))
                    .or_else(|| {
                        cross_closes
                            .last()
                            .filter(|cb| cb.close_ord == *ord && b_lo + cb.suffix_end_rel == pos)
                            .map(|cb| (Some(cb.state.rule), Some(cb.state)))
                    })
                    .unwrap_or((None, None)),
                None => {
                    if let Some(DraftEvent::Exit { end, rule }) = lead_veiled_events.last().copied()
                    {
                        if b_lo + end == pos {
                            let st = lead_veiled_state.unwrap_or(ElemState {
                                rule,
                                ..ElemState::default()
                            });
                            (Some(rule), Some(st))
                        } else {
                            (None, None)
                        }
                    } else if pos == b_lo {
                        (cur_entry_attr.map(|s| s.rule), cur_entry_attr)
                    } else {
                        (None, None)
                    }
                }
                _ => (None, None),
            };
            let prev_attaches_attrs = prev_atom_state.is_some_and(|st| {
                table
                    .spec_of(st.rule)
                    .and_then(|s| s.inline)
                    .is_some_and(|ih| (ih.attaches_inline_attrs)(st))
            });
            let prev_is_escape = matches!(rel_items.last(), Some(RelLexItem::Atom { rel, .. }) if {
                b_lo + rel.end == pos
                    && prev_atom_state.is_some_and(|st| {
                        table
                            .spec_of(st.rule)
                            .and_then(|s| s.inline)
                            .is_some_and(|ih| {
                                ih.is_escape_prefix
                                    && (ih.post_text_mode)(st) == PostTextMode::DecodedInline
                            })
                    })
            });
            let after_note_open = match rel_items.last() {
                Some(RelLexItem::BracketOpen { rel, token, .. }) => {
                    (token.flag & PAIR_WALLS_LABEL) != 0 && b_lo + rel.end == pos
                }
                None if cur_in_bra => bra_stack.top_bra().is_some_and(|open| {
                    (open.token.flag & PAIR_WALLS_LABEL) != 0
                        && fresh_ahead
                            .bra_open_bounds(open.piece_owner, open.local_ord)
                            .is_some_and(|ob| ob.end == pos)
                }),
                _ => false,
            };

            let mut matched_step = false;
            let mut best_missed: Option<(u8, usize, RuleId)> = None;
            let record_missed = move |best: &mut Option<(u8, usize, RuleId)>,
                                      marks: &mut BTreeMap<usize, (usize, RecTag, u8, u16)>,
                                      rule: RuleId,
                                      opened_end: Option<(usize, bool)>,
                                      miss: Miss| {
                let (n_tier, n_end) = missed_rank(pos, opened_end, miss);
                if let Some((k_tier, k_end, _)) = *best {
                    let stands = (k_tier, k_end) >= (n_tier, n_end);
                    if n_tier >= 2 && k_tier >= 2 {
                        let (first_end, other_end) = if stands {
                            (k_end, n_end)
                        } else {
                            (n_end, k_end)
                        };
                        if byte.is_ascii_punctuation() && first_end < other_end {
                            marks.insert(first_end, (other_end, RecTag::LITERAL, 0, 0));
                        }
                    }
                    if !stands {
                        *best = Some((n_tier, n_end, rule));
                    }
                } else if n_tier > 0 {
                    *best = Some((n_tier, n_end, rule));
                }
            };

            for phase in [Phase::InlineLexical, Phase::Bracket, Phase::Delimiter] {
                let (specs, cand_indices): (&[crate::kernel::probe::ElementSpec], &[u16]) =
                    if tail_space_end.is_some() {
                        if phase == Phase::InlineLexical {
                            if let Some(hb_spec) =
                                table.tail_space_break_rule().and_then(|r| table.spec_of(r))
                            {
                                (core::slice::from_ref(hb_spec), ONE_SPEC_IDX)
                            } else {
                                (&[], &[])
                            }
                        } else {
                            (&[], &[])
                        }
                    } else {
                        table.candidates_at(phase, byte)
                    };
                for &spec_idx in cand_indices {
                    let spec = &specs[spec_idx as usize];
                    let Some(hooks) = spec.inline else {
                        continue;
                    };
                    if let Some((cached_miss, cached_opened)) = barren.lookup(spec.id, pos) {
                        if let Miss::Exhausted { read_to } = cached_miss {
                            max_read_to = max_read_to.max(read_to);
                            if read_to >= host.end {
                                exhausted_to_end = true;
                            }
                        }
                        record_missed(
                            &mut best_missed,
                            &mut forced_marks,
                            spec.id,
                            cached_opened,
                            cached_miss,
                        );
                        continue;
                    }

                    let fast_cont_delim = if phase == Phase::Delimiter
                        && pos == first_non_hole_pos
                        && rel_items.is_empty()
                    {
                        piece_split_delim.and_then(|(_, run_end, run_read_to, prev_tok)| {
                            (run_end > pos && prev_tok.rule == spec.id).then_some((
                                InlineOutcome::Candidate {
                                    next_pos: run_end,
                                    read_to: run_read_to,
                                    token: PairToken {
                                        flag: (prev_tok.flag & !DELIM_SPLIT_TAIL) | DELIM_CONT_RUN,
                                        ..prev_tok
                                    },
                                },
                                None,
                                false,
                            ))
                        })
                    } else {
                        None
                    };

                    let (outcome, opened_end, probed_ctx) = if let Some(hit) = fast_cont_delim {
                        sink.clear();
                        hit
                    } else {
                        loop {
                            sink.clear();
                            let ahead_view = SpanAhead::of(&fresh_ahead);
                            let mut probe = InlineProbe {
                                rule: spec.id,
                                features: table.features_mask(),
                                cursor: text.cursor_cached(
                                    Bounds::new(pos, host.end),
                                    hole_list.as_slice(),
                                    &mut leaf_cache,
                                ),
                                host_bounds: host,
                                escape_code: table.escape_code(),
                                host_delim,
                                in_label_val: cur_in_label,
                                in_bra_val: cur_in_bra,
                                probed_bra_ctx: false,
                                after_note_open,
                                prev_attaches_attrs,
                                prev_is_escape,
                                prev_scalar,
                                prev_atom,
                                prev_plain_run: plain_run,
                                opened_end: None,
                                custom_fn: hooks.custom_fn,
                                ahead: ahead_view,
                                defs,
                                barren: &mut barren,
                                sink: &mut sink,
                            };
                            let res = (hooks.scan)(&mut probe);
                            let opened = probe.opened_end;
                            let did_probe_ctx = probe.probed_bra_ctx;
                            let reach = match res {
                                InlineOutcome::Miss(Miss::Exhausted { read_to }) => read_to,
                                InlineOutcome::Miss(Miss::Refused { at }) => at,
                                InlineOutcome::Plain { next_pos, read_to }
                                | InlineOutcome::Atom {
                                    next_pos, read_to, ..
                                }
                                | InlineOutcome::Candidate {
                                    next_pos, read_to, ..
                                } => next_pos.max(read_to),
                            };
                            if reach > hole_prev_end && hole_hi_idx + 1 < count {
                                let span_w = hole_prev_end.saturating_sub(b_lo).max(1024);
                                let expand_to = reach.max(hole_prev_end + span_w).min(host.end);
                                let prev_holes = hole_list.as_slice().len();
                                ensure_holes_to(
                                    expand_to,
                                    (&mut hole_hi_idx, &mut hole_prev_end),
                                    &mut hole_list,
                                );
                                if hole_list.as_slice().len() != prev_holes {
                                    barren.clear();
                                    continue;
                                }
                            }
                            break (res, opened, did_probe_ctx);
                        }
                    };
                    if probed_ctx {
                        p_bra_tr.record_ctx_probe(
                            p_popped,
                            p_pushed.has_bra(),
                            cur_in_bra,
                            cur_in_label,
                        );
                    }

                    match outcome {
                        InlineOutcome::Miss(miss) => {
                            match miss {
                                Miss::Exhausted { read_to } => {
                                    max_read_to = max_read_to.max(read_to);
                                    if read_to >= host.end {
                                        exhausted_to_end = true;
                                    }
                                }
                                Miss::Refused { at } => {
                                    max_read_to = max_read_to.max(at);
                                }
                            }
                            barren.insert(spec.id, pos, miss, opened_end);
                            record_missed(
                                &mut best_missed,
                                &mut forced_marks,
                                spec.id,
                                opened_end,
                                miss,
                            );
                        }
                        InlineOutcome::Plain { next_pos, read_to } => {
                            max_read_to = max_read_to.max(read_to);
                            let clamped_end = next_pos.min(b_hi);
                            let m_cur = text.cursor_cached(
                                Bounds::new(pos, host.end),
                                hole_list.as_slice(),
                                &mut leaf_cache,
                            );
                            let p_span = scan_bra_span_cur(
                                m_cur,
                                clamped_end,
                                sec_split_mask,
                                &mut fusable_ws,
                            );
                            bra_stack.push_span(p_span);
                            p_pushed.push_span(p_span);
                            update_plain_run_cur(m_cur, clamped_end, &mut plain_run);
                            let prev_slash = rel_prev_is_plain_or_literal(
                                &rel_items,
                                b_lo,
                                pos,
                                prev_ended_plain,
                            ) && m_cur
                                .prev_pos_before(host.start, pos)
                                .is_some_and(|(_, b)| esc_mask.has(b));
                            let has_ws =
                                plain_has_word_space_cur(m_cur, clamped_end, prev_slash, esc_mask);
                            rel_items.push(RelLexItem::PlainText {
                                rel: Bounds::new(pos - b_lo, clamped_end - b_lo),
                                has_word_space: has_ws,
                            });
                            pos = clamped_end;
                            matched_step = true;
                            break;
                        }
                        InlineOutcome::Atom {
                            next_pos,
                            read_to,
                            mut state,
                        } => {
                            max_read_to = max_read_to.max(read_to);
                            ensure_holes_to(
                                next_pos,
                                (&mut hole_hi_idx, &mut hole_prev_end),
                                &mut hole_list,
                            );
                            // Iteratively resolve any nested `DraftEvent::Host` inside `sink.events`.
                            let mut sub_had_wb = false;
                            let mut ev_idx = 0usize;
                            while ev_idx < sink.events.len() {
                                if let DraftEvent::Host(sub_host) = sink.events[ev_idx] {
                                    let mut sub_barren = BarrenCache::new();
                                    let (sub_out, sub_wb) = run_inline_host_with_word_break(
                                        (text, table),
                                        info.owner,
                                        (
                                            sub_host.bounds,
                                            sub_host.host_delim,
                                            hole_list.as_slice(),
                                        ),
                                        defs,
                                        (Some(SpanAhead::of(&fresh_ahead)), None),
                                        false,
                                        &mut sub_barren,
                                    );
                                    sub_had_wb = sub_had_wb || sub_wb;
                                    for key in sub_out.probed_defs {
                                        if !probed_defs.contains(&key) {
                                            probed_defs.push(key);
                                        }
                                    }
                                    for key in sub_out.named_defs {
                                        if !sub_named_defs.contains(&key) {
                                            sub_named_defs.push(key);
                                        }
                                    }
                                    for (uk, ub) in sub_out.unresolved_defs {
                                        let rs = ub.start.saturating_sub(b_lo).min(p_len);
                                        let re = ub.end.saturating_sub(b_lo).min(p_len);
                                        unresolved_defs.push((uk, Bounds::new(rs, re)));
                                    }
                                    let mut sub_sink = InlineSink {
                                        events: sub_out.events,
                                        texts: sub_out.texts,
                                        attrs: sub_out.attrs,
                                        unresolved_defs: Vec::new(),
                                        probed_defs: Vec::new(),
                                        post_marks: Vec::new(),
                                        open_read_to: 0,
                                    };
                                    let mut stub = ElemState {
                                        aux: NONE_LINK,
                                        ..ElemState::default()
                                    };
                                    let mapped_sub = remap_sink_slots(
                                        &mut stub,
                                        &mut sub_sink,
                                        &mut sink.texts,
                                        &mut sink.attrs,
                                    );
                                    let step_len = mapped_sub.len();
                                    sink.events.splice(ev_idx..=ev_idx, mapped_sub);
                                    ev_idx += step_len;
                                } else {
                                    ev_idx += 1;
                                }
                            }

                            let atom_hooks = table.spec_of(state.rule).and_then(|sp| sp.inline);
                            let is_break =
                                sub_had_wb || atom_hooks.is_some_and(|ih| ih.is_word_break);
                            let splits_sec = atom_hooks.is_some_and(|ih| ih.splits_section_scope);
                            let is_tail_space = atom_hooks.is_some_and(|ih| ih.is_tail_space_break);
                            let atom_span = if is_tail_space {
                                BraSpan::SPACE_TAB
                            } else {
                                fusable_ws = u8::from(
                                    atom_hooks.is_some_and(|ih| ih.fuses_prior_atom.is_some()),
                                );
                                if atom_hooks.is_some_and(|ih| ih.is_section_key) {
                                    BraSpan::KEY
                                } else {
                                    BraSpan::INK
                                }
                            };
                            bra_stack.push_span(atom_span);
                            p_pushed.push_span(atom_span);

                            if next_pos <= b_hi {
                                let abs_events = remap_sink_slots(
                                    &mut state,
                                    &mut sink,
                                    &mut p_texts,
                                    &mut p_attrs,
                                );
                                let rel_events =
                                    slice_draft_events_for_piece(&abs_events, b_lo, p_len);
                                rel_items.push(RelLexItem::Atom {
                                    rel: Bounds::new(pos - b_lo, next_pos - b_lo),
                                    state,
                                    rel_events,
                                    has_word_break: is_break,
                                    splits_section_scope: splits_sec,
                                });
                                pos = next_pos;
                            } else {
                                // Multi-piece Atom spanning `[p_idx ..= end_idx]`: partition head,
                                // veiled middle, and tail without scanning pure-plain middle pieces!
                                veiled_to_rel = next_pos - b_lo;
                                tail_veiled_word_break = is_break;
                                tail_veiled_splits_sec = splits_sec;
                                let raw_sink_texts = core::mem::take(&mut sink.texts);
                                let raw_sink_attrs = core::mem::take(&mut sink.attrs);
                                let raw_sink_events = core::mem::take(&mut sink.events);

                                let mut local_sink = InlineSink {
                                    events: raw_sink_events.clone(),
                                    texts: raw_sink_texts.clone(),
                                    attrs: raw_sink_attrs.clone(),
                                    unresolved_defs: Vec::new(),
                                    probed_defs: Vec::new(),
                                    post_marks: Vec::new(),
                                    open_read_to: 0,
                                };
                                let abs_head = remap_sink_slots(
                                    &mut state,
                                    &mut local_sink,
                                    &mut p_texts,
                                    &mut p_attrs,
                                );
                                tail_veiled_events.push(DraftEvent::Enter {
                                    start: pos - b_lo,
                                    state,
                                });
                                tail_veiled_events
                                    .extend(slice_draft_events_for_piece(&abs_head, b_lo, p_len));

                                for (oi, o_rel, o_ow, ci, c_rel, c_ow, pair_ord) in
                                    collect_cross_veiled_pairs(None, &raw_sink_events)
                                {
                                    if oi == p_idx {
                                        local_veiled_peers.push((o_rel, c_ow, true, pair_ord));
                                    } else {
                                        queued_veiled_peers
                                            .entry(oi)
                                            .or_default()
                                            .push((o_rel, c_ow, true, pair_ord));
                                        woken_a.insert(oi);
                                    }
                                    queued_veiled_peers
                                        .entry(ci)
                                        .or_default()
                                        .push((c_rel, o_ow, false, pair_ord));
                                    woken_a.insert(ci);
                                }
                                let end_idx = pieces.piece_index_of_offset(
                                    next_pos.saturating_sub(1).min(host.end - 1),
                                );
                                let end_p_opt = (end_idx > p_idx && end_idx < count)
                                    .then(|| pieces.piece_at(end_idx));
                                let end_owner =
                                    end_p_opt.as_ref().map_or(info.owner, |ep| ep.owner);
                                if end_p_opt.is_some() {
                                    veiled_end_owner = Some(end_owner);
                                    veiled_skips_mid = end_idx > p_idx + 1;
                                }
                                let whole_mid_leaf = end_p_opt.as_ref().and_then(|ep| {
                                    bare_mid_leaf_in(&raw_sink_events, b_hi, ep.bounds.start)
                                });
                                let opener_kept = info.prior.as_ref().is_some_and(|pr| {
                                    pr.lex.veiled_end_owner == Some(end_owner)
                                        && matches!(
                                            pr.lex.tail_veiled_events.first(),
                                            Some(DraftEvent::Enter { state: old_st, .. })
                                                if old_st.rule == state.rule
                                        )
                                });
                                let closer_kept = end_p_opt
                                    .as_ref()
                                    .and_then(|ep| ep.prior.as_ref())
                                    .is_some_and(|epr| {
                                        epr.lex.veil_source_owner == Some(info.owner)
                                            && epr.lex.veiled_owner == Some(info.owner)
                                            && matches!(
                                                epr.lex.lead_veiled_events.last(),
                                                Some(DraftEvent::Exit { rule, .. })
                                                    if *rule == state.rule
                                            )
                                    });
                                let reuse_veiled_mids = whole_mid_leaf.is_some()
                                    && old_veiled_end == Some(end_idx)
                                    && (opener_kept || closer_kept)
                                    && pieces.all_veiled_in((p_idx + 1)..end_idx);
                                let can_fold_mids = matches!(
                                    whole_mid_leaf,
                                    Some((_, RecTag::CONTENT | RecTag::LITERAL, _, _))
                                ) && state_post_text_mode(table, state)
                                    == PostTextMode::Opaque
                                    && atom_span == BraSpan::INK
                                    && fusable_ws == 0;
                                if let (true, Some((v_start, v_tag, v_flag, v_rule))) =
                                    (reuse_veiled_mids, whole_mid_leaf)
                                {
                                    veiled_skip_until = veiled_skip_until.max(end_idx);
                                    let mut cur_mid = p_idx + 1;
                                    while let Some(s_mid) =
                                        next_stale_from(stale_spans, &woken_a, cur_mid)
                                    {
                                        if s_mid >= end_idx {
                                            break;
                                        }
                                        let s_p = pieces.piece_at(s_mid);
                                        let mid_f = v_flag
                                            | if v_start < s_p.bounds.start {
                                                super::probe::SPLIT_CONT_LEAF
                                            } else {
                                                0
                                            };
                                        forced_veiled_mids.insert(
                                            s_mid,
                                            (
                                                end_owner,
                                                info.owner,
                                                v_tag,
                                                mid_f,
                                                v_rule,
                                                Some(state.rule),
                                            ),
                                        );
                                        woken_a.insert(s_mid);
                                        cur_mid = s_mid + 1;
                                    }
                                } else if let (true, Some(mid_leaf)) =
                                    (can_fold_mids, whole_mid_leaf)
                                {
                                    veiled_skip_until = veiled_skip_until.max(end_idx);
                                    let queued_hits = if pieces.is_initial_open() {
                                        collect_queued_in(
                                            (p_idx + 2)..end_idx.saturating_sub(1),
                                            &queued_veiled_leads,
                                            &queued_veiled_peers,
                                            &queued_forced_marks,
                                        )
                                    } else {
                                        Vec::new()
                                    };
                                    plan_veiled_middle_pieces(
                                        (pieces, stale_spans),
                                        (
                                            &mut woken_a,
                                            &mut forced_veiled_mids,
                                            veil_folds.entry(p_idx).or_default(),
                                        ),
                                        (p_idx + 1)..end_idx,
                                        (end_owner, info.owner),
                                        mid_leaf,
                                        Some(state.rule),
                                        &queued_hits,
                                    );
                                } else {
                                    for mid_idx in (p_idx + 1)..end_idx {
                                        let mid_p = pieces.piece_at(mid_idx);
                                        let one_leaf = whole_mid_leaf.or_else(|| {
                                            bare_mid_leaf_in(
                                                &raw_sink_events,
                                                mid_p.bounds.start,
                                                mid_p.bounds.end,
                                            )
                                        });
                                        if let Some((v_start, v_tag, v_flag, v_rule)) = one_leaf {
                                            let mid_f = v_flag
                                                | if v_start < mid_p.bounds.start {
                                                    super::probe::SPLIT_CONT_LEAF
                                                } else {
                                                    0
                                                };
                                            let same_veiled_mid =
                                                mid_p.prior.as_ref().is_some_and(|pr| {
                                                    pr.lex.is_veiled_middle
                                                        && pr.lex.veiled_mid_rule
                                                            == Some(state.rule)
                                                        && pr.lex.has_non_content_veil
                                                            == (v_tag != RecTag::CONTENT)
                                                        && pr.lex.veiled_owner == Some(end_owner)
                                                        && pr.lex.veil_source_owner
                                                            == Some(info.owner)
                                                }) && !is_stale_piece(
                                                    stale_spans,
                                                    &woken_a,
                                                    mid_idx,
                                                );
                                            if same_veiled_mid {
                                                continue;
                                            }
                                            forced_veiled_mids.insert(
                                                mid_idx,
                                                (
                                                    end_owner,
                                                    info.owner,
                                                    v_tag,
                                                    mid_f,
                                                    v_rule,
                                                    Some(state.rule),
                                                ),
                                            );
                                            woken_a.insert(mid_idx);
                                        } else {
                                            let mid_len =
                                                mid_p.bounds.end.saturating_sub(mid_p.bounds.start);
                                            let mut mid_evs = slice_draft_events_for_piece(
                                                &raw_sink_events,
                                                mid_p.bounds.start,
                                                mid_len,
                                            );
                                            queued_veiled_leads.insert(
                                                mid_idx,
                                                (
                                                    mid_p.bounds.end,
                                                    end_owner,
                                                    info.owner,
                                                    None,
                                                    core::mem::take(&mut mid_evs),
                                                    raw_sink_texts.clone(),
                                                    raw_sink_attrs.clone(),
                                                ),
                                            );
                                            woken_a.insert(mid_idx);
                                        }
                                    }
                                }

                                if let Some(end_p) = end_p_opt {
                                    let end_len =
                                        end_p.bounds.end.saturating_sub(end_p.bounds.start);
                                    let mut end_evs = slice_draft_events_for_piece(
                                        &raw_sink_events,
                                        end_p.bounds.start,
                                        end_len,
                                    );
                                    end_evs.push(DraftEvent::Exit {
                                        end: next_pos
                                            .saturating_sub(end_p.bounds.start)
                                            .min(end_len),
                                        rule: state.rule,
                                    });
                                    queued_veiled_leads.insert(
                                        end_idx,
                                        (
                                            next_pos,
                                            info.owner,
                                            info.owner,
                                            Some(ElemState {
                                                aux: NONE_LINK,
                                                ..state
                                            }),
                                            end_evs,
                                            raw_sink_texts,
                                            raw_sink_attrs,
                                        ),
                                    );
                                    woken_a.insert(end_idx);
                                }
                                pos = next_pos;
                            }
                            plain_run = (0, 0);
                            matched_step = true;
                            break;
                        }
                        InlineOutcome::Candidate {
                            next_pos,
                            read_to,
                            token,
                        } => {
                            plain_run = (0, 0);
                            max_read_to = max_read_to.max(read_to);
                            let ord = next_ord;
                            next_ord += 1;
                            let cand_bounds = Bounds::new(pos, next_pos.min(b_hi));
                            let rel_cand =
                                Bounds::new(cand_bounds.start - b_lo, cand_bounds.end - b_lo);

                            if phase == Phase::Bracket {
                                if token.can_close {
                                    fusable_ws = 0;
                                    let mut advance_end = cand_bounds.end;
                                    rel_items.push(RelLexItem::BracketClose {
                                        ord,
                                        rel: rel_cand,
                                        rule: spec.id,
                                    });
                                    if let Some((open, inner_span)) = bra_stack.pop_last_bra() {
                                        let has_inner_link = inner_span.has_link_barrier;
                                        let open_bounds = fresh_ahead
                                            .bra_open_bounds(open.piece_owner, open.local_ord);
                                        let open_start =
                                            open_bounds.map_or(cand_bounds.start, |ob| ob.start);
                                        let far_open_idx = (open.piece_owner != info.owner)
                                            .then(|| pieces.piece_index_of_owner(open.piece_owner))
                                            .flatten()
                                            .filter(|&oi| oi < hole_lo_idx);

                                        let verdict = if let Some(pair_fn) = hooks.pair {
                                            let mut open_hole_list = crate::text::HoleList::new();
                                            let mut open_hole_hi: Option<usize> = None;
                                            let mut open_hole_prev_end = 0usize;
                                            let mut open_leaf_cache = crate::text::LeafCache::new();
                                            loop {
                                                sink.clear();
                                                let ahead_view = SpanAhead::of(&fresh_ahead);
                                                let open_holes_slice = if far_open_idx.is_some() {
                                                    open_hole_list.as_slice()
                                                } else {
                                                    hole_list.as_slice()
                                                };
                                                let mut check = PairCheck {
                                                    features: table.features_mask(),
                                                    table_opt: Some(table),
                                                    cursor: text.cursor_cached(
                                                        Bounds::new(cand_bounds.end, host.end),
                                                        hole_list.as_slice(),
                                                        &mut leaf_cache,
                                                    ),
                                                    open_cursor: text.cursor_cached(
                                                        Bounds::new(open_start, cand_bounds.start),
                                                        open_holes_slice,
                                                        &mut open_leaf_cache,
                                                    ),
                                                    host_bounds: host,
                                                    open_bounds,
                                                    close_bounds: cand_bounds,
                                                    has_inner_link,
                                                    inner_span,
                                                    piece_start: b_lo,
                                                    ahead: ahead_view,
                                                    defs,
                                                    sink: &mut sink,
                                                };
                                                let v = pair_fn(&mut check, open.token, token);
                                                if let Some(oi) = far_open_idx {
                                                    if sink.open_read_to > open_start
                                                        && host.end > 0
                                                    {
                                                        let need_open_reach = sink
                                                            .open_read_to
                                                            .min(cand_bounds.start);
                                                        if open_hole_hi.is_none()
                                                            || need_open_reach > open_hole_prev_end
                                                        {
                                                            let next_from = if let Some(cur_hi) =
                                                                open_hole_hi
                                                            {
                                                                cur_hi + 1
                                                            } else {
                                                                open_hole_prev_end = if oi == 0 {
                                                                    host.start
                                                                } else {
                                                                    pieces.piece_at(oi).bounds.start
                                                                };
                                                                oi
                                                            };
                                                            if next_from <= p_idx {
                                                                let span_w = open_hole_prev_end
                                                                    .saturating_sub(open_start)
                                                                    .max(256);
                                                                let expand_to = need_open_reach
                                                                    .max(
                                                                        open_hole_prev_end + span_w,
                                                                    )
                                                                    .min(cand_bounds.start)
                                                                    .min(host.end);
                                                                let aim_open_hi =
                                                                    (pieces.piece_index_of_offset(
                                                                        expand_to.saturating_sub(1),
                                                                    ) + 1)
                                                                        .min(p_idx)
                                                                        .max(next_from);
                                                                let prev_open_snap = (
                                                                    open_hole_list.as_slice().len(),
                                                                    open_hole_list
                                                                        .as_slice()
                                                                        .spans()
                                                                        .last()
                                                                        .map(|s| s.bounds),
                                                                );
                                                                pieces.collect_piece_holes(
                                                                    next_from..(aim_open_hi + 1),
                                                                    &mut open_hole_prev_end,
                                                                    &mut open_hole_list,
                                                                );
                                                                open_hole_hi = Some(aim_open_hi);
                                                                let cur_open_snap = (
                                                                    open_hole_list.as_slice().len(),
                                                                    open_hole_list
                                                                        .as_slice()
                                                                        .spans()
                                                                        .last()
                                                                        .map(|s| s.bounds),
                                                                );
                                                                if cur_open_snap != prev_open_snap {
                                                                    continue;
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                                let v_reach = match v {
                                                    PairVerdict::Paired {
                                                        suffix_end,
                                                        read_to: pr,
                                                        ..
                                                    } => suffix_end
                                                        .unwrap_or(cand_bounds.end)
                                                        .max(pr),
                                                    PairVerdict::UnclosedSuffix {
                                                        read_to: pr,
                                                        ..
                                                    }
                                                    | PairVerdict::Unresolved {
                                                        read_to: pr, ..
                                                    } => pr,
                                                    PairVerdict::Pass => cand_bounds.end,
                                                };
                                                if v_reach > hole_prev_end
                                                    && hole_hi_idx + 1 < count
                                                {
                                                    let span_w = hole_prev_end
                                                        .saturating_sub(b_lo)
                                                        .max(1024);
                                                    let expand_to = v_reach
                                                        .max(hole_prev_end + span_w)
                                                        .min(host.end);
                                                    let prev_snap = (
                                                        hole_list.as_slice().len(),
                                                        hole_list
                                                            .as_slice()
                                                            .spans()
                                                            .last()
                                                            .map(|s| s.bounds),
                                                    );
                                                    ensure_holes_to(
                                                        expand_to,
                                                        (&mut hole_hi_idx, &mut hole_prev_end),
                                                        &mut hole_list,
                                                    );
                                                    let cur_snap = (
                                                        hole_list.as_slice().len(),
                                                        hole_list
                                                            .as_slice()
                                                            .spans()
                                                            .last()
                                                            .map(|s| s.bounds),
                                                    );
                                                    if cur_snap != prev_snap {
                                                        continue;
                                                    }
                                                }
                                                break v;
                                            }
                                        } else {
                                            sink.clear();
                                            PairVerdict::Pass
                                        };
                                        for key in sink.probed_defs.drain(..) {
                                            if !probed_defs.contains(&key) {
                                                probed_defs.push(key);
                                            }
                                        }

                                        match verdict {
                                            PairVerdict::Paired {
                                                mut state,
                                                open_take,
                                                suffix_end,
                                                read_to: pair_read,
                                                forms_link,
                                                lone_close,
                                                ..
                                            } => {
                                                max_read_to = max_read_to.max(pair_read);
                                                let resume_at =
                                                    suffix_end.unwrap_or(cand_bounds.end);
                                                if (pair_read > resume_at && pair_read >= host.end)
                                                    || (cand_bounds.end == host.end
                                                        && suffix_end.is_none())
                                                {
                                                    exhausted_to_end = true;
                                                }
                                                let paired_hooks = table
                                                    .spec_of(state.rule)
                                                    .and_then(|sp| sp.inline);
                                                let rule_forms_link = forms_link
                                                    || paired_hooks.is_some_and(|ih| ih.forms_link);
                                                let walls_label =
                                                    (open.token.flag & PAIR_WALLS_LABEL) != 0;
                                                let want_barrier = rule_forms_link
                                                    || (!walls_label && has_inner_link);
                                                let closed_span = BraSpan {
                                                    has_link_barrier: want_barrier,
                                                    has_non_space_tab: true,
                                                    cite: CiteScan::INK_TOKEN,
                                                };
                                                bra_stack.push_span(closed_span);
                                                p_pushed.close_one(closed_span, &mut p_popped);

                                                for (mb, mark_code, mrule) in
                                                    sink.post_marks.drain(..)
                                                {
                                                    if mb.start >= resume_at {
                                                        if mb.start < b_hi {
                                                            forced_marks.insert(
                                                                mb.start,
                                                                (mb.end, mark_code, 0, mrule),
                                                            );
                                                        } else if mb.start < host.end {
                                                            let dst_idx = pieces
                                                                .piece_index_of_offset(mb.start);
                                                            let dst_owner =
                                                                pieces.piece_at(dst_idx).owner;
                                                            if !cross_forced_mark_owners
                                                                .contains(&dst_owner)
                                                            {
                                                                cross_forced_mark_owners
                                                                    .push(dst_owner);
                                                            }
                                                            queued_forced_marks
                                                                .entry(dst_idx)
                                                                .or_default()
                                                                .push((
                                                                    info.owner, mb.start, mb.end,
                                                                    mark_code, 0, mrule,
                                                                ));
                                                            woken_a.insert(dst_idx);
                                                        }
                                                    }
                                                }
                                                for (uk, ub) in sink.unresolved_defs.drain(..) {
                                                    let rs =
                                                        ub.start.saturating_sub(b_lo).min(p_len);
                                                    let re = ub.end.saturating_sub(b_lo).min(p_len);
                                                    unresolved_defs.push((uk, Bounds::new(rs, re)));
                                                }

                                                let raw_sfx_texts = sink.texts.clone();
                                                let raw_sfx_attrs = sink.attrs.clone();
                                                let raw_sfx_events = sink.events.clone();
                                                let abs_suffix_events = remap_sink_slots(
                                                    &mut state,
                                                    &mut sink,
                                                    &mut p_texts,
                                                    &mut p_attrs,
                                                );
                                                let rel_suffix_events =
                                                    slice_draft_events_for_piece(
                                                        &abs_suffix_events,
                                                        b_lo,
                                                        p_len,
                                                    );
                                                let splits_on_semi = table
                                                    .spec_of(state.rule)
                                                    .and_then(|sp| sp.inline)
                                                    .and_then(|ih| ih.splits_scope_on_semi)
                                                    .is_some_and(|pred| pred(state));
                                                let direct_sfx =
                                                    has_direct_suffix_delim(&raw_sfx_events);

                                                if let Some(ob) = open_bounds {
                                                    if open.piece_owner == info.owner {
                                                        local_formed.push(RelFormedBra {
                                                            open_ord: open.local_ord,
                                                            close_ord: ord,
                                                            open_rel: Bounds::new(
                                                                ob.start - b_lo,
                                                                ob.end - b_lo,
                                                            ),
                                                            open_take,
                                                            close_rel: rel_cand,
                                                            suffix_end_rel: resume_at - b_lo,
                                                            state,
                                                            lone_close,
                                                            has_direct_sfx: direct_sfx,
                                                            forms_link: rule_forms_link,
                                                            rel_suffix_events,
                                                        });
                                                    } else {
                                                        let (aux_texts, aux_attr) =
                                                            extract_side_meta(
                                                                state, &p_texts, &p_attrs,
                                                            );
                                                        cross_closes.push(CrossBraClose {
                                                            close_ord: ord,
                                                            open_owner: open.piece_owner,
                                                            open_ord: open.local_ord,
                                                            open_take,
                                                            close_rel: rel_cand,
                                                            suffix_end_rel: resume_at - b_lo,
                                                            state,
                                                            lone_close,
                                                            has_direct_sfx: direct_sfx,
                                                            forms_link: rule_forms_link,
                                                            splits_on_semi,
                                                            aux_texts,
                                                            aux_attr,
                                                            rel_suffix_events,
                                                        });
                                                    }
                                                }

                                                if resume_at > b_hi {
                                                    veiled_to_rel = resume_at - b_lo;
                                                    let init_open = if direct_sfx && !lone_close {
                                                        open_bounds.map(|ob| {
                                                            let open_prefix = table
                                                                .spec_of(open.token.rule)
                                                                .and_then(|sp| sp.inline)
                                                                .map_or(0, |ih| {
                                                                    usize::from(
                                                                        ih.unpaired_prefix_len,
                                                                    )
                                                                });
                                                            let eff_end = if open_prefix > 0
                                                                && state.rule != open.token.rule
                                                                && ob.end > ob.start + open_prefix
                                                            {
                                                                ob.start + open_prefix
                                                            } else {
                                                                ob.end
                                                            };
                                                            let ob_len =
                                                                eff_end.saturating_sub(ob.start);
                                                            let take_open = if open_take == 0
                                                                || open_take > ob_len
                                                            {
                                                                ob_len
                                                            } else {
                                                                open_take
                                                            };
                                                            let pair_abs = eff_end - take_open;
                                                            let open_pi = pieces
                                                                .piece_index_of_offset(pair_abs);
                                                            (pair_abs, open_pi, open.piece_owner)
                                                        })
                                                    } else {
                                                        None
                                                    };
                                                    for (
                                                        oi,
                                                        o_rel,
                                                        o_ow,
                                                        ci,
                                                        c_rel,
                                                        c_ow,
                                                        pair_ord,
                                                    ) in collect_cross_veiled_pairs(
                                                        init_open,
                                                        &raw_sfx_events,
                                                    ) {
                                                        if oi == p_idx {
                                                            local_veiled_peers.push((
                                                                o_rel, c_ow, true, pair_ord,
                                                            ));
                                                        } else if oi > p_idx {
                                                            queued_veiled_peers
                                                                .entry(oi)
                                                                .or_default()
                                                                .push((
                                                                    o_rel, c_ow, true, pair_ord,
                                                                ));
                                                            woken_a.insert(oi);
                                                        }
                                                        queued_veiled_peers
                                                            .entry(ci)
                                                            .or_default()
                                                            .push((c_rel, o_ow, false, pair_ord));
                                                        woken_a.insert(ci);
                                                    }
                                                    let end_idx = pieces.piece_index_of_offset(
                                                        resume_at
                                                            .saturating_sub(1)
                                                            .min(host.end - 1),
                                                    );
                                                    let end_p_opt = (end_idx > p_idx
                                                        && end_idx < count)
                                                        .then(|| pieces.piece_at(end_idx));
                                                    if let Some(ref ep) = end_p_opt {
                                                        veiled_end_owner = Some(ep.owner);
                                                        veiled_skips_mid = end_idx > p_idx + 1;
                                                    }
                                                    let whole_mid_leaf =
                                                        end_p_opt.as_ref().and_then(|ep| {
                                                            bare_mid_leaf_in(
                                                                &raw_sfx_events,
                                                                b_hi,
                                                                ep.bounds.start,
                                                            )
                                                        });
                                                    let sfx_opener_kept =
                                                        end_p_opt.as_ref().is_some_and(|ep| {
                                                            info.prior.as_ref().is_some_and(|pr| {
                                                                pr.lex.veiled_end_owner
                                                                    == Some(ep.owner)
                                                            })
                                                        });
                                                    let sfx_closer_kept = end_p_opt
                                                        .as_ref()
                                                        .and_then(|ep| ep.prior.as_ref())
                                                        .is_some_and(|epr| {
                                                            epr.lex.veil_source_owner
                                                                == Some(info.owner)
                                                                && epr.lex.veiled_owner
                                                                    == Some(open.piece_owner)
                                                        });
                                                    let reuse_veiled_mids = whole_mid_leaf
                                                        .is_some()
                                                        && old_veiled_end == Some(end_idx)
                                                        && (sfx_opener_kept || sfx_closer_kept)
                                                        && pieces
                                                            .all_veiled_in((p_idx + 1)..end_idx);
                                                    let can_fold_sfx_mids = matches!(
                                                        whole_mid_leaf,
                                                        Some((
                                                            _,
                                                            RecTag::CONTENT | RecTag::LITERAL,
                                                            _,
                                                            _
                                                        ))
                                                    );
                                                    if let (
                                                        true,
                                                        Some((v_start, v_tag, v_flag, v_rule)),
                                                    ) = (reuse_veiled_mids, whole_mid_leaf)
                                                    {
                                                        veiled_skip_until =
                                                            veiled_skip_until.max(end_idx);
                                                        let mut cur_mid = p_idx + 1;
                                                        while let Some(s_mid) = next_stale_from(
                                                            stale_spans,
                                                            &woken_a,
                                                            cur_mid,
                                                        ) {
                                                            if s_mid >= end_idx {
                                                                break;
                                                            }
                                                            let s_p = pieces.piece_at(s_mid);
                                                            let mid_f = v_flag
                                                                | if v_start < s_p.bounds.start {
                                                                    super::probe::SPLIT_CONT_LEAF
                                                                } else {
                                                                    0
                                                                };
                                                            forced_veiled_mids.insert(
                                                                s_mid,
                                                                (
                                                                    open.piece_owner,
                                                                    info.owner,
                                                                    v_tag,
                                                                    mid_f,
                                                                    v_rule,
                                                                    None,
                                                                ),
                                                            );
                                                            woken_a.insert(s_mid);
                                                            cur_mid = s_mid + 1;
                                                        }
                                                    } else if let (true, Some(mid_leaf)) =
                                                        (can_fold_sfx_mids, whole_mid_leaf)
                                                    {
                                                        veiled_skip_until =
                                                            veiled_skip_until.max(end_idx);
                                                        let queued_hits =
                                                            if pieces.is_initial_open() {
                                                                collect_queued_in(
                                                                    (p_idx + 2)
                                                                        ..end_idx.saturating_sub(1),
                                                                    &queued_veiled_leads,
                                                                    &queued_veiled_peers,
                                                                    &queued_forced_marks,
                                                                )
                                                            } else {
                                                                Vec::new()
                                                            };
                                                        plan_veiled_middle_pieces(
                                                            (pieces, stale_spans),
                                                            (
                                                                &mut woken_a,
                                                                &mut forced_veiled_mids,
                                                                veil_folds
                                                                    .entry(p_idx)
                                                                    .or_default(),
                                                            ),
                                                            (p_idx + 1)..end_idx,
                                                            (open.piece_owner, info.owner),
                                                            mid_leaf,
                                                            None,
                                                            &queued_hits,
                                                        );
                                                    } else {
                                                        for mid_idx in (p_idx + 1)..end_idx {
                                                            let mid_p = pieces.piece_at(mid_idx);
                                                            let one_leaf =
                                                                whole_mid_leaf.or_else(|| {
                                                                    bare_mid_leaf_in(
                                                                        &raw_sfx_events,
                                                                        mid_p.bounds.start,
                                                                        mid_p.bounds.end,
                                                                    )
                                                                });
                                                            if let Some((
                                                                v_start,
                                                                v_tag,
                                                                v_flag,
                                                                v_rule,
                                                            )) = one_leaf
                                                            {
                                                                let mid_f = v_flag
                                                                    | if v_start
                                                                        < mid_p.bounds.start
                                                                    {
                                                                        super::probe::SPLIT_CONT_LEAF
                                                                    } else {
                                                                        0
                                                                    };
                                                                let same_veiled_mid = mid_p
                                                                    .prior
                                                                    .as_ref()
                                                                    .is_some_and(|pr| {
                                                                        pr.lex.is_veiled_middle
                                                                            && pr
                                                                                .lex
                                                                                .veiled_mid_rule
                                                                                .is_none()
                                                                            && pr
                                                                                .lex
                                                                                .has_non_content_veil
                                                                                == (v_tag
                                                                                    != RecTag::CONTENT)
                                                                            && pr.lex.veiled_owner
                                                                                == Some(
                                                                                    open.piece_owner,
                                                                                )
                                                                            && pr
                                                                                .lex
                                                                                .veil_source_owner
                                                                                == Some(info.owner)
                                                                    })
                                                                    && !is_stale_piece(
                                                                        stale_spans,
                                                                        &woken_a,
                                                                        mid_idx,
                                                                    );
                                                                if same_veiled_mid {
                                                                    continue;
                                                                }
                                                                forced_veiled_mids.insert(
                                                                    mid_idx,
                                                                    (
                                                                        open.piece_owner,
                                                                        info.owner,
                                                                        v_tag,
                                                                        mid_f,
                                                                        v_rule,
                                                                        None,
                                                                    ),
                                                                );
                                                                woken_a.insert(mid_idx);
                                                            } else {
                                                                let mid_len = mid_p
                                                                    .bounds
                                                                    .end
                                                                    .saturating_sub(
                                                                        mid_p.bounds.start,
                                                                    );
                                                                let mid_evs =
                                                                    slice_draft_events_for_piece(
                                                                        &raw_sfx_events,
                                                                        mid_p.bounds.start,
                                                                        mid_len,
                                                                    );
                                                                queued_veiled_leads.insert(
                                                                    mid_idx,
                                                                    (
                                                                        mid_p.bounds.end,
                                                                        open.piece_owner,
                                                                        info.owner,
                                                                        None,
                                                                        mid_evs,
                                                                        raw_sfx_texts.clone(),
                                                                        raw_sfx_attrs.clone(),
                                                                    ),
                                                                );
                                                                woken_a.insert(mid_idx);
                                                            }
                                                        }
                                                    }
                                                    if let Some(end_p) = end_p_opt {
                                                        let end_len = end_p
                                                            .bounds
                                                            .end
                                                            .saturating_sub(end_p.bounds.start);
                                                        let mut end_evs =
                                                            slice_draft_events_for_piece(
                                                                &raw_sfx_events,
                                                                end_p.bounds.start,
                                                                end_len,
                                                            );
                                                        end_evs.push(DraftEvent::Exit {
                                                            end: resume_at
                                                                .saturating_sub(end_p.bounds.start)
                                                                .min(end_len),
                                                            rule: state.rule,
                                                        });
                                                        queued_veiled_leads.insert(
                                                            end_idx,
                                                            (
                                                                resume_at,
                                                                open.piece_owner,
                                                                info.owner,
                                                                Some(ElemState {
                                                                    aux: NONE_LINK,
                                                                    ..state
                                                                }),
                                                                end_evs,
                                                                raw_sfx_texts,
                                                                raw_sfx_attrs,
                                                            ),
                                                        );
                                                        woken_a.insert(end_idx);
                                                    }
                                                }

                                                pos = resume_at;
                                                matched_step = true;
                                                break;
                                            }
                                            PairVerdict::UnclosedSuffix {
                                                extra_close_len,
                                                quote_marks,
                                                read_to: pair_read,
                                            } => {
                                                max_read_to = max_read_to.max(pair_read);
                                                if pair_read >= host.end {
                                                    exhausted_to_end = true;
                                                }
                                                if open.piece_owner == info.owner {
                                                    set_ord_bit(
                                                        &mut unclosed_open_bits,
                                                        open.local_ord,
                                                    );
                                                } else {
                                                    cross_unclosed_aims
                                                        .push((open.piece_owner, open.local_ord));
                                                }
                                                set_ord_bit(&mut unclosed_inner_bits, ord);
                                                if extra_close_len > 0 {
                                                    let mut ec = text.cursor_cached(
                                                        Bounds::new(cand_bounds.end, host.end),
                                                        hole_list.as_slice(),
                                                        &mut leaf_cache,
                                                    );
                                                    let over_start = ec.pos();
                                                    ec.step(extra_close_len);
                                                    let raw_ext_end = ec.pos().min(host.end);
                                                    let ext_end = raw_ext_end.min(b_hi);
                                                    let mut close_rule_raw = 0u16;
                                                    if let Some(RelLexItem::BracketClose {
                                                        rel: cb,
                                                        rule: cr,
                                                        ..
                                                    }) = rel_items.last_mut()
                                                    {
                                                        cb.end = ext_end - b_lo;
                                                        close_rule_raw = cr.0;
                                                    }
                                                    if raw_ext_end > b_hi && b_hi < host.end {
                                                        let cont_start = over_start.max(b_hi);
                                                        if cont_start < raw_ext_end {
                                                            let dst_idx = pieces
                                                                .piece_index_of_offset(cont_start);
                                                            let dst_owner =
                                                                pieces.piece_at(dst_idx).owner;
                                                            if !cross_forced_mark_owners
                                                                .contains(&dst_owner)
                                                            {
                                                                cross_forced_mark_owners
                                                                    .push(dst_owner);
                                                            }
                                                            queued_forced_marks
                                                                .entry(dst_idx)
                                                                .or_default()
                                                                .push((
                                                                    info.owner,
                                                                    cont_start,
                                                                    raw_ext_end,
                                                                    RecTag::delimiter(
                                                                        MarkRole::Inner,
                                                                        MarkState::Unclosed,
                                                                    ),
                                                                    super::probe::SPLIT_CONT_LEAF,
                                                                    close_rule_raw,
                                                                ));
                                                            woken_a.insert(dst_idx);
                                                        }
                                                    }
                                                    advance_end = ext_end;
                                                }
                                                for q_at in quote_marks {
                                                    let q_tag = RecTag::delimiter(
                                                        MarkRole::Inner,
                                                        MarkState::Unclosed,
                                                    );
                                                    if q_at < b_hi {
                                                        forced_marks
                                                            .insert(q_at, (q_at + 1, q_tag, 0, 0));
                                                    } else if q_at < host.end {
                                                        let dst_idx =
                                                            pieces.piece_index_of_offset(q_at);
                                                        let dst_owner =
                                                            pieces.piece_at(dst_idx).owner;
                                                        if !cross_forced_mark_owners
                                                            .contains(&dst_owner)
                                                        {
                                                            cross_forced_mark_owners
                                                                .push(dst_owner);
                                                        }
                                                        queued_forced_marks
                                                            .entry(dst_idx)
                                                            .or_default()
                                                            .push((
                                                                info.owner,
                                                                q_at,
                                                                q_at + 1,
                                                                q_tag,
                                                                0,
                                                                0,
                                                            ));
                                                        woken_a.insert(dst_idx);
                                                    }
                                                }
                                                let closed_span = BraSpan {
                                                    has_link_barrier: has_inner_link,
                                                    has_non_space_tab: true,
                                                    cite: CiteScan::INK_TOKEN,
                                                };
                                                bra_stack.push_span(closed_span);
                                                p_pushed.close_one(closed_span, &mut p_popped);
                                            }
                                            PairVerdict::Unresolved {
                                                probed_def,
                                                literal_marks,
                                                read_to: pair_read,
                                            } => {
                                                max_read_to = max_read_to.max(pair_read);
                                                if cand_bounds.end == host.end {
                                                    exhausted_to_end = true;
                                                }
                                                if let Some((dk, db)) = probed_def {
                                                    let rs =
                                                        db.start.saturating_sub(b_lo).min(p_len);
                                                    let re = db.end.saturating_sub(b_lo).min(p_len);
                                                    unresolved_defs.push((dk, Bounds::new(rs, re)));
                                                }
                                                if open.piece_owner == info.owner {
                                                    set_ord_bit(
                                                        &mut unresolved_bits,
                                                        open.local_ord,
                                                    );
                                                } else {
                                                    cross_unres_aims
                                                        .push((open.piece_owner, open.local_ord));
                                                }
                                                set_ord_bit(&mut unresolved_bits, ord);
                                                for l_at in literal_marks {
                                                    if l_at < b_hi {
                                                        forced_marks.insert(
                                                            l_at,
                                                            (l_at + 1, RecTag::LITERAL, 0, 0),
                                                        );
                                                    } else if l_at < host.end {
                                                        let dst_idx =
                                                            pieces.piece_index_of_offset(l_at);
                                                        let dst_owner =
                                                            pieces.piece_at(dst_idx).owner;
                                                        if !cross_forced_mark_owners
                                                            .contains(&dst_owner)
                                                        {
                                                            cross_forced_mark_owners
                                                                .push(dst_owner);
                                                        }
                                                        queued_forced_marks
                                                            .entry(dst_idx)
                                                            .or_default()
                                                            .push((
                                                                info.owner,
                                                                l_at,
                                                                l_at + 1,
                                                                RecTag::LITERAL,
                                                                0,
                                                                0,
                                                            ));
                                                        woken_a.insert(dst_idx);
                                                    }
                                                }
                                                let closed_span = BraSpan {
                                                    has_link_barrier: has_inner_link,
                                                    has_non_space_tab: true,
                                                    cite: CiteScan::INK_TOKEN,
                                                };
                                                bra_stack.push_span(closed_span);
                                                p_pushed.close_one(closed_span, &mut p_popped);
                                            }
                                            PairVerdict::Pass => {
                                                if cand_bounds.end == host.end {
                                                    exhausted_to_end = true;
                                                }
                                                if open.piece_owner == info.owner {
                                                    set_ord_bit(
                                                        &mut unresolved_bits,
                                                        open.local_ord,
                                                    );
                                                } else {
                                                    cross_unres_aims
                                                        .push((open.piece_owner, open.local_ord));
                                                }
                                                set_ord_bit(&mut unresolved_bits, ord);
                                                let closed_span = BraSpan {
                                                    has_link_barrier: has_inner_link,
                                                    has_non_space_tab: true,
                                                    cite: CiteScan::INK_TOKEN,
                                                };
                                                bra_stack.push_span(closed_span);
                                                p_pushed.close_one(closed_span, &mut p_popped);
                                            }
                                        }
                                    } else {
                                        p_unmatched_ket = true;
                                    }
                                    pos = advance_end;
                                    matched_step = true;
                                    break;
                                } else if token.can_open {
                                    let mut open_tok = token;
                                    if fusable_ws != 0 {
                                        open_tok.flag |= PAIR_AFTER_FUSABLE_ATOM;
                                    }
                                    fusable_ws = 0;
                                    fresh_ahead
                                        .fresh_bras
                                        .insert((info.owner, ord), cand_bounds);
                                    let idx_o = ord as usize;
                                    if idx_o >= bra_open_rel.len() {
                                        bra_open_rel.resize(idx_o + 1, None);
                                    }
                                    bra_open_rel[idx_o] = Some(rel_cand);
                                    rel_items.push(RelLexItem::BracketOpen {
                                        ord,
                                        rel: rel_cand,
                                        rule: spec.id,
                                        token: open_tok,
                                    });
                                    let sb = StackBra {
                                        piece_owner: info.owner,
                                        local_ord: ord,
                                        rule: spec.id,
                                        token: open_tok,
                                    };
                                    bra_stack.push_bra(sb);
                                    p_pushed.push_bra(sb);
                                    pos = cand_bounds.end;
                                    matched_step = true;
                                    break;
                                }
                            }

                            fusable_ws = 0;
                            bra_stack.push_span(BraSpan::INK);
                            p_pushed.push_span(BraSpan::INK);
                            let mut d_tok = token;
                            if next_pos > b_hi {
                                d_tok.flag |= DELIM_SPLIT_TAIL;
                                active_split_delim = Some((p_idx, next_pos, read_to, token));
                            }
                            rel_items.push(RelLexItem::DelimRun {
                                ord,
                                rel: rel_cand,
                                token: d_tok,
                            });
                            pos = cand_bounds.end;
                            matched_step = true;
                            break;
                        }
                    }
                }
                if matched_step {
                    break;
                }
            }

            if !matched_step {
                if let Some((ts_end, ts_has_ws)) = tail_space_end {
                    bra_stack.push_span(BraSpan::SPACE_TAB);
                    p_pushed.push_span(BraSpan::SPACE_TAB);
                    rel_items.push(RelLexItem::PlainText {
                        rel: Bounds::new(pos - b_lo, ts_end - b_lo),
                        has_word_space: ts_has_ws,
                    });
                    pos = ts_end;
                    continue;
                }
                let tail_cur = text.cursor_cached(
                    Bounds::new(pos, host.end),
                    hole_list.as_slice(),
                    &mut leaf_cache,
                );
                let marker_choice = forced_marks.remove(&pos).or_else(|| {
                    if !byte.is_ascii_punctuation() {
                        return None;
                    }
                    best_missed.and_then(|(tier, m_end, m_rule)| match tier {
                        3 => Some((
                            m_end,
                            RecTag::delimiter(MarkRole::Open, MarkState::Unclosed),
                            0,
                            m_rule.0,
                        )),
                        1 | 2 => Some((m_end, RecTag::LITERAL, 0, m_rule.0)),
                        _ => None,
                    })
                });
                if let Some((m_end, m_tag, m_flag, m_rule)) = marker_choice {
                    let raw_end = clamp_before_eol(&tail_cur, m_end, next_hole_start);
                    let end = raw_end.min(b_hi);
                    if raw_end > b_hi && b_hi < host.end {
                        let dst_idx = pieces.piece_index_of_offset(b_hi);
                        if dst_idx > p_idx {
                            let dst_owner = pieces.piece_at(dst_idx).owner;
                            if !cross_forced_mark_owners.contains(&dst_owner) {
                                cross_forced_mark_owners.push(dst_owner);
                            }
                            queued_forced_marks.entry(dst_idx).or_default().push((
                                info.owner,
                                b_hi,
                                raw_end,
                                m_tag,
                                super::probe::SPLIT_CONT_LEAF,
                                m_rule,
                            ));
                            woken_a.insert(dst_idx);
                        }
                    }
                    if end > pos {
                        let m_span =
                            scan_bra_span_cur(tail_cur, end, sec_split_mask, &mut fusable_ws);
                        bra_stack.push_span(m_span);
                        p_pushed.push_span(m_span);
                        update_plain_run_cur(tail_cur, end, &mut plain_run);
                        let prev_slash =
                            rel_prev_is_plain_or_literal(&rel_items, b_lo, pos, prev_ended_plain)
                                && tail_cur
                                    .prev_pos_before(host.start, pos)
                                    .is_some_and(|(_, b)| esc_mask.has(b));
                        let has_ws = plain_has_word_space_cur(tail_cur, end, prev_slash, esc_mask);
                        rel_items.push(RelLexItem::MarkerLeaf {
                            rel: Bounds::new(pos - b_lo, end - b_lo),
                            tag: m_tag,
                            flag: m_flag,
                            rule_or_depth: m_rule,
                            has_word_space: has_ws,
                        });
                        pos = end;
                        continue;
                    }
                }

                step_plain_run(&mut plain_run, byte);
                let step = tail_cur.peek_char().map_or(1, char::len_utf8);
                let mut sc = tail_cur;
                sc.step(step);
                let end = sc.pos().min(b_hi);
                let s_span = if sec_split_mask.has(byte) {
                    fusable_ws = 0;
                    BraSpan::SEMI
                } else if byte == b' ' || byte == b'\t' {
                    BraSpan::SPACE_TAB
                } else {
                    fusable_ws = 0;
                    BraSpan::INK
                };
                bra_stack.push_span(s_span);
                p_pushed.push_span(s_span);
                let has_space = byte == b'\t'
                    || (byte == b' '
                        && !(rel_prev_is_plain_or_literal(
                            &rel_items,
                            b_lo,
                            pos,
                            prev_ended_plain,
                        ) && tail_cur
                            .prev_pos_before(host.start, pos)
                            .is_some_and(|(_, b)| esc_mask.has(b))));
                if end <= next_hole_start {
                    if let Some(RelLexItem::PlainText {
                        rel,
                        has_word_space,
                    }) = rel_items.last_mut()
                    {
                        if b_lo + rel.end == pos {
                            rel.end = end - b_lo;
                            *has_word_space = *has_word_space || has_space;
                            pos = end;
                            continue;
                        }
                    }
                }
                rel_items.push(RelLexItem::PlainText {
                    rel: Bounds::new(pos - b_lo, end - b_lo),
                    has_word_space: has_space,
                });
                pos = end;
            }
        }

        let after_start = text
            .cursor_cached(
                Bounds::new(b_hi, host.end),
                hole_list.as_slice(),
                &mut leaf_cache,
            )
            .pos();
        let text_exit = pos == b_hi || pos == after_start;
        p_bra_tr.flow.text_entry_and_exit = text_entry && text_exit;
        p_bra_tr.flow.has_unmatched_ket_past_popped = p_unmatched_ket;
        p_bra_tr.flow.popped_bras = p_popped;
        p_bra_tr.pushed = p_pushed.into_tree();
        p_bra_tr.refresh_flow_ctx();

        let next_bra_state = BraState {
            lex_mode: u8::from(!text_exit),
            entries: bra_stack.into_tree(),
        };
        bra_state = next_bra_state.clone();

        let ends_with_fusable_atom = if tail_veiled_events.is_empty() && veiled_to_rel == p_len {
            fusable_ws
        } else {
            0
        };

        let ends_with_attr_base = if veiled_to_rel == p_len {
            let cand_st = match rel_items.last() {
                Some(RelLexItem::Atom { rel, state, .. }) if rel.end == p_len => Some(*state),
                Some(RelLexItem::BracketClose { ord, .. }) => local_formed
                    .last()
                    .filter(|fb| fb.close_ord == *ord && fb.suffix_end_rel == p_len)
                    .map(|fb| fb.state)
                    .or_else(|| {
                        cross_closes
                            .last()
                            .filter(|cb| cb.close_ord == *ord && cb.suffix_end_rel == p_len)
                            .map(|cb| cb.state)
                    }),
                None => match lead_veiled_events.last().copied() {
                    Some(DraftEvent::Exit { end, rule }) if end == p_len => {
                        Some(lead_veiled_state.unwrap_or(ElemState {
                            rule,
                            ..ElemState::default()
                        }))
                    }
                    _ => None,
                },
                _ => None,
            };
            cand_st
                .filter(|st| {
                    table
                        .spec_of(st.rule)
                        .and_then(|s| s.inline)
                        .is_some_and(|ih| (ih.attaches_inline_attrs)(*st))
                })
                .map(|st| ElemState {
                    aux: NONE_LINK,
                    ..st
                })
        } else {
            None
        };
        if let Some(old_end_idx) = old_veiled_end {
            let uncov_lo = if veiled_to_rel > p_len {
                let new_end_idx = pieces
                    .piece_index_of_offset(
                        (b_lo + veiled_to_rel).saturating_sub(1).min(host.end - 1),
                    )
                    .min(count - 1);
                new_end_idx + 1
            } else {
                p_idx + 1
            };
            wake_unveiled_span(uncov_lo, old_end_idx, &mut woken_a);
        }
        wake_top_open_closer(p_idx, info.owner, &next_bra_state, &mut woken_a);
        if p_idx + 1 < count {
            if let Some(ref next_pr) = pieces.piece_at(p_idx + 1).prior {
                if next_pr.lex.entry_fusable_atom != ends_with_fusable_atom
                    || next_pr.lex.entry_attr_base != ends_with_attr_base
                {
                    woken_a.insert(p_idx + 1);
                }
            }
            split_a = pieces
                .prior_entry_bra_state_with(host, p_idx + 1, &mut prior_bra_cur)
                .as_ref()
                != Some(&next_bra_state);
        } else {
            split_a = false;
        }

        let new_lex = PieceInlineLex {
            piece_len: p_len,
            items: rel_items,
            bra_open_rel,
            local_formed,
            cross_closes,
            cross_unres_aims,
            cross_unclosed_aims,
            cross_forced_mark_owners,
            forced_mark_source_owners,
            unresolved_bits,
            unclosed_open_bits,
            unclosed_inner_bits,
            unsettled_bras: None,
            next_ord,
            texts: p_texts,
            attrs: p_attrs,
            probed_defs,
            sub_named_defs,
            unresolved_defs,
            bra_transfer: p_bra_tr,
            entry_bras: piece_entry_bras,
            exit_bras: next_bra_state,
            entry_fusable_atom: cur_entry_fusable,
            entry_attr_base: cur_entry_attr,
            rel_max_read_to: max_read_to.saturating_sub(b_lo),
            exhausted_to_end: exhausted_to_end || max_read_to >= host.end,
            ends_with_fusable_atom,
            ends_with_attr_base,
            veiled_to_rel,
            veiled_owner,
            veil_source_owner,
            veiled_end_owner,
            veiled_skips_mid,
            veiled_peers: local_veiled_peers,
            is_veiled_middle: false,
            veiled_mid_rule: None,
            has_non_content_veil: false,
            lead_veiled_events,
            tail_veiled_events,
            tail_veiled_word_break,
            tail_veiled_splits_sec,
        };
        lexed.insert(p_idx, std::sync::Arc::new(new_lex));
        p_idx += 1;
    }

    // Dispatch post-Stage-A nested bracket settling hooks (`InlineHooks::settle_brackets`)
    // across affected bracket clusters before reconciling `CrossBraOpen` / `CrossBraUnresolved`.
    let mut woken_b: std::collections::BTreeSet<usize> = lexed.keys().copied().collect();
    settle_formed_brackets_incremental(text, table, host, count, pieces, &mut lexed, &mut woken_b);

    // Reconcile cross-piece `CrossBraOpen`, `CrossBraUnresolved`, & `cross_bra_unclosed`
    // partnerships across `lexed` and any affected surviving opener pieces.
    let mut cross_opens_map: BTreeMap<usize, Vec<CrossBraOpen>> = BTreeMap::new();
    let mut cross_unres_map: BTreeMap<usize, Vec<(u32, OwnerId)>> = BTreeMap::new();
    let mut cross_unclosed_map: BTreeMap<usize, Vec<(u32, OwnerId)>> = BTreeMap::new();
    let mut relexed_owners: std::collections::BTreeSet<OwnerId> = std::collections::BTreeSet::new();
    for &c_idx in lexed.keys() {
        relexed_owners.insert(pieces.piece_at(c_idx).owner);
    }

    for (&c_idx, c_lex) in &lexed {
        let c_info = pieces.piece_at(c_idx);
        if let Some(ref prior) = c_info.prior {
            cross_opens_map.entry(c_idx).or_default();
            cross_unres_map.entry(c_idx).or_default();
            cross_unclosed_map.entry(c_idx).or_default();
            // Wake any opener piece that previously paired with `c_idx`!
            for old_cb in &prior.lex.cross_closes {
                if let Some(o_idx) = pieces.piece_index_of_owner(old_cb.open_owner) {
                    cross_opens_map.entry(o_idx).or_insert_with(|| {
                        if lexed.contains_key(&o_idx) {
                            Vec::new()
                        } else {
                            pieces.piece_at(o_idx).prior.map_or_else(Vec::new, |p| {
                                p.cross_bra_opens
                                    .iter()
                                    .filter(|x| !relexed_owners.contains(&x.close_owner))
                                    .cloned()
                                    .collect()
                            })
                        }
                    });
                } else {
                    push_external_owner(external_owners, old_cb.open_owner);
                }
            }
            for &(old_o_owner, _) in &prior.lex.cross_unres_aims {
                if let Some(o_idx) = pieces.piece_index_of_owner(old_o_owner) {
                    cross_unres_map.entry(o_idx).or_insert_with(|| {
                        if lexed.contains_key(&o_idx) {
                            Vec::new()
                        } else {
                            pieces.piece_at(o_idx).prior.map_or_else(Vec::new, |p| {
                                p.cross_bra_unres
                                    .iter()
                                    .copied()
                                    .filter(|&(_, co)| !relexed_owners.contains(&co))
                                    .collect()
                            })
                        }
                    });
                } else {
                    push_external_owner(external_owners, old_o_owner);
                }
            }
            for &(old_o_owner, _) in &prior.lex.cross_unclosed_aims {
                if let Some(o_idx) = pieces.piece_index_of_owner(old_o_owner) {
                    cross_unclosed_map.entry(o_idx).or_insert_with(|| {
                        if lexed.contains_key(&o_idx) {
                            Vec::new()
                        } else {
                            pieces.piece_at(o_idx).prior.map_or_else(Vec::new, |p| {
                                p.cross_bra_unclosed
                                    .iter()
                                    .copied()
                                    .filter(|&(_, co)| !relexed_owners.contains(&co))
                                    .collect()
                            })
                        }
                    });
                } else {
                    push_external_owner(external_owners, old_o_owner);
                }
            }
            // If `c_idx` itself is an opener piece that was re-lexed, retain surviving cross-opens
            // closed by untouched downstream pieces whose `(c_info.owner, local_ord)` still exits `c_idx`!
            for old_open in &prior.cross_bra_opens {
                let close_idx_opt = pieces.piece_index_of_owner(old_open.close_owner);
                if close_idx_opt.is_none() {
                    push_external_owner(external_owners, old_open.close_owner);
                }
                let end_in_host = match old_open.end_owner {
                    Some(eo) => {
                        let ok = pieces.piece_index_of_owner(eo).is_some();
                        if !ok {
                            push_external_owner(external_owners, eo);
                        }
                        ok
                    }
                    None => true,
                };
                if let Some(close_idx) = close_idx_opt {
                    if end_in_host && !lexed.contains_key(&close_idx) {
                        let has_back_link =
                            pieces
                                .piece_at(close_idx)
                                .prior
                                .as_ref()
                                .is_some_and(|close_pr| {
                                    find_cross_close(&close_pr.lex.cross_closes, old_open.close_ord)
                                        .is_some_and(|cb| {
                                            cb.open_owner == c_info.owner
                                                && cb.open_ord == old_open.local_ord
                                        })
                                });
                        let still_opens = c_lex
                            .bra_open_rel
                            .get(old_open.local_ord as usize)
                            .is_some_and(Option::is_some);
                        if has_back_link && still_opens {
                            cross_opens_map
                                .entry(c_idx)
                                .or_default()
                                .push(old_open.clone());
                        }
                    }
                }
            }
            for &(old_u, old_close_owner) in &prior.cross_bra_unres {
                let Some(close_idx) = pieces.piece_index_of_owner(old_close_owner) else {
                    push_external_owner(external_owners, old_close_owner);
                    continue;
                };
                if !lexed.contains_key(&close_idx) {
                    let has_back_link =
                        pieces
                            .piece_at(close_idx)
                            .prior
                            .as_ref()
                            .is_some_and(|close_pr| {
                                close_pr
                                    .lex
                                    .cross_unres_aims
                                    .contains(&(c_info.owner, old_u))
                            });
                    let still_opens = c_lex
                        .bra_open_rel
                        .get(old_u as usize)
                        .is_some_and(Option::is_some);
                    if has_back_link && still_opens {
                        cross_unres_map
                            .entry(c_idx)
                            .or_default()
                            .push((old_u, old_close_owner));
                    }
                }
            }
            for &(old_u, old_close_owner) in &prior.cross_bra_unclosed {
                let Some(close_idx) = pieces.piece_index_of_owner(old_close_owner) else {
                    push_external_owner(external_owners, old_close_owner);
                    continue;
                };
                if !lexed.contains_key(&close_idx) {
                    let has_back_link =
                        pieces
                            .piece_at(close_idx)
                            .prior
                            .as_ref()
                            .is_some_and(|close_pr| {
                                close_pr
                                    .lex
                                    .cross_unclosed_aims
                                    .contains(&(c_info.owner, old_u))
                            });
                    let still_opens = c_lex
                        .bra_open_rel
                        .get(old_u as usize)
                        .is_some_and(Option::is_some);
                    if has_back_link && still_opens {
                        cross_unclosed_map
                            .entry(c_idx)
                            .or_default()
                            .push((old_u, old_close_owner));
                    }
                }
            }
        }
    }

    for (&c_idx, c_lex) in &lexed {
        let c_info = pieces.piece_at(c_idx);
        let c_owner = c_info.owner;
        let c_len = c_info.bounds.end.saturating_sub(c_info.bounds.start);
        for cb in &c_lex.cross_closes {
            let end_owner = (cb.suffix_end_rel > c_len).then(|| {
                let end_abs = (c_info.bounds.start + cb.suffix_end_rel)
                    .saturating_sub(1)
                    .min(host.end.saturating_sub(1));
                pieces.piece_at(pieces.piece_index_of_offset(end_abs)).owner
            });
            if let Some(o_idx) = pieces.piece_index_of_owner(cb.open_owner) {
                let list = cross_opens_map.entry(o_idx).or_insert_with(|| {
                    if lexed.contains_key(&o_idx) {
                        Vec::new()
                    } else {
                        pieces.piece_at(o_idx).prior.map_or_else(Vec::new, |p| {
                            p.cross_bra_opens
                                .iter()
                                .filter(|x| !relexed_owners.contains(&x.close_owner))
                                .cloned()
                                .collect()
                        })
                    }
                });
                list.push(CrossBraOpen {
                    local_ord: cb.open_ord,
                    close_owner: c_owner,
                    end_owner,
                    close_ord: cb.close_ord,
                    open_take: cb.open_take,
                    state: cb.state,
                    lone_close: cb.lone_close,
                    has_direct_sfx: cb.has_direct_sfx,
                    forms_link: cb.forms_link,
                    splits_on_semi: cb.splits_on_semi,
                    aux_texts: cb.aux_texts.clone(),
                    aux_attr: cb.aux_attr.clone(),
                });
            }
        }
        for &(o_owner, o_ord) in &c_lex.cross_unres_aims {
            if let Some(o_idx) = pieces.piece_index_of_owner(o_owner) {
                let list = cross_unres_map.entry(o_idx).or_insert_with(|| {
                    if lexed.contains_key(&o_idx) {
                        Vec::new()
                    } else {
                        pieces.piece_at(o_idx).prior.map_or_else(Vec::new, |p| {
                            p.cross_bra_unres
                                .iter()
                                .copied()
                                .filter(|&(_, co)| !relexed_owners.contains(&co))
                                .collect()
                        })
                    }
                });
                list.push((o_ord, c_owner));
            }
        }
        for &(o_owner, o_ord) in &c_lex.cross_unclosed_aims {
            if let Some(o_idx) = pieces.piece_index_of_owner(o_owner) {
                let list = cross_unclosed_map.entry(o_idx).or_insert_with(|| {
                    if lexed.contains_key(&o_idx) {
                        Vec::new()
                    } else {
                        pieces.piece_at(o_idx).prior.map_or_else(Vec::new, |p| {
                            p.cross_bra_unclosed
                                .iter()
                                .copied()
                                .filter(|&(_, co)| !relexed_owners.contains(&co))
                                .collect()
                        })
                    }
                });
                list.push((o_ord, c_owner));
            }
        }
    }

    let mut opaque_post_wakes: Vec<usize> = Vec::new();
    let post_wake_mask = table.post_wake_mask();
    for (&o_idx, opens) in &mut cross_opens_map {
        opens.sort_by_key(|x| x.local_ord);
        dedup_keep_last(opens, |x| x.local_ord);
        let o_info = pieces.piece_at(o_idx);
        let old_opens = o_info
            .prior
            .as_ref()
            .map_or(&[][..], |pr| pr.cross_bra_opens.as_slice());
        let mut wake_span_end: Option<usize> = None;
        for co in opens.iter() {
            if state_post_text_mode(table, co.state) == PostTextMode::Opaque {
                let was_opaque = find_cross_open(old_opens, co.local_ord).is_some_and(|old| {
                    old.close_owner == co.close_owner
                        && old.end_owner == co.end_owner
                        && state_post_text_mode(table, old.state) == PostTextMode::Opaque
                });
                if !was_opaque {
                    let end_o = co.end_owner.unwrap_or(co.close_owner);
                    if let Some(end_i) = pieces.piece_index_of_owner(end_o) {
                        wake_span_end = Some(wake_span_end.map_or(end_i, |cur| cur.max(end_i)));
                    }
                }
            }
        }
        for old in old_opens {
            if state_post_text_mode(table, old.state) == PostTextMode::Opaque {
                let still_opaque = find_cross_open(opens, old.local_ord).is_some_and(|co| {
                    co.close_owner == old.close_owner
                        && co.end_owner == old.end_owner
                        && state_post_text_mode(table, co.state) == PostTextMode::Opaque
                });
                if !still_opaque {
                    let end_o = old.end_owner.unwrap_or(old.close_owner);
                    let end_i = pieces
                        .piece_index_of_owner(end_o)
                        .unwrap_or_else(|| count.saturating_sub(1));
                    wake_span_end = Some(wake_span_end.map_or(end_i, |cur| cur.max(end_i)));
                }
            }
        }
        if let Some(end_i) = wake_span_end {
            if o_idx < end_i.min(count.saturating_sub(1)) {
                pieces.collect_token_pieces(
                    (o_idx + 1)..(end_i + 1).min(count),
                    post_wake_mask,
                    &mut opaque_post_wakes,
                );
            }
        }
        if let std::collections::btree_map::Entry::Vacant(e) = lexed.entry(o_idx) {
            let same = o_info
                .prior
                .as_ref()
                .is_some_and(|pr| pr.cross_bra_opens == *opens);
            if !same {
                if let Some(ref pr) = o_info.prior {
                    e.insert(std::sync::Arc::clone(&pr.lex));
                    woken_b.insert(o_idx);
                }
            }
        }
    }
    for (&o_idx, unres) in &mut cross_unres_map {
        unres.sort_by_key(|&(u, _)| u);
        dedup_keep_last(unres, |&(u, _)| u);
        if let std::collections::btree_map::Entry::Vacant(e) = lexed.entry(o_idx) {
            let o_info = pieces.piece_at(o_idx);
            let same = o_info
                .prior
                .as_ref()
                .is_some_and(|pr| pr.cross_bra_unres == *unres);
            if !same {
                if let Some(ref pr) = o_info.prior {
                    e.insert(std::sync::Arc::clone(&pr.lex));
                    woken_b.insert(o_idx);
                }
            }
        }
    }
    for (&o_idx, unclosed_list) in &mut cross_unclosed_map {
        unclosed_list.sort_by_key(|&(u, _)| u);
        dedup_keep_last(unclosed_list, |&(u, _)| u);
        if let std::collections::btree_map::Entry::Vacant(e) = lexed.entry(o_idx) {
            let o_info = pieces.piece_at(o_idx);
            let same = o_info
                .prior
                .as_ref()
                .is_some_and(|pr| pr.cross_bra_unclosed == *unclosed_list);
            if !same {
                if let Some(ref pr) = o_info.prior {
                    e.insert(std::sync::Arc::clone(&pr.lex));
                    woken_b.insert(o_idx);
                }
            }
        }
    }

    // === Pass B: Incremental per-piece attention delimiter pairing (`ScopeFloor`-exact) ===
    let Some(mut b_idx) = woken_b.iter().next().copied() else {
        return InlineHostUpdate::Done {
            caches: Vec::new(),
            folds: Vec::new(),
        };
    };
    let mut piece_delim_uses: BTreeMap<usize, Vec<PieceDelimUse>> = BTreeMap::new();
    let mut piece_cross_d_closes: BTreeMap<usize, Vec<(u32, usize, OwnerId, u32)>> =
        BTreeMap::new();
    let mut piece_d_transfers: BTreeMap<usize, (DelimTransfer, DelimState, DelimState)> =
        BTreeMap::new();
    let mut remote_open_updates: BTreeMap<usize, Vec<PieceDelimUse>> = BTreeMap::new();
    let mut sink_b = InlineSink::default();
    let vacant_ahead = StoreAhead::new(text);

    let veil_end_of = |k_idx: usize,
                       lex_map: &BTreeMap<usize, std::sync::Arc<PieceInlineLex>>|
     -> Option<usize> {
        let prior_hold;
        let lx: &PieceInlineLex = if let Some(l) = lex_map.get(&k_idx) {
            l.as_ref()
        } else {
            prior_hold = pieces.piece_at(k_idx).prior;
            prior_hold.as_ref()?.lex.as_ref()
        };
        if lx.veiled_to_rel <= lx.piece_len {
            return None;
        }
        lx.veiled_end_owner
            .and_then(|eo| pieces.piece_index_of_owner(eo))
            .filter(|&ei| ei > k_idx)
    };

    let load_entry_delim = |aim_idx: usize,
                            lex_map: &BTreeMap<usize, std::sync::Arc<PieceInlineLex>>,
                            tr_map: &BTreeMap<usize, (DelimTransfer, DelimState, DelimState)>|
     -> DelimState {
        if aim_idx == 0 {
            return DelimState::default();
        }
        let mut st = DelimState::default();
        let mut cur = 0usize;
        if let Some((&k, (_, _, ex))) = tr_map.range(..aim_idx).next_back() {
            st = ex.clone();
            cur = veil_end_of(k, lex_map).map_or(k + 1, |ei| ei.min(aim_idx));
        }
        if cur < aim_idx {
            if let Some(fm_idx) = pieces
                .last_floor_mutator_before(aim_idx)
                .filter(|&m| m >= cur)
            {
                if let Some(ref pr) = pieces
                    .piece_at(fm_idx)
                    .prior
                    .filter(|p| p.has_delim_checkpoint)
                {
                    st = pr.exit_delims.clone();
                    cur = veil_end_of(fm_idx, lex_map).map_or(fm_idx + 1, |ei| ei.min(aim_idx));
                }
            }
        }
        if cur < aim_idx {
            pieces.compose_delim_range(cur..aim_idx, &mut st);
        }
        st
    };

    let mut delim_state = load_entry_delim(b_idx, &lexed, &piece_d_transfers);
    let mut split_b = false;
    let mut veiled_hold_delim: Option<(usize, DelimState)> = None;
    let mut common_floors = 0u32;
    let mut common_delims = 0u32;
    let mut b_barren = BarrenCache::new();
    let mut leaf_cache_b = crate::text::LeafCache::new();
    let mut prior_delim_cur: Option<(usize, DelimState)> = None;
    if b_idx > 0
        && lexed.iter().next().is_none_or(|(&k, _)| k >= b_idx)
        && piece_d_transfers.is_empty()
    {
        pieces.seed_prior_delim_cursor(b_idx, &delim_state, &mut prior_delim_cur);
    }

    while b_idx < count {
        let is_b_stale = woken_b.contains(&b_idx);
        if !is_b_stale {
            if !split_b {
                common_floors = 0;
                common_delims = 0;
                if let Some(&next_b) = woken_b.range((b_idx + 1)..).next() {
                    b_idx = next_b;
                    delim_state = load_entry_delim(b_idx, &lexed, &piece_d_transfers);
                    if lexed.iter().next().is_none_or(|(&k, _)| k >= b_idx)
                        && piece_d_transfers.is_empty()
                    {
                        pieces.seed_prior_delim_cursor(b_idx, &delim_state, &mut prior_delim_cur);
                    }
                    continue;
                }
                break;
            }
            let limit_idx = woken_b
                .range((b_idx + 1)..)
                .next()
                .copied()
                .unwrap_or(count);
            if let Some(stepped_idx) = pieces.step_unpopped_delim(
                b_idx,
                limit_idx,
                &mut delim_state,
                (&mut common_floors, &mut common_delims),
            ) {
                if stepped_idx >= count {
                    break;
                }
                b_idx = stepped_idx;
                if pieces
                    .prior_entry_delim_state_with(host, b_idx, &mut prior_delim_cur)
                    .as_ref()
                    == Some(&delim_state)
                {
                    split_b = false;
                    common_floors = 0;
                    common_delims = 0;
                }
                continue;
            }
        }
        common_floors = 0;
        common_delims = 0;

        let piece_entry_delims = delim_state.clone();
        let info = pieces.piece_at(b_idx);
        let p_lex = if let Some(l) = lexed.get(&b_idx) {
            std::sync::Arc::clone(l)
        } else if let Some(ref pr) = info.prior {
            std::sync::Arc::clone(&pr.lex)
        } else {
            let pc = pure_plain_piece_cache(
                info.bounds.end - info.bounds.start,
                info.has_word_space,
                info.raw_email,
            );
            pc.lex
        };
        lexed
            .entry(b_idx)
            .or_insert_with(|| std::sync::Arc::clone(&p_lex));

        // Clear any old cross-piece delimiter uses that `info.owner` previously recorded!
        let mut old_open_owners: Vec<OwnerId> = Vec::new();
        if let Some(ref pr) = info.prior {
            for &(_, _, old_o_owner, _) in &pr.cross_delim_closes {
                old_open_owners.push(old_o_owner);
            }
        }
        pieces.collect_prior_cross_delim_openers(b_idx, &mut old_open_owners);
        old_open_owners.sort_unstable();
        old_open_owners.dedup();
        for old_o_owner in old_open_owners {
            if let Some(o_idx) = pieces.piece_index_of_owner(old_o_owner) {
                let list = remote_open_updates.entry(o_idx).or_insert_with(|| {
                    piece_delim_uses
                        .get(&o_idx)
                        .cloned()
                        .or_else(|| pieces.piece_at(o_idx).prior.map(|p| p.delim_uses.clone()))
                        .unwrap_or_default()
                });
                list.retain(|u| u.cause_owner != Some(info.owner));
            } else {
                push_external_owner(external_owners, old_o_owner);
            }
        }

        let filtered_prior_opens: Vec<CrossBraOpen>;
        let c_opens: &[CrossBraOpen] = if let Some(list) = cross_opens_map.get(&b_idx) {
            list.as_slice()
        } else if let Some(ref pr) = info.prior {
            if pr.cross_bra_opens.iter().all(|co| {
                p_lex
                    .bra_open_rel
                    .get(co.local_ord as usize)
                    .is_some_and(Option::is_some)
            }) {
                pr.cross_bra_opens.as_slice()
            } else {
                filtered_prior_opens = pr
                    .cross_bra_opens
                    .iter()
                    .filter(|co| {
                        p_lex
                            .bra_open_rel
                            .get(co.local_ord as usize)
                            .is_some_and(Option::is_some)
                    })
                    .cloned()
                    .collect();
                filtered_prior_opens.as_slice()
            }
        } else {
            &[]
        };

        let fast_b = (p_lex.is_veiled_middle && c_opens.is_empty()).then(|| {
            (
                pure_plain_delim_transfer(false),
                Vec::new(),
                Vec::new(),
                piece_entry_delims.clone(),
            )
        });
        if let Some((d_tr, mut local_uses, cross_d_closes, next_delim_state)) = fast_b {
            if let Some(updated_remote_for_self) = remote_open_updates.remove(&b_idx) {
                for ru in updated_remote_for_self {
                    if !local_uses.contains(&ru) {
                        local_uses.push(ru);
                    }
                }
            }
            piece_delim_uses.insert(b_idx, local_uses);
            piece_cross_d_closes.insert(b_idx, cross_d_closes);
            piece_d_transfers.insert(b_idx, (d_tr, piece_entry_delims, next_delim_state.clone()));
            if veiled_hold_delim.is_none() {
                if let Some(end_i) = veil_end_of(b_idx, &lexed) {
                    veiled_hold_delim = Some((end_i, next_delim_state.clone()));
                }
            }
            if let Some((hold_end, _)) = veiled_hold_delim {
                if let Some(&next_m) = woken_b.range((b_idx + 1)..hold_end).next() {
                    b_idx = next_m;
                    delim_state = DelimState::default();
                    split_b = false;
                    continue;
                }
                if let Some((end_i, end_st)) = veiled_hold_delim.take() {
                    b_idx = end_i;
                    delim_state = end_st;
                    if b_idx < count {
                        split_b = pieces
                            .prior_entry_delim_state_with(host, b_idx, &mut prior_delim_cur)
                            .as_ref()
                            != Some(&delim_state);
                    } else {
                        split_b = false;
                    }
                    continue;
                }
            }
            if b_idx + 1 < count {
                split_b = pieces
                    .prior_entry_delim_state_with(host, b_idx + 1, &mut prior_delim_cur)
                    .as_ref()
                    != Some(&next_delim_state);
            } else {
                split_b = false;
            }
            delim_state = next_delim_state;
            b_idx += 1;
            continue;
        }

        // Expand `unpaired_prefix_len` openers (`[^` -> `[` + `^`) & `;` splits for Stage B!
        let has_semi_cand = has_semi_scope_floor(&delim_state.entries)
            || p_lex.local_formed.iter().any(|fb| {
                table
                    .spec_of(fb.state.rule)
                    .and_then(|sp| sp.inline)
                    .and_then(|ih| ih.splits_scope_on_semi)
                    .is_some_and(|pred| pred(fb.state))
            })
            || c_opens.iter().any(|co| co.splits_on_semi)
            || p_lex.cross_closes.iter().any(|cc| cc.splits_on_semi);

        let prev_ended_plain_b = if b_idx > 0 {
            let prev_p = pieces.piece_at(b_idx - 1);
            let prev_len = prev_p.bounds.end.saturating_sub(prev_p.bounds.start);
            lexed
                .get(&(b_idx - 1))
                .or_else(|| prev_p.prior.as_ref().map(|pr| &pr.lex))
                .map_or(prev_p.is_pure_plain, |lx| {
                    lx.items
                        .last()
                        .is_some_and(|it| rel_is_plain_or_literal_ending_at(it, prev_len))
                })
        } else {
            true
        };

        let mut hole_list_b = crate::text::HoleList::new();
        if b_idx > 0 {
            let prev_p = pieces.piece_at(b_idx - 1);
            for rh in &prev_p.rel_holes {
                hole_list_b.push_merged(Bounds::new(
                    prev_p.bounds.start + rh.start,
                    prev_p.bounds.start + rh.end,
                ));
            }
            if prev_p.bounds.end < info.bounds.start {
                hole_list_b.push_merged(Bounds::new(prev_p.bounds.end, info.bounds.start));
            }
        }
        for rh in &info.rel_holes {
            hole_list_b.push_merged(Bounds::new(
                info.bounds.start + rh.start,
                info.bounds.start + rh.end,
            ));
        }

        b_barren.clear();
        let b_ctx = InlineCtx {
            text,
            table,
            piece_owner: info.owner,
            host,
            host_delim,
            holes: hole_list_b.as_slice(),
            defs,
            barren: &mut b_barren,
        };
        let local_open_slots = build_local_open_slots(&p_lex.local_formed, p_lex.next_ord);
        let has_brackets = !p_lex.bra_open_rel.is_empty();
        let mut needs_work_expand = false;
        if has_brackets || has_semi_cand {
            for item in &p_lex.items {
                if has_brackets {
                    if let RelLexItem::BracketOpen { ord, rel, rule, .. } = item {
                        let prefix_len = table
                            .spec_of(*rule)
                            .and_then(|sp| sp.inline)
                            .map_or(0, |ih| usize::from(ih.unpaired_prefix_len));
                        if prefix_len > 0 && rel.end > rel.start + prefix_len {
                            let paired_self =
                                find_local_open(&p_lex.local_formed, &local_open_slots, *ord)
                                    .is_some_and(|fb| fb.state.rule == *rule)
                                    || find_cross_open(c_opens, *ord)
                                        .is_some_and(|co| co.state.rule == *rule);
                            if !paired_self {
                                needs_work_expand = true;
                                break;
                            }
                        }
                    }
                }
                if has_semi_cand {
                    if let RelLexItem::PlainText { rel, .. } = item {
                        let abs_b =
                            Bounds::new(info.bounds.start + rel.start, info.bounds.start + rel.end);
                        let mut sc = text.cursor_in_with_holes(abs_b, hole_list_b.as_slice());
                        while let Some(ch_b) = sc.peek() {
                            if sec_split_mask.has(ch_b) {
                                needs_work_expand = true;
                                break;
                            }
                            sc.step(1);
                        }
                        if needs_work_expand {
                            break;
                        }
                    }
                }
            }
        }
        let mut expanded_work: Vec<RelLexItem> = Vec::new();
        let work_items_slice: &[RelLexItem] = if needs_work_expand {
            let host_cur_b = text.cursor_in_with_holes(host, hole_list_b.as_slice());
            let mut work_next_ord = p_lex.next_ord;
            expanded_work.reserve(p_lex.items.len() + 2);
            for item in &p_lex.items {
                if let RelLexItem::BracketOpen {
                    ord,
                    rel,
                    rule,
                    token,
                } = item
                {
                    let prefix_len = table
                        .spec_of(*rule)
                        .and_then(|sp| sp.inline)
                        .map_or(0, |ih| usize::from(ih.unpaired_prefix_len));
                    if prefix_len > 0 && rel.end > rel.start + prefix_len {
                        let paired_self =
                            find_local_open(&p_lex.local_formed, &local_open_slots, *ord)
                                .is_some_and(|fb| fb.state.rule == *rule)
                                || find_cross_open(c_opens, *ord)
                                    .is_some_and(|co| co.state.rule == *rule);
                        if !paired_self {
                            let split_rel = rel.start + prefix_len;
                            expanded_work.push(RelLexItem::BracketOpen {
                                ord: *ord,
                                rel: Bounds::new(rel.start, split_rel),
                                rule: *rule,
                                token: *token,
                            });
                            let abs_rem = Bounds::new(
                                info.bounds.start + split_rel,
                                info.bounds.start + rel.end,
                            );
                            let scanned = scan_unpaired_suffix_as_delim(
                                &b_ctx,
                                abs_rem,
                                &mut work_next_ord,
                                &mut sink_b,
                            );
                            match scanned {
                                LexItem::DelimRun {
                                    ord: d_ord,
                                    bounds: d_b,
                                    token: d_tok,
                                } => expanded_work.push(RelLexItem::DelimRun {
                                    ord: d_ord,
                                    rel: Bounds::new(
                                        d_b.start - info.bounds.start,
                                        d_b.end - info.bounds.start,
                                    ),
                                    token: d_tok,
                                }),
                                LexItem::PlainText {
                                    bounds: pt_b,
                                    has_word_space: ws,
                                } => expanded_work.push(RelLexItem::PlainText {
                                    rel: Bounds::new(
                                        pt_b.start - info.bounds.start,
                                        pt_b.end - info.bounds.start,
                                    ),
                                    has_word_space: ws,
                                }),
                                _ => {}
                            }
                            continue;
                        }
                    }
                }
                if has_semi_cand {
                    if let RelLexItem::PlainText { rel, .. } = item {
                        let abs_b =
                            Bounds::new(info.bounds.start + rel.start, info.bounds.start + rel.end);
                        let mut sc = text.cursor_in_with_holes(abs_b, hole_list_b.as_slice());
                        let mut has_semi = false;
                        while let Some(ch_b) = sc.peek() {
                            if sec_split_mask.has(ch_b) {
                                has_semi = true;
                                break;
                            }
                            sc.step(1);
                        }
                        if has_semi {
                            let prev_slash_at_start = rel_prev_is_plain_or_literal(
                                &expanded_work,
                                info.bounds.start,
                                abs_b.start,
                                prev_ended_plain_b,
                            ) && host_cur_b
                                .prev_pos_before(host.start, abs_b.start)
                                .is_some_and(|(_, b)| esc_mask.has(b));
                            let mut part_s = abs_b.start;
                            let mut pc = text.cursor_in_with_holes(abs_b, hole_list_b.as_slice());
                            while let Some(ch_b) = pc.peek() {
                                let p_at = pc.pos();
                                if sec_split_mask.has(ch_b) {
                                    if part_s < p_at {
                                        let sb = Bounds::new(part_s, p_at);
                                        let lead_slash =
                                            part_s == abs_b.start && prev_slash_at_start;
                                        expanded_work.push(RelLexItem::PlainText {
                                            rel: Bounds::new(
                                                sb.start - info.bounds.start,
                                                sb.end - info.bounds.start,
                                            ),
                                            has_word_space: plain_range_has_word_space(
                                                text,
                                                hole_list_b.as_slice(),
                                                sb,
                                                lead_slash,
                                                esc_mask,
                                            ),
                                        });
                                    }
                                    expanded_work.push(RelLexItem::PlainText {
                                        rel: Bounds::new(
                                            p_at - info.bounds.start,
                                            p_at + 1 - info.bounds.start,
                                        ),
                                        has_word_space: false,
                                    });
                                    pc.step(1);
                                    part_s = pc.pos();
                                } else {
                                    pc.step(1);
                                }
                            }
                            if part_s < abs_b.end {
                                let sb = Bounds::new(part_s, abs_b.end);
                                let lead_slash = part_s == abs_b.start && prev_slash_at_start;
                                expanded_work.push(RelLexItem::PlainText {
                                    rel: Bounds::new(
                                        sb.start - info.bounds.start,
                                        sb.end - info.bounds.start,
                                    ),
                                    has_word_space: plain_range_has_word_space(
                                        text,
                                        hole_list_b.as_slice(),
                                        sb,
                                        lead_slash,
                                        esc_mask,
                                    ),
                                });
                            }
                            continue;
                        }
                    }
                }
                expanded_work.push(item.clone());
            }
            expanded_work.as_slice()
        } else {
            p_lex.items.as_slice()
        };

        // Run Stage-B stack transition across `work_items_slice`, recording exact `DelimTransfer`
        // (including `popped_floors` across `ScopeFloor` boundaries!).
        let entry_stack = delim_state.entries.clone();
        let mut cur_entries = entry_stack.clone();
        let mut delim_tail: Vec<std::sync::Arc<super::probe::DelimEntry>> = Vec::new();
        let mut delim_tail_count = 0u32;
        let mut floor_buf: Vec<BufferedFloor> = Vec::new();
        let mut deferred_pops = 0u32;
        let mut popped_floors = 0u32;
        let mut local_floors = 0u32;
        let mut mutates_inherited_floor = false;
        let mut base_scope_stack = entry_stack.clone();
        let mut base_entry_delims = delim_stats(&base_scope_stack).top_delim_count;
        let mut base_untouched_delims = base_entry_delims;
        let mut exposed_delim = 0u32;
        let mut exposed_word = 0u32;
        let mut past_exposed_delim = 0u32;
        let mut past_exposed_word = 0u32;
        let mut scope_wb = false;
        let mut lead_wb = false;
        let mut had_any_wb = false;

        let mut local_uses: Vec<PieceDelimUse> = Vec::new();
        let mut cross_d_closes: Vec<(u32, usize, OwnerId, u32)> = Vec::new();
        let mut pair_seq = 0usize;
        let mut cached_owner: Option<(OwnerId, Option<usize>)> = None;
        let mut lookup_owner_idx = |ow: OwnerId| -> Option<usize> {
            if let Some((prev_ow, prev_res)) = cached_owner {
                if prev_ow == ow {
                    return prev_res;
                }
            }
            let res = pieces.piece_index_of_owner(ow);
            cached_owner = Some((ow, res));
            res
        };

        macro_rules! flush_pops {
            () => {
                if deferred_pops > 0 {
                    flush_delim_tail(&mut cur_entries, &mut delim_tail, &mut delim_tail_count);
                    flush_deferred_pops(
                        &mut deferred_pops,
                        (&mut cur_entries, &mut base_scope_stack),
                        (
                            &mut popped_floors,
                            &mut base_entry_delims,
                            &mut base_untouched_delims,
                            &mut exposed_delim,
                            &mut exposed_word,
                            &mut past_exposed_delim,
                            &mut past_exposed_word,
                        ),
                        (&mut scope_wb, &mut lead_wb, &mut had_any_wb),
                    );
                }
            };
        }

        for item in work_items_slice {
            match item {
                RelLexItem::PlainText {
                    rel,
                    has_word_space,
                } => {
                    flush_pops!();
                    if has_semi_cand
                        && rel.end == rel.start + 1
                        && leaf_cache_b
                            .byte_at(text, info.bounds.start + rel.start)
                            .is_some_and(|b| sec_split_mask.has(b))
                    {
                        if let Some(top) = floor_buf.last_mut() {
                            if top.2 .0 && top.2 .2 == 0 {
                                top.2 = (true, false, 0);
                            }
                        } else {
                            flush_delim_tail(
                                &mut cur_entries,
                                &mut delim_tail,
                                &mut delim_tail_count,
                            );
                            if let Some((true, _, 0)) = peek_last_scope_floor_meta(&cur_entries) {
                                if let Some(next_t) =
                                    set_last_scope_floor_meta(&cur_entries, true, (true, false, 0))
                                {
                                    cur_entries = next_t;
                                    if local_floors == 0 {
                                        base_untouched_delims = 0;
                                        mutates_inherited_floor = true;
                                    }
                                }
                            }
                        }
                    }
                    if *has_word_space {
                        had_any_wb = true;
                        if let Some(top) = floor_buf.last_mut() {
                            top.3 = true;
                        } else {
                            push_buffered_word_break(&cur_entries, &mut delim_tail);
                            if local_floors == 0 {
                                scope_wb = true;
                                if delim_stats(&cur_entries).top_delim_count + delim_tail_count
                                    == base_untouched_delims
                                {
                                    lead_wb = true;
                                }
                            }
                        }
                    }
                }
                RelLexItem::MarkerLeaf { has_word_space, .. } => {
                    flush_pops!();
                    if *has_word_space {
                        had_any_wb = true;
                        if let Some(top) = floor_buf.last_mut() {
                            top.3 = true;
                        } else {
                            push_buffered_word_break(&cur_entries, &mut delim_tail);
                            if local_floors == 0 {
                                scope_wb = true;
                                if delim_stats(&cur_entries).top_delim_count + delim_tail_count
                                    == base_untouched_delims
                                {
                                    lead_wb = true;
                                }
                            }
                        }
                    }
                }
                RelLexItem::LineBreak { .. } => {
                    flush_pops!();
                    had_any_wb = true;
                    if let Some(top) = floor_buf.last_mut() {
                        top.3 = true;
                    } else {
                        push_buffered_word_break(&cur_entries, &mut delim_tail);
                        if local_floors == 0 {
                            scope_wb = true;
                            if delim_stats(&cur_entries).top_delim_count + delim_tail_count
                                == base_untouched_delims
                            {
                                lead_wb = true;
                            }
                        }
                    }
                }
                RelLexItem::Atom {
                    has_word_break,
                    splits_section_scope,
                    ..
                } => {
                    flush_pops!();
                    if *splits_section_scope {
                        if let Some(top) = floor_buf.last_mut() {
                            if top.2 == (true, false, 0) {
                                top.2 = (true, true, 0);
                            }
                        } else {
                            flush_delim_tail(
                                &mut cur_entries,
                                &mut delim_tail,
                                &mut delim_tail_count,
                            );
                            if let Some((true, false, 0)) = peek_last_scope_floor_meta(&cur_entries)
                            {
                                if let Some(next_t) =
                                    set_last_scope_floor_meta(&cur_entries, true, (true, true, 0))
                                {
                                    cur_entries = next_t;
                                    if local_floors == 0 {
                                        base_untouched_delims = 0;
                                        mutates_inherited_floor = true;
                                    }
                                }
                            }
                        }
                    }
                    if *has_word_break {
                        had_any_wb = true;
                        if let Some(top) = floor_buf.last_mut() {
                            top.3 = true;
                        } else {
                            push_buffered_word_break(&cur_entries, &mut delim_tail);
                            if local_floors == 0 {
                                scope_wb = true;
                                if delim_stats(&cur_entries).top_delim_count + delim_tail_count
                                    == base_untouched_delims
                                {
                                    lead_wb = true;
                                }
                            }
                        }
                    }
                }
                RelLexItem::BracketOpen { ord, .. } => {
                    flush_pops!();
                    let formed_semi = find_local_open(&p_lex.local_formed, &local_open_slots, *ord)
                        .map(|fb| {
                            table
                                .spec_of(fb.state.rule)
                                .and_then(|sp| sp.inline)
                                .and_then(|ih| ih.splits_scope_on_semi)
                                .is_some_and(|pred| pred(fb.state))
                        })
                        .or_else(|| find_cross_open(c_opens, *ord).map(|co| co.splits_on_semi));
                    if let Some(splits_semi) = formed_semi {
                        if floor_buf.is_empty() {
                            flush_delim_tail(
                                &mut cur_entries,
                                &mut delim_tail,
                                &mut delim_tail_count,
                            );
                        }
                        floor_buf.push((info.owner, *ord, (splits_semi, false, 0), false));
                        local_floors += 1;
                    } else if let Some(top) = floor_buf.last_mut() {
                        top.2 .2 += 1;
                    } else {
                        flush_delim_tail(&mut cur_entries, &mut delim_tail, &mut delim_tail_count);
                        if let Some((sp_s, seen_m, depth)) =
                            peek_last_scope_floor_meta(&cur_entries)
                        {
                            if let Some(next_t) = set_last_scope_floor_meta(
                                &cur_entries,
                                false,
                                (sp_s, seen_m, depth + 1),
                            ) {
                                cur_entries = next_t;
                                if local_floors == 0 {
                                    mutates_inherited_floor = true;
                                }
                            }
                        }
                    }
                }
                RelLexItem::BracketClose { ord, .. } => {
                    let is_formed = find_local_close(&p_lex.local_formed, *ord).is_some()
                        || find_cross_close(&p_lex.cross_closes, *ord).is_some();
                    if is_formed {
                        if let Some((_, _, _, inner_wb)) = floor_buf.pop() {
                            local_floors -= 1;
                            if inner_wb {
                                had_any_wb = true;
                                if let Some(parent) = floor_buf.last_mut() {
                                    parent.3 = true;
                                } else {
                                    push_buffered_word_break(&cur_entries, &mut delim_tail);
                                    if local_floors == 0 {
                                        scope_wb = true;
                                        if delim_stats(&cur_entries).top_delim_count
                                            + delim_tail_count
                                            == base_untouched_delims
                                        {
                                            lead_wb = true;
                                        }
                                    }
                                }
                            }
                        } else if local_floors > 0 {
                            flush_delim_tail(
                                &mut cur_entries,
                                &mut delim_tail,
                                &mut delim_tail_count,
                            );
                            if let Some((below, _, _, inner_wb)) =
                                split_last_scope_floor(&cur_entries)
                            {
                                local_floors -= 1;
                                cur_entries = below;
                                if inner_wb {
                                    push_buffered_word_break(&cur_entries, &mut delim_tail);
                                    had_any_wb = true;
                                    if local_floors == 0 {
                                        scope_wb = true;
                                        if delim_stats(&cur_entries).top_delim_count
                                            + delim_tail_count
                                            == base_untouched_delims
                                        {
                                            lead_wb = true;
                                        }
                                    }
                                }
                            }
                        } else {
                            flush_delim_tail(
                                &mut cur_entries,
                                &mut delim_tail,
                                &mut delim_tail_count,
                            );
                            let avail_floors = delim_stats(&cur_entries).floor_count;
                            if deferred_pops < avail_floors {
                                deferred_pops += 1;
                            }
                        }
                    } else {
                        flush_pops!();
                        if let Some(top) = floor_buf.last_mut() {
                            if top.2 .2 > 0 {
                                top.2 .2 -= 1;
                            }
                        } else {
                            flush_delim_tail(
                                &mut cur_entries,
                                &mut delim_tail,
                                &mut delim_tail_count,
                            );
                            if let Some((sp_s, seen_m, depth)) =
                                peek_last_scope_floor_meta(&cur_entries)
                            {
                                if depth > 0 {
                                    if let Some(next_t) = set_last_scope_floor_meta(
                                        &cur_entries,
                                        false,
                                        (sp_s, seen_m, depth - 1),
                                    ) {
                                        cur_entries = next_t;
                                        if local_floors == 0 {
                                            mutates_inherited_floor = true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                RelLexItem::DelimRun { ord, rel, token } => {
                    flush_pops!();
                    if !floor_buf.is_empty() {
                        flush_delim_tail(&mut cur_entries, &mut delim_tail, &mut delim_tail_count);
                        flush_floor_buf(&mut cur_entries, &mut floor_buf);
                    }
                    let mut rem = rel.end.saturating_sub(rel.start);
                    let min_take = if (token.flag & DELIM_MIN_TWO) != 0 {
                        2
                    } else {
                        1
                    };
                    let is_cont = (token.flag & DELIM_CONT_RUN) != 0;
                    let is_split_tail = (token.flag & DELIM_SPLIT_TAIL) != 0;
                    let mut close_sub = 0usize;
                    let mut skip_close = false;
                    let mut seam_closer: Option<(StackDelim, super::pair::MatchedDelim)> = None;

                    if is_cont {
                        flush_delim_tail(&mut cur_entries, &mut delim_tail, &mut delim_tail_count);
                        if let Some((before_prev, prev_slice)) = peek_top_delim(&cur_entries) {
                            if (prev_slice.token.flag & DELIM_SPLIT_TAIL) != 0
                                && prev_slice.token.rule == token.rule
                                && prev_slice.token.group == token.group
                            {
                                if token.can_close && local_floors == 0 {
                                    let (want_o, want_w) = delim_close_compat_masks(*token);
                                    exposed_delim |= want_o;
                                    if !scope_wb {
                                        exposed_word |= want_w;
                                    }
                                }
                                if prev_slice.rem_len == 1
                                    && min_take == 2
                                    && token.can_close
                                    && rem >= 1
                                {
                                    if let Some(matched) =
                                        match_delim_closer(&before_prev, *token, 2)
                                    {
                                        seam_closer = Some((prev_slice, matched));
                                    } else {
                                        if local_floors == 0 {
                                            let (want_o, want_w) = delim_close_compat_masks(*token);
                                            past_exposed_delim |= want_o;
                                            if !scope_wb {
                                                past_exposed_word |= want_w;
                                            }
                                        }
                                        skip_close = true;
                                    }
                                } else {
                                    skip_close = true;
                                }
                            }
                        }
                    }

                    loop {
                        enum StepKind {
                            Seam(StackDelim, super::pair::MatchedDelim),
                            Tail {
                                idx: usize,
                                open: StackDelim,
                                take: usize,
                                inner_had_word_break: bool,
                            },
                            Tree(super::pair::MatchedDelim),
                        }
                        let step_match = if let Some((prev_s, m)) = seam_closer.take() {
                            rem -= 1;
                            Some(StepKind::Seam(prev_s, m))
                        } else if !skip_close && token.can_close && rem >= min_take {
                            let mut tail_res = match_tail_delim(&delim_tail, *token, rem);
                            if matches!(
                                tail_res,
                                TailMatch::NeedBase {
                                    must_flush: false,
                                    ..
                                }
                            ) {
                                let (want_o, want_w) = delim_close_compat_masks(*token);
                                let is_w = (token.flag & super::pair::DELIM_WORD_INNER) != 0;
                                let r_st = delim_stats(&cur_entries);
                                let has_cand = if is_w {
                                    (r_st.top_word_open_mask & want_w) != 0
                                } else {
                                    (r_st.top_open_mask & want_o) != 0
                                };
                                if has_cand
                                    && pull_base_delim_tail(
                                        &mut cur_entries,
                                        &mut delim_tail,
                                        &mut delim_tail_count,
                                    )
                                {
                                    tail_res = match_tail_delim(&delim_tail, *token, rem);
                                }
                            }
                            match tail_res {
                                TailMatch::Hit {
                                    idx,
                                    open,
                                    take,
                                    inner_had_word_break,
                                } => {
                                    rem -= take;
                                    Some(StepKind::Tail {
                                        idx,
                                        open,
                                        take,
                                        inner_had_word_break,
                                    })
                                }
                                TailMatch::Blocked => {
                                    if local_floors == 0 {
                                        let (want_o, want_w) = delim_close_compat_masks(*token);
                                        exposed_delim |= want_o;
                                        if !scope_wb {
                                            exposed_word |= want_w;
                                        }
                                        if delim_stats(&cur_entries).top_delim_count
                                            + delim_tail_count
                                            <= base_untouched_delims
                                        {
                                            past_exposed_delim |= want_o;
                                            if !scope_wb {
                                                past_exposed_word |= want_w;
                                            }
                                        }
                                    }
                                    None
                                }
                                TailMatch::NeedBase {
                                    must_flush,
                                    tail_had_word_break,
                                } => {
                                    if must_flush {
                                        flush_delim_tail(
                                            &mut cur_entries,
                                            &mut delim_tail,
                                            &mut delim_tail_count,
                                        );
                                    }
                                    if let Some(mut m) =
                                        match_delim_closer(&cur_entries, *token, rem)
                                    {
                                        if !must_flush {
                                            m.inner_had_word_break |= tail_had_word_break;
                                            delim_tail.clear();
                                            delim_tail_count = 0;
                                        }
                                        rem -= m.take;
                                        Some(StepKind::Tree(m))
                                    } else {
                                        if local_floors == 0 {
                                            let (want_o, want_w) = delim_close_compat_masks(*token);
                                            exposed_delim |= want_o;
                                            past_exposed_delim |= want_o;
                                            if !scope_wb {
                                                exposed_word |= want_w;
                                                past_exposed_word |= want_w;
                                            }
                                        }
                                        None
                                    }
                                }
                            }
                        } else {
                            None
                        };
                        let Some(step_kind) = step_match else {
                            break;
                        };

                        let (
                            seam_prev_opt,
                            tail_idx_opt,
                            before_open_opt,
                            open,
                            split_head,
                            take,
                            inner_had_wb,
                        ) = match step_kind {
                            StepKind::Seam(prev_s, m) => (
                                Some(prev_s),
                                None,
                                Some(m.before_open),
                                m.open,
                                m.split_head,
                                m.take,
                                m.inner_had_word_break,
                            ),
                            StepKind::Tail {
                                idx,
                                open,
                                take,
                                inner_had_word_break,
                            } => (
                                None,
                                Some(idx),
                                None,
                                open,
                                None,
                                take,
                                inner_had_word_break,
                            ),
                            StepKind::Tree(m) => (
                                None,
                                None,
                                Some(m.before_open),
                                m.open,
                                m.split_head,
                                m.take,
                                m.inner_had_word_break,
                            ),
                        };

                        let tail_removed_d = if let Some(t_idx) = tail_idx_opt {
                            let mut rd = 0u32;
                            for elem in &delim_tail[t_idx..] {
                                if matches!(**elem, super::probe::DelimEntry::Delim(_)) {
                                    rd += 1;
                                }
                            }
                            rd
                        } else {
                            0
                        };

                        if local_floors == 0 {
                            let before_c_opt = if let Some(ref bo) = before_open_opt {
                                Some(delim_stats(bo).top_delim_count)
                            } else if tail_idx_opt.is_some() {
                                Some(
                                    delim_stats(&cur_entries).top_delim_count
                                        + delim_tail_count.saturating_sub(tail_removed_d),
                                )
                            } else {
                                None
                            };
                            if let Some(before_c) = before_c_opt {
                                if before_c < base_untouched_delims {
                                    let (want_o, want_w) = delim_close_compat_masks(*token);
                                    exposed_delim |= want_o;
                                    if !scope_wb {
                                        exposed_word |= want_w;
                                    }
                                    base_untouched_delims = before_c;
                                }
                            }
                        }

                        let pair_state = resolve_delim_pair_state(
                            &b_ctx,
                            Some(SpanAhead::of(&fresh_ahead)),
                            &vacant_ahead,
                            open.token,
                            *token,
                            take,
                            &mut sink_b,
                        );
                        let rank = pair_seq;
                        pair_seq += 1;
                        let c_sub = close_sub;
                        close_sub += 1;

                        let (open_head_owner, open_head_ord, op_slices, op_count) =
                            if let Some(head) = split_head {
                                (
                                    head.piece_owner,
                                    head.local_ord,
                                    [(head, 1usize, 1u8), (open, 1usize, 2u8)],
                                    2usize,
                                )
                            } else {
                                (
                                    open.piece_owner,
                                    open.local_ord,
                                    [(open, take, 0u8), (open, 0, 0)],
                                    1usize,
                                )
                            };

                        if let Some(prev_s) = seam_prev_opt {
                            let seam_sub = 10_000 + c_sub;
                            local_uses.push(PieceDelimUse {
                                delim_ord: *ord,
                                sub_rank: rank,
                                take: 1,
                                is_open: false,
                                split_part: 2,
                                rule: pair_state.rule,
                                state: pair_state,
                                far_peer: None,
                                cause_owner: None,
                            });
                            cross_d_closes.push((
                                *ord,
                                seam_sub,
                                prev_s.piece_owner,
                                prev_s.local_ord,
                            ));
                            if let Some(prev_idx) = lookup_owner_idx(prev_s.piece_owner) {
                                let p_list =
                                    remote_open_updates.entry(prev_idx).or_insert_with(|| {
                                        piece_delim_uses
                                            .get(&prev_idx)
                                            .cloned()
                                            .or_else(|| {
                                                pieces
                                                    .piece_at(prev_idx)
                                                    .prior
                                                    .map(|p| p.delim_uses.clone())
                                            })
                                            .unwrap_or_default()
                                    });
                                let next_r = p_list.len() + 10_000 + rank;
                                p_list.push(PieceDelimUse {
                                    delim_ord: prev_s.local_ord,
                                    sub_rank: next_r,
                                    take: 1,
                                    is_open: false,
                                    split_part: 1,
                                    rule: pair_state.rule,
                                    state: pair_state,
                                    far_peer: (open_head_owner != prev_s.piece_owner).then_some((
                                        open_head_owner,
                                        open_head_ord,
                                        seam_sub,
                                    )),
                                    cause_owner: Some(info.owner),
                                });
                            }
                            for &(op_sd, op_take, op_part) in &op_slices[..op_count] {
                                cross_d_closes.push((
                                    *ord,
                                    seam_sub,
                                    op_sd.piece_owner,
                                    op_sd.local_ord,
                                ));
                                if let Some(o_idx) = lookup_owner_idx(op_sd.piece_owner) {
                                    let o_list =
                                        remote_open_updates.entry(o_idx).or_insert_with(|| {
                                            piece_delim_uses
                                                .get(&o_idx)
                                                .cloned()
                                                .or_else(|| {
                                                    pieces
                                                        .piece_at(o_idx)
                                                        .prior
                                                        .map(|p| p.delim_uses.clone())
                                                })
                                                .unwrap_or_default()
                                        });
                                    let next_r = o_list.len() + 10_000 + rank;
                                    o_list.push(PieceDelimUse {
                                        delim_ord: op_sd.local_ord,
                                        sub_rank: next_r,
                                        take: op_take,
                                        is_open: true,
                                        split_part: op_part,
                                        rule: pair_state.rule,
                                        state: pair_state,
                                        far_peer: (op_sd.piece_owner != prev_s.piece_owner)
                                            .then_some((
                                                prev_s.piece_owner,
                                                prev_s.local_ord,
                                                seam_sub,
                                            )),
                                        cause_owner: Some(info.owner),
                                    });
                                }
                            }
                        } else {
                            local_uses.push(PieceDelimUse {
                                delim_ord: *ord,
                                sub_rank: rank,
                                take,
                                is_open: false,
                                split_part: 0,
                                rule: pair_state.rule,
                                state: pair_state,
                                far_peer: (open_head_owner != info.owner).then_some((
                                    open_head_owner,
                                    open_head_ord,
                                    c_sub,
                                )),
                                cause_owner: None,
                            });
                            for &(op_sd, op_take, op_part) in &op_slices[..op_count] {
                                if op_sd.piece_owner == info.owner {
                                    local_uses.push(PieceDelimUse {
                                        delim_ord: op_sd.local_ord,
                                        sub_rank: rank,
                                        take: op_take,
                                        is_open: true,
                                        split_part: op_part,
                                        rule: pair_state.rule,
                                        state: pair_state,
                                        far_peer: None,
                                        cause_owner: None,
                                    });
                                } else {
                                    cross_d_closes.push((
                                        *ord,
                                        c_sub,
                                        op_sd.piece_owner,
                                        op_sd.local_ord,
                                    ));
                                    if let Some(o_idx) = lookup_owner_idx(op_sd.piece_owner) {
                                        let o_list =
                                            remote_open_updates.entry(o_idx).or_insert_with(|| {
                                                piece_delim_uses
                                                    .get(&o_idx)
                                                    .cloned()
                                                    .or_else(|| {
                                                        pieces
                                                            .piece_at(o_idx)
                                                            .prior
                                                            .map(|p| p.delim_uses.clone())
                                                    })
                                                    .unwrap_or_default()
                                            });
                                        let next_r = o_list.len() + 10_000 + rank;
                                        o_list.push(PieceDelimUse {
                                            delim_ord: op_sd.local_ord,
                                            sub_rank: next_r,
                                            take: op_take,
                                            is_open: true,
                                            split_part: op_part,
                                            rule: pair_state.rule,
                                            state: pair_state,
                                            far_peer: Some((info.owner, *ord, c_sub)),
                                            cause_owner: Some(info.owner),
                                        });
                                    }
                                }
                            }
                        }

                        let touched_entry = if let Some(next_tree) = before_open_opt {
                            let touched = local_floors == 0
                                && delim_stats(&next_tree).top_delim_count < base_entry_delims;
                            cur_entries = next_tree;
                            touched
                        } else if let Some(t_idx) = tail_idx_opt {
                            delim_tail.truncate(t_idx);
                            delim_tail_count -= tail_removed_d;
                            local_floors == 0
                                && (delim_stats(&cur_entries).top_delim_count + delim_tail_count)
                                    < base_entry_delims
                        } else {
                            false
                        };

                        if let Some(head) = split_head {
                            let head_left = head.rem_len.saturating_sub(1);
                            let keep_head = head.token.can_open
                                && (head_left >= min_take
                                    || (head_left > 0 && (head.token.flag & DELIM_CONT_RUN) != 0));
                            if keep_head {
                                delim_tail.push(std::sync::Arc::new(
                                    super::probe::DelimEntry::Delim(StackDelim {
                                        rem_len: head_left,
                                        token: PairToken {
                                            flag: head.token.flag & !DELIM_SPLIT_TAIL,
                                            ..head.token
                                        },
                                        ..head
                                    }),
                                ));
                                delim_tail_count += 1;
                            }
                        } else {
                            let open_left = open.rem_len.saturating_sub(take);
                            let keep_open = open.token.can_open
                                && (open_left >= min_take
                                    || (open_left > 0 && (open.token.flag & DELIM_CONT_RUN) != 0));
                            if keep_open {
                                delim_tail.push(std::sync::Arc::new(
                                    super::probe::DelimEntry::Delim(StackDelim {
                                        rem_len: open_left,
                                        token: PairToken {
                                            flag: open.token.flag & !DELIM_SPLIT_TAIL,
                                            ..open.token
                                        },
                                        ..open
                                    }),
                                ));
                                delim_tail_count += 1;
                            }
                        }
                        if inner_had_wb {
                            push_buffered_word_break(&cur_entries, &mut delim_tail);
                            had_any_wb = true;
                            if local_floors == 0 && !touched_entry {
                                scope_wb = true;
                                if delim_stats(&cur_entries).top_delim_count + delim_tail_count
                                    == base_untouched_delims
                                {
                                    lead_wb = true;
                                }
                            }
                        }
                    }

                    let push_rem = (token.can_open && rem >= min_take)
                        || (rem > 0 && is_split_tail && (token.can_open || token.can_close))
                        || (rem > 0 && is_cont && token.can_open);
                    if push_rem {
                        delim_tail.push(std::sync::Arc::new(super::probe::DelimEntry::Delim(
                            StackDelim {
                                piece_owner: info.owner,
                                local_ord: *ord,
                                rem_len: rem,
                                token: *token,
                            },
                        )));
                        delim_tail_count += 1;
                    }
                }
            }
        }
        flush_pops!();
        flush_delim_tail(&mut cur_entries, &mut delim_tail, &mut delim_tail_count);
        flush_floor_buf(&mut cur_entries, &mut floor_buf);

        if p_lex.tail_veiled_splits_sec {
            if let Some((true, false, 0)) = peek_last_scope_floor_meta(&cur_entries) {
                if let Some(next_t) = set_last_scope_floor_meta(&cur_entries, true, (true, true, 0))
                {
                    cur_entries = next_t;
                    if local_floors == 0 {
                        base_untouched_delims = 0;
                        mutates_inherited_floor = true;
                    }
                }
            }
        }
        if p_lex.tail_veiled_word_break {
            cur_entries = push_idempotent_word_break(&cur_entries);
            had_any_wb = true;
            if local_floors == 0
                && delim_stats(&cur_entries).top_delim_count == base_untouched_delims
            {
                lead_wb = true;
            }
        }

        let p_popped_delims = base_entry_delims.saturating_sub(base_untouched_delims);
        let cut_idx = if p_popped_delims == 0 {
            base_scope_stack.count()
        } else {
            delim_prefix_item_count(&base_scope_stack, base_untouched_delims)
        };
        let p_pushed = cur_entries.suffix(cut_idx.min(cur_entries.count()));
        let d_tr = DelimTransfer {
            is_non_vacant: true,
            mutates_floor_meta: mutates_inherited_floor,
            popped_floors,
            lead_wb,
            had_wb: had_any_wb,
            flow: DelimFlow {
                popped_delims: p_popped_delims,
                exposed_delim_close_mask: exposed_delim,
                exposed_word_close_mask: exposed_word,
                past_popped_delim_close_mask: past_exposed_delim,
                past_popped_word_close_mask: past_exposed_word,
            },
            pushed: p_pushed,
        };
        let next_delim_state = DelimState {
            entries: cur_entries,
        };

        if let Some(updated_remote_for_self) = remote_open_updates.remove(&b_idx) {
            // Merge any cross-piece opener uses recorded onto `b_idx` before `b_idx` ran.
            for ru in updated_remote_for_self {
                if !local_uses.contains(&ru) {
                    local_uses.push(ru);
                }
            }
        }
        piece_delim_uses.insert(b_idx, local_uses);
        piece_cross_d_closes.insert(b_idx, cross_d_closes);
        piece_d_transfers.insert(b_idx, (d_tr, piece_entry_delims, next_delim_state.clone()));

        if veiled_hold_delim.is_none() {
            if let Some(end_i) = veil_end_of(b_idx, &lexed) {
                veiled_hold_delim = Some((end_i, next_delim_state.clone()));
            }
        }
        if let Some((hold_end, _)) = veiled_hold_delim {
            if let Some(&next_m) = woken_b.range((b_idx + 1)..hold_end).next() {
                b_idx = next_m;
                delim_state = DelimState::default();
                split_b = false;
                continue;
            }
            if let Some((end_i, end_st)) = veiled_hold_delim.take() {
                b_idx = end_i;
                delim_state = end_st;
                if b_idx < count {
                    split_b = pieces
                        .prior_entry_delim_state_with(host, b_idx, &mut prior_delim_cur)
                        .as_ref()
                        != Some(&delim_state);
                } else {
                    split_b = false;
                }
                continue;
            }
        }

        if b_idx + 1 < count {
            split_b = pieces
                .prior_entry_delim_state_with(host, b_idx + 1, &mut prior_delim_cur)
                .as_ref()
                != Some(&next_delim_state);
        } else {
            split_b = false;
        }
        delim_state = next_delim_state;
        b_idx += 1;
    }

    let canonicalize_delim_uses = |uses: &mut [PieceDelimUse]| {
        let mut cached_owner: Option<(OwnerId, Option<usize>)> = None;
        let mut cross_order: Vec<(usize, (usize, u32, usize))> = uses
            .iter()
            .enumerate()
            .filter_map(|(ui, u)| {
                if u.is_open {
                    u.far_peer.map(|(fo, fo_ord, fo_sub)| {
                        let fi_opt = match cached_owner {
                            Some((prev_ow, prev_res)) if prev_ow == fo => prev_res,
                            _ => {
                                let res = pieces.piece_index_of_owner(fo);
                                cached_owner = Some((fo, res));
                                res
                            }
                        };
                        let fi = fi_opt.unwrap_or(usize::MAX);
                        (ui, (fi, fo_ord, fo_sub))
                    })
                } else {
                    None
                }
            })
            .collect();
        if !cross_order.is_empty() {
            cross_order.sort_by_key(|&(_, k)| k);
            for (rank_pos, (ui, _)) in cross_order.into_iter().enumerate() {
                uses[ui].sub_rank = 10_000 + rank_pos;
            }
        }
        uses.sort_by_key(|u| (u.delim_ord, u.is_open, u.split_part, u.sub_rank));
    };

    let ran_b_sets: std::collections::BTreeSet<usize> =
        piece_cross_d_closes.keys().copied().collect();
    for (o_idx, mut r_uses) in remote_open_updates {
        if let std::collections::btree_map::Entry::Occupied(mut e) = piece_delim_uses.entry(o_idx) {
            e.insert(r_uses);
            continue;
        }
        canonicalize_delim_uses(&mut r_uses);
        let o_info = pieces.piece_at(o_idx);
        let same = o_info
            .prior
            .as_ref()
            .is_some_and(|pr| pr.delim_uses == r_uses);
        if !same {
            piece_delim_uses.insert(o_idx, r_uses);
            if let Some(ref pr) = o_info.prior {
                lexed
                    .entry(o_idx)
                    .or_insert_with(|| std::sync::Arc::clone(&pr.lex));
                piece_d_transfers.entry(o_idx).or_insert_with(|| {
                    (
                        pr.delim_transfer.clone(),
                        pr.entry_delims.clone(),
                        pr.exit_delims.clone(),
                    )
                });
                piece_cross_d_closes
                    .entry(o_idx)
                    .or_insert_with(|| pr.cross_delim_closes.clone());
            }
        }
    }

    for &ran_idx in &ran_b_sets {
        let ran_info = pieces.piece_at(ran_idx);
        let ran_owner = ran_info.owner;
        if let Some(ref pr) = ran_info.prior {
            let mut pushed_ords: Option<Vec<(u32, usize)>> = None;
            for old_u in &pr.delim_uses {
                if let Some(c_owner) = old_u.cause_owner {
                    if let Some(c_idx) = pieces.piece_index_of_owner(c_owner) {
                        if !ran_b_sets.contains(&c_idx) {
                            let has_back_link =
                                pieces.piece_at(c_idx).prior.as_ref().is_some_and(|far_pr| {
                                    far_pr
                                        .cross_delim_closes
                                        .iter()
                                        .any(|&(_, _, o_ow, o_ord)| {
                                            o_ow == ran_owner && o_ord == old_u.delim_ord
                                        })
                                });
                            let still_pushed = if has_back_link {
                                let ords = pushed_ords.get_or_insert_with(|| {
                                    let mut list = Vec::new();
                                    if let Some((d_tr, _, _)) = piece_d_transfers.get(&ran_idx) {
                                        d_tr.pushed.walk(0, &mut |visit| match visit {
                                            crate::sum::Visit::Tree { .. } => {
                                                crate::sum::Walk::Open
                                            }
                                            crate::sum::Visit::Item { item, .. } => {
                                                if let super::probe::DelimEntry::Delim(sd) = &**item
                                                {
                                                    if sd.piece_owner == ran_owner {
                                                        list.push((sd.local_ord, sd.rem_len));
                                                    }
                                                }
                                                crate::sum::Walk::Pass
                                            }
                                        });
                                    }
                                    list.sort_unstable();
                                    list
                                });
                                let lo = ords.partition_point(|&(ord, _)| ord < old_u.delim_ord);
                                ords[lo..]
                                    .iter()
                                    .take_while(|&&(ord, _)| ord == old_u.delim_ord)
                                    .any(|&(_, rem)| rem >= old_u.take)
                            } else {
                                false
                            };
                            if has_back_link && still_pushed {
                                let uses = piece_delim_uses.entry(ran_idx).or_default();
                                if !uses.iter().any(|u| {
                                    u.is_open == old_u.is_open
                                        && u.delim_ord == old_u.delim_ord
                                        && u.split_part == old_u.split_part
                                        && u.far_peer == old_u.far_peer
                                        && u.cause_owner == old_u.cause_owner
                                }) {
                                    uses.push(*old_u);
                                }
                            }
                        }
                    } else {
                        push_external_owner(external_owners, c_owner);
                    }
                }
            }
        }
    }
    for uses in piece_delim_uses.values_mut() {
        canonicalize_delim_uses(uses);
    }

    // === Pass C: Assemble piece-relative `DraftEvent`s, `BareSpan`s, `CrossPeer`s, & `PostText` ===
    let mut init_unveiled_spans: Vec<core::ops::Range<usize>> = Vec::new();
    for (&src_idx, list) in &veil_folds {
        if let Some(src_lx) = lexed.get(&src_idx) {
            let src_start = pieces.piece_at(src_idx).bounds.start;
            let veil_end = src_start + src_lx.veiled_to_rel;
            for plan in list {
                if plan.init_unveiled
                    && plan.rel_span.start < plan.rel_span.end
                    && plan.rel_span.end < count
                    && pieces.piece_at(plan.rel_span.end).bounds.start <= veil_end
                {
                    init_unveiled_spans.push(plan.rel_span.clone());
                }
            }
        }
    }
    let in_init_unveiled =
        |idx: usize| -> bool { init_unveiled_spans.iter().any(|sp| sp.contains(&idx)) };
    if !init_unveiled_spans.is_empty() {
        opaque_post_wakes.retain(|idx| !in_init_unveiled(*idx));
    }

    let mut final_indices: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
    final_indices.extend(lexed.keys().copied());
    final_indices.extend(piece_delim_uses.keys().copied());
    final_indices.extend(opaque_post_wakes);

    // Expand `@`-bearing seam runs so cross-piece email autolinks (`long-email-seam`) resolve
    // identically across arbitrary UTF-8 piece cuts.
    let mut email_seeds: std::collections::BTreeSet<usize> =
        final_indices.iter().copied().collect();
    for &s_i in &final_indices {
        let mut prev_w = s_i;
        while prev_w > 0
            && !in_init_unveiled(prev_w - 1)
            && pieces
                .piece_at(prev_w - 1)
                .prior
                .as_ref()
                .is_some_and(|p| p.in_cross_email)
        {
            prev_w -= 1;
            if !email_seeds.insert(prev_w) {
                break;
            }
        }
        let mut next_w = s_i;
        while next_w + 1 < count
            && !in_init_unveiled(next_w + 1)
            && pieces
                .piece_at(next_w + 1)
                .prior
                .as_ref()
                .is_some_and(|p| p.in_cross_email)
        {
            next_w += 1;
            if !email_seeds.insert(next_w) {
                break;
            }
        }
    }
    let email_seam_connects = |prev_idx: usize, cur_idx: usize| -> bool {
        if in_init_unveiled(prev_idx) || in_init_unveiled(cur_idx) {
            return false;
        }
        let p_prev = pieces.piece_at(prev_idx);
        let p_cur = pieces.piece_at(cur_idx);
        let prev_lx = lexed.get(&prev_idx).cloned().or_else(|| {
            p_prev
                .prior
                .as_ref()
                .map(|pr| std::sync::Arc::clone(&pr.lex))
        });
        let cur_lx = lexed.get(&cur_idx).cloned().or_else(|| {
            p_cur
                .prior
                .as_ref()
                .map(|pr| std::sync::Arc::clone(&pr.lex))
        });
        let s_prev = prev_lx
            .as_deref()
            .map(|lx| lex_decoded_email_shape(table, lx));
        let s_cur = cur_lx
            .as_deref()
            .map(|lx| lex_decoded_email_shape(table, lx));
        let prev_veiled_out = prev_lx
            .as_deref()
            .is_some_and(|lx| lx.is_veiled_middle || lx.veiled_to_rel > lx.piece_len);
        let cur_veiled_in = cur_lx
            .as_deref()
            .is_some_and(|lx| lx.is_veiled_middle || !lx.lead_veiled_events.is_empty());
        if prev_veiled_out || cur_veiled_in {
            return s_prev.is_some_and(|sp| sp.veils_next || sp.is_mid)
                && s_cur.is_some_and(|sc| sc.veils_prev || sc.is_mid);
        }
        let prev_stats = if lexed.contains_key(&prev_idx) {
            p_prev.raw_email
        } else {
            p_prev
                .prior
                .as_ref()
                .map_or(p_prev.raw_email, |pr| pr.email_stats)
        };
        let cur_stats = if lexed.contains_key(&cur_idx) {
            p_cur.raw_email
        } else {
            p_cur
                .prior
                .as_ref()
                .map_or(p_cur.raw_email, |pr| pr.email_stats)
        };
        let prev_tail_ok = p_prev.raw_email.tail_email_len > 0
            || prev_stats.tail_email_len > 0
            || s_prev.is_some_and(|sp| sp.can_tail);
        let cur_lead_ok = p_cur.raw_email.lead_email_len > 0
            || cur_stats.lead_email_len > 0
            || s_cur.is_some_and(|sc| sc.can_lead);
        prev_tail_ok && cur_lead_ok
    };
    let seed_set = email_seeds.clone();
    let mut cross_email_indices: std::collections::BTreeSet<usize> =
        std::collections::BTreeSet::new();
    let piece_local_has_at = |k_idx: usize| -> bool {
        let pk = pieces.piece_at(k_idx);
        let k_has_decoded = lexed
            .get(&k_idx)
            .cloned()
            .or_else(|| pk.prior.as_ref().map(|pr| std::sync::Arc::clone(&pr.lex)))
            .is_some_and(|lx| lex_decoded_email_shape(table, &lx).has_decoded);
        pk.raw_email.has_at
            || k_has_decoded
            || pieces.seam_word_has_at(k_idx)
            || pk
                .prior
                .as_ref()
                .is_some_and(|p| p.email_stats.has_at || p.in_cross_email)
    };
    let mut covered_to: Option<usize> = None;
    for idx in email_seeds {
        if covered_to.is_some_and(|hi| idx <= hi) {
            continue;
        }
        let mut left = idx;
        while left > 0 && seed_set.contains(&(left - 1)) && email_seam_connects(left - 1, left) {
            left -= 1;
        }
        let mut end_w = idx;
        while end_w + 1 < count
            && seed_set.contains(&(end_w + 1))
            && email_seam_connects(end_w, end_w + 1)
        {
            end_w += 1;
        }
        let has_at_near = (left..=end_w).any(&piece_local_has_at)
            || (left > 0 && email_seam_connects(left - 1, left) && piece_local_has_at(left - 1))
            || (end_w + 1 < count
                && email_seam_connects(end_w, end_w + 1)
                && piece_local_has_at(end_w + 1));
        if has_at_near {
            while left > 0 && email_seam_connects(left - 1, left) {
                left -= 1;
            }
            while end_w + 1 < count && email_seam_connects(end_w, end_w + 1) {
                end_w += 1;
            }
        }
        covered_to = Some(end_w);
        if left < end_w {
            if has_at_near || (left..=end_w).any(&piece_local_has_at) {
                for k_idx in left..=end_w {
                    final_indices.insert(k_idx);
                    cross_email_indices.insert(k_idx);
                }
            }
        } else if pieces
            .piece_at(left)
            .prior
            .as_ref()
            .is_some_and(|p| p.in_cross_email)
        {
            final_indices.insert(left);
        }
    }

    let piece_fuses_prior = |idx: usize| -> bool {
        if idx == 0 || idx >= count || in_init_unveiled(idx) {
            return false;
        }
        let info = pieces.piece_at(idx);
        let b_lo = info.bounds.start;
        let p_lex = lexed
            .get(&idx)
            .cloned()
            .or_else(|| info.prior.as_ref().map(|p| std::sync::Arc::clone(&p.lex)));
        let Some(p_lex) = p_lex else {
            return false;
        };
        let c_opens_ref = cross_opens_map
            .get(&idx)
            .or_else(|| info.prior.as_ref().map(|p| &p.cross_bra_opens));
        for item in &p_lex.items {
            match item {
                RelLexItem::PlainText { rel, .. } => {
                    let mut cur = text.cursor_in(Bounds::new(b_lo + rel.start, b_lo + rel.end));
                    let mut all_ws = true;
                    while let Some(b) = cur.peek() {
                        if !matches!(b, b' ' | b'\t') {
                            all_ws = false;
                            break;
                        }
                        cur.step(1);
                    }
                    if !all_ws {
                        return false;
                    }
                }
                RelLexItem::BracketOpen { ord, rel, .. } => {
                    let st_opt = p_lex
                        .local_formed
                        .iter()
                        .find(|fb| fb.open_ord == *ord && fb.open_take >= (rel.end - rel.start))
                        .map(|fb| fb.state)
                        .or_else(|| {
                            c_opens_ref.and_then(|co_list| {
                                find_cross_open(co_list, *ord)
                                    .filter(|co| {
                                        co.open_take == 0 || co.open_take >= (rel.end - rel.start)
                                    })
                                    .map(|co| co.state)
                            })
                        });
                    return st_opt.is_some_and(|st| {
                        table
                            .spec_of(st.rule)
                            .and_then(|sp| sp.inline)
                            .and_then(|ih| ih.fuses_prior_atom)
                            .is_some_and(|f| f(st))
                    });
                }
                _ => return false,
            }
        }
        false
    };

    let fuse_check_seeds: Vec<usize> = final_indices.iter().copied().collect();
    for idx in fuse_check_seeds {
        if idx > 0 && !in_init_unveiled(idx - 1) {
            let now_fuses = piece_fuses_prior(idx);
            let prev_was = pieces
                .piece_at(idx - 1)
                .prior
                .as_ref()
                .is_some_and(|pr| pr.fused_next);
            if now_fuses != prev_was {
                final_indices.insert(idx - 1);
            }
        }
    }

    // Pre-assemble pre-PostText piece artifacts, then run `resolve_post_text` locally (or across
    // contiguous `@`-connected runs in `final_indices`).
    let piece_has_split_delim_side = |k_idx: usize| -> (bool, bool) {
        if in_init_unveiled(k_idx) {
            return (false, false);
        }
        let k_info = pieces.piece_at(k_idx);
        let k_lex_opt = lexed
            .get(&k_idx)
            .or_else(|| k_info.prior.as_ref().map(|p| &p.lex));
        let Some(k_lex) = k_lex_opt else {
            return (false, false);
        };
        let has_l = matches!(
            k_lex.items.first(),
            Some(RelLexItem::DelimRun { rel, token, .. })
                if rel.start == 0 && (token.flag & DELIM_CONT_RUN) != 0
        );
        let has_r = matches!(
            k_lex.items.last(),
            Some(RelLexItem::DelimRun { token, .. })
                if (token.flag & DELIM_SPLIT_TAIL) != 0
        );
        (has_l, has_r)
    };
    let delim_seeds: Vec<usize> = final_indices.iter().copied().collect();
    for s_idx in delim_seeds {
        let (cur_l, cur_r) = piece_has_split_delim_side(s_idx);
        if s_idx > 0
            && !in_init_unveiled(s_idx - 1)
            && (cur_l || piece_has_split_delim_side(s_idx - 1).1)
        {
            final_indices.insert(s_idx - 1);
        }
        if s_idx + 1 < count
            && !in_init_unveiled(s_idx + 1)
            && (cur_r || piece_has_split_delim_side(s_idx + 1).0)
        {
            final_indices.insert(s_idx + 1);
        }
    }

    let piece_delim_leftover_sides = |k_idx: usize| -> (bool, bool) {
        let k_info = pieces.piece_at(k_idx);
        let k_span = k_info.bounds.end.saturating_sub(k_info.bounds.start);
        let k_lex_opt = lexed
            .get(&k_idx)
            .or_else(|| k_info.prior.as_ref().map(|p| &p.lex));
        let Some(k_lex) = k_lex_opt else {
            return (false, false);
        };
        let no_uses: &[PieceDelimUse] = &[];
        let k_uses: &[PieceDelimUse] = piece_delim_uses
            .get(&k_idx)
            .map(Vec::as_slice)
            .or_else(|| k_info.prior.as_ref().map(|p| p.delim_uses.as_slice()))
            .unwrap_or(no_uses);
        let head_leftover = match k_lex.items.first() {
            Some(RelLexItem::DelimRun { ord, rel, token })
                if rel.start == 0 && (token.flag & DELIM_CONT_RUN) != 0 =>
            {
                let close_take: usize = k_uses
                    .iter()
                    .filter(|u| u.delim_ord == *ord && !u.is_open)
                    .map(|u| u.take)
                    .sum();
                let open_take: usize = k_uses
                    .iter()
                    .filter(|u| u.delim_ord == *ord && u.is_open)
                    .map(|u| u.take)
                    .sum();
                close_take == 0 && open_take < rel.end.saturating_sub(rel.start)
            }
            _ => false,
        };
        let tail_leftover = match k_lex.items.last() {
            Some(RelLexItem::DelimRun { ord, rel, token })
                if rel.end == k_span && (token.flag & DELIM_SPLIT_TAIL) != 0 =>
            {
                let close_take: usize = k_uses
                    .iter()
                    .filter(|u| u.delim_ord == *ord && !u.is_open)
                    .map(|u| u.take)
                    .sum();
                let open_take: usize = k_uses
                    .iter()
                    .filter(|u| u.delim_ord == *ord && u.is_open)
                    .map(|u| u.take)
                    .sum();
                open_take == 0 && close_take < rel.end.saturating_sub(rel.start)
            }
            _ => false,
        };
        (head_leftover, tail_leftover)
    };

    let mut built_map: BTreeMap<usize, PrePost> = BTreeMap::new();
    for &idx in &final_indices {
        let prev_tail_leftover = idx > 0 && piece_delim_leftover_sides(idx - 1).1;
        let next_head_leftover = idx + 1 < count && piece_delim_leftover_sides(idx + 1).0;
        let info = pieces.piece_at(idx);
        let b_lo = info.bounds.start;
        let piece_span = info.bounds.end.saturating_sub(b_lo);
        let p_lex = lexed
            .get(&idx)
            .cloned()
            .or_else(|| info.prior.as_ref().map(|p| std::sync::Arc::clone(&p.lex)))
            .unwrap_or_else(|| {
                pure_plain_piece_cache(piece_span, info.has_word_space, info.raw_email).lex
            });
        let c_opens = cross_opens_map
            .get(&idx)
            .cloned()
            .or_else(|| info.prior.as_ref().map(|p| p.cross_bra_opens.clone()))
            .unwrap_or_default();
        let c_unres = cross_unres_map
            .get(&idx)
            .cloned()
            .or_else(|| info.prior.as_ref().map(|p| p.cross_bra_unres.clone()))
            .unwrap_or_default();
        let c_unclosed = cross_unclosed_map
            .get(&idx)
            .cloned()
            .or_else(|| info.prior.as_ref().map(|p| p.cross_bra_unclosed.clone()))
            .unwrap_or_default();
        let d_uses = piece_delim_uses
            .get(&idx)
            .cloned()
            .or_else(|| info.prior.as_ref().map(|p| p.delim_uses.clone()))
            .unwrap_or_default();
        let c_d_closes = piece_cross_d_closes
            .get(&idx)
            .cloned()
            .or_else(|| info.prior.as_ref().map(|p| p.cross_delim_closes.clone()))
            .unwrap_or_default();
        let has_d_cp = ran_b_sets.contains(&idx)
            || info.prior.as_ref().is_some_and(|p| p.has_delim_checkpoint);
        let (d_tr, d_entry, d_exit) = piece_d_transfers
            .get(&idx)
            .cloned()
            .or_else(|| {
                info.prior.as_ref().map(|p| {
                    (
                        p.delim_transfer.clone(),
                        p.entry_delims.clone(),
                        p.exit_delims.clone(),
                    )
                })
            })
            .unwrap_or_else(|| {
                (
                    pure_plain_delim_transfer(info.has_word_space),
                    DelimState::default(),
                    DelimState::default(),
                )
            });

        let mut texts = p_lex.texts.clone();
        let mut attrs = p_lex.attrs.clone();
        let mut named_defs: Vec<DefKey> = p_lex.sub_named_defs.clone();
        for fb in &p_lex.local_formed {
            if let Some(ref_fn) = table
                .spec_of(fb.state.rule)
                .and_then(|sp| sp.inline)
                .and_then(|ih| ih.ref_def_of_state)
            {
                if let Some(key) = ref_fn(fb.state, &texts) {
                    if !named_defs.contains(&key) {
                        named_defs.push(key);
                    }
                }
            }
        }
        for cc in &p_lex.cross_closes {
            if let Some(ref_fn) = table
                .spec_of(cc.state.rule)
                .and_then(|sp| sp.inline)
                .and_then(|ih| ih.ref_def_of_state)
            {
                let hit = if cc.aux_texts.is_empty() {
                    ref_fn(cc.state, &texts)
                } else {
                    let mut st = cc.state;
                    st.aux = 0;
                    ref_fn(st, &cc.aux_texts)
                };
                if let Some(key) = hit {
                    if !named_defs.contains(&key) {
                        named_defs.push(key);
                    }
                }
            }
        }

        let mut abs_events: Vec<DraftEvent> = Vec::new();
        let mut bares: Vec<BareSpan> = Vec::new();
        let mut raw_peers: Vec<CrossPeer> = Vec::new();
        let mut paired_tok_ord = 0u32;

        let count_paired_delims_in = |evs: &[DraftEvent]| -> u32 {
            let mut n = 0u32;
            for ev in evs {
                if let DraftEvent::Leaf { tag, flag, .. } = *ev {
                    if (flag & super::probe::SPLIT_CONT_LEAF) == 0
                        && tag
                            .as_delimiter()
                            .is_some_and(|(_, st)| st == MarkState::Paired)
                    {
                        n += 1;
                    }
                }
            }
            n
        };

        for ev in &p_lex.lead_veiled_events {
            if let DraftEvent::Leaf { tag, .. } = *ev {
                if tag
                    .as_delimiter()
                    .is_some_and(|(_, st)| st == MarkState::Paired)
                {
                    paired_tok_ord += 1;
                }
            }
            abs_events.push(shift_draft_event_abs(ev, b_lo));
        }

        // Expand `unpaired_prefix_len` openers for event emission only when present.
        let local_open_slots = build_local_open_slots(&p_lex.local_formed, p_lex.next_ord);
        let mut open_wall_bits: Vec<bool> = if p_lex.local_formed.is_empty() {
            Vec::new()
        } else {
            vec![false; p_lex.next_ord as usize]
        };
        let mut needs_emit_expand = false;
        if !p_lex.bra_open_rel.is_empty() {
            for item in &p_lex.items {
                if let RelLexItem::BracketOpen {
                    ord,
                    rel,
                    rule,
                    token,
                } = item
                {
                    let prefix_len = table
                        .spec_of(*rule)
                        .and_then(|sp| sp.inline)
                        .map_or(0, |ih| usize::from(ih.unpaired_prefix_len));
                    if (*ord as usize) < open_wall_bits.len()
                        && (token.flag & PAIR_WALLS_LABEL) != 0
                        && prefix_len == 0
                    {
                        open_wall_bits[*ord as usize] = true;
                    }
                    if !needs_emit_expand && prefix_len > 0 && rel.end > rel.start + prefix_len {
                        let paired_self =
                            find_local_open(&p_lex.local_formed, &local_open_slots, *ord)
                                .is_some_and(|fb| fb.state.rule == *rule)
                                || find_cross_open(&c_opens, *ord)
                                    .is_some_and(|co| co.state.rule == *rule);
                        if !paired_self {
                            needs_emit_expand = true;
                        }
                    }
                }
            }
        }
        let hole_list_e = build_local_hole_list(b_lo, &info.rel_holes);
        let mut expanded_emit: Vec<RelLexItem> = Vec::new();
        let emit_items_slice: &[RelLexItem] = if needs_emit_expand {
            let mut e_barren = BarrenCache::new();
            let e_ctx = InlineCtx {
                text,
                table,
                piece_owner: info.owner,
                host,
                host_delim,
                holes: hole_list_e.as_slice(),
                defs,
                barren: &mut e_barren,
            };
            let mut e_sink = InlineSink::default();
            let mut e_next_ord = p_lex.next_ord;
            expanded_emit.reserve(p_lex.items.len() + 2);
            for item in &p_lex.items {
                if let RelLexItem::BracketOpen {
                    ord,
                    rel,
                    rule,
                    token,
                } = item
                {
                    let prefix_len = table
                        .spec_of(*rule)
                        .and_then(|sp| sp.inline)
                        .map_or(0, |ih| usize::from(ih.unpaired_prefix_len));
                    if prefix_len > 0 && rel.end > rel.start + prefix_len {
                        let paired_self =
                            find_local_open(&p_lex.local_formed, &local_open_slots, *ord)
                                .is_some_and(|fb| fb.state.rule == *rule)
                                || find_cross_open(&c_opens, *ord)
                                    .is_some_and(|co| co.state.rule == *rule);
                        if !paired_self {
                            let split_rel = rel.start + prefix_len;
                            expanded_emit.push(RelLexItem::BracketOpen {
                                ord: *ord,
                                rel: Bounds::new(rel.start, split_rel),
                                rule: *rule,
                                token: *token,
                            });
                            let abs_rem = Bounds::new(b_lo + split_rel, b_lo + rel.end);
                            let scanned = scan_unpaired_suffix_as_delim(
                                &e_ctx,
                                abs_rem,
                                &mut e_next_ord,
                                &mut e_sink,
                            );
                            match scanned {
                                LexItem::DelimRun {
                                    ord: d_ord,
                                    bounds: d_b,
                                    token: d_tok,
                                } => expanded_emit.push(RelLexItem::DelimRun {
                                    ord: d_ord,
                                    rel: Bounds::new(d_b.start - b_lo, d_b.end - b_lo),
                                    token: d_tok,
                                }),
                                LexItem::PlainText {
                                    bounds: pt_b,
                                    has_word_space: ws,
                                } => expanded_emit.push(RelLexItem::PlainText {
                                    rel: Bounds::new(pt_b.start - b_lo, pt_b.end - b_lo),
                                    has_word_space: ws,
                                }),
                                _ => {}
                            }
                            continue;
                        }
                    }
                }
                expanded_emit.push(item.clone());
            }
            expanded_emit.as_slice()
        } else {
            p_lex.items.as_slice()
        };

        let mut sorted_uses = d_uses.clone();
        sorted_uses.sort_by_key(|u| u.delim_ord);
        let mut closers_buf: Vec<PieceDelimUse> = Vec::new();
        let mut openers_buf: Vec<PieceDelimUse> = Vec::new();

        for item in emit_items_slice {
            match item {
                RelLexItem::PlainText { rel, .. } => {
                    abs_events.push(DraftEvent::Leaf {
                        bounds: Bounds::new(b_lo + rel.start, b_lo + rel.end),
                        tag: RecTag::CONTENT,
                        flag: 0,
                        rule_or_depth: 0,
                        text_slot: NONE_LINK,
                    });
                }
                RelLexItem::MarkerLeaf {
                    rel,
                    tag,
                    flag,
                    rule_or_depth,
                    ..
                } => {
                    if (*flag & super::probe::SPLIT_CONT_LEAF) == 0
                        && tag
                            .as_delimiter()
                            .is_some_and(|(_, st)| st == MarkState::Paired)
                    {
                        paired_tok_ord += 1;
                    }
                    abs_events.push(DraftEvent::Leaf {
                        bounds: Bounds::new(b_lo + rel.start, b_lo + rel.end),
                        tag: *tag,
                        flag: *flag,
                        rule_or_depth: *rule_or_depth,
                        text_slot: NONE_LINK,
                    });
                }
                RelLexItem::LineBreak { rel } => {
                    abs_events.push(DraftEvent::Leaf {
                        bounds: Bounds::new(b_lo + rel.start, b_lo + rel.end),
                        tag: RecTag::SPACE,
                        flag: 1,
                        rule_or_depth: 0,
                        text_slot: NONE_LINK,
                    });
                }
                RelLexItem::Atom {
                    rel,
                    state,
                    rel_events,
                    ..
                } => {
                    let abs_b = Bounds::new(b_lo + rel.start, b_lo + rel.end);
                    abs_events.push(DraftEvent::Enter {
                        start: abs_b.start,
                        state: *state,
                    });
                    paired_tok_ord += count_paired_delims_in(rel_events);
                    for re in rel_events {
                        abs_events.push(shift_draft_event_abs(re, b_lo));
                    }
                    abs_events.push(DraftEvent::Exit {
                        end: abs_b.end,
                        rule: state.rule,
                    });
                }
                RelLexItem::BracketOpen {
                    ord,
                    rel,
                    rule,
                    token,
                } => {
                    let abs_b = Bounds::new(b_lo + rel.start, b_lo + rel.end);
                    let prefix_len = table
                        .spec_of(*rule)
                        .and_then(|sp| sp.inline)
                        .map_or(0, |ih| usize::from(ih.unpaired_prefix_len));
                    let walls = (token.flag & PAIR_WALLS_LABEL) != 0;

                    if let Some(fb) = find_local_open(&p_lex.local_formed, &local_open_slots, *ord)
                    {
                        let open_len = rel.end.saturating_sub(rel.start);
                        let take = if fb.open_take == 0 || fb.open_take > open_len {
                            open_len
                        } else {
                            fb.open_take
                        };
                        let pair_rel_start = rel.end - take;
                        if rel.start < pair_rel_start {
                            abs_events.push(DraftEvent::Leaf {
                                bounds: Bounds::new(b_lo + rel.start, b_lo + pair_rel_start),
                                tag: RecTag::LITERAL,
                                flag: 0,
                                rule_or_depth: rule.0,
                                text_slot: NONE_LINK,
                            });
                        }
                        if fb.forms_link {
                            bares.push(BareSpan {
                                rel: Bounds::new(pair_rel_start, rel.end),
                                mark: BareMark::Link,
                            });
                        } else if walls && prefix_len == 0 {
                            bares.push(BareSpan {
                                rel: Bounds::new(pair_rel_start, rel.end),
                                mark: BareMark::NoteOpen,
                            });
                        }
                        abs_events.push(DraftEvent::Enter {
                            start: b_lo + pair_rel_start,
                            state: fb.state,
                        });
                        if take >= 2 {
                            let mid = b_lo + pair_rel_start + 1;
                            abs_events.push(DraftEvent::Leaf {
                                bounds: Bounds::new(b_lo + pair_rel_start, mid),
                                tag: RecTag::delimiter(MarkRole::Open, MarkState::Paired),
                                flag: if fb.lone_close {
                                    super::probe::LONE_DELIM_LEAF
                                } else {
                                    0
                                },
                                rule_or_depth: fb.state.rule.0,
                                text_slot: NONE_LINK,
                            });
                            paired_tok_ord += 1;
                            if mid < abs_b.end {
                                abs_events.push(DraftEvent::Leaf {
                                    bounds: Bounds::new(mid, abs_b.end),
                                    tag: RecTag::delimiter(MarkRole::Inner, MarkState::Paired),
                                    flag: 0,
                                    rule_or_depth: fb.state.rule.0,
                                    text_slot: NONE_LINK,
                                });
                                paired_tok_ord += 1;
                            }
                        } else {
                            abs_events.push(DraftEvent::Leaf {
                                bounds: Bounds::new(b_lo + pair_rel_start, abs_b.end),
                                tag: RecTag::delimiter(MarkRole::Open, MarkState::Paired),
                                flag: if fb.lone_close {
                                    super::probe::LONE_DELIM_LEAF
                                } else {
                                    0
                                },
                                rule_or_depth: fb.state.rule.0,
                                text_slot: NONE_LINK,
                            });
                            paired_tok_ord += 1;
                        }
                    } else if let Some(co) = find_cross_open(&c_opens, *ord) {
                        let open_len = rel.end.saturating_sub(rel.start);
                        let take = if co.open_take == 0 || co.open_take > open_len {
                            open_len
                        } else {
                            co.open_take
                        };
                        let pair_rel_start = rel.end - take;
                        if rel.start < pair_rel_start {
                            abs_events.push(DraftEvent::Leaf {
                                bounds: Bounds::new(b_lo + rel.start, b_lo + pair_rel_start),
                                tag: RecTag::LITERAL,
                                flag: 0,
                                rule_or_depth: rule.0,
                                text_slot: NONE_LINK,
                            });
                        }
                        if co.forms_link {
                            bares.push(BareSpan {
                                rel: Bounds::new(pair_rel_start, rel.end),
                                mark: BareMark::Link,
                            });
                        } else if walls && prefix_len == 0 {
                            bares.push(BareSpan {
                                rel: Bounds::new(pair_rel_start, rel.end),
                                mark: BareMark::NoteOpen,
                            });
                        }
                        let bound_state = bind_side_meta(
                            co.state,
                            &co.aux_texts,
                            co.aux_attr.as_ref(),
                            &mut texts,
                            &mut attrs,
                        );
                        abs_events.push(DraftEvent::Enter {
                            start: b_lo + pair_rel_start,
                            state: bound_state,
                        });
                        if !co.lone_close {
                            if let Some(e_owner) = co.end_owner.filter(|_| co.has_direct_sfx) {
                                raw_peers.push(CrossPeer {
                                    local_tok_ord: paired_tok_ord,
                                    far_owner: e_owner,
                                    is_open: true,
                                    pair_id: CrossPairId::Veiled(0),
                                });
                            } else {
                                raw_peers.push(CrossPeer {
                                    local_tok_ord: paired_tok_ord,
                                    far_owner: co.close_owner,
                                    is_open: true,
                                    pair_id: CrossPairId::Bracket {
                                        open_ord: *ord,
                                        close_ord: co.close_ord,
                                    },
                                });
                            }
                        }
                        if take >= 2 {
                            let mid = b_lo + pair_rel_start + 1;
                            abs_events.push(DraftEvent::Leaf {
                                bounds: Bounds::new(b_lo + pair_rel_start, mid),
                                tag: RecTag::delimiter(MarkRole::Open, MarkState::Paired),
                                flag: if co.lone_close {
                                    super::probe::LONE_DELIM_LEAF
                                } else {
                                    0
                                },
                                rule_or_depth: bound_state.rule.0,
                                text_slot: NONE_LINK,
                            });
                            paired_tok_ord += 1;
                            if mid < abs_b.end {
                                abs_events.push(DraftEvent::Leaf {
                                    bounds: Bounds::new(mid, abs_b.end),
                                    tag: RecTag::delimiter(MarkRole::Inner, MarkState::Paired),
                                    flag: 0,
                                    rule_or_depth: bound_state.rule.0,
                                    text_slot: NONE_LINK,
                                });
                                paired_tok_ord += 1;
                            }
                        } else {
                            abs_events.push(DraftEvent::Leaf {
                                bounds: Bounds::new(b_lo + pair_rel_start, abs_b.end),
                                tag: RecTag::delimiter(MarkRole::Open, MarkState::Paired),
                                flag: if co.lone_close {
                                    super::probe::LONE_DELIM_LEAF
                                } else {
                                    0
                                },
                                rule_or_depth: bound_state.rule.0,
                                text_slot: NONE_LINK,
                            });
                            paired_tok_ord += 1;
                        }
                    } else {
                        let is_unres = has_ord_bit(&p_lex.unresolved_bits, *ord)
                            || has_cross_ord(&c_unres, *ord);
                        let is_unclosed_pair = has_ord_bit(&p_lex.unclosed_open_bits, *ord)
                            || has_cross_ord(&c_unclosed, *ord);
                        if is_unres || is_unclosed_pair {
                            let caret = prefix_len > 0;
                            let open_w = rel.end.saturating_sub(rel.start);
                            bares.push(BareSpan {
                                rel: *rel,
                                mark: BareMark::Open {
                                    plain: !walls && open_w == 1,
                                    embed: !walls && open_w == 2,
                                    link: !walls || caret,
                                    caret,
                                },
                            });
                        }
                        let m_state = if is_unres {
                            MarkState::Unresolved
                        } else {
                            MarkState::Unclosed
                        };
                        abs_events.push(DraftEvent::Leaf {
                            bounds: abs_b,
                            tag: RecTag::delimiter(MarkRole::Open, m_state),
                            flag: 0,
                            rule_or_depth: rule.0,
                            text_slot: NONE_LINK,
                        });
                    }
                }
                RelLexItem::BracketClose { ord, rel, rule } => {
                    let abs_b = Bounds::new(b_lo + rel.start, b_lo + rel.end);
                    if let Some(fb) = find_local_close(&p_lex.local_formed, *ord) {
                        let open_walls = !fb.forms_link
                            && (fb.open_ord as usize) < open_wall_bits.len()
                            && open_wall_bits[fb.open_ord as usize];
                        if open_walls {
                            bares.push(BareSpan {
                                rel: *rel,
                                mark: BareMark::NoteClose,
                            });
                        }
                        let direct_sfx = fb.has_direct_sfx;
                        let close_role = if direct_sfx {
                            MarkRole::Inner
                        } else if fb.lone_close {
                            MarkRole::Open
                        } else {
                            MarkRole::Close
                        };
                        abs_events.push(DraftEvent::Leaf {
                            bounds: abs_b,
                            tag: RecTag::delimiter(close_role, MarkState::Paired),
                            flag: 1 | if fb.lone_close {
                                super::probe::LONE_DELIM_LEAF
                            } else {
                                0
                            },
                            rule_or_depth: fb.state.rule.0,
                            text_slot: NONE_LINK,
                        });
                        paired_tok_ord += 1;
                        paired_tok_ord += count_paired_delims_in(&fb.rel_suffix_events);
                        for se in &fb.rel_suffix_events {
                            abs_events.push(shift_draft_event_abs(se, b_lo));
                        }
                        if fb.suffix_end_rel <= piece_span {
                            abs_events.push(DraftEvent::Exit {
                                end: b_lo + fb.suffix_end_rel,
                                rule: fb.state.rule,
                            });
                        }
                    } else if let Some(cc) = find_cross_close(&p_lex.cross_closes, *ord) {
                        let spec_ih = table.spec_of(cc.state.rule).and_then(|sp| sp.inline);
                        if !cc.forms_link
                            && spec_ih
                                .is_some_and(|ih| ih.is_word_break && ih.unpaired_prefix_len == 0)
                        {
                            bares.push(BareSpan {
                                rel: *rel,
                                mark: BareMark::NoteClose,
                            });
                        }
                        let direct_sfx = cc.has_direct_sfx;
                        let close_role = if direct_sfx {
                            MarkRole::Inner
                        } else if cc.lone_close {
                            MarkRole::Open
                        } else {
                            MarkRole::Close
                        };
                        let close_tok_ord = paired_tok_ord;
                        abs_events.push(DraftEvent::Leaf {
                            bounds: abs_b,
                            tag: RecTag::delimiter(close_role, MarkState::Paired),
                            flag: 1 | if cc.lone_close {
                                super::probe::LONE_DELIM_LEAF
                            } else {
                                0
                            },
                            rule_or_depth: cc.state.rule.0,
                            text_slot: NONE_LINK,
                        });
                        paired_tok_ord += 1;
                        let sfx_delims = count_paired_delims_in(&cc.rel_suffix_events);
                        if !cc.lone_close && (cc.suffix_end_rel <= piece_span || !direct_sfx) {
                            let partner_tok = if direct_sfx && sfx_delims > 0 {
                                close_tok_ord + sfx_delims
                            } else {
                                close_tok_ord
                            };
                            raw_peers.push(CrossPeer {
                                local_tok_ord: partner_tok,
                                far_owner: cc.open_owner,
                                is_open: false,
                                pair_id: CrossPairId::Bracket {
                                    open_ord: cc.open_ord,
                                    close_ord: *ord,
                                },
                            });
                        }
                        paired_tok_ord += sfx_delims;
                        for se in &cc.rel_suffix_events {
                            abs_events.push(shift_draft_event_abs(se, b_lo));
                        }
                        if cc.suffix_end_rel <= piece_span {
                            abs_events.push(DraftEvent::Exit {
                                end: b_lo + cc.suffix_end_rel,
                                rule: cc.state.rule,
                            });
                        }
                    } else if has_ord_bit(&p_lex.unclosed_inner_bits, *ord) {
                        bares.push(BareSpan {
                            rel: Bounds::new(rel.start, (rel.start + 1).min(rel.end)),
                            mark: BareMark::Close,
                        });
                        abs_events.push(DraftEvent::Leaf {
                            bounds: abs_b,
                            tag: RecTag::delimiter(MarkRole::Inner, MarkState::Unclosed),
                            flag: 0,
                            rule_or_depth: rule.0,
                            text_slot: NONE_LINK,
                        });
                    } else {
                        let is_unres = has_ord_bit(&p_lex.unresolved_bits, *ord);
                        if is_unres {
                            bares.push(BareSpan {
                                rel: *rel,
                                mark: BareMark::Close,
                            });
                        }
                        let m_state = if is_unres {
                            MarkState::Unresolved
                        } else {
                            MarkState::Unmatched
                        };
                        abs_events.push(DraftEvent::Leaf {
                            bounds: abs_b,
                            tag: RecTag::delimiter(MarkRole::Close, m_state),
                            flag: 0,
                            rule_or_depth: rule.0,
                            text_slot: NONE_LINK,
                        });
                    }
                }
                RelLexItem::DelimRun { ord, rel, token } => {
                    let abs_b = Bounds::new(b_lo + rel.start, b_lo + rel.end);
                    let can_fuse_l =
                        (token.flag & DELIM_CONT_RUN) != 0 && rel.start == 0 && prev_tail_leftover;
                    let can_fuse_r = (token.flag & DELIM_SPLIT_TAIL) != 0
                        && rel.end == piece_span
                        && next_head_leftover;
                    let use_lo = sorted_uses.partition_point(|u| u.delim_ord < *ord);
                    let use_hi =
                        use_lo + sorted_uses[use_lo..].partition_point(|u| u.delim_ord == *ord);
                    if use_lo < use_hi {
                        closers_buf.clear();
                        openers_buf.clear();
                        for u in &sorted_uses[use_lo..use_hi] {
                            if u.is_open {
                                openers_buf.push(*u);
                            } else {
                                closers_buf.push(*u);
                            }
                        }
                        closers_buf.sort_by_key(|u| {
                            (
                                match u.split_part {
                                    2 => 0u8,
                                    0 => 1u8,
                                    _ => 2u8,
                                },
                                u.sub_rank,
                            )
                        });
                        openers_buf.sort_by_key(|u| {
                            (
                                match u.split_part {
                                    2 => 0u8,
                                    0 => 1u8,
                                    _ => 2u8,
                                },
                                core::cmp::Reverse(u.sub_rank),
                            )
                        });

                        let mut left_pos = abs_b.start;
                        for c in &closers_buf {
                            let end = (left_pos + c.take).min(abs_b.end);
                            if c.split_part != 2 {
                                if let Some((fo, fo_ord, fo_sub)) = c.far_peer {
                                    raw_peers.push(CrossPeer {
                                        local_tok_ord: paired_tok_ord,
                                        far_owner: fo,
                                        is_open: false,
                                        pair_id: CrossPairId::Delim {
                                            open_ord: fo_ord,
                                            close_ord: *ord,
                                            close_sub: fo_sub as u32,
                                        },
                                    });
                                }
                            }
                            let c_flag = if c.split_part == 2 {
                                super::probe::SPLIT_CONT_LEAF
                            } else {
                                0
                            };
                            abs_events.push(DraftEvent::Leaf {
                                bounds: Bounds::new(left_pos, end),
                                tag: RecTag::delimiter(MarkRole::Close, MarkState::Paired),
                                flag: c_flag,
                                rule_or_depth: c.rule.0,
                                text_slot: NONE_LINK,
                            });
                            paired_tok_ord += 1;
                            if c.split_part != 1 {
                                abs_events.push(DraftEvent::Exit { end, rule: c.rule });
                            }
                            left_pos = end;
                        }

                        let total_open_take: usize = openers_buf.iter().map(|o| o.take).sum();
                        let open_start = abs_b.end.saturating_sub(total_open_take).max(left_pos);
                        if left_pos < open_start {
                            let fuse_l = can_fuse_l && left_pos == abs_b.start;
                            let fuse_r = can_fuse_r && open_start == abs_b.end;
                            let eff_rem =
                                (open_start - left_pos) + usize::from(fuse_l) + usize::from(fuse_r);
                            emit_leftover_delim_ext(
                                Bounds::new(left_pos, open_start),
                                *token,
                                eff_rem,
                                fuse_l,
                                &mut abs_events,
                            );
                        }

                        let mut cur_open = open_start;
                        for o in &openers_buf {
                            let end = (cur_open + o.take).min(abs_b.end);
                            if o.split_part != 2 {
                                if let Some((fo, fo_ord, fo_sub)) = o.far_peer {
                                    raw_peers.push(CrossPeer {
                                        local_tok_ord: paired_tok_ord,
                                        far_owner: fo,
                                        is_open: true,
                                        pair_id: CrossPairId::Delim {
                                            open_ord: *ord,
                                            close_ord: fo_ord,
                                            close_sub: fo_sub as u32,
                                        },
                                    });
                                }
                                abs_events.push(DraftEvent::Enter {
                                    start: cur_open,
                                    state: o.state,
                                });
                            }
                            let o_flag = if o.split_part == 2 {
                                super::probe::SPLIT_CONT_LEAF
                            } else {
                                0
                            };
                            abs_events.push(DraftEvent::Leaf {
                                bounds: Bounds::new(cur_open, end),
                                tag: RecTag::delimiter(MarkRole::Open, MarkState::Paired),
                                flag: o_flag,
                                rule_or_depth: o.rule.0,
                                text_slot: NONE_LINK,
                            });
                            paired_tok_ord += 1;
                            cur_open = end;
                        }
                    } else {
                        let eff_rem = (abs_b.end - abs_b.start)
                            + usize::from(can_fuse_l)
                            + usize::from(can_fuse_r);
                        emit_leftover_delim_ext(
                            abs_b,
                            *token,
                            eff_rem,
                            can_fuse_l,
                            &mut abs_events,
                        );
                    }
                }
            }
        }

        for ev in &p_lex.tail_veiled_events {
            abs_events.push(shift_draft_event_abs(ev, b_lo));
        }

        if !p_lex.veiled_peers.is_empty() {
            let mut tok_i = 0u32;
            for ev in &abs_events {
                if let DraftEvent::Leaf { bounds, tag, .. } = *ev {
                    if tag
                        .as_delimiter()
                        .is_some_and(|(_, st)| st == MarkState::Paired)
                    {
                        let rel_s = bounds.start.saturating_sub(b_lo);
                        for &(vp_rel, far_owner, is_open, pair_ord) in &p_lex.veiled_peers {
                            if vp_rel == rel_s {
                                raw_peers.push(CrossPeer {
                                    local_tok_ord: tok_i,
                                    far_owner,
                                    is_open,
                                    pair_id: CrossPairId::Veiled(pair_ord),
                                });
                            }
                        }
                        tok_i += 1;
                    }
                }
            }
            raw_peers.sort_by_key(|p| p.local_tok_ord);
        }

        let at_line_or_host_start = !p_lex.is_veiled_middle
            && ((b_lo == host.start && info.trim_outer_ws)
                || (b_lo > host.start
                    && p_lex.lead_veiled_events.is_empty()
                    && (info.at_line_start
                        || matches!(text.byte_at(b_lo - 1), Some(b'\n' | b'\r')))));
        let at_host_end = !p_lex.is_veiled_middle
            && p_lex.tail_veiled_events.is_empty()
            && info.bounds.end == host.end
            && info.trim_outer_ws;
        let at_eol_end = !p_lex.is_veiled_middle
            && p_lex.tail_veiled_events.is_empty()
            && info.bounds.end < host.end
            && matches!(text.byte_at(info.bounds.end), Some(b'\n' | b'\r'));
        trim_inline_whitespace(
            text,
            hole_list_e.as_slice(),
            (at_line_or_host_start, at_host_end, at_eol_end),
            &mut abs_events,
        );

        let fused_next = (idx + 1 < count) && piece_fuses_prior(idx + 1);

        built_map.insert(
            idx,
            PrePost {
                info,
                lex: p_lex,
                c_opens,
                c_unres,
                c_unclosed,
                d_uses,
                c_d_closes,
                d_tr,
                d_entry,
                d_exit,
                has_d_cp,
                abs_events,
                texts,
                attrs,
                named_defs,
                bares,
                raw_peers,
                fused_next,
            },
        );
    }

    let entry_opaque_for_piece = |first_idx: usize,
                                  first_lex: &PieceInlineLex|
     -> Vec<(RuleId, PostTextMode, bool)> {
        if first_idx == 0 {
            return Vec::new();
        }
        let mut cand_pieces: Vec<usize> = Vec::new();
        pieces.collect_cross_bra_open_pieces(first_idx, &mut cand_pieces);
        for (&k_idx, list) in cross_opens_map.range(..first_idx) {
            if !list.is_empty() {
                cand_pieces.push(k_idx);
            }
        }
        cand_pieces.sort_unstable();
        cand_pieces.dedup();
        let mut enc_bras: Vec<(RuleId, PostTextMode, bool)> = Vec::new();
        for o_idx in cand_pieces {
            let prior_hold;
            let c_opens_slice: &[CrossBraOpen] = if let Some(list) = cross_opens_map.get(&o_idx) {
                list.as_slice()
            } else {
                prior_hold = pieces.piece_at(o_idx).prior;
                prior_hold
                    .as_ref()
                    .map_or(&[], |p| p.cross_bra_opens.as_slice())
            };
            for co in c_opens_slice {
                if pieces
                    .piece_index_of_owner(co.close_owner)
                    .is_some_and(|c_idx| c_idx >= first_idx)
                {
                    let mode = state_post_text_mode(table, co.state);
                    if mode != PostTextMode::DecodedInline {
                        enc_bras.push((co.state.rule, mode, mode == PostTextMode::Opaque));
                    }
                }
            }
        }
        if first_lex.is_veiled_middle {
            let m_rule = first_lex.veiled_mid_rule.unwrap_or(RuleId(0));
            let m_mode = if is_decoded_inline_rule(table, m_rule) {
                PostTextMode::DecodedInline
            } else {
                PostTextMode::Opaque
            };
            enc_bras.push((m_rule, m_mode, true));
        }
        if !first_lex.lead_veiled_events.is_empty() {
            let mut local_enters: Vec<RuleId> = Vec::new();
            let mut unmatched_exits: Vec<RuleId> = Vec::new();
            for ev in &first_lex.lead_veiled_events {
                match *ev {
                    DraftEvent::Enter { state, .. } => local_enters.push(state.rule),
                    DraftEvent::Exit { rule, .. } => {
                        if let Some(pos) = local_enters.iter().rposition(|&r| r == rule) {
                            local_enters.remove(pos);
                        } else {
                            unmatched_exits.push(rule);
                        }
                    }
                    _ => {}
                }
            }
            for rule in unmatched_exits.into_iter().rev() {
                enc_bras.push((rule, PostTextMode::Opaque, true));
            }
        }
        enc_bras
    };

    // Group `final_indices` into contiguous runs where `seam_word_has_at` connects adjacent pieces,
    // running `resolve_post_text` per run and partitioning relative events back onto each piece!
    let ordered_indices: Vec<usize> = built_map.keys().copied().collect();
    let mut out_caches: Vec<(usize, std::sync::Arc<PieceInlineCache>)> =
        Vec::with_capacity(ordered_indices.len());
    let mut carried_opaque: Option<(usize, Vec<OpaqueItem>)> = Some((0, Vec::new()));
    let mut r_pos = 0usize;
    let mut no_at_until = 0usize;

    while r_pos < ordered_indices.len() {
        let first_i = ordered_indices[r_pos];
        let mut cand_end = r_pos + 1;
        if r_pos >= no_at_until {
            while cand_end < ordered_indices.len()
                && ordered_indices[cand_end] == ordered_indices[cand_end - 1] + 1
            {
                let prev_i = ordered_indices[cand_end - 1];
                let cur_i = ordered_indices[cand_end];
                let seam_ok = match (built_map.get(&prev_i), built_map.get(&cur_i)) {
                    (Some(p_prev), Some(p_cur)) => {
                        let s_prev = lex_decoded_email_shape(table, &p_prev.lex);
                        let s_cur = lex_decoded_email_shape(table, &p_cur.lex);
                        if (s_prev.veils_next || s_prev.is_mid)
                            && (s_cur.veils_prev || s_cur.is_mid)
                        {
                            true
                        } else {
                            let prev_tail_ok =
                                p_prev.info.raw_email.tail_email_len > 0 || s_prev.can_tail;
                            let cur_lead_ok =
                                p_cur.info.raw_email.lead_email_len > 0 || s_cur.can_lead;
                            prev_tail_ok && cur_lead_ok
                        }
                    }
                    _ => false,
                };
                if !seam_ok {
                    break;
                }
                cand_end += 1;
            }
        }
        let mut end_r = r_pos + 1;
        if cand_end > r_pos + 1 {
            let mut has_at_in_run = false;
            for &k_idx in &ordered_indices[r_pos..cand_end] {
                let p_has = built_map.get(&k_idx).is_some_and(|p| {
                    p.info.raw_email.has_at
                        || lex_decoded_email_shape(table, &p.lex).has_decoded
                        || p.info
                            .prior
                            .as_ref()
                            .is_some_and(|pr| pr.email_stats.has_at || pr.in_cross_email)
                }) || pieces.seam_word_has_at(k_idx);
                if p_has {
                    has_at_in_run = true;
                    break;
                }
            }
            if has_at_in_run {
                end_r = cand_end;
            } else {
                no_at_until = cand_end;
            }
        }

        let last_run_idx = ordered_indices[end_r - 1];
        let need_next_opaque = ordered_indices[end_r..]
            .first()
            .is_some_and(|&nxt| nxt == last_run_idx + 1);

        if end_r == r_pos + 1 {
            let idx = first_i;
            let mut pre = built_map.remove(&idx).expect("present in built_map");
            let b_lo = pre.info.bounds.start;
            let p_len = pre.info.bounds.end.saturating_sub(b_lo);
            let run_post = pre.info.raw_email.has_at
                || !pre.lex.lead_veiled_events.is_empty()
                || !pre.lex.tail_veiled_events.is_empty()
                || pre
                    .lex
                    .items
                    .iter()
                    .any(|it| matches!(it, RelLexItem::Atom { .. }));
            let mut cur_opaque = match carried_opaque.take() {
                Some((exp_idx, st)) if exp_idx == idx => Some(st),
                _ => (run_post || need_next_opaque).then(|| entry_opaque_for_piece(idx, &pre.lex)),
            };
            let email_stats = if run_post {
                let opaque_ref = cur_opaque
                    .as_mut()
                    .expect("cur_opaque initialized when run_post");
                let hl = build_local_hole_list(b_lo, &pre.info.rel_holes);
                resolve_post_text(
                    text,
                    table,
                    hl.as_slice(),
                    opaque_ref,
                    &mut pre.abs_events,
                    &mut pre.texts,
                    &pre.attrs,
                )
            } else {
                if need_next_opaque {
                    if let Some(ref mut st) = cur_opaque {
                        advance_opaque_stack(table, st, &pre.abs_events);
                    }
                }
                pre.info.raw_email
            };
            if need_next_opaque {
                carried_opaque = cur_opaque.map(|st| (idx + 1, st));
            }
            let rel_events: Box<[DraftEvent]> =
                slice_draft_events_for_piece(&pre.abs_events, b_lo, p_len).into_boxed_slice();
            let out_texts = pre.texts.into_boxed_slice();
            collect_event_named_defs(table, &rel_events, &out_texts, &mut pre.named_defs);
            let (ev_opens, ev_closes) = unmatched_event_balance(&rel_events);
            let (nd_closes, nd_opens) = non_delim_event_balance(table, &rel_events);
            let fuses_prior = piece_fuses_prior(idx);
            let cache = PieceInlineCache {
                lex: pre.lex,
                cross_bra_opens: pre.c_opens,
                cross_bra_unres: pre.c_unres,
                cross_bra_unclosed: pre.c_unclosed,
                delim_uses: pre.d_uses,
                cross_delim_closes: pre.c_d_closes,
                delim_transfer: pre.d_tr,
                entry_delims: pre.d_entry,
                exit_delims: pre.d_exit,
                has_delim_checkpoint: pre.has_d_cp,
                email_stats,
                rel_events,
                out_texts,
                out_attrs: pre.attrs.into_boxed_slice(),
                named_defs: pre.named_defs.into_boxed_slice(),
                bares: pre.bares.into_boxed_slice(),
                cross_peers: pre.raw_peers.into_boxed_slice(),
                inline_opens: ev_opens + u32::from(pre.fused_next),
                inline_closes: ev_closes + u32::from(fuses_prior),
                non_delim_closes: nd_closes,
                non_delim_opens: nd_opens,
                fused_next: pre.fused_next,
                in_cross_email: false,
                was_pruned: false,
            };
            out_caches.push((idx, std::sync::Arc::new(cache)));
        } else {
            let run_slice = &ordered_indices[r_pos..end_r];
            let mut run_holes = crate::text::HoleList::new();
            let mut merged_events: Vec<DraftEvent> = Vec::new();
            let mut merged_texts: Vec<Box<str>> = Vec::new();
            let mut merged_attrs: Vec<Attributes> = Vec::new();
            let mut run_pres: Vec<(usize, PrePost)> = Vec::with_capacity(run_slice.len());
            let mut work_cuts: Vec<usize> = Vec::with_capacity(run_slice.len() + 1);

            for &idx in run_slice {
                let mut pre = built_map.remove(&idx).expect("present in built_map");
                if work_cuts.is_empty() {
                    work_cuts.push(pre.info.bounds.start);
                }
                work_cuts.push(pre.info.bounds.end);
                for rh in &pre.info.rel_holes {
                    run_holes.push_merged(Bounds::new(
                        pre.info.bounds.start + rh.start,
                        pre.info.bounds.start + rh.end,
                    ));
                }
                let t_base = merged_texts.len() as u32;
                let a_base = merged_attrs.len() as u32;
                merged_texts.append(&mut pre.texts);
                merged_attrs.append(&mut pre.attrs);
                for ev in &mut pre.abs_events {
                    match ev {
                        DraftEvent::Enter { state, .. } => {
                            state.aux = shift_aux_slot(state.aux, t_base, a_base);
                        }
                        DraftEvent::Leaf { text_slot, .. } if *text_slot != NONE_LINK => {
                            *text_slot += t_base;
                        }
                        _ => {}
                    }
                }
                merged_events.append(&mut pre.abs_events);
                run_pres.push((idx, pre));
            }

            let mut cur_opaque = match carried_opaque.take() {
                Some((exp_idx, st)) if exp_idx == run_pres[0].0 => st,
                _ => entry_opaque_for_piece(run_pres[0].0, &run_pres[0].1.lex),
            };
            let per_piece_email = compute_piece_decoded_email_stats(
                (text, table, run_holes.as_slice()),
                &cur_opaque,
                (&merged_events, &merged_texts, &merged_attrs),
                &work_cuts,
            );
            let _ = resolve_post_text(
                text,
                table,
                run_holes.as_slice(),
                &mut cur_opaque,
                &mut merged_events,
                &mut merged_texts,
                &merged_attrs,
            );
            if need_next_opaque {
                carried_opaque = Some((last_run_idx + 1, cur_opaque));
            }

            // Partition `merged_events` back onto each piece in `run_pres`!
            let mut has_cross_email = false;
            let mut part_pres = Vec::with_capacity(run_pres.len());
            for (run_k, (idx, pre)) in run_pres.into_iter().enumerate() {
                let b_lo = pre.info.bounds.start;
                let b_hi = pre.info.bounds.end;
                let p_len = b_hi.saturating_sub(b_lo);
                let rel_events =
                    slice_draft_events_for_piece(&merged_events, b_lo, p_len).into_boxed_slice();
                let (ev_opens, ev_closes) = unmatched_event_balance(&rel_events);
                let p_email = per_piece_email
                    .get(run_k)
                    .copied()
                    .unwrap_or(pre.info.raw_email);
                if p_email.has_at || ev_opens > 0 || ev_closes > 0 {
                    has_cross_email = true;
                }
                part_pres.push((idx, pre, rel_events, ev_opens, ev_closes, p_email));
            }
            for (idx, mut pre, rel_events, ev_opens, ev_closes, p_email) in part_pres {
                let out_texts = merged_texts.clone().into_boxed_slice();
                collect_event_named_defs(table, &rel_events, &out_texts, &mut pre.named_defs);
                let (nd_closes, nd_opens) = non_delim_event_balance(table, &rel_events);
                let fuses_prior = piece_fuses_prior(idx);
                let cache = PieceInlineCache {
                    lex: pre.lex,
                    cross_bra_opens: pre.c_opens,
                    cross_bra_unres: pre.c_unres,
                    cross_bra_unclosed: pre.c_unclosed,
                    delim_uses: pre.d_uses,
                    cross_delim_closes: pre.c_d_closes,
                    delim_transfer: pre.d_tr,
                    entry_delims: pre.d_entry,
                    exit_delims: pre.d_exit,
                    has_delim_checkpoint: pre.has_d_cp,
                    email_stats: p_email,
                    rel_events,
                    out_texts,
                    out_attrs: merged_attrs.clone().into_boxed_slice(),
                    named_defs: pre.named_defs.into_boxed_slice(),
                    bares: pre.bares.into_boxed_slice(),
                    cross_peers: pre.raw_peers.into_boxed_slice(),
                    inline_opens: ev_opens + u32::from(pre.fused_next),
                    inline_closes: ev_closes + u32::from(fuses_prior),
                    non_delim_closes: nd_closes,
                    non_delim_opens: nd_opens,
                    fused_next: pre.fused_next,
                    in_cross_email: has_cross_email,
                    was_pruned: false,
                };
                out_caches.push((idx, std::sync::Arc::new(cache)));
            }
        }

        r_pos = end_r;
    }

    let mut folds: Vec<VeilFoldPlan> = Vec::new();
    for (src_idx, list) in veil_folds {
        if let Some(src_lx) = lexed.get(&src_idx) {
            let src_start = pieces.piece_at(src_idx).bounds.start;
            let veil_end = src_start + src_lx.veiled_to_rel;
            for plan in list {
                if plan.rel_span.end < count
                    && pieces.piece_at(plan.rel_span.end).bounds.start <= veil_end
                {
                    if final_indices.range(plan.rel_span.clone()).next().is_none() {
                        folds.push(plan);
                    } else if plan.init_unveiled {
                        let mut sub_s = plan.rel_span.start;
                        for &hit in final_indices.range(plan.rel_span.clone()) {
                            if sub_s < hit {
                                folds.push(VeilFoldPlan {
                                    rel_span: sub_s..hit,
                                    ..plan.clone()
                                });
                            }
                            sub_s = hit + 1;
                        }
                        if sub_s < plan.rel_span.end {
                            folds.push(VeilFoldPlan {
                                rel_span: sub_s..plan.rel_span.end,
                                ..plan
                            });
                        }
                    }
                }
            }
        }
    }

    InlineHostUpdate::Done {
        caches: out_caches,
        folds,
    }
}

#[allow(clippy::too_many_lines, clippy::cast_possible_truncation)]
fn settle_formed_brackets_incremental(
    text: &TextStore,
    table: &PhaseTable,
    _host: Bounds,
    count: usize,
    pieces: &dyn HostPieceAccess,
    lexed: &mut BTreeMap<usize, std::sync::Arc<PieceInlineLex>>,
    woken_b: &mut std::collections::BTreeSet<usize>,
) {
    if lexed.is_empty() {
        return;
    }
    let mut settle_fns = Vec::new();
    let mut settle_mask = table.section_split_mask().union(table.escape_mask());
    for phase in [Phase::InlineLexical, Phase::Bracket] {
        for spec in table.rules_in(phase) {
            if let Some(f) = spec.inline.and_then(|ih| ih.settle_brackets) {
                settle_fns.push(f);
            }
            if phase == Phase::Bracket
                || spec
                    .inline
                    .is_some_and(|ih| ih.settle_brackets.is_some() || ih.fuses_prior_atom.is_some())
            {
                settle_mask = settle_mask.union(spec.starts);
            }
        }
    }
    if settle_fns.is_empty() {
        return;
    }

    let closer_was_unsettled = |close_ow: OwnerId| -> Option<usize> {
        let close_i = pieces.piece_index_of_owner(close_ow)?;
        let was_unsettled = pieces
            .piece_at(close_i)
            .prior
            .as_ref()
            .is_some_and(|cpr| cpr.lex.unsettled_bras.is_some());
        was_unsettled.then_some(close_i)
    };

    let mut relexed_formed_pairs: std::collections::BTreeMap<(OwnerId, u32), usize> =
        std::collections::BTreeMap::new();
    for (&c_i, lx) in lexed.iter() {
        for cb in &lx.cross_closes {
            relexed_formed_pairs.insert((cb.open_owner, cb.open_ord), c_i);
        }
    }

    let in_fusable_of = |idx: usize| -> u8 {
        if let Some(lx) = lexed.get(&idx) {
            lx.entry_fusable_atom
        } else if let Some(ref pr) = pieces.piece_at(idx).prior {
            pr.lex.entry_fusable_atom
        } else {
            0
        }
    };

    let widen_span_for = |p_idx: usize, lo: &mut usize, hi: &mut usize| {
        let info = pieces.piece_at(p_idx);
        let cur_lx = lexed.get(&p_idx);
        let prior_opt = info.prior;
        if let Some(lx) = cur_lx {
            for cb in &lx.cross_closes {
                if let Some(oi) = pieces.piece_index_of_owner(cb.open_owner) {
                    *lo = (*lo).min(oi);
                }
            }
        }
        if let Some(ref pr) = prior_opt {
            for cb in &pr.lex.cross_closes {
                if let Some(oi) = pieces.piece_index_of_owner(cb.open_owner) {
                    *lo = (*lo).min(oi);
                }
            }
            if let Some(ref ub) = pr.lex.unsettled_bras {
                for cb in &ub.cross_closes {
                    if let Some(oi) = pieces.piece_index_of_owner(cb.open_owner) {
                        *lo = (*lo).min(oi);
                    }
                }
            }
            for co in &pr.cross_bra_opens {
                if let Some(close_i) = pieces.piece_index_of_owner(co.close_owner) {
                    *hi = (*hi).max(close_i);
                }
            }
            for &(_, close_ow) in &pr.cross_bra_unres {
                if let Some(close_i) = closer_was_unsettled(close_ow) {
                    *hi = (*hi).max(close_i);
                }
            }
        }
        let bra_tree_opt = cur_lx
            .map(|lx| &lx.entry_bras.entries)
            .or_else(|| prior_opt.as_ref().map(|pr| &pr.lex.entry_bras.entries));
        if let Some(bra_tree) = bra_tree_opt {
            for_each_bra_rev(bra_tree, |open| {
                let Some(oi) = pieces.piece_index_of_owner(open.piece_owner) else {
                    return false;
                };
                let pair = (open.piece_owner, open.local_ord);
                if let Some(&close_i) = relexed_formed_pairs.get(&pair) {
                    *lo = (*lo).min(oi);
                    *hi = (*hi).max(close_i);
                    return false;
                }
                let opr_opt = pieces.piece_at(oi).prior;
                let is_formed = opr_opt.as_ref().is_some_and(|opr| {
                    opr.cross_bra_opens
                        .iter()
                        .any(|co| co.local_ord == open.local_ord)
                        || opr.cross_bra_unres.iter().any(|&(ord, co)| {
                            ord == open.local_ord && closer_was_unsettled(co).is_some()
                        })
                });
                if is_formed {
                    *lo = (*lo).min(oi);
                }
                false
            });
        }
        let v_src = cur_lx.map_or_else(
            || prior_opt.as_ref().and_then(|p| p.lex.veil_source_owner),
            |lx| lx.veil_source_owner,
        );
        if let Some(src_ow) = v_src {
            if let Some(src_i) = pieces.piece_index_of_owner(src_ow) {
                *lo = (*lo).min(src_i);
            }
        }
        let v_end = cur_lx.map_or_else(
            || prior_opt.as_ref().and_then(|p| p.lex.veiled_end_owner),
            |lx| lx.veiled_end_owner,
        );
        if let Some(end_ow) = v_end {
            if let Some(end_i) = pieces.piece_index_of_owner(end_ow) {
                *hi = (*hi).max(end_i);
            }
        }
        while *lo > 0 && in_fusable_of(*lo) > 0 {
            *lo -= 1;
        }
        while *hi + 1 < count && in_fusable_of(*hi + 1) > 0 {
            *hi += 1;
        }
    };

    let mut raw_spans: Vec<(usize, usize)> = Vec::new();
    for (&c_idx, c_lex) in lexed.iter() {
        let prior_opt = pieces.piece_at(c_idx).prior;
        let has_fusable_atom = c_lex.ends_with_fusable_atom > 0
            || prior_opt
                .as_ref()
                .is_some_and(|pr| pr.lex.ends_with_fusable_atom > 0)
            || matches!(
                c_lex.tail_veiled_events.first(),
                Some(DraftEvent::Enter { state, .. })
                    if table
                        .spec_of(state.rule)
                        .and_then(|sp| sp.inline)
                        .is_some_and(|ih| ih.fuses_prior_atom.is_some())
            )
            || c_lex.items.iter().any(|it| {
                matches!(
                    it,
                    RelLexItem::Atom { state, .. }
                        if table
                            .spec_of(state.rule)
                            .and_then(|sp| sp.inline)
                            .is_some_and(|ih| ih.fuses_prior_atom.is_some())
                )
            });
        let has_bra_work = !c_lex.local_formed.is_empty()
            || !c_lex.cross_closes.is_empty()
            || c_lex.bra_open_rel.iter().any(Option::is_some)
            || has_any_bra(&c_lex.entry_bras.entries)
            || has_fusable_atom
            || prior_opt.as_ref().is_some_and(|pr| {
                pr.lex.unsettled_bras.is_some()
                    || !pr.lex.cross_closes.is_empty()
                    || !pr.cross_bra_opens.is_empty()
                    || pr
                        .cross_bra_unres
                        .iter()
                        .any(|&(_, co)| closer_was_unsettled(co).is_some())
            });
        if !has_bra_work {
            continue;
        }
        let mut lo = c_idx;
        let mut hi = c_idx;
        widen_span_for(c_idx, &mut lo, &mut hi);
        if let Some(prev) = raw_spans.last_mut() {
            if lo <= prev.1 + 1 && prev.0 <= hi + 1 {
                prev.0 = prev.0.min(lo);
                prev.1 = prev.1.max(hi);
                continue;
            }
        }
        raw_spans.push((lo, hi));
    }
    if raw_spans.is_empty() {
        return;
    }

    raw_spans.sort_unstable();
    let mut seed_clusters: Vec<(usize, usize)> = Vec::with_capacity(raw_spans.len());
    for (lo, hi) in raw_spans {
        if let Some(last) = seed_clusters.last_mut() {
            if lo <= last.1 + 1 {
                last.1 = last.1.max(hi);
                continue;
            }
        }
        seed_clusters.push((lo, hi));
    }

    let mut clusters: Vec<(usize, usize)> = Vec::with_capacity(seed_clusters.len());
    for (mut raw_lo, mut raw_hi) in seed_clusters {
        if let Some(prev_cl) = clusters.pop_if(|last| raw_lo <= last.1 + 1) {
            raw_lo = raw_lo.min(prev_cl.0);
            raw_hi = raw_hi.max(prev_cl.1);
        }
        let mut checked_lo = raw_lo;
        let mut checked_hi = raw_hi;
        let mut seen_cands: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
        let mut cand_pieces: Vec<usize> = Vec::new();
        let mut token_hits: Vec<usize> = Vec::new();
        pieces.collect_token_pieces(
            raw_lo..(raw_hi + 1).min(count),
            settle_mask,
            &mut token_hits,
        );
        for k_idx in token_hits.drain(..) {
            if seen_cands.insert(k_idx) {
                cand_pieces.push(k_idx);
            }
        }
        for (&k_idx, _) in lexed.range(raw_lo..=raw_hi) {
            if seen_cands.insert(k_idx) {
                cand_pieces.push(k_idx);
            }
        }
        if seen_cands.insert(raw_lo) {
            cand_pieces.push(raw_lo);
        }
        if seen_cands.insert(raw_hi) {
            cand_pieces.push(raw_hi);
        }

        let mut p_cur = 0usize;
        while p_cur < cand_pieces.len() {
            let cand_idx = cand_pieces[p_cur];
            p_cur += 1;
            widen_span_for(cand_idx, &mut raw_lo, &mut raw_hi);
            while let Some(prev_cl) = clusters.pop_if(|last| raw_lo <= last.1 + 1) {
                raw_lo = raw_lo.min(prev_cl.0);
                raw_hi = raw_hi.max(prev_cl.1);
            }
            if raw_lo < checked_lo {
                pieces.collect_token_pieces(raw_lo..checked_lo, settle_mask, &mut token_hits);
                for k_idx in token_hits.drain(..) {
                    if seen_cands.insert(k_idx) {
                        cand_pieces.push(k_idx);
                    }
                }
                for (&k_idx, _) in lexed.range(raw_lo..checked_lo) {
                    if seen_cands.insert(k_idx) {
                        cand_pieces.push(k_idx);
                    }
                }
                if seen_cands.insert(raw_lo) {
                    cand_pieces.push(raw_lo);
                }
                checked_lo = raw_lo;
            }
            if raw_hi > checked_hi {
                let next_hi = (raw_hi + 1).min(count);
                pieces.collect_token_pieces(
                    (checked_hi + 1)..next_hi,
                    settle_mask,
                    &mut token_hits,
                );
                for k_idx in token_hits.drain(..) {
                    if seen_cands.insert(k_idx) {
                        cand_pieces.push(k_idx);
                    }
                }
                for (&k_idx, _) in lexed.range((checked_hi + 1)..=raw_hi) {
                    if seen_cands.insert(k_idx) {
                        cand_pieces.push(k_idx);
                    }
                }
                if seen_cands.insert(raw_hi) {
                    cand_pieces.push(raw_hi);
                }
                checked_hi = raw_hi;
            }
        }
        clusters.push((raw_lo, raw_hi));
    }

    let rule_settles = |r: RuleId| -> bool {
        table
            .spec_of(r)
            .and_then(|sp| sp.inline)
            .is_some_and(|ih| ih.settle_brackets.is_some())
    };

    for (lo, hi) in clusters {
        let mut active_set: std::collections::BTreeSet<usize> = lexed
            .range(lo..=hi)
            .filter_map(|(&k, lx)| {
                let non_plain = !lx.local_formed.is_empty()
                    || !lx.cross_closes.is_empty()
                    || lx.unsettled_bras.is_some()
                    || !lx.tail_veiled_events.is_empty()
                    || !lx.lead_veiled_events.is_empty()
                    || lx
                        .items
                        .iter()
                        .any(|it| !matches!(it, RelLexItem::PlainText { .. }));
                non_plain.then_some(k)
            })
            .collect();
        let mut token_hits: Vec<usize> = Vec::new();
        pieces.collect_token_pieces(lo..(hi + 1), settle_mask, &mut token_hits);
        for k_idx in token_hits {
            active_set.insert(k_idx);
        }

        let mut formed_total = 0usize;
        let mut has_settle_bra = false;
        for &k_idx in &active_set {
            let info = pieces.piece_at(k_idx);
            let lx_opt = lexed
                .get(&k_idx)
                .or_else(|| info.prior.as_ref().map(|p| &p.lex));
            if let Some(lx) = lx_opt {
                let ub_opt = lx.unsettled_bras.as_deref();
                let lf_slice =
                    ub_opt.map_or(lx.local_formed.as_slice(), |u| u.local_formed.as_slice());
                let cc_slice =
                    ub_opt.map_or(lx.cross_closes.as_slice(), |u| u.cross_closes.as_slice());
                formed_total += lf_slice.len() + cc_slice.len();
                if !has_settle_bra {
                    has_settle_bra = lf_slice.iter().any(|fb| rule_settles(fb.state.rule))
                        || cc_slice.iter().any(|cb| rule_settles(cb.state.rule));
                }
            }
        }
        if formed_total == 0 || !has_settle_bra {
            continue;
        }

        let mut open_extras: Vec<usize> = Vec::new();
        for &k_idx in &active_set {
            let info = pieces.piece_at(k_idx);
            let lx_opt = lexed
                .get(&k_idx)
                .or_else(|| info.prior.as_ref().map(|p| &p.lex));
            if let Some(lx) = lx_opt {
                if let Some(v_src) = lx.veil_source_owner {
                    if let Some(src_i) = pieces.piece_index_of_owner(v_src) {
                        if src_i >= lo && src_i <= hi && !active_set.contains(&src_i) {
                            open_extras.push(src_i);
                        }
                    }
                }
                let cc_slice = lx
                    .unsettled_bras
                    .as_deref()
                    .map_or(lx.cross_closes.as_slice(), |u| u.cross_closes.as_slice());
                for cb in cc_slice {
                    if let Some(o_idx) = pieces.piece_index_of_owner(cb.open_owner) {
                        if o_idx >= lo && o_idx <= hi && !active_set.contains(&o_idx) {
                            open_extras.push(o_idx);
                        }
                    }
                }
            }
        }
        for o_idx in open_extras {
            active_set.insert(o_idx);
        }
        active_set.insert(lo);
        active_set.insert(hi);

        let mut cluster_lex: BTreeMap<usize, std::sync::Arc<PieceInlineLex>> = BTreeMap::new();
        let mut restored_unsettled: Vec<usize> = Vec::new();
        for &idx in &active_set {
            let arc_lex = if let Some(known) = lexed.get(&idx) {
                std::sync::Arc::clone(known)
            } else {
                let info = pieces.piece_at(idx);
                if let Some(ref pr) = info.prior {
                    std::sync::Arc::clone(&pr.lex)
                } else {
                    pure_plain_piece_cache(
                        info.bounds.end.saturating_sub(info.bounds.start),
                        info.has_word_space,
                        info.raw_email,
                    )
                    .lex
                }
            };
            if let Some(ref ub) = arc_lex.unsettled_bras {
                let mut raw_lx = (*arc_lex).clone();
                raw_lx.local_formed.clone_from(&ub.local_formed);
                raw_lx.cross_closes.clone_from(&ub.cross_closes);
                raw_lx.cross_unres_aims.clone_from(&ub.cross_unres_aims);
                raw_lx.unresolved_bits.clone_from(&ub.unresolved_bits);
                raw_lx.texts.truncate(ub.texts_len);
                restored_unsettled.push(idx);
                cluster_lex.insert(idx, std::sync::Arc::new(raw_lx));
            } else {
                cluster_lex.insert(idx, arc_lex);
            }
        }

        let mut cluster_holes = crate::text::HoleList::new();
        let mut prev_end = pieces.piece_at(lo).bounds.start;
        let mut veiled_atom_end = prev_end;
        let mut prev_active_idx: Option<usize> = None;
        let mut bra_items: Vec<BraItemInfo> = Vec::new();
        let mut atom_meta: Vec<(usize, u32)> = Vec::new();
        let mut open_flat_map: BTreeMap<(OwnerId, u32), u32> = BTreeMap::new();
        let mut close_flat_map: BTreeMap<(OwnerId, u32), u32> = BTreeMap::new();
        let mut next_flat_ord = 0u32;

        for &idx in &active_set {
            let info = pieces.piece_at(idx);
            let b_lo = info.bounds.start;
            if let Some(p_prev) = prev_active_idx {
                if idx > p_prev + 1 {
                    let span_lo = prev_end.max(veiled_atom_end);
                    pieces.collect_piece_holes(
                        (p_prev + 1)..idx,
                        &mut prev_end,
                        &mut cluster_holes,
                    );
                    if span_lo < b_lo {
                        atom_meta.push((p_prev + 1, NONE_LINK));
                        bra_items.push(BraItemInfo {
                            bounds: Bounds::new(span_lo, b_lo),
                            open_ord: None,
                            close_ord: None,
                            atom_rule: None,
                            atom_flag: 0,
                            is_plain_text: true,
                        });
                    }
                }
            }
            if idx > lo && prev_end < b_lo {
                cluster_holes.push_merged(Bounds::new(prev_end, b_lo));
            }
            for rh in &info.rel_holes {
                cluster_holes.push_merged(Bounds::new(b_lo + rh.start, b_lo + rh.end));
            }
            prev_end = info.bounds.end.max(prev_end);
            prev_active_idx = Some(idx);

            let lx = &cluster_lex[&idx];
            if lx.is_veiled_middle || info.bounds.end <= veiled_atom_end {
                continue;
            }
            for it in &lx.items {
                match *it {
                    RelLexItem::BracketOpen { ord, rel, .. } => {
                        if b_lo + rel.end <= veiled_atom_end {
                            continue;
                        }
                        let fo = next_flat_ord;
                        next_flat_ord += 1;
                        open_flat_map.insert((info.owner, ord), fo);
                        atom_meta.push((idx, NONE_LINK));
                        bra_items.push(BraItemInfo {
                            bounds: Bounds::new(b_lo + rel.start, b_lo + rel.end),
                            open_ord: Some(fo),
                            close_ord: None,
                            atom_rule: None,
                            atom_flag: 0,
                            is_plain_text: false,
                        });
                    }
                    RelLexItem::BracketClose { ord, rel, .. } => {
                        if b_lo + rel.end <= veiled_atom_end {
                            continue;
                        }
                        let fo = next_flat_ord;
                        next_flat_ord += 1;
                        close_flat_map.insert((info.owner, ord), fo);
                        atom_meta.push((idx, NONE_LINK));
                        bra_items.push(BraItemInfo {
                            bounds: Bounds::new(b_lo + rel.start, b_lo + rel.end),
                            open_ord: None,
                            close_ord: Some(fo),
                            atom_rule: None,
                            atom_flag: 0,
                            is_plain_text: false,
                        });
                    }
                    RelLexItem::Atom { rel, state, .. } => {
                        if b_lo + rel.end <= veiled_atom_end {
                            continue;
                        }
                        atom_meta.push((idx, state.aux));
                        bra_items.push(BraItemInfo {
                            bounds: Bounds::new(b_lo + rel.start, b_lo + rel.end),
                            open_ord: None,
                            close_ord: None,
                            atom_rule: Some(state.rule),
                            atom_flag: state.flag,
                            is_plain_text: false,
                        });
                    }
                    RelLexItem::PlainText { rel, .. } | RelLexItem::MarkerLeaf { rel, .. } => {
                        let eff_s = (b_lo + rel.start).max(veiled_atom_end);
                        let eff_e = b_lo + rel.end;
                        if eff_s >= eff_e {
                            continue;
                        }
                        atom_meta.push((idx, NONE_LINK));
                        bra_items.push(BraItemInfo {
                            bounds: Bounds::new(eff_s, eff_e),
                            open_ord: None,
                            close_ord: None,
                            atom_rule: None,
                            atom_flag: 0,
                            is_plain_text: true,
                        });
                    }
                    RelLexItem::LineBreak { rel, .. } | RelLexItem::DelimRun { rel, .. } => {
                        if b_lo + rel.end <= veiled_atom_end {
                            continue;
                        }
                        atom_meta.push((idx, NONE_LINK));
                        bra_items.push(BraItemInfo {
                            bounds: Bounds::new(b_lo + rel.start, b_lo + rel.end),
                            open_ord: None,
                            close_ord: None,
                            atom_rule: None,
                            atom_flag: 0,
                            is_plain_text: false,
                        });
                    }
                }
            }
            if let Some(&DraftEvent::Enter { start, state }) = lx.tail_veiled_events.first() {
                if table
                    .spec_of(state.rule)
                    .is_some_and(|s| s.phase == Phase::InlineLexical)
                {
                    let full_end = (b_lo + lx.veiled_to_rel).max(b_lo + start);
                    veiled_atom_end = veiled_atom_end.max(full_end);
                    atom_meta.push((idx, state.aux));
                    bra_items.push(BraItemInfo {
                        bounds: Bounds::new(b_lo + start, full_end),
                        open_ord: None,
                        close_ord: None,
                        atom_rule: Some(state.rule),
                        atom_flag: state.flag,
                        is_plain_text: false,
                    });
                }
            }
        }

        // Collect all formed brackets in `active_set` in inside-out closing order.
        let mut records: Vec<SettledBraItem> = Vec::with_capacity(formed_total);
        for &idx in &active_set {
            let info = pieces.piece_at(idx);
            let b_lo = info.bounds.start;
            let lx = &cluster_lex[&idx];
            if lx.is_veiled_middle {
                continue;
            }
            for fb in &lx.local_formed {
                let Some(&o_fo) = open_flat_map.get(&(info.owner, fb.open_ord)) else {
                    continue;
                };
                let Some(&c_fo) = close_flat_map.get(&(info.owner, fb.close_ord)) else {
                    continue;
                };
                let prev_head = (fb.state.aux != NONE_LINK && (fb.state.aux & (1u32 << 31)) == 0)
                    .then(|| lx.texts.get(fb.state.aux as usize).cloned())
                    .flatten();
                records.push((
                    SettledBra {
                        open_ord: o_fo,
                        close_ord: c_fo,
                        open_bounds: Bounds::new(b_lo + fb.open_rel.start, b_lo + fb.open_rel.end),
                        close_bounds: Bounds::new(
                            b_lo + fb.close_rel.start,
                            b_lo + fb.close_rel.end,
                        ),
                        suffix_end: b_lo + fb.suffix_end_rel,
                        state: fb.state,
                        lone_close: fb.lone_close,
                        alive: true,
                        head_atom_item: None,
                    },
                    idx,
                    false,
                    fb.close_ord,
                    info.owner,
                    fb.open_ord,
                    fb.state,
                    fb.lone_close,
                    prev_head,
                ));
            }
            for cb in &lx.cross_closes {
                let Some(&o_fo) = open_flat_map.get(&(cb.open_owner, cb.open_ord)) else {
                    continue;
                };
                let Some(&c_fo) = close_flat_map.get(&(info.owner, cb.close_ord)) else {
                    continue;
                };
                let Some(o_idx) = pieces.piece_index_of_owner(cb.open_owner) else {
                    continue;
                };
                let open_piece_start = pieces.piece_at(o_idx).bounds.start;
                let Some(o_rel) = cluster_lex[&o_idx]
                    .bra_open_rel
                    .get(cb.open_ord as usize)
                    .copied()
                    .flatten()
                else {
                    continue;
                };
                let prev_head = (cb.state.aux != NONE_LINK && (cb.state.aux & (1u32 << 31)) == 0)
                    .then(|| cb.aux_texts.get(cb.state.aux as usize).cloned())
                    .flatten();
                records.push((
                    SettledBra {
                        open_ord: o_fo,
                        close_ord: c_fo,
                        open_bounds: Bounds::new(
                            open_piece_start + o_rel.start,
                            open_piece_start + o_rel.end,
                        ),
                        close_bounds: Bounds::new(
                            b_lo + cb.close_rel.start,
                            b_lo + cb.close_rel.end,
                        ),
                        suffix_end: b_lo + cb.suffix_end_rel,
                        state: cb.state,
                        lone_close: cb.lone_close,
                        alive: true,
                        head_atom_item: None,
                    },
                    idx,
                    true,
                    cb.close_ord,
                    cb.open_owner,
                    cb.open_ord,
                    cb.state,
                    cb.lone_close,
                    prev_head,
                ));
            }
        }
        if records.is_empty() {
            continue;
        }
        records.sort_by_key(|r| r.0.close_bounds.start);
        let mut settled: Vec<SettledBra> = records.iter().map(|r| r.0).collect();
        for settle_fn in &settle_fns {
            settle_fn(text, cluster_holes.as_slice(), &bra_items, &mut settled);
        }

        let mut mutated_lex: BTreeMap<usize, std::sync::Arc<PieceInlineLex>> = BTreeMap::new();
        for (
            sb,
            (_, c_idx, is_cross, close_ord, open_owner, open_ord, prev_st, prev_lone, prev_head),
        ) in settled.into_iter().zip(records)
        {
            let new_head: Option<Box<str>> = sb
                .head_atom_item
                .and_then(|ii| atom_meta.get(ii as usize).copied())
                .and_then(|(p_i, slot)| {
                    (slot != NONE_LINK)
                        .then(|| cluster_lex[&p_i].texts.get(slot as usize).cloned())
                        .flatten()
                });
            let same_settled = if new_head.is_some() {
                sb.alive
                    && sb.state.rule == prev_st.rule
                    && sb.state.flag == prev_st.flag
                    && sb.state.word_a == prev_st.word_a
                    && sb.state.word_b == prev_st.word_b
                    && sb.lone_close == prev_lone
                    && new_head.as_deref() == prev_head.as_deref()
            } else {
                sb.alive && sb.state == prev_st && sb.lone_close == prev_lone
            };
            if same_settled {
                continue;
            }
            let c_arc = mutated_lex
                .entry(c_idx)
                .or_insert_with(|| std::sync::Arc::clone(&cluster_lex[&c_idx]));
            let c_mut = std::sync::Arc::make_mut(c_arc);
            if c_mut.unsettled_bras.is_none() {
                c_mut.unsettled_bras = Some(Box::new(UnsettledBras {
                    local_formed: c_mut.local_formed.clone(),
                    cross_closes: c_mut.cross_closes.clone(),
                    cross_unres_aims: c_mut.cross_unres_aims.clone(),
                    unresolved_bits: c_mut.unresolved_bits.clone(),
                    texts_len: c_mut.texts.len(),
                }));
            }
            let new_forms_link = table
                .spec_of(sb.state.rule)
                .and_then(|sp| sp.inline)
                .is_some_and(|ih| ih.forms_link);
            let new_splits_semi = table
                .spec_of(sb.state.rule)
                .and_then(|sp| sp.inline)
                .and_then(|ih| ih.splits_scope_on_semi)
                .is_some_and(|pred| pred(sb.state));

            if is_cross {
                if sb.alive {
                    if let Some(cb_mut) = c_mut
                        .cross_closes
                        .iter_mut()
                        .find(|x| x.close_ord == close_ord)
                    {
                        let mut next_st = sb.state;
                        if let Some(ht) = new_head {
                            cb_mut.aux_texts = vec![ht];
                            next_st.aux = 0;
                        } else if next_st.aux == NONE_LINK {
                            cb_mut.aux_texts.clear();
                        }
                        cb_mut.state = next_st;
                        cb_mut.lone_close = sb.lone_close;
                        cb_mut.forms_link = new_forms_link;
                        cb_mut.splits_on_semi = new_splits_semi;
                    }
                } else {
                    c_mut.cross_closes.retain(|x| x.close_ord != close_ord);
                    set_ord_bit(&mut c_mut.unresolved_bits, close_ord);
                    c_mut.cross_unres_aims.push((open_owner, open_ord));
                }
            } else if sb.alive {
                let mut next_st = sb.state;
                if let Some(ht) = new_head {
                    let slot = u32::try_from(c_mut.texts.len()).unwrap_or(0);
                    c_mut.texts.push(ht);
                    next_st.aux = slot;
                }
                if let Some(fb_mut) = c_mut
                    .local_formed
                    .iter_mut()
                    .find(|x| x.close_ord == close_ord)
                {
                    fb_mut.state = next_st;
                    fb_mut.lone_close = sb.lone_close;
                    fb_mut.forms_link = new_forms_link;
                }
            } else {
                c_mut.local_formed.retain(|x| x.close_ord != close_ord);
                set_ord_bit(&mut c_mut.unresolved_bits, open_ord);
                set_ord_bit(&mut c_mut.unresolved_bits, close_ord);
            }
        }

        for r_idx in restored_unsettled {
            mutated_lex
                .entry(r_idx)
                .or_insert_with(|| std::sync::Arc::clone(&cluster_lex[&r_idx]));
        }
        for (c_idx, final_arc) in mutated_lex {
            let piece_prior = pieces.piece_at(c_idx).prior;
            let cur_known = lexed
                .get(&c_idx)
                .map(std::sync::Arc::as_ref)
                .or_else(|| piece_prior.as_ref().map(|p| p.lex.as_ref()));
            if cur_known == Some(final_arc.as_ref()) {
                continue;
            }
            woken_b.insert(c_idx);
            for cb in &final_arc.cross_closes {
                if let Some(o_idx) = pieces.piece_index_of_owner(cb.open_owner) {
                    woken_b.insert(o_idx);
                }
            }
            if let Some(prev_lx) = cur_known {
                for cb in &prev_lx.cross_closes {
                    if let Some(o_idx) = pieces.piece_index_of_owner(cb.open_owner) {
                        woken_b.insert(o_idx);
                    }
                }
            }
            lexed.insert(c_idx, final_arc);
        }
    }
}

fn unmatched_event_balance(events: &[DraftEvent]) -> (u32, u32) {
    let mut opens = 0u32;
    let mut closes = 0u32;
    for ev in events {
        match *ev {
            DraftEvent::Enter { .. } => opens += 1,
            DraftEvent::Exit { .. } => {
                if opens > 0 {
                    opens -= 1;
                } else {
                    closes += 1;
                }
            }
            _ => {}
        }
    }
    (opens, closes)
}

fn non_delim_event_balance(table: &PhaseTable, events: &[DraftEvent]) -> (u32, u32) {
    let mut opens = 0u32;
    let mut closes = 0u32;
    for ev in events {
        match *ev {
            DraftEvent::Enter { state, .. }
                if table.spec_of(state.rule).is_some_and(|s| {
                    matches!(
                        s.phase,
                        Phase::InlineLexical | Phase::Bracket | Phase::PostText
                    )
                }) =>
            {
                opens += 1;
            }
            DraftEvent::Exit { rule, .. }
                if table.spec_of(rule).is_some_and(|s| {
                    matches!(
                        s.phase,
                        Phase::InlineLexical | Phase::Bracket | Phase::PostText
                    )
                }) =>
            {
                if opens > 0 {
                    opens -= 1;
                } else {
                    closes += 1;
                }
            }
            _ => {}
        }
    }
    (closes, opens)
}

fn collect_event_named_defs(
    table: &PhaseTable,
    events: &[DraftEvent],
    texts: &[Box<str>],
    out: &mut Vec<DefKey>,
) {
    for ev in events {
        if let DraftEvent::Enter { state, .. } = *ev {
            if let Some(ref_fn) = table
                .spec_of(state.rule)
                .and_then(|sp| sp.inline)
                .and_then(|ih| ih.ref_def_of_state)
            {
                if let Some(key) = ref_fn(state, texts) {
                    if !out.contains(&key) {
                        out.push(key);
                    }
                }
            }
        }
    }
}
