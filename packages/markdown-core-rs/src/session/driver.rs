//! Incremental transaction driver (`L4`): content-defined piece boundary selection,
//! `Kernel`-backed `BlockPieceSkeleton` scanning, `CheckpointState` suffix reuse,
//! `update_inline_host_pieces` incremental inline host execution, `RelationIndex`
//! reference/footnote invalidation, and `O(log B + |Δpieces|)` [`TileDelta`] + [`ContainerDelta`] emission.
//!
//! Strictly `L4`: zero imports of [`crate::session::read`] (`L5`) and zero construct-specific
//! `RuleId::*` branches.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{
    DefKey, DefRecord, ElemState, HostId, MarkRole, MarkState, OwnerId, Phase, RecTag, RuleId,
    TapeAux, TapeRec, EXIT_FOLDED, NONE_LINK,
};
use crate::kernel::inline::{
    build_veiled_mid_piece_cache, pruned_piece_cache, pure_plain_piece_cache,
    update_inline_host_pieces, InlineHostUpdate, PieceInlineCache, RelLexItem, VeilFoldPlan,
};
use crate::kernel::probe::{
    is_hole_rec, BlockPeerKind, DefLookup, ElemRole, FlowKind, SliceHoldProbe, SliceLimits,
    SliceRewind, SpanAhead, EXIT_BEFORE_PIECE,
};
use crate::kernel::run::{Kernel, PieceEntryRef, PieceScanHooks, PieceScanner};
use crate::kernel::seam::PieceSeam;
use crate::kernel::table::PhaseTable;
use crate::session::index::{OrderKey, RelationIndex};
use crate::session::profile::DialectProfile;
use crate::session::scope::{
    diff_shell_fields, same_shell_form, Balance, NodeHead, RowCells, ShellField, ShellFields,
};
use crate::session::tree::{
    build_shell_from_opener, compute_scope_and_balance, find_enter_state_at_depth,
    find_flow_state_at_depth, resolve_anchor_in_tree, AssembleBuf, BlockHostSlot,
    BlockPieceSkeleton, CheckpointParts, CheckpointState, FoldedVeilSubtree, PieceHostSlot,
    PieceRecord, PriorTreeSplice, ScopeWindowInfo, TileAhead, TileTree, TreeHostAccess,
};
use crate::session::{
    Cause, Causes, CommittedEdit, ContainerDelta, Counters, FallbackReason, Side, TileDelta,
};
use crate::text::{CloserMask, PositionMap, TextStore};
use crate::util::parts::{strip_line_end, trim_end_spaces_tabs};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::Arc;

const ROW_CELLS: usize = 8;
const ROW_BYTES: usize = 512;
const PROSE_SPAN: usize = 512;

/// Hidden test-only fault switches used to prove tests catch broken invariants (Spec §7.2.G).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FaultSwitch {
    /// Disable block suffix reuse so incremental edits scan to EOF.
    pub no_reuse: bool,
    /// Drop unresolved miss reverse edges when recording inline host probes.
    pub drop_miss_deps: bool,
    /// Ignore open fenced-code state at blank-line tile checkpoints.
    pub weak_fence_check: bool,
    /// Custom `(row_cells, row_bytes)` thresholds for wide table row cuts.
    pub row_tile: Option<(usize, usize)>,
    /// Custom `prose_span` threshold for long line cuts.
    pub prose_span: Option<usize>,
    /// Custom initial scan window size.
    pub window: Option<usize>,
}

/// Complete immutable state held inside a published [`crate::session::Snapshot`].
///
/// `_sealed` is private to this module so no external layer can forge an uncommitted state.
#[derive(Clone, Debug)]
pub(crate) struct DriverState {
    pub(crate) text: TextStore,
    pub(crate) tree: TileTree,
    pub(crate) relations: RelationIndex,
    pub(crate) doc_span_end: usize,
    pub(crate) defs_epoch: u64,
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

/// Transaction input bundle passed to [`commit_transaction`].
pub(crate) struct CommitInput<'a> {
    pub prior: &'a DriverState,
    pub new_text: TextStore,
    pub pos_map: PositionMap,
    pub old_profile: &'a DialectProfile,
    pub new_profile: &'a DialectProfile,
}

/// Committed delta lists returned by [`commit_transaction`].
pub(crate) struct Outcome {
    pub text_edits: Vec<CommittedEdit>,
    pub tiles: Vec<TileDelta>,
    pub containers: Vec<ContainerDelta>,
}

fn compute_doc_span_end(store: &TextStore) -> usize {
    let len = store.len_bytes();
    if len == 0 {
        return 0;
    }
    if len >= 2 && store.byte_at(len - 2) == Some(b'\r') && store.byte_at(len - 1) == Some(b'\n') {
        len - 2
    } else if matches!(store.byte_at(len - 1), Some(b'\n' | b'\r')) {
        len - 1
    } else {
        len
    }
}

// === Unified `Kernel`-backed block piece skeleton scanner ===

#[derive(Default)]
struct DriverScanBufs {
    scanner: PieceScanner,
    holes_buf: Vec<Bounds>,
    seam_holes_buf: Vec<Bounds>,
}

impl DriverScanBufs {
    fn scan_one_piece<'h>(
        &mut self,
        (store, profile): (&'h TextStore, &'h DialectProfile),
        piece_start: usize,
        entry: &CheckpointState,
        switches: FaultSwitch,
        scan_hooks: PieceScanHooks<'h>,
        counters: &mut Counters,
    ) -> BlockPieceSkeleton {
        let table = profile.phase_table();
        let span = switches.prose_span.unwrap_or(PROSE_SPAN);
        let row_limits = switches.row_tile.unwrap_or((ROW_CELLS, ROW_BYTES));
        let entry_ref = PieceEntryRef {
            slice: entry.slice,
            containers: &entry.containers,
            leaf: entry.leaf,
            in_prose_body: entry.in_prose_body,
            peers_at_depth: &entry.peers_at_depth,
            blanks_at_depth: &entry.blanks_at_depth,
            headed_at_depth: &entry.headed_at_depth,
        };
        let limits = SliceLimits {
            prose_span: span,
            row_limits,
            prior_cut: scan_hooks.prior_cut,
        };
        let scan_ref = self.scanner.scan_piece(
            (store, table),
            piece_start,
            entry_ref,
            (limits, scan_hooks),
            switches.weak_fence_check,
        );
        counters.block_lines += scan_ref.lines_scanned;
        let exit = CheckpointState::from_parts_with_prior(
            Some(entry),
            &CheckpointParts {
                profile_id: entry.profile_id,
                at_doc_start: false,
                slice: scan_ref.exit_slice,
                containers: scan_ref.exit_containers,
                leaf: scan_ref.exit_leaf,
                in_prose_body: scan_ref.in_prose_body,
                peers_at_depth: scan_ref.peers_at_depth,
                blanks_at_depth: scan_ref.blanks_at_depth,
                headed_at_depth: scan_ref.headed_at_depth,
            },
        );
        let host_slots: Box<[BlockHostSlot]> = if scan_ref.hosts.is_empty() {
            Box::new([])
        } else {
            let mut slots = Vec::with_capacity(scan_ref.hosts.len());
            for h in scan_ref.hosts.iter_mut() {
                slots.push(BlockHostSlot {
                    rel_bounds: h.rel_bounds,
                    rel_holes: core::mem::take(&mut h.rel_holes),
                    rel_hole_leaves: core::mem::take(&mut h.rel_hole_leaves),
                    host_delim: h.host_delim,
                    trim_outer_ws: h.trim_outer_ws,
                    linked_prev: h.linked_prev,
                    linked_next: h.linked_next,
                    is_cell: h.is_cell,
                    tape_pos: h.tape_pos,
                });
            }
            slots.into_boxed_slice()
        };
        let defs_box: Box<[DefRecord]> = if scan_ref.defs.is_empty() {
            Box::new([])
        } else {
            let mut defs_vec = Vec::with_capacity(scan_ref.defs.len());
            defs_vec.append(scan_ref.defs);
            defs_vec.into_boxed_slice()
        };
        let piece_end = scan_ref.piece_end;
        let kept_depth = scan_ref.kept_depth;
        let held_depth = scan_ref.held_depth;
        let ended_with_blank = scan_ref.ended_with_blank;
        let tail_blank_quotes = scan_ref.tail_blank_quotes;
        let row_cells = scan_ref.row_cells;
        let row_fresh = scan_ref.row_fresh;
        let block_read_ahead = scan_ref.block_read_ahead;
        let eof_closers = scan_ref.eof_closers;
        let block_tape = scan_ref.tape;
        let block_aux = scan_ref.aux;

        let mut out = finalize_skeleton(
            (store, table),
            (Bounds::new(piece_start, piece_end), kept_depth, held_depth),
            (entry.clone(), exit),
            (
                ended_with_blank,
                tail_blank_quotes,
                row_cells,
                row_fresh,
                block_read_ahead,
            ),
            (defs_box, block_tape, block_aux, host_slots),
            (&mut self.holes_buf, &mut self.seam_holes_buf),
            counters,
        );
        out.eof_closers = CloserMask(eof_closers);
        out
    }
}

type SkeletonParts = (
    Box<[DefRecord]>,
    Box<[TapeRec]>,
    TapeAux,
    Box<[BlockHostSlot]>,
);

fn finalize_skeleton(
    (store, table): (&TextStore, &PhaseTable),
    (bounds, kept_depth, held_depth): (Bounds, usize, usize),
    (entry_state, exit_state): (CheckpointState, CheckpointState),
    (ended_with_blank, tail_blank_quotes, row_cells, row_fresh, block_read_ahead): (
        bool,
        Option<u16>,
        usize,
        bool,
        usize,
    ),
    (defs, block_tape, block_aux, host_slots): SkeletonParts,
    (holes_buf, seam_holes_buf): (&mut Vec<Bounds>, &mut Vec<Bounds>),
    counters: &mut Counters,
) -> BlockPieceSkeleton {
    let piece_bytes = bounds.end.saturating_sub(bounds.start);
    counters.scanned_bytes += piece_bytes;
    counters.created_blocks += 1;

    holes_buf.clear();
    for rec in &block_tape {
        if is_hole_rec(*rec) && rec.rel_start < rec.rel_end {
            let b = Bounds::new(rec.rel_start as usize, rec.rel_end as usize);
            if let Some(last) = holes_buf.last_mut() {
                if last.end == b.start {
                    last.end = b.end;
                    continue;
                }
            }
            holes_buf.push(b);
        }
    }
    let rel_holes_box: Box<[Bounds]> = if holes_buf.is_empty() {
        Box::new([])
    } else {
        holes_buf.as_slice().into()
    };
    let raw_seam = if host_slots.len() == 1 {
        let slot = &host_slots[0];
        let slot_s = slot.rel_bounds.start.min(piece_bytes);
        let slot_e = slot.rel_bounds.end.min(piece_bytes).max(slot_s);
        seam_holes_buf.clear();
        if slot_s > 0 {
            seam_holes_buf.push(Bounds::new(0, slot_s));
        }
        for h in &slot.rel_holes {
            let hs = h.start.clamp(slot_s, slot_e);
            let he = h.end.clamp(hs, slot_e);
            if hs < he {
                if let Some(last) = seam_holes_buf.last_mut() {
                    if last.end >= hs {
                        last.end = last.end.max(he);
                        continue;
                    }
                }
                seam_holes_buf.push(Bounds::new(hs, he));
            }
        }
        if slot_e < piece_bytes {
            if let Some(last) = seam_holes_buf.last_mut() {
                if last.end >= slot_e {
                    last.end = piece_bytes;
                } else {
                    seam_holes_buf.push(Bounds::new(slot_e, piece_bytes));
                }
            } else {
                seam_holes_buf.push(Bounds::new(slot_e, piece_bytes));
            }
        }
        PieceSeam::from_store_span(store, bounds, seam_holes_buf)
    } else {
        PieceSeam::from_store_span(store, bounds, &rel_holes_box)
    };
    let piece_no_eol = strip_line_end(store, bounds).saturating_sub(bounds.start);
    let eof_closers = CloserMask::NONE;
    let (balance, scope, first_anchor_end) = compute_scope_and_balance(
        table,
        (piece_bytes, piece_no_eol),
        &entry_state,
        &exit_state,
        kept_depth,
        (ended_with_blank, tail_blank_quotes),
        (&block_tape, &block_aux),
    );

    BlockPieceSkeleton {
        piece_bytes,
        piece_no_eol,
        text_hash: store.hash_bytes(bounds),
        block_read_ahead,
        built_at_eof: bounds.end == store.len_bytes(),
        entry_state,
        exit_state,
        kept_depth,
        held_depth,
        ended_with_blank,
        tail_blank_quotes,
        row_cells,
        row_fresh,
        eof_closers,
        balance,
        scope,
        first_anchor_end,
        defs,
        block_tape,
        block_aux,
        rel_holes: rel_holes_box,
        raw_seam,
        host_slots,
    }
}

// === Inline Host Chain Discovery & Execution (`update_inline_host_pieces`) ===

/// Finds the contiguous piece chain `start_piece..end_piece` and `(host_bounds, host_delim)`
/// containing `(piece_idx, slot_idx)` in `tree`!
fn resolve_host_chain(
    store: &TextStore,
    tree: &TileTree,
    piece_idx: usize,
    slot_idx: usize,
) -> Option<(Range<usize>, Bounds, Option<u8>)> {
    let (p_start, rec) = tree.piece_at(piece_idx)?;
    let slot = rec
        .hosts
        .get(slot_idx)
        .map(|h| &h.slot)
        .or_else(|| rec.skeleton.host_slots.get(slot_idx))?;

    if !slot.linked_prev && !slot.linked_next {
        return Some((
            piece_idx..piece_idx + 1,
            Bounds::new(
                p_start + slot.rel_bounds.start,
                p_start + slot.rel_bounds.end,
            ),
            slot.host_delim,
        ));
    }

    let chain = tree.chain_span_of(piece_idx, slot_idx)?;
    let (lo, hi) = (chain.start, chain.end);

    let (lo_byte, lo_rec) = tree.piece_at(lo)?;
    let lo_slot = if lo == piece_idx {
        slot
    } else {
        lo_rec
            .hosts
            .last()
            .map(|h| &h.slot)
            .or_else(|| lo_rec.skeleton.host_slots.last())?
    };
    let (hi_byte, hi_rec) = tree.piece_at(hi - 1)?;
    let hi_slot = if hi - 1 == piece_idx {
        slot
    } else if hi - 1 == lo {
        lo_slot
    } else {
        hi_rec
            .hosts
            .first()
            .map(|h| &h.slot)
            .or_else(|| hi_rec.skeleton.host_slots.first())?
    };

    let lo_start = lo_byte + lo_slot.rel_bounds.start;
    let raw_hi_end = hi_byte + hi_slot.rel_bounds.end;
    let eff_hi_end = if hi_slot.linked_next && hi_rec.exit_state().ends_line() {
        let hi_start = hi_byte + hi_slot.rel_bounds.start;
        let no_eol = strip_line_end(store, Bounds::new(hi_start, raw_hi_end));
        let trim_floor = hi_slot
            .rel_holes
            .iter()
            .filter(|h| hi_byte + h.end <= no_eol)
            .map(|h| hi_byte + h.end)
            .max()
            .unwrap_or(hi_start);
        trim_end_spaces_tabs(store, trim_floor, no_eol).max(lo_start)
    } else {
        raw_hi_end
    };
    let host_bounds = Bounds::new(lo_start, eff_hi_end);
    Some((lo..hi, host_bounds, slot.host_delim))
}

type PriorSpliceMut<'a> = (
    &'a TileTree,
    &'a mut Vec<Range<usize>>,
    &'a mut Vec<Range<usize>>,
);
type RemotePieceSets<'a> = (&'a mut BTreeSet<usize>, &'a mut BTreeSet<usize>);

fn record_tree_splice(
    old_splices: &mut Vec<Range<usize>>,
    new_splices: &mut Vec<Range<usize>>,
    span_new: Range<usize>,
    rep_len: usize,
) {
    debug_assert_eq!(old_splices.len(), new_splices.len());
    let lo = span_new.start;
    let hi = span_new.end;
    let mut prev_old_end = 0usize;
    let mut prev_new_end = 0usize;
    let mut first_hit: Option<usize> = None;
    let mut last_hit: Option<usize> = None;
    for (idx, (o_sp, n_sp)) in old_splices.iter().zip(new_splices.iter()).enumerate() {
        if n_sp.end < lo {
            prev_old_end = o_sp.end;
            prev_new_end = n_sp.end;
        } else if n_sp.start <= hi {
            if first_hit.is_none() {
                first_hit = Some(idx);
            }
            last_hit = Some(idx);
        } else {
            break;
        }
    }

    let (span_old_start, span_new_start) = match first_hit {
        Some(fi) if lo >= new_splices[fi].start => (old_splices[fi].start, new_splices[fi].start),
        _ => (prev_old_end + (lo - prev_new_end), lo),
    };
    let (span_old_end, span_new_end) = match last_hit {
        Some(li) => {
            if hi <= new_splices[li].end {
                (
                    old_splices[li].end,
                    span_new_start + (lo - span_new_start) + rep_len + (new_splices[li].end - hi),
                )
            } else {
                (
                    old_splices[li].end + (hi - new_splices[li].end),
                    lo + rep_len,
                )
            }
        }
        None => (prev_old_end + (hi - prev_new_end), lo + rep_len),
    };

    let mut out_old: Vec<Range<usize>> = Vec::with_capacity(old_splices.len() + 1);
    let mut out_new: Vec<Range<usize>> = Vec::with_capacity(new_splices.len() + 1);
    let mut pushed_comb = false;
    for (idx, (o_sp, n_sp)) in old_splices.drain(..).zip(new_splices.drain(..)).enumerate() {
        if n_sp.end < lo {
            out_old.push(o_sp);
            out_new.push(n_sp);
        } else if first_hit.is_some_and(|fi| idx >= fi) && last_hit.is_some_and(|li| idx <= li) {
            if !pushed_comb {
                out_old.push(span_old_start..span_old_end);
                out_new.push(span_new_start..span_new_end);
                pushed_comb = true;
            }
        } else {
            if !pushed_comb {
                out_old.push(span_old_start..span_old_end);
                out_new.push(span_new_start..span_new_end);
                pushed_comb = true;
            }
            let shifted_s = lo + rep_len + (n_sp.start - hi);
            let shifted_e = lo + rep_len + (n_sp.end - hi);
            out_old.push(o_sp);
            out_new.push(shifted_s..shifted_e);
        }
    }
    if !pushed_comb {
        out_old.push(span_old_start..span_old_end);
        out_new.push(span_new_start..span_new_end);
    }
    *old_splices = out_old;
    *new_splices = out_new;
}

#[inline]
fn shift_index_after(idx: usize, from_idx: usize, old_end: usize, new_len: usize) -> Option<usize> {
    if idx < from_idx {
        Some(idx)
    } else if idx >= old_end {
        Some(from_idx + new_len + (idx - old_end))
    } else {
        None
    }
}

fn shift_piece_set(set: &mut BTreeSet<usize>, from_idx: usize, old_end: usize, new_len: usize) {
    if set.is_empty() {
        return;
    }
    let mut next_set = BTreeSet::new();
    for &item in set.iter() {
        if let Some(mapped) = shift_index_after(item, from_idx, old_end, new_len) {
            next_set.insert(mapped);
        }
    }
    *set = next_set;
}

fn shift_piece_vec(
    list: &mut Vec<usize>,
    start_at: usize,
    from_idx: usize,
    old_end: usize,
    new_len: usize,
) {
    if start_at >= list.len() {
        return;
    }
    let mut tail: Vec<usize> = Vec::with_capacity(list.len() - start_at);
    for &item in &list[start_at..] {
        if let Some(mapped) = shift_index_after(item, from_idx, old_end, new_len) {
            tail.push(mapped);
        }
    }
    list.truncate(start_at);
    list.extend(tail);
}

fn shift_end_map(
    ends: &mut BTreeMap<usize, usize>,
    from_idx: usize,
    old_end: usize,
    new_len: usize,
) {
    if ends.is_empty() {
        return;
    }
    let mut next_map = BTreeMap::new();
    for (&k_start, &v_end) in ends.iter() {
        let nk = if k_start <= from_idx {
            k_start
        } else if k_start >= old_end {
            from_idx + new_len + (k_start - old_end)
        } else {
            from_idx
        };
        let nv = if v_end <= from_idx {
            v_end
        } else if v_end >= old_end {
            from_idx + new_len + (v_end - old_end)
        } else {
            from_idx + new_len
        };
        let slot = next_map.entry(nk).or_insert(0);
        *slot = (*slot).max(nv);
    }
    *ends = next_map;
}

fn shift_unfolded_spans(
    spans: &mut [Range<usize>],
    from_idx: usize,
    old_end: usize,
    new_len: usize,
) {
    for sp in spans.iter_mut() {
        if sp.end <= from_idx {
            continue;
        }
        if sp.start >= old_end {
            sp.start = from_idx + new_len + (sp.start - old_end);
            sp.end = from_idx + new_len + (sp.end - old_end);
        } else {
            if sp.start > from_idx {
                sp.start = from_idx;
            }
            if sp.end >= old_end {
                sp.end = from_idx + new_len + (sp.end - old_end);
            } else {
                sp.end = sp.start;
            }
        }
    }
}

fn shift_stale_on_unfold(spans: &mut Vec<Range<usize>>, rel_idx: usize, sub_len: usize) {
    let mut out: Vec<Range<usize>> = Vec::with_capacity(spans.len() + 1);
    let mut push_span = |r: Range<usize>| {
        if r.start >= r.end {
            return;
        }
        if let Some(last) = out.last_mut() {
            if last.end >= r.start {
                last.end = last.end.max(r.end);
                return;
            }
        }
        out.push(r);
    };
    for sp in spans.drain(..) {
        if sp.end <= rel_idx {
            push_span(sp);
        } else if sp.start > rel_idx {
            push_span((sp.start + sub_len - 1)..(sp.end + sub_len - 1));
        } else {
            if sp.start < rel_idx {
                push_span(sp.start..rel_idx);
            }
            push_span(rel_idx..(rel_idx + 1));
            if sp.end > rel_idx + 1 {
                push_span((rel_idx + sub_len)..(sp.end + sub_len - 1));
            }
        }
    }
    *spans = out;
}

fn insert_stale_rel(spans: &mut Vec<Range<usize>>, rel_idx: usize) {
    let mut out: Vec<Range<usize>> = Vec::with_capacity(spans.len() + 1);
    let mut push_span = |r: Range<usize>| {
        if let Some(last) = out.last_mut() {
            if last.end >= r.start {
                last.end = last.end.max(r.end);
                return;
            }
        }
        out.push(r);
    };
    let mut placed = false;
    for sp in spans.drain(..) {
        if !placed && rel_idx < sp.start {
            push_span(rel_idx..(rel_idx + 1));
            placed = true;
        }
        push_span(sp);
    }
    if !placed {
        push_span(rel_idx..(rel_idx + 1));
    }
    *spans = out;
}

fn collect_def_offsets(sub: &crate::sum::SumTree<PieceRecord>, out: &mut Vec<usize>) {
    use crate::sum::{Visit, Walk};
    sub.walk(0, &mut |visit| match visit {
        Visit::Tree { stats, .. } => {
            if stats.has_named_defs {
                Walk::Open
            } else {
                Walk::Pass
            }
        }
        Visit::Item { item, index, .. } => {
            if item.cached_stats.has_named_defs {
                out.push(index);
            }
            Walk::Pass
        }
    });
}

#[allow(clippy::cast_possible_truncation)]
fn build_folded_veil_piece(
    ids: &mut IdSource,
    relations: &mut RelationIndex,
    cur_defs_epoch: u64,
    fold: &VeilFoldPlan,
    sub: crate::sum::SumTree<PieceRecord>,
    assemble_buf: &mut AssembleBuf,
) -> Arc<PieceRecord> {
    let sub_len = sub.count();
    let sub_stats = sub.stats().cloned().expect("non-vacant folded subtree");
    let sub_first = sub.item(0).expect("folded first");
    let sub_last = sub.item(sub_len - 1).expect("folded last");
    let fold_len = sub_stats.seam.bytes;
    let raw_seam = PieceSeam {
        byte_mask: sub_stats.seam.byte_mask,
        ticks: sub_stats.seam.ticks,
        wide_lens: Box::new([]),
        raw_close: sub_stats.seam.raw_close,
        autolink: sub_stats.seam.autolink,
        esc_close: sub_stats.seam.esc_close,
        raw_dest: sub_stats.seam.raw_dest,
        attr_close: sub_stats.seam.attr_close,
        url: sub_stats.seam.url,
        closer: sub_stats.seam.closer,
        row: crate::util::row::RowScan::default(),
        email: sub_stats.seam.email,
        has_word_space: sub_stats.seam.has_word_space,
        has_esc_or_amp: sub_stats.seam.has_esc_or_amp,
        has_exhausted_inline: false,
        has_veiled_lead: true,
        has_veiled_tail: false,
        has_holes: sub_stats.seam.has_holes,
        bra: sub_stats.seam.bra.clone(),
        delim: sub_stats.seam.delim.clone(),
    };
    let base_slot = &sub_first.skeleton.host_slots[0];
    let host_slot = BlockHostSlot {
        rel_bounds: Bounds::new(0, fold_len),
        rel_holes: Box::new([]),
        rel_hole_leaves: Box::new([]),
        host_delim: base_slot.host_delim,
        trim_outer_ws: base_slot.trim_outer_ws,
        linked_prev: true,
        linked_next: true,
        is_cell: base_slot.is_cell,
        tape_pos: 0,
    };
    let folded_skel = Arc::new(BlockPieceSkeleton {
        piece_bytes: fold_len,
        piece_no_eol: fold_len,
        text_hash: sub_stats.seal.mark(),
        block_read_ahead: 0,
        built_at_eof: sub_last.skeleton.built_at_eof,
        entry_state: sub_first.skeleton.entry_state.clone(),
        exit_state: sub_last.skeleton.exit_state.clone(),
        kept_depth: sub_first
            .skeleton
            .kept_depth
            .min(sub_last.skeleton.kept_depth),
        held_depth: sub_first
            .skeleton
            .held_depth
            .min(sub_last.skeleton.held_depth),
        ended_with_blank: sub_last.skeleton.ended_with_blank,
        tail_blank_quotes: sub_stats.last_tail_quotes,
        row_cells: sub_stats.row.cells,
        row_fresh: sub_stats.row.fresh,
        eof_closers: sub_stats.eof_closers,
        balance: sub_stats.balance,
        scope: sub_stats.scope,
        first_anchor_end: sub_stats.first_anchor_end,
        defs: Box::new([]),
        block_tape: Box::new([TapeRec {
            tag: RecTag::HOST,
            flag: 0,
            rule_or_depth: 0,
            rel_start: 0,
            rel_end: fold_len as u32,
            link: NONE_LINK,
        }]),
        block_aux: TapeAux::default(),
        rel_holes: Box::new([]),
        raw_seam,
        host_slots: Box::new([host_slot.clone()]),
    });
    let folded_cache = Arc::new(build_veiled_mid_piece_cache(
        fold_len,
        sub_stats.seam.email,
        fold.veiled_owner,
        fold.source_owner,
        (fold.tag, fold.flag, fold.rule_or_depth),
        fold.mid_rule,
    ));
    let folded_host = PieceHostSlot {
        host_id: ids.alloc_host(),
        slot: host_slot,
        cache: folded_cache,
    };
    let folded_owner = ids.alloc_owner();
    let ord = sub_first.order_key;
    relations.put_owner_order(folded_owner, ord);
    Arc::new(
        PieceRecord::assemble_with_buf(
            folded_owner,
            ord,
            folded_skel,
            Box::new([folded_host]),
            assemble_buf,
        )
        .with_folded_veil(FoldedVeilSubtree {
            defs_epoch: cur_defs_epoch,
            subtree: sub,
        }),
    )
}

struct InlineFoldShiftCtx<'a> {
    cur_p_idx: &'a mut usize,
    r_cursor: usize,
    round_stale: &'a mut Vec<usize>,
    seen_stale: &'a mut BTreeSet<usize>,
    handled_chain_ends: &'a mut BTreeMap<usize, usize>,
    remote_presence: Option<&'a mut BTreeSet<usize>>,
    remote_value: Option<&'a mut BTreeSet<usize>>,
}

impl InlineFoldShiftCtx<'_> {
    fn run_fold_shift(
        &mut self,
        updated_pieces: &mut BTreeSet<usize>,
        from_idx: usize,
        old_end: usize,
        new_len: usize,
    ) {
        if *self.cur_p_idx >= old_end {
            *self.cur_p_idx = from_idx + new_len + (*self.cur_p_idx - old_end);
        }
        shift_piece_set(updated_pieces, from_idx, old_end, new_len);
        shift_piece_set(self.seen_stale, from_idx, old_end, new_len);
        shift_piece_vec(self.round_stale, self.r_cursor, from_idx, old_end, new_len);
        shift_end_map(self.handled_chain_ends, from_idx, old_end, new_len);
        if let Some(rp) = self.remote_presence.as_deref_mut() {
            shift_piece_set(rp, from_idx, old_end, new_len);
        }
        if let Some(rv) = self.remote_value.as_deref_mut() {
            shift_piece_set(rv, from_idx, old_end, new_len);
        }
    }
}

#[allow(clippy::too_many_lines)]
fn run_stale_inline_hosts(
    (store, table): (&TextStore, &PhaseTable),
    (tree, relations): (&mut TileTree, &mut RelationIndex),
    (ids, cur_defs_epoch): (&mut IdSource, u64),
    (stale_pieces, remote_pieces): (&BTreeSet<usize>, &BTreeSet<usize>),
    (mut prior_info, mut remote_sets): (Option<PriorSpliceMut<'_>>, Option<RemotePieceSets<'_>>),
    switches: FaultSwitch,
    counters: &mut Counters,
) -> BTreeSet<usize> {
    let mut all_stale: Vec<usize> = stale_pieces
        .iter()
        .chain(remote_pieces.iter())
        .copied()
        .collect();
    all_stale.sort_unstable();
    all_stale.dedup();
    if all_stale.is_empty() {
        return BTreeSet::new();
    }

    let mut extra_peers = Vec::new();
    let total_pieces = tree.piece_count();
    for &p_idx in &all_stale {
        if p_idx > 0 {
            if let (Some((_, prev_rec)), Some((_, rec_arc))) =
                (tree.piece_at(p_idx - 1), tree.piece_at(p_idx))
            {
                let prev_linked_next = prev_rec
                    .hosts
                    .last()
                    .map(|h| h.slot.linked_next)
                    .or_else(|| prev_rec.skeleton.host_slots.last().map(|s| s.linked_next))
                    .unwrap_or(false);
                let cur_linked_prev = rec_arc
                    .skeleton
                    .host_slots
                    .first()
                    .is_some_and(|s| s.linked_prev);
                let prev_slot_mismatch = cur_linked_prev
                    && prev_rec.hosts.last().is_some_and(|h| {
                        !h.cache.delim_transfer.is_non_vacant
                            || h.cache.lex.piece_len
                                != h.slot
                                    .rel_bounds
                                    .end
                                    .saturating_sub(h.slot.rel_bounds.start)
                    });
                if prev_linked_next && (!cur_linked_prev || prev_slot_mismatch) {
                    extra_peers.push(p_idx - 1);
                }
            }
        }
        if p_idx + 1 < total_pieces {
            if let (Some((_, rec_arc)), Some((_, next_rec))) =
                (tree.piece_at(p_idx), tree.piece_at(p_idx + 1))
            {
                let cur_linked_next = rec_arc
                    .skeleton
                    .host_slots
                    .last()
                    .is_some_and(|s| s.linked_next);
                let next_linked_prev = next_rec
                    .hosts
                    .first()
                    .map(|h| h.slot.linked_prev)
                    .or_else(|| next_rec.skeleton.host_slots.first().map(|s| s.linked_prev))
                    .unwrap_or(false);
                if !cur_linked_next && next_linked_prev {
                    extra_peers.push(p_idx + 1);
                }
            }
        }
    }
    if !extra_peers.is_empty() {
        all_stale.extend(extra_peers);
        all_stale.sort_unstable();
        all_stale.dedup();
    }

    let mut updated_pieces: BTreeSet<usize> = BTreeSet::new();
    let mut seen_stale: BTreeSet<usize> = all_stale.iter().copied().collect();
    let mut round_stale = all_stale;
    let mut assemble_buf = AssembleBuf::default();

    while !round_stale.is_empty() {
        let mut handled_chain_ends: BTreeMap<usize, usize> = BTreeMap::new();
        let mut external_owners: Vec<OwnerId> = Vec::new();
        let mut local_batch_start = 0usize;
        let mut local_batch_recs: Vec<Arc<PieceRecord>> = Vec::new();

        let mut r_cursor = 0usize;
        while r_cursor < round_stale.len() {
            let mut cur_p_idx = round_stale[r_cursor];
            r_cursor += 1;
            if handled_chain_ends
                .range(..cur_p_idx)
                .next_back()
                .is_some_and(|(_, &end)| cur_p_idx + 1 < end)
            {
                continue;
            }
            let Some((p_start, rec_arc)) = tree.piece_at(cur_p_idx) else {
                continue;
            };
            let rec = Arc::clone(rec_arc);
            let slot_count = rec.skeleton.host_slots.len();
            if slot_count == 0 {
                continue;
            }

            // Single-piece self-contained slots (`!linked_prev && !linked_next`).
            let base_cells = tree.cells_before(cur_p_idx);
            let mut new_hosts_opt: Option<Vec<PieceHostSlot>> = None;

            for (s_idx, (slot, dst_host)) in rec.skeleton.host_slots[..slot_count]
                .iter()
                .zip(rec.hosts[..slot_count].iter())
                .enumerate()
            {
                if slot.linked_prev || slot.linked_next {
                    if let Some((chain_span, host_bounds, host_delim)) =
                        resolve_host_chain(store, tree, cur_p_idx, s_idx)
                    {
                        let was_handled = handled_chain_ends
                            .get(&chain_span.start)
                            .is_some_and(|&end| end >= chain_span.end);
                        if !was_handled {
                            if !local_batch_recs.is_empty() {
                                let batch_end = local_batch_start + local_batch_recs.len();
                                *tree =
                                    tree.splice(local_batch_start..batch_end, &local_batch_recs);
                                local_batch_recs.clear();
                            }
                            let chain_live =
                                tree.piece_item(chain_span.start).is_none_or(|lo_rec| {
                                    let lo_s_idx = if chain_span.start == cur_p_idx {
                                        s_idx
                                    } else {
                                        lo_rec.skeleton.host_slots.len().saturating_sub(1)
                                    };
                                    let lo_base = tree.cells_before(chain_span.start);
                                    lo_rec.host_is_live(table, lo_base, lo_s_idx)
                                });
                            if chain_live {
                                let chain_start = chain_span.start;
                                let (pres_opt, val_opt) = match remote_sets.as_mut() {
                                    Some((rp, rv)) => (Some(&mut **rp), Some(&mut **rv)),
                                    None => (None, None),
                                };
                                let mut shift_ctx = InlineFoldShiftCtx {
                                    cur_p_idx: &mut cur_p_idx,
                                    r_cursor,
                                    round_stale: &mut round_stale,
                                    seen_stale: &mut seen_stale,
                                    handled_chain_ends: &mut handled_chain_ends,
                                    remote_presence: pres_opt,
                                    remote_value: val_opt,
                                };
                                let p_info = prior_info
                                    .as_mut()
                                    .map(|(pt, os, ns)| (*pt, &mut **os, &mut **ns));
                                let new_chain_end = run_multi_piece_chain(
                                    (store, table),
                                    (tree, relations),
                                    (ids, cur_defs_epoch),
                                    (chain_span, host_bounds, host_delim),
                                    (switches, p_info),
                                    &mut shift_ctx,
                                    (counters, &mut updated_pieces, &mut external_owners),
                                );
                                let end_slot = handled_chain_ends.entry(chain_start).or_insert(0);
                                *end_slot = (*end_slot).max(new_chain_end);
                            } else {
                                let end_slot =
                                    handled_chain_ends.entry(chain_span.start).or_insert(0);
                                *end_slot = (*end_slot).max(chain_span.end);
                                let mut pruned_batch_start = 0usize;
                                let mut pruned_batch_recs: Vec<Arc<PieceRecord>> = Vec::new();
                                for cp_idx in chain_span {
                                    if let Some((_, cp_arc)) = tree.piece_at(cp_idx) {
                                        let cp_rec = Arc::clone(cp_arc);
                                        let cs_idx = if cp_idx == cur_p_idx {
                                            s_idx
                                        } else if cp_rec
                                            .skeleton
                                            .host_slots
                                            .first()
                                            .is_some_and(|s| s.linked_prev)
                                        {
                                            0
                                        } else {
                                            cp_rec.skeleton.host_slots.len().saturating_sub(1)
                                        };
                                        if cs_idx < cp_rec.hosts.len() {
                                            push_slot_partners(
                                                &cp_rec.hosts[cs_idx].cache,
                                                cp_rec.owner_id,
                                                &mut external_owners,
                                            );
                                            relations.withdraw_host(cp_rec.hosts[cs_idx].host_id);
                                            let c_slot = &cp_rec.skeleton.host_slots[cs_idx];
                                            let c_len = c_slot
                                                .rel_bounds
                                                .end
                                                .saturating_sub(c_slot.rel_bounds.start);
                                            let mut c_hosts = cp_rec.hosts.to_vec();
                                            c_hosts[cs_idx].cache = Arc::new(pruned_piece_cache(
                                                c_len,
                                                cp_rec.skeleton.raw_seam.has_word_space,
                                                cp_rec.skeleton.raw_seam.email,
                                            ));
                                            let assembled =
                                                Arc::new(PieceRecord::assemble_with_buf(
                                                    cp_rec.owner_id,
                                                    cp_rec.order_key,
                                                    Arc::clone(&cp_rec.skeleton),
                                                    c_hosts.into_boxed_slice(),
                                                    &mut assemble_buf,
                                                ));
                                            if !pruned_batch_recs.is_empty()
                                                && pruned_batch_start + pruned_batch_recs.len()
                                                    != cp_idx
                                            {
                                                let batch_end =
                                                    pruned_batch_start + pruned_batch_recs.len();
                                                *tree = tree.splice(
                                                    pruned_batch_start..batch_end,
                                                    &pruned_batch_recs,
                                                );
                                                pruned_batch_recs.clear();
                                            }
                                            if pruned_batch_recs.is_empty() {
                                                pruned_batch_start = cp_idx;
                                            }
                                            pruned_batch_recs.push(assembled);
                                            updated_pieces.insert(cp_idx);
                                        }
                                    }
                                }
                                if !pruned_batch_recs.is_empty() {
                                    let batch_end = pruned_batch_start + pruned_batch_recs.len();
                                    *tree = tree
                                        .splice(pruned_batch_start..batch_end, &pruned_batch_recs);
                                }
                            }
                        }
                    }
                    continue;
                }

                // Self-contained single-piece inline host!
                push_slot_partners(&dst_host.cache, rec.owner_id, &mut external_owners);
                let host_id = dst_host.host_id;
                let hb = Bounds::new(
                    p_start + slot.rel_bounds.start,
                    p_start + slot.rel_bounds.end,
                );
                let rel_len = slot.rel_bounds.end.saturating_sub(slot.rel_bounds.start);
                let live_host = rec.host_is_live(table, base_cells, s_idx);
                let plain_ws = check_unlinked_plain_slot(store, table, hb, slot);

                let cache = if !live_host {
                    relations.withdraw_host(host_id);
                    counters.created_inlines += 1;
                    Arc::new(pruned_piece_cache(
                        rel_len,
                        rec.skeleton.raw_seam.has_word_space,
                        rec.skeleton.raw_seam.email,
                    ))
                } else if let Some(has_ws) = plain_ws {
                    relations.withdraw_host(host_id);
                    if hb.start < hb.end {
                        counters.inline_hosts += 1;
                        counters.inline_bytes += rel_len;
                    }
                    counters.created_inlines += 1;
                    if prior_info.is_none()
                        && slot_cache_is_unlinked_plain(dst_host, rel_len, has_ws)
                    {
                        continue;
                    }
                    Arc::new(pure_plain_piece_cache(
                        rel_len,
                        has_ws,
                        crate::kernel::probe::EmailStats::default(),
                    ))
                } else {
                    counters.inline_hosts += 1;
                    counters.inline_bytes += rel_len;
                    counters.created_inlines += 1;
                    let updated = {
                        let rel_ref = &*relations;
                        let lookup_fn = |key: &DefKey| rel_ref.has_def(key);
                        let def_lookup = DefLookup::of(&lookup_fn);
                        let tile_ahead = TileAhead {
                            store,
                            tree,
                            relations: rel_ref,
                        };
                        let one_access = OneSlotAccess {
                            owner: rec.owner_id,
                            bounds: hb,
                            piece_mask: rec.seam.byte_mask,
                            at_line_start: true,
                            trim_outer_ws: slot.trim_outer_ws,
                            has_word_space: rec.skeleton.raw_seam.has_word_space,
                            raw_email: rec.skeleton.raw_seam.email,
                            rel_holes: slot
                                .rel_holes
                                .iter()
                                .filter_map(|h| {
                                    let s = h.start.max(slot.rel_bounds.start);
                                    let e = h.end.min(slot.rel_bounds.end);
                                    (s < e).then(|| {
                                        Bounds::new(
                                            s - slot.rel_bounds.start,
                                            e - slot.rel_bounds.start,
                                        )
                                    })
                                })
                                .collect(),
                        };
                        match update_inline_host_pieces(
                            store,
                            table,
                            (hb, slot.host_delim),
                            def_lookup,
                            SpanAhead::of(&tile_ahead),
                            &one_access,
                            &mut external_owners,
                        ) {
                            InlineHostUpdate::Done { caches, .. } => caches,
                            InlineHostUpdate::UnfoldPiece(_) => Vec::new(),
                        }
                    };
                    let c = updated.into_iter().next().map_or_else(
                        || {
                            Arc::new(pure_plain_piece_cache(
                                rel_len,
                                rec.skeleton.raw_seam.has_word_space,
                                rec.skeleton.raw_seam.email,
                            ))
                        },
                        |(_, arc_c)| arc_c,
                    );
                    let probes = collect_probes_for_index(&c, switches.drop_miss_deps);
                    counters.ref_lookups += probes.len();
                    if !probes.is_empty() {
                        counters.index_updates += 1;
                    }
                    relations.record_host_probes(host_id, rec.order_key, probes);
                    c
                };

                new_hosts_opt.get_or_insert_with(|| rec.hosts.to_vec())[s_idx].cache = cache;
            }

            if let Some(new_hosts) = new_hosts_opt {
                if !local_batch_recs.is_empty()
                    && local_batch_start + local_batch_recs.len() != cur_p_idx
                {
                    let batch_end = local_batch_start + local_batch_recs.len();
                    *tree = tree.splice(local_batch_start..batch_end, &local_batch_recs);
                    local_batch_recs.clear();
                }
                // Re-fetch `cur_p_idx` in case a multi-piece chain updated slot 0 of `cur_p_idx`!
                if let Some((_, latest_rec)) = tree.piece_at(cur_p_idx) {
                    let mut merged_hosts = latest_rec.hosts.to_vec();
                    for (si, sl) in latest_rec.skeleton.host_slots.iter().enumerate() {
                        if !sl.linked_prev && !sl.linked_next {
                            merged_hosts[si] = new_hosts[si].clone();
                        }
                    }
                    let assembled = Arc::new(PieceRecord::assemble_with_buf(
                        latest_rec.owner_id,
                        latest_rec.order_key,
                        Arc::clone(&latest_rec.skeleton),
                        merged_hosts.into_boxed_slice(),
                        &mut assemble_buf,
                    ));
                    if local_batch_recs.is_empty() {
                        local_batch_start = cur_p_idx;
                    }
                    local_batch_recs.push(assembled);
                    updated_pieces.insert(cur_p_idx);
                }
            }
        }

        if !local_batch_recs.is_empty() {
            let batch_end = local_batch_start + local_batch_recs.len();
            *tree = tree.splice(local_batch_start..batch_end, &local_batch_recs);
        }

        let mut next_round: Vec<usize> = Vec::new();
        for owner in external_owners {
            if let Some(ord) = relations.owner_order(owner) {
                if let Some((abs_idx, _, p_rec)) = tree.piece_at_order_key(*ord) {
                    if p_rec.owner_id == owner && seen_stale.insert(abs_idx) {
                        next_round.push(abs_idx);
                    }
                }
            }
        }
        next_round.sort_unstable();
        next_round.dedup();
        round_stale = next_round;
    }

    updated_pieces
}

fn push_slot_partners(cache: &PieceInlineCache, self_owner: OwnerId, out: &mut Vec<OwnerId>) {
    let lx = &cache.lex;
    for owner in [lx.veil_source_owner, lx.veiled_owner, lx.veiled_end_owner]
        .into_iter()
        .flatten()
    {
        if owner != self_owner {
            out.push(owner);
        }
    }
    for &ow in lx
        .cross_forced_mark_owners
        .iter()
        .chain(lx.forced_mark_source_owners.iter())
    {
        if ow != self_owner {
            out.push(ow);
        }
    }
    for &(_, fo, _, _) in &lx.veiled_peers {
        if fo != self_owner {
            out.push(fo);
        }
    }
    for co in &cache.cross_bra_opens {
        if co.close_owner != self_owner {
            out.push(co.close_owner);
        }
        if let Some(eo) = co.end_owner {
            if eo != self_owner {
                out.push(eo);
            }
        }
    }
    for &(_, co) in &cache.cross_bra_unres {
        if co != self_owner {
            out.push(co);
        }
    }
    for &(_, co) in &cache.cross_bra_unclosed {
        if co != self_owner {
            out.push(co);
        }
    }
    for cb in &lx.cross_closes {
        if cb.open_owner != self_owner {
            out.push(cb.open_owner);
        }
    }
    for &(oo, _) in &lx.cross_unres_aims {
        if oo != self_owner {
            out.push(oo);
        }
    }
    for &(oo, _) in &lx.cross_unclosed_aims {
        if oo != self_owner {
            out.push(oo);
        }
    }
    for u_item in &cache.delim_uses {
        if let Some((fo, _, _)) = u_item.far_peer {
            if fo != self_owner {
                out.push(fo);
            }
        }
    }
    for &(_, _, oo, _) in &cache.cross_delim_closes {
        if oo != self_owner {
            out.push(oo);
        }
    }
    for cp in &cache.cross_peers {
        if cp.far_owner != self_owner {
            out.push(cp.far_owner);
        }
    }
}

#[allow(clippy::too_many_lines)]
fn run_multi_piece_chain(
    (store, table): (&TextStore, &PhaseTable),
    (tree, relations): (&mut TileTree, &mut RelationIndex),
    (ids, cur_defs_epoch): (&mut IdSource, u64),
    (mut chain_span, host_bounds, host_delim): (Range<usize>, Bounds, Option<u8>),
    (switches, mut prior_info): (FaultSwitch, Option<PriorSpliceMut<'_>>),
    shift_ctx: &mut InlineFoldShiftCtx<'_>,
    (counters, updated_pieces, external_owners): (
        &mut Counters,
        &mut BTreeSet<usize>,
        &mut Vec<OwnerId>,
    ),
) -> usize {
    let mut stale_set: BTreeSet<usize> = BTreeSet::new();
    for &abs_p in shift_ctx.round_stale.iter() {
        if chain_span.contains(&abs_p) {
            stale_set.insert(abs_p - chain_span.start);
        }
    }
    let in_table_row = tree
        .piece_item(chain_span.start)
        .is_some_and(|r| r.active_table_cols(table).is_some());
    if !stale_set.is_empty() && in_table_row {
        for (rel, cp_rec) in tree
            .records(chain_span.start)
            .take(chain_span.len())
            .enumerate()
        {
            let cs_idx = if rel == 0 {
                cp_rec.hosts.len().saturating_sub(1)
            } else {
                0
            };
            if cp_rec.hosts.get(cs_idx).is_some_and(|h| h.cache.was_pruned) {
                stale_set.insert(rel);
            }
        }
    }
    let chain_len = chain_span.len();
    if !stale_set.is_empty() && chain_len > 0 {
        let mut cands: Vec<usize> = Vec::with_capacity(stale_set.len() * 2 + 1);
        for &rel in &stale_set {
            if let Some(prev_rel) = rel.checked_sub(1) {
                cands.push(prev_rel);
            }
            cands.push(rel);
        }
        cands.push(chain_len - 1);
        cands.sort_unstable();
        cands.dedup();
        let mut invalid_partners: Vec<OwnerId> = Vec::new();
        for cand_rel in cands {
            let abs_p = chain_span.start + cand_rel;
            let Some((p_start, cp_rec)) = tree.piece_at(abs_p) else {
                continue;
            };
            let cs_idx = if cand_rel == 0 {
                cp_rec.hosts.len().saturating_sub(1)
            } else {
                0
            };
            let Some(h_ref) = cp_rec.hosts.get(cs_idx) else {
                continue;
            };
            let mut rel_b = h_ref.slot.rel_bounds;
            if cand_rel + 1 == chain_len {
                rel_b.end = host_bounds
                    .end
                    .saturating_sub(p_start)
                    .clamp(rel_b.start, rel_b.end);
            }
            let expected_len = rel_b.end.saturating_sub(rel_b.start);
            if !h_ref.cache.was_pruned
                && h_ref.cache.delim_transfer.is_non_vacant
                && h_ref.cache.lex.piece_len != expected_len
            {
                stale_set.insert(cand_rel);
                push_slot_partners(&h_ref.cache, cp_rec.owner_id, &mut invalid_partners);
            }
        }
        for ow in invalid_partners {
            if let Some(ord) = relations.owner_order(ow) {
                if let Some((part_abs, _, part_rec)) = tree.piece_at_order_key(*ord) {
                    if part_rec.owner_id == ow && chain_span.contains(&part_abs) {
                        stale_set.insert(part_abs - chain_span.start);
                        continue;
                    }
                }
            }
            if !external_owners.contains(&ow) {
                external_owners.push(ow);
            }
        }
    }
    let mut stale_spans: Vec<Range<usize>> = Vec::new();
    for rel in stale_set {
        if let Some(last) = stale_spans.last_mut() {
            if last.end == rel {
                last.end = rel + 1;
                continue;
            }
        }
        stale_spans.push(rel..rel + 1);
    }
    if stale_spans.is_empty() {
        return chain_span.end;
    }

    counters.inline_hosts += 1;
    let mut unfolded_spans: Vec<Range<usize>> = Vec::new();

    let (out_caches, folds) = loop {
        let outcome = {
            let rel_ref = &*relations;
            let lookup_fn = |key: &DefKey| rel_ref.has_def(key);
            let def_lookup = DefLookup::of(&lookup_fn);
            let tile_ahead = TileAhead {
                store,
                tree,
                relations: rel_ref,
            };
            let prior_splice =
                prior_info
                    .as_ref()
                    .map(|(pt, old_splices, new_splices)| PriorTreeSplice {
                        prior_tree: pt,
                        old_splices: old_splices.as_slice(),
                        new_splices: new_splices.as_slice(),
                        unfolded_spans: unfolded_spans.as_slice(),
                        updated_set: updated_pieces,
                    });
            let access = TreeHostAccess {
                store,
                table,
                tree,
                relations: rel_ref,
                host_pieces: chain_span.clone(),
                host_end: host_bounds.end,
                stale: &stale_spans,
                prior_splice,
            };
            update_inline_host_pieces(
                store,
                table,
                (host_bounds, host_delim),
                def_lookup,
                SpanAhead::of(&tile_ahead),
                &access,
                external_owners,
            )
        };
        match outcome {
            InlineHostUpdate::UnfoldPiece(rel_idx) => {
                let abs_fold = chain_span.start + rel_idx;
                let Some(folded_rec) = tree.piece_item(abs_fold).cloned() else {
                    break (Vec::new(), Vec::new());
                };
                let Some(fv) = folded_rec.folded_veil.as_ref() else {
                    break (Vec::new(), Vec::new());
                };
                let sub_len = fv.subtree.count();
                if sub_len == 0 {
                    break (Vec::new(), Vec::new());
                }
                let prev_ord = abs_fold
                    .checked_sub(1)
                    .and_then(|i| tree.piece_item(i))
                    .map(|r| r.max_order_key());
                let next_ord = tree.piece_item(abs_fold + 1).map(|r| r.order_key);
                let sub_first_ord = fv.subtree.item(0).expect("first").order_key;
                let sub_last_ord = fv.subtree.item(sub_len - 1).expect("last").order_key;
                let orders_fit = prev_ord.is_none_or(|lo_ord| lo_ord < sub_first_ord)
                    && next_ord.is_none_or(|hi_ord| sub_last_ord < hi_ord);

                relations.drop_owner_order(folded_rec.owner_id);
                if let Some(fh) = folded_rec.hosts.first() {
                    relations.withdraw_host(fh.host_id);
                }
                if orders_fit {
                    *tree = tree.splice_subtree(abs_fold..(abs_fold + 1), &fv.subtree);
                } else {
                    let (next_tree, fresh_orders) = tree.allocate_orders_with_re_space(
                        abs_fold..(abs_fold + 1),
                        sub_len,
                        relations,
                    );
                    *tree = next_tree;
                    let mut rebound: Vec<Arc<PieceRecord>> = Vec::with_capacity(sub_len);
                    for (sub_off, ord) in fresh_orders.into_iter().enumerate() {
                        let item = fv.subtree.item(sub_off).expect("sub item");
                        relations.put_owner_order(item.owner_id, ord);
                        if !item.skeleton.defs.is_empty() {
                            relations.refresh_owner_defs(item.owner_id, ord);
                        }
                        for h_slot in &item.hosts {
                            relations.update_host_order(h_slot.host_id, &ord);
                        }
                        rebound.push(Arc::new(item.with_order_key(ord)));
                    }
                    *tree = tree.splice(abs_fold..(abs_fold + 1), &rebound);
                }

                chain_span.end += sub_len - 1;
                shift_stale_on_unfold(&mut stale_spans, rel_idx, sub_len);
                shift_unfolded_spans(&mut unfolded_spans, abs_fold, abs_fold + 1, sub_len);
                unfolded_spans.push(abs_fold..(abs_fold + sub_len));
                shift_ctx.run_fold_shift(updated_pieces, abs_fold, abs_fold + 1, sub_len);
                if let Some((_, os, ns)) = prior_info.as_mut() {
                    record_tree_splice(os, ns, abs_fold..(abs_fold + 1), sub_len);
                }
                if fv.defs_epoch != cur_defs_epoch
                    && fv.subtree.stats().is_some_and(|s| s.has_named_defs)
                {
                    let mut def_offs = Vec::new();
                    collect_def_offsets(&fv.subtree, &mut def_offs);
                    for sub_off in def_offs {
                        insert_stale_rel(&mut stale_spans, rel_idx + sub_off);
                    }
                }
            }
            InlineHostUpdate::Done { caches, folds } => break (caches, folds),
        }
    };

    let updated_count = out_caches.len();
    counters.created_inlines += updated_count;
    counters.reused_inlines += chain_span.len().saturating_sub(updated_count);

    let mut batch_start = 0usize;
    let mut batch_recs: Vec<Arc<PieceRecord>> = Vec::with_capacity(updated_count);
    let mut assemble_buf = AssembleBuf::default();

    for (rel_idx, cache) in out_caches {
        let abs_idx = chain_span.start + rel_idx;
        let Some((_, rec_arc)) = tree.piece_at(abs_idx) else {
            continue;
        };
        let rec = Arc::clone(rec_arc);
        let slot_idx = if rel_idx == 0 {
            rec.hosts.len().saturating_sub(1)
        } else {
            0
        };
        if slot_idx >= rec.hosts.len() {
            continue;
        }
        counters.inline_bytes += cache.lex.piece_len;
        let host_id = rec.hosts[slot_idx].host_id;
        let probes = collect_probes_for_index(&cache, switches.drop_miss_deps);
        let no_probes = probes.is_empty();
        counters.ref_lookups += probes.len();
        if !no_probes {
            counters.index_updates += 1;
        }
        relations.record_host_probes(host_id, rec.order_key, probes);

        let mut new_hosts = rec.hosts.to_vec();
        new_hosts[slot_idx].cache = Arc::clone(&cache);

        // Check `long-line-anchor`: if this is the tail piece of a multi-piece one-line block
        // (`rel_idx + 1 == chain_span.len() && chain_span.len() > 1`) that peeled trailing `{attrs}`,
        // verify no inline `Atom` / veiled span crossed `slot.rel_bounds.end`!
        let mut skel_to_use = Arc::clone(&rec.skeleton);
        if rel_idx + 1 == chain_span.len() && chain_span.len() > 1 {
            let tail_end = new_hosts[slot_idx].slot.rel_bounds.end;
            let veiled_past_end = cache.lex.is_veiled_middle
                || cache.lex.veiled_to_rel > tail_end
                || cache
                    .lex
                    .items
                    .iter()
                    .any(|it| matches!(it, RelLexItem::Atom { rel, .. } if rel.end > tail_end));
            if veiled_past_end {
                skel_to_use =
                    unpeel_tail_attrs_on_skeleton(store, table, tree, abs_idx, &skel_to_use);
            }
        }

        if prior_info.is_none()
            && no_probes
            && rec.folded_veil.is_none()
            && rec.hosts.len() == 1
            && slot_idx == 0
            && Arc::ptr_eq(&skel_to_use, &rec.skeleton)
            && crate::session::tree::cache_is_plain_content(&rec.hosts[0], rec.piece_bytes())
            && crate::session::tree::cache_is_plain_content(&new_hosts[0], rec.piece_bytes())
            && rec.hosts[0].cache.delim_transfer.had_wb == cache.delim_transfer.had_wb
            && rec.hosts[0].cache.email_stats == cache.email_stats
        {
            continue;
        }

        let mut raw_rec = PieceRecord::assemble_with_buf(
            rec.owner_id,
            rec.order_key,
            skel_to_use,
            new_hosts.into_boxed_slice(),
            &mut assemble_buf,
        );
        if cache.lex.is_veiled_middle {
            if let Some(ref fv) = rec.folded_veil {
                raw_rec = raw_rec.with_folded_veil(fv.clone());
            }
        }
        let assembled = Arc::new(raw_rec);
        if !batch_recs.is_empty() && batch_start + batch_recs.len() != abs_idx {
            let batch_end = batch_start + batch_recs.len();
            *tree = tree.splice(batch_start..batch_end, &batch_recs);
            batch_recs.clear();
        }
        if batch_recs.is_empty() {
            batch_start = abs_idx;
        }
        batch_recs.push(assembled);
        updated_pieces.insert(abs_idx);
    }
    if !batch_recs.is_empty() {
        let batch_end = batch_start + batch_recs.len();
        *tree = tree.splice(batch_start..batch_end, &batch_recs);
    }

    // Fold contiguous self-contained interior veiled spans in reverse document order (`O(log B)` each).
    for fold in folds.into_iter().rev() {
        let abs_lo = chain_span.start + fold.rel_span.start;
        let abs_hi = chain_span.start + fold.rel_span.end;
        let min_hi = if fold.init_unveiled {
            abs_lo + 1
        } else {
            abs_lo + 2
        };
        if abs_hi < min_hi || abs_hi > chain_span.end {
            continue;
        }
        if fold.init_unveiled {
            let removed = init_unveiled_fold_span(
                (store, table),
                (tree, relations),
                (ids, cur_defs_epoch),
                (host_bounds, host_delim, switches),
                (abs_lo, abs_hi, &fold),
                shift_ctx,
                (counters, updated_pieces, &mut assemble_buf),
            );
            chain_span.end -= removed;
            continue;
        }
        let sub = tree.slice_pieces(abs_lo..abs_hi);
        if sub.count() < 2
            || sub
                .stats()
                .is_none_or(|st| st.has_folded_veil || !st.all_veil_foldable)
        {
            continue;
        }
        let sub_len = sub.count();
        let folded_rec = build_folded_veil_piece(
            ids,
            relations,
            cur_defs_epoch,
            &fold,
            sub,
            &mut assemble_buf,
        );
        *tree = tree.splice(abs_lo..abs_hi, &[folded_rec]);
        counters.created_inlines += 1;
        chain_span.end -= sub_len - 1;
        shift_ctx.run_fold_shift(updated_pieces, abs_lo, abs_hi, 1);
        updated_pieces.insert(abs_lo);
        if let Some((_, os, ns)) = prior_info.as_mut() {
            record_tree_splice(os, ns, abs_lo..abs_hi, 1);
        }
    }

    chain_span.end
}

#[allow(clippy::too_many_lines)]
fn init_unveiled_fold_span(
    (store, table): (&TextStore, &PhaseTable),
    (tree, relations): (&mut TileTree, &mut RelationIndex),
    (ids, cur_defs_epoch): (&mut IdSource, u64),
    (host_bounds, host_delim, switches): (Bounds, Option<u8>, FaultSwitch),
    (abs_lo, abs_hi, fold): (usize, usize, &VeilFoldPlan),
    shift_ctx: &mut InlineFoldShiftCtx<'_>,
    (counters, updated_pieces, assemble_buf): (
        &mut Counters,
        &mut BTreeSet<usize>,
        &mut AssembleBuf,
    ),
) -> usize {
    let mut need_init = Vec::new();
    tree.collect_unfoldable_items(abs_lo..abs_hi, &mut need_init);
    if !need_init.is_empty() {
        let esc_code = table.escape_code();
        let mut init_start = 0usize;
        let mut init_recs: Vec<Arc<PieceRecord>> = Vec::with_capacity(need_init.len());
        for abs_p in need_init {
            let Some((p_start, rec_arc)) = tree.piece_at(abs_p) else {
                continue;
            };
            let rec = Arc::clone(rec_arc);
            let p_len = rec.piece_bytes();
            let p_end = p_start + p_len;
            let b_prev = p_start.checked_sub(1).and_then(|i| store.byte_at(i));
            let b_first = store.byte_at(p_start);
            let b_last = p_end.checked_sub(1).and_then(|i| store.byte_at(i));
            let b_next = (p_end < host_bounds.end)
                .then(|| store.byte_at(p_end))
                .flatten();
            let head_blocked = b_prev.zip(esc_code).is_some_and(|(a, e)| a == e)
                || (b_prev.is_some_and(|b| b.is_ascii_punctuation())
                    && b_first.is_some_and(|b| b.is_ascii_punctuation()))
                || (matches!(b_prev, Some(b' ' | b'\t'))
                    && matches!(b_first, Some(b' ' | b'\t' | b'\n' | b'\r')));
            let head_ok = !head_blocked;
            let tail_blocked = b_last.zip(esc_code).is_some_and(|(a, e)| a == e)
                || (b_last.is_some_and(|b| b.is_ascii_punctuation())
                    && b_next.is_some_and(|b| b.is_ascii_punctuation()))
                || (matches!(b_last, Some(b' ' | b'\t'))
                    && (b_next.is_none() || matches!(b_next, Some(b' ' | b'\t' | b'\n' | b'\r'))));
            let tail_ok = !tail_blocked;
            let shape_ok = p_len > 0
                && rec.cached_stats.all_mid_chain
                && !rec.cached_stats.has_line_end
                && rec.hosts.len() == 1
                && rec.skeleton.rel_holes.is_empty()
                && rec.skeleton.defs.is_empty()
                && rec.skeleton.block_tape.len() == 1
                && rec.skeleton.block_tape[0].tag == RecTag::HOST
                && !rec.skeleton.raw_seam.email.has_at;

            let mut chosen: Option<Arc<PieceRecord>> = None;
            if shape_ok && head_ok && tail_ok {
                let cand_opt = {
                    let rel_ref = &*relations;
                    let lookup_fn = |key: &DefKey| rel_ref.has_def(key);
                    let def_lookup = DefLookup::of(&lookup_fn);
                    let tile_ahead = TileAhead {
                        store,
                        tree,
                        relations: rel_ref,
                    };
                    let probe_hb = Bounds::new(p_start, host_bounds.end);
                    let one_access = OneSlotAccess {
                        owner: rec.owner_id,
                        bounds: Bounds::new(p_start, p_end),
                        piece_mask: rec.seam.byte_mask,
                        at_line_start: matches!(b_prev, None | Some(b'\n' | b'\r')),
                        trim_outer_ws: rec
                            .skeleton
                            .host_slots
                            .first()
                            .is_none_or(|s| s.trim_outer_ws),
                        has_word_space: rec.skeleton.raw_seam.has_word_space,
                        raw_email: rec.skeleton.raw_seam.email,
                        rel_holes: Vec::new(),
                    };
                    let mut local_ext = Vec::new();
                    match update_inline_host_pieces(
                        store,
                        table,
                        (probe_hb, host_delim),
                        def_lookup,
                        SpanAhead::of(&tile_ahead),
                        &one_access,
                        &mut local_ext,
                    ) {
                        InlineHostUpdate::Done { mut caches, .. } => caches.pop().map(|(_, c)| c),
                        InlineHostUpdate::UnfoldPiece(_) => None,
                    }
                };
                if let Some(cand_cache) = cand_opt {
                    let mut cand_hosts = rec.hosts.to_vec();
                    cand_hosts[0].cache = Arc::clone(&cand_cache);
                    let cand_rec = PieceRecord::assemble_with_buf(
                        rec.owner_id,
                        rec.order_key,
                        Arc::clone(&rec.skeleton),
                        cand_hosts.into_boxed_slice(),
                        assemble_buf,
                    );
                    if cand_rec.cached_stats.all_veil_foldable {
                        let host_id = rec.hosts[0].host_id;
                        let probes = collect_probes_for_index(&cand_cache, switches.drop_miss_deps);
                        let no_probes = probes.is_empty();
                        counters.ref_lookups += probes.len();
                        if !no_probes {
                            counters.index_updates += 1;
                        }
                        relations.record_host_probes(host_id, rec.order_key, probes);
                        counters.created_inlines += 1;
                        counters.inline_bytes += p_len;
                        chosen = Some(Arc::new(cand_rec));
                    }
                }
            }

            let chosen_rec = chosen.unwrap_or_else(|| {
                let v_cache = Arc::new(build_veiled_mid_piece_cache(
                    p_len,
                    rec.skeleton.raw_seam.email,
                    fold.veiled_owner,
                    fold.source_owner,
                    (fold.tag, fold.flag, fold.rule_or_depth),
                    fold.mid_rule,
                ));
                let mut v_hosts = rec.hosts.to_vec();
                if let Some(h0) = v_hosts.first_mut() {
                    h0.cache = v_cache;
                }
                counters.created_inlines += 1;
                Arc::new(PieceRecord::assemble_with_buf(
                    rec.owner_id,
                    rec.order_key,
                    Arc::clone(&rec.skeleton),
                    v_hosts.into_boxed_slice(),
                    assemble_buf,
                ))
            });

            if !init_recs.is_empty() && init_start + init_recs.len() != abs_p {
                let batch_end = init_start + init_recs.len();
                *tree = tree.splice(init_start..batch_end, &init_recs);
                init_recs.clear();
            }
            if init_recs.is_empty() {
                init_start = abs_p;
            }
            init_recs.push(chosen_rec);
            updated_pieces.insert(abs_p);
        }
        if !init_recs.is_empty() {
            let batch_end = init_start + init_recs.len();
            *tree = tree.splice(init_start..batch_end, &init_recs);
        }
    }

    let mut sub_folds = Vec::new();
    let mut sub_stamps = Vec::new();
    tree.collect_foldable_veil_spans(abs_lo..abs_hi, 0, &mut sub_folds, &mut sub_stamps);
    for abs_s in sub_stamps {
        let Some(s_rec_arc) = tree.piece_item(abs_s) else {
            continue;
        };
        if s_rec_arc.cached_stats.all_veiled_mid {
            continue;
        }
        let s_rec = Arc::clone(s_rec_arc);
        let s_len = s_rec.piece_bytes();
        let v_cache = Arc::new(build_veiled_mid_piece_cache(
            s_len,
            s_rec.skeleton.raw_seam.email,
            fold.veiled_owner,
            fold.source_owner,
            (fold.tag, fold.flag, fold.rule_or_depth),
            fold.mid_rule,
        ));
        let mut s_hosts = s_rec.hosts.to_vec();
        if let Some(h0) = s_hosts.first_mut() {
            h0.cache = v_cache;
        }
        let s_assembled = Arc::new(PieceRecord::assemble_with_buf(
            s_rec.owner_id,
            s_rec.order_key,
            Arc::clone(&s_rec.skeleton),
            s_hosts.into_boxed_slice(),
            assemble_buf,
        ));
        *tree = tree.splice(abs_s..(abs_s + 1), &[s_assembled]);
        counters.created_inlines += 1;
        updated_pieces.insert(abs_s);
    }

    let mut removed = 0usize;
    for sub_span in sub_folds.into_iter().rev() {
        let sub = tree.slice_pieces(sub_span.clone());
        let sub_len = sub.count();
        if sub_len < 2 {
            continue;
        }
        let folded_rec =
            build_folded_veil_piece(ids, relations, cur_defs_epoch, fold, sub, assemble_buf);
        *tree = tree.splice(sub_span.clone(), &[folded_rec]);
        counters.created_inlines += 1;
        removed += sub_len - 1;
        shift_ctx.run_fold_shift(updated_pieces, sub_span.start, sub_span.end, 1);
        updated_pieces.insert(sub_span.start);
    }
    removed
}

fn unpeel_tail_attrs_on_skeleton(
    store: &TextStore,
    table: &PhaseTable,
    tree: &TileTree,
    abs_idx: usize,
    skel: &Arc<BlockPieceSkeleton>,
) -> Arc<BlockPieceSkeleton> {
    let Some((p_start, _)) = tree.piece_at(abs_idx) else {
        return Arc::clone(skel);
    };
    let line_end = store.next_line_end(p_start).min(p_start + skel.piece_bytes);
    let line_no_eol = strip_line_end(store, Bounds::new(p_start, line_end));
    let rel_no_eol = line_no_eol.saturating_sub(p_start);
    let has_attr_sidecar = skel.block_tape.iter().any(|r| {
        r.tag == RecTag::ENTER
            && table
                .spec_of(RuleId(r.rule_or_depth))
                .is_some_and(|sp| sp.semantic.role == ElemRole::BlockSidecar)
    });
    if !has_attr_sidecar {
        return Arc::clone(skel);
    }
    let mut next_skel = (**skel).clone();
    if let Some(first_slot) = next_skel.host_slots.first_mut() {
        first_slot.rel_bounds.end = rel_no_eol;
    }
    let filtered: Vec<TapeRec> = next_skel
        .block_tape
        .iter()
        .copied()
        .filter(|r| {
            !(matches!(r.tag, RecTag::ENTER | RecTag::EXIT)
                && table
                    .spec_of(RuleId(r.rule_or_depth))
                    .is_some_and(|sp| sp.semantic.role == ElemRole::BlockSidecar))
        })
        .collect();
    next_skel.block_tape = filtered.into_boxed_slice();
    Arc::new(next_skel)
}

fn collect_probes_for_index(cache: &PieceInlineCache, drop_miss_deps: bool) -> Vec<DefKey> {
    if drop_miss_deps {
        return cache.named_defs.to_vec();
    }
    let mut out = cache.lex.probed_defs.clone();
    for (uk, _) in &cache.lex.unresolved_defs {
        if !out.contains(uk) {
            out.push(uk.clone());
        }
    }
    for nk in &cache.named_defs {
        if !out.contains(nk) {
            out.push(nk.clone());
        }
    }
    out
}

struct OneSlotAccess {
    owner: OwnerId,
    bounds: Bounds,
    piece_mask: crate::kernel::probe::ByteMask,
    at_line_start: bool,
    trim_outer_ws: bool,
    has_word_space: bool,
    raw_email: crate::kernel::probe::EmailStats,
    rel_holes: Vec<Bounds>,
}

impl crate::kernel::inline::HostPieceAccess for OneSlotAccess {
    fn piece_count(&self) -> usize {
        1
    }

    fn piece_at(&self, _rel_idx: usize) -> crate::kernel::inline::HostPieceRef {
        crate::kernel::inline::HostPieceRef {
            owner: self.owner,
            bounds: self.bounds,
            piece_mask: self.piece_mask,
            at_line_start: self.at_line_start,
            trim_outer_ws: self.trim_outer_ws,
            is_pure_plain: false,
            has_word_space: self.has_word_space,
            has_folded_veil: false,
            raw_email: self.raw_email,
            rel_holes: self.rel_holes.clone(),
            prior: None,
        }
    }

    fn piece_index_of_offset(&self, _offset: usize) -> usize {
        0
    }

    fn piece_index_of_owner(&self, owner: OwnerId) -> Option<usize> {
        (owner == self.owner).then_some(0)
    }

    fn stale_spans(&self) -> &[Range<usize>] {
        static ONE: Range<usize> = 0..1;
        core::slice::from_ref(&ONE)
    }

    fn seam_word_has_at(&self, _rel_idx: usize) -> bool {
        false
    }

    fn collect_token_pieces(
        &self,
        _span: Range<usize>,
        _mask: crate::kernel::probe::ByteMask,
        out: &mut Vec<usize>,
    ) {
        out.push(0);
    }

    fn load_prior_bra_state(
        &self,
        _host: Bounds,
        _rel_idx: usize,
    ) -> crate::kernel::probe::BraState {
        crate::kernel::probe::BraState::default()
    }

    fn step_unpopped_bra(
        &self,
        _at: usize,
        _limit: usize,
        _state: &mut crate::kernel::probe::BraState,
        _common_bras: &mut u32,
    ) -> Option<usize> {
        None
    }

    fn load_prior_delim_state(
        &self,
        _host: Bounds,
        _rel_idx: usize,
    ) -> crate::kernel::probe::DelimState {
        crate::kernel::probe::DelimState::default()
    }

    fn step_unpopped_delim(
        &self,
        _at: usize,
        _limit: usize,
        _state: &mut crate::kernel::probe::DelimState,
        (_common_floors, _common_delims): (&mut u32, &mut u32),
    ) -> Option<usize> {
        None
    }
}

fn check_unlinked_plain_slot(
    text: &TextStore,
    table: &PhaseTable,
    hb: Bounds,
    slot: &crate::session::tree::BlockHostSlot,
) -> Option<bool> {
    const SPACE_TAB_MASK: crate::kernel::probe::ByteMask =
        crate::kernel::probe::ByteMask::of(b" \t");
    if slot.linked_prev || slot.linked_next || !slot.rel_holes.is_empty() {
        return None;
    }
    if hb.start >= hb.end {
        return Some(false);
    }
    let mut chunks = text.raw_chunks(hb.start, hb.end);
    let mut first_b: Option<u8> = None;
    let mut last_b: Option<u8> = None;
    let mut slot_mask = crate::kernel::probe::ByteMask::NONE;
    while let Some(slice) = chunks.next_bytes() {
        let Some(&head_b) = slice.first() else {
            continue;
        };
        if first_b.is_none() {
            first_b = Some(head_b);
        }
        last_b = slice.last().copied();
        slot_mask = slot_mask.union(crate::kernel::probe::ByteMask::of(slice));
    }
    if slot.trim_outer_ws
        && (matches!(first_b, Some(b' ' | b'\t')) || matches!(last_b, Some(b' ' | b'\t')))
    {
        return None;
    }
    if (slot.trim_outer_ws && slot_mask.is_subset_of(SPACE_TAB_MASK))
        || table.piece_has_inline_stops(slot_mask)
        || slot_mask.first_shared(&table.post_wake_mask()).is_some()
        || slot.host_delim.is_some_and(|d| slot_mask.has(d))
    {
        return None;
    }
    Some(slot_mask.first_shared(&SPACE_TAB_MASK).is_some())
}

fn slot_cache_is_unlinked_plain(host: &PieceHostSlot, rel_len: usize, has_ws: bool) -> bool {
    !host.cache.was_pruned
        && !host.cache.in_cross_email
        && !host.cache.email_stats.has_at
        && host.cache.delim_transfer.had_wb == has_ws
        && host.cache.lex.piece_len == rel_len
        && host.cache.bares.is_empty()
        && host.cache.lex.probed_defs.is_empty()
        && host.cache.rel_events.len() == usize::from(rel_len > 0)
        && (rel_len == 0
            || matches!(
                host.cache.rel_events[0],
                crate::kernel::probe::DraftEvent::Leaf {
                    bounds,
                    tag: RecTag::CONTENT,
                    flag: 0,
                    rule_or_depth: 0,
                    text_slot: NONE_LINK,
                } if bounds == Bounds::new(0, rel_len)
            ))
}

fn init_slot_cache(
    (text, table, doc_len): (&TextStore, &PhaseTable, usize),
    (p_start, skel): (usize, &BlockPieceSkeleton),
    (slot, slot_live): (&crate::session::tree::BlockHostSlot, bool),
    blank_cache: &Arc<PieceInlineCache>,
) -> (Arc<PieceInlineCache>, bool) {
    const SPACE_TAB_MASK: crate::kernel::probe::ByteMask =
        crate::kernel::probe::ByteMask::of(b" \t");
    let rel_len = slot.rel_bounds.end.saturating_sub(slot.rel_bounds.start);
    if !slot.linked_prev && !slot.linked_next && slot_live {
        let hb = Bounds::new(
            p_start + slot.rel_bounds.start,
            p_start + slot.rel_bounds.end,
        );
        if let Some(has_ws) = check_unlinked_plain_slot(text, table, hb, slot) {
            return (
                Arc::new(pure_plain_piece_cache(
                    rel_len,
                    has_ws,
                    crate::kernel::probe::EmailStats::default(),
                )),
                true,
            );
        }
    }
    let p_end = p_start + skel.piece_bytes;
    let safe_tail_ws = skel.piece_bytes > 0
        && (!slot.trim_outer_ws
            || !matches!(text.byte_at(p_end - 1), Some(b' ' | b'\t'))
            || (p_end < doc_len
                && !matches!(text.byte_at(p_end), Some(b' ' | b'\t' | b'\r' | b'\n'))));
    let safe_lead_ws = !slot.trim_outer_ws
        || (p_start > 0
            && !skel.entry_state.ends_line()
            && !matches!(text.byte_at(p_start - 1), Some(b'\r' | b'\n')))
        || !matches!(text.byte_at(p_start), Some(b' ' | b'\t'));
    let mut eff_mask = skel.raw_seam.byte_mask;
    if slot.linked_next
        && p_end < doc_len
        && eff_mask
            .first_shared(&table.filtered_starter_mask())
            .is_some()
    {
        let lim = (p_end + 16).min(doc_len);
        let mut cur = p_end;
        while cur < lim {
            if let Some(ch) = text.byte_at(cur) {
                eff_mask = eff_mask.union(crate::kernel::probe::ByteMask::of(
                    core::slice::from_ref(&ch),
                ));
            }
            cur += 1;
        }
    }
    let is_plain = slot_live
        && slot.rel_bounds.start == 0
        && slot.rel_bounds.end == skel.piece_bytes
        && skel.piece_bytes > 0
        && slot.rel_holes.is_empty()
        && skel.rel_holes.is_empty()
        && !skel.raw_seam.email.has_at
        && (!slot.trim_outer_ws || !skel.raw_seam.byte_mask.is_subset_of(SPACE_TAB_MASK))
        && !table.piece_has_inline_stops(eff_mask)
        && safe_lead_ws
        && safe_tail_ws;
    let cache = if is_plain {
        Arc::new(pure_plain_piece_cache(
            rel_len,
            skel.raw_seam.has_word_space,
            skel.raw_seam.email,
        ))
    } else {
        Arc::clone(blank_cache)
    };
    (cache, false)
}

fn init_initial_hosts(
    (text, table, doc_len): (&TextStore, &PhaseTable, usize),
    (p_start, skel, piece_base_cells): (usize, &BlockPieceSkeleton, usize),
    ids: &mut IdSource,
    blank_cache: &Arc<PieceInlineCache>,
    counters_opt: Option<&mut Counters>,
) -> (Box<[PieceHostSlot]>, bool) {
    let mut hosts = Vec::with_capacity(skel.host_slots.len());
    let mut all_settled = true;
    let mut plain_hosts = 0usize;
    let mut plain_bytes = 0usize;
    for (si, slot) in skel.host_slots.iter().enumerate() {
        let rel_len = slot.rel_bounds.end.saturating_sub(slot.rel_bounds.start);
        let slot_live = skel.slot_is_live(table, piece_base_cells, si);
        let (cache, settled) = init_slot_cache(
            (text, table, doc_len),
            (p_start, skel),
            (slot, slot_live),
            blank_cache,
        );
        if settled {
            if rel_len > 0 {
                plain_hosts += 1;
                plain_bytes += rel_len;
            }
        } else {
            all_settled = false;
        }
        hosts.push(PieceHostSlot {
            host_id: ids.alloc_host(),
            slot: slot.clone(),
            cache,
        });
    }
    if all_settled && !skel.host_slots.is_empty() {
        if let Some(cnt) = counters_opt {
            cnt.inline_hosts += plain_hosts;
            cnt.inline_bytes += plain_bytes;
            cnt.created_inlines += skel.host_slots.len();
        }
    }
    let needs_inline_run = !skel.host_slots.is_empty() && !all_settled;
    (hosts.into_boxed_slice(), needs_inline_run)
}

// === Initial Open (`open_initial`) ===

/// Open a fresh session state from `source` and `profile` without whole-document flattening.
pub(crate) fn open_initial(
    source: &str,
    profile: &DialectProfile,
    ids: &mut IdSource,
    switches: FaultSwitch,
) -> (DriverState, Counters) {
    let text = TextStore::from_text(source);
    let doc_span_end = compute_doc_span_end(&text);
    rebuild_all_on_text(
        text,
        doc_span_end,
        profile,
        RelationIndex::default(),
        ids,
        switches,
    )
}

fn rebuild_all_on_text(
    text: TextStore,
    doc_span_end: usize,
    profile: &DialectProfile,
    mut relations: RelationIndex,
    ids: &mut IdSource,
    switches: FaultSwitch,
) -> (DriverState, Counters) {
    let mut counters = Counters {
        ran_to_eof: true,
        ..Counters::default()
    };
    let doc_len = text.len_bytes();
    if doc_len == 0 {
        return (
            DriverState {
                text,
                tree: TileTree::default(),
                relations,
                doc_span_end,
                defs_epoch: 0,
                _sealed: (),
            },
            counters,
        );
    }

    let mut skeletons: Vec<(usize, Arc<BlockPieceSkeleton>)> = Vec::new();
    let mut cur_pos = 0usize;
    let mut entry = CheckpointState::doc_start(profile.id());
    let mut scan_bufs = DriverScanBufs::default();

    while cur_pos < doc_len {
        let prose_ctx_hook = |upto: usize| -> (Vec<Bounds>, Vec<Bounds>) {
            collect_open_prose_ctx(&text, None, &skeletons, upto)
        };
        let skel = scan_bufs.scan_one_piece(
            (&text, profile),
            cur_pos,
            &entry,
            switches,
            PieceScanHooks {
                prior_prose_ctx: Some(&prose_ctx_hook),
                ..PieceScanHooks::default()
            },
            &mut counters,
        );
        let step = skel.piece_bytes.max(1);
        let p_start = cur_pos;
        entry = skel.exit_state.clone();
        skeletons.push((p_start, Arc::new(skel)));
        cur_pos += step;
    }
    drop(scan_bufs);

    let table = profile.phase_table();
    let blank_cache = Arc::new(PieceInlineCache::default());
    let orders = OrderKey::checked_between(None, None, skeletons.len())
        .expect("initial document pieces fit 128-bit order space");
    let mut pieces = Vec::with_capacity(skeletons.len());
    let mut added_defs = Vec::new();
    let mut stale: BTreeSet<usize> = BTreeSet::new();
    let mut assemble_buf = AssembleBuf::default();

    let mut cur_row_cells = 0usize;
    for (p_idx, ((p_start, skel), ord)) in skeletons.into_iter().zip(orders).enumerate() {
        let piece_base_cells = if !skel.entry_state.mid_row() || skel.row_fresh {
            0
        } else {
            cur_row_cells
        };
        cur_row_cells = piece_base_cells + skel.row_cells;
        let owner = ids.alloc_owner();
        relations.put_owner_order(owner, ord);
        if !skel.defs.is_empty() {
            added_defs.push((owner, ord, skel.defs.to_vec()));
        }
        let (hosts, needs_inline_run) = init_initial_hosts(
            (&text, table, doc_len),
            (p_start, &skel, piece_base_cells),
            ids,
            &blank_cache,
            Some(&mut counters),
        );
        if needs_inline_run {
            stale.insert(p_idx);
        }
        pieces.push(Arc::new(PieceRecord::assemble_with_buf(
            owner,
            ord,
            skel,
            hosts,
            &mut assemble_buf,
        )));
    }
    drop(assemble_buf);

    if !added_defs.is_empty() {
        let idx_out = relations.update_batch(&[], &added_defs);
        counters.semantic_key_count += idx_out.touched_key_count;
        counters.index_updates += idx_out.mutation_count;
    }
    drop(added_defs);

    let mut tree = TileTree::from_pieces(&pieces);
    drop(pieces);
    drop(blank_cache);
    if !stale.is_empty() {
        let _ = run_stale_inline_hosts(
            (&text, table),
            (&mut tree, &mut relations),
            (ids, 0),
            (&stale, &BTreeSet::new()),
            (None, None),
            switches,
            &mut counters,
        );
    }
    drop(stale);
    // Coalesce `O(N)` open-phase temporary fastbin allocations inside `Session::open`
    // rather than deferring allocator consolidation onto the first `O(log B)` edit.
    drop(core::hint::black_box(Vec::<u8>::with_capacity(2048)));

    (
        DriverState {
            text,
            tree,
            relations,
            doc_span_end,
            defs_epoch: 0,
            _sealed: (),
        },
        counters,
    )
}

// === Incremental Transaction Commit (`commit_transaction`) ===

fn collect_open_prose_ctx(
    store: &TextStore,
    prior_prefix: Option<(&TileTree, usize)>,
    scanned: &[(usize, Arc<BlockPieceSkeleton>)],
    upto: usize,
) -> (Vec<Bounds>, Vec<Bounds>) {
    let mut open_prose_s = upto;
    let mut prose_holes: Vec<Bounds> = Vec::new();
    let mut reached_opener = false;

    for &(p_start, ref sk) in scanned.iter().rev() {
        if p_start >= upto {
            continue;
        }
        let continues_into_next =
            sk.exit_state.in_prose_body || sk.exit_state.inline_slice_state().is_some();
        if !continues_into_next {
            reached_opener = true;
            break;
        }
        if let Some(slot) = sk.host_slots.last() {
            open_prose_s = open_prose_s.min(p_start + slot.rel_bounds.start);
            for h in &slot.rel_holes {
                prose_holes.push(Bounds::new(p_start + h.start, p_start + h.end));
            }
        }
        if !sk.entry_state.in_prose_body && sk.entry_state.inline_slice_state().is_none() {
            reached_opener = true;
            break;
        }
    }

    if !reached_opener {
        if let Some((p_tree, prefix_end)) = prior_prefix {
            let cur_end = scanned.first().map_or(upto, |&(s, _)| s);
            p_tree.collect_open_prose_prefix(
                store,
                prefix_end,
                cur_end,
                &mut open_prose_s,
                &mut prose_holes,
            );
        }
    }

    if open_prose_s >= upto {
        return (Vec::new(), Vec::new());
    }
    prose_holes.sort_by_key(|h| h.start);
    let doc_len = store.len_bytes();
    let mut lines = Vec::new();
    let mut cur_s = open_prose_s;
    let mut hole_idx = 0usize;
    while cur_s < upto {
        while hole_idx < prose_holes.len() && prose_holes[hole_idx].end <= cur_s {
            hole_idx += 1;
        }
        if let Some(&h_ref) = prose_holes.get(hole_idx) {
            if h_ref.start == cur_s
                && h_ref.end < upto
                && store.line_start_from(h_ref.start) == h_ref.start
                && store.line_start_from(h_ref.end) == h_ref.end
            {
                cur_s = h_ref.end;
                hole_idx += 1;
                continue;
            }
        }
        let nl = store.next_line_end(cur_s).min(upto).min(doc_len);
        if nl <= cur_s {
            break;
        }
        lines.push(Bounds::new(cur_s, nl));
        cur_s = nl;
    }
    (lines, prose_holes)
}

fn checkpoints_match_for_reuse(
    left: &CheckpointState,
    right: &CheckpointState,
    ignore_doc_start: bool,
) -> bool {
    if left == right {
        return true;
    }
    let same_ds = ignore_doc_start || left.at_doc_start == right.at_doc_start;
    same_ds
        && left.profile_id == right.profile_id
        && left.slice == right.slice
        && left.containers == right.containers
        && left.in_prose_body == right.in_prose_body
        && left.leaf == right.leaf
        && left.peers_at_depth == right.peers_at_depth
        && left.blanks_at_depth == right.blanks_at_depth
        && left.headed_at_depth == right.headed_at_depth
}

fn same_block_skeleton(
    new_s: &BlockPieceSkeleton,
    old_s: &BlockPieceSkeleton,
    ignore_entry_ds: bool,
    allow_defs: bool,
) -> bool {
    if !allow_defs && (!new_s.defs.is_empty() || !old_s.defs.is_empty()) {
        return false;
    }
    let BlockPieceSkeleton {
        piece_bytes,
        piece_no_eol,
        text_hash,
        block_read_ahead,
        built_at_eof,
        ref entry_state,
        ref exit_state,
        kept_depth,
        held_depth,
        ended_with_blank,
        tail_blank_quotes,
        row_cells,
        row_fresh,
        eof_closers,
        balance,
        ref scope,
        first_anchor_end,
        ref defs,
        ref block_tape,
        ref block_aux,
        ref rel_holes,
        ref raw_seam,
        ref host_slots,
    } = *new_s;
    // `old_s` may be retained whenever its recorded `block_read_ahead` already covers the
    // rescanned piece's lookahead (for example, `prior_cut` snapping reads `9` bytes while
    // `old_s` recorded the full rolling window reach).
    piece_bytes == old_s.piece_bytes
        && piece_no_eol == old_s.piece_no_eol
        && text_hash == old_s.text_hash
        && block_read_ahead <= old_s.block_read_ahead
        && built_at_eof == old_s.built_at_eof
        && kept_depth == old_s.kept_depth
        && held_depth == old_s.held_depth
        && ended_with_blank == old_s.ended_with_blank
        && tail_blank_quotes == old_s.tail_blank_quotes
        && row_cells == old_s.row_cells
        && row_fresh == old_s.row_fresh
        && eof_closers == old_s.eof_closers
        && balance == old_s.balance
        && *scope == old_s.scope
        && first_anchor_end == old_s.first_anchor_end
        && *defs == old_s.defs
        && *block_tape == old_s.block_tape
        && *block_aux == old_s.block_aux
        && *rel_holes == old_s.rel_holes
        && *raw_seam == old_s.raw_seam
        && *host_slots == old_s.host_slots
        && checkpoints_match_for_reuse(entry_state, &old_s.entry_state, ignore_entry_ds)
        && checkpoints_match_for_reuse(exit_state, &old_s.exit_state, false)
}

fn span_has_line_break(store: &TextStore, span: Bounds) -> bool {
    if span.start >= span.end {
        return false;
    }
    store.line_start_from(span.start) != store.line_start_from(span.end)
        || matches!(store.byte_at(span.end - 1), Some(b'\r' | b'\n'))
}

fn eval_slice_rewind_at(
    (input, prior_tree): (&CommitInput<'_>, &TileTree),
    table: &PhaseTable,
    piece_byte: usize,
    rec: &PieceRecord,
    any_eol: bool,
    start_old: usize,
    seen_l0: &mut Vec<((usize, ElemState, bool), usize)>,
) -> usize {
    if start_old == 0 {
        return 0;
    }
    let Some(slice_st) = rec.entry_state().slice.state else {
        return start_old;
    };
    let is_mid_host = rec.entry_state().slice.mid_inline_host;
    let old_text = &input.prior.text;
    let old_l0_start = old_text.line_start_from(piece_byte);
    let cache_item = (old_l0_start, slice_st, is_mid_host);
    if let Some(&(_, floor)) = seen_l0.iter().find(|&&(k, _)| k == cache_item) {
        return start_old.min(floor);
    }
    let new_text = &input.new_text;
    let old_doc_len = old_text.len_bytes();
    let new_doc_len = new_text.len_bytes();
    let Some((l0_idx, l0_pos, l0_rec)) = prior_tree.piece_at_byte(old_l0_start) else {
        return start_old;
    };
    let new_l0_start = input.pos_map.old_to_new(old_l0_start, Side::Left);
    let mut rewind_floor = usize::MAX;

    if is_mid_host {
        let old_l0_end = old_text.next_line_end(old_l0_start).min(old_doc_len);
        let old_l0_no_eol = strip_line_end(old_text, Bounds::new(old_l0_start, old_l0_end));
        let new_l0_end = new_text.next_line_end(new_l0_start).min(new_doc_len);
        let new_l0_no_eol = strip_line_end(new_text, Bounds::new(new_l0_start, new_l0_end));
        let old_tail_opt =
            table.find_tail_open(old_text, old_l0_start, old_l0_no_eol, slice_st.rule);
        let new_tail_opt =
            table.find_tail_open(new_text, new_l0_start, new_l0_no_eol, slice_st.rule);
        let mapped_old_tail =
            old_tail_opt.map(|ot| input.pos_map.old_to_new(ot, Side::Left).min(new_doc_len));
        let tail_altered = mapped_old_tail != new_tail_opt;
        if let Some(new_tail_at) = new_tail_opt {
            let old_tail_at = input
                .pos_map
                .new_to_old(new_tail_at, Side::Left)
                .min(old_doc_len);
            if let Some((t_idx, _, _)) = prior_tree.piece_at_byte(old_tail_at) {
                rewind_floor = rewind_floor.min(t_idx);
            }
        }
        if tail_altered {
            if let Some(old_tail_at) = old_tail_opt {
                if let Some((t_idx, _, _)) = prior_tree.piece_at_byte(old_tail_at) {
                    rewind_floor = rewind_floor.min(t_idx);
                }
            }
        }
    }

    let verdict = if let Some(holds_fn) = table
        .spec_of(slice_st.rule)
        .and_then(|s| s.block)
        .and_then(|b| b.slice_holds)
    {
        let hold_probe = SliceHoldProbe {
            table,
            new_text,
            has_line_break: any_eol,
            old_line0_start: old_l0_start,
            new_line0_start: new_l0_start,
            entry_containers: &l0_rec.entry_state().containers,
            exit_containers: &l0_rec.exit_state().containers,
        };
        holds_fn(&hold_probe, slice_st)
    } else {
        let new_p0_pos = input.pos_map.old_to_new(l0_pos, Side::Left);
        let l0_ent = l0_rec.entry_state();
        let l0_in = PieceEntryRef {
            slice: l0_ent.slice,
            containers: &l0_ent.containers,
            leaf: l0_ent.leaf,
            in_prose_body: l0_ent.in_prose_body,
            peers_at_depth: &l0_ent.peers_at_depth,
            blanks_at_depth: &l0_ent.blanks_at_depth,
            headed_at_depth: &l0_ent.headed_at_depth,
        };
        Kernel::sliced_line0_holds(
            new_text,
            table,
            (new_p0_pos, new_l0_start),
            l0_in,
            &l0_rec.exit_state().containers,
            slice_st.rule,
        )
    };
    match verdict {
        SliceRewind::Keep => {}
        SliceRewind::Line0 => {
            rewind_floor = rewind_floor.min(l0_idx);
        }
        SliceRewind::PrevPiece => {
            rewind_floor = rewind_floor.min(l0_idx.saturating_sub(1));
        }
        SliceRewind::PrevLine0 => {
            let prev_l0 = old_text.line_start_from(old_l0_start.saturating_sub(1));
            if let Some((p_idx, _, _)) = prior_tree.piece_at_byte(prev_l0) {
                rewind_floor = rewind_floor.min(p_idx);
            } else {
                rewind_floor = rewind_floor.min(l0_idx);
            }
        }
    }
    seen_l0.push((cache_item, rewind_floor));
    start_old.min(rewind_floor)
}

fn rewind_multi_piece_line(
    input: &CommitInput<'_>,
    prior_tree: &TileTree,
    table: &PhaseTable,
    (first_hit, first_hit_byte): (usize, usize),
    mut start_old: usize,
    seen_l0: &mut Vec<((usize, ElemState, bool), usize)>,
) -> (usize, usize) {
    let old_text = &input.prior.text;
    let new_text = &input.new_text;
    let any_eol = input.pos_map.edits.iter().any(|e| {
        span_has_line_break(old_text, e.old_range) || span_has_line_break(new_text, e.new_range)
    });
    let old_l0 = old_text.line_start_from(first_hit_byte);

    if let Some(first_rec) = prior_tree.piece_item(first_hit) {
        start_old = eval_slice_rewind_at(
            (input, prior_tree),
            table,
            first_hit_byte,
            first_rec,
            any_eol,
            start_old,
            seen_l0,
        );
    }
    if start_old != first_hit {
        if let Some((start_pos, start_rec)) = prior_tree.piece_at(start_old) {
            if start_pos < old_l0 {
                start_old = eval_slice_rewind_at(
                    (input, prior_tree),
                    table,
                    start_pos,
                    start_rec,
                    any_eol,
                    start_old,
                    seen_l0,
                );
            }
        }
    }
    if old_l0 > 0 {
        let prev_at = old_l0 - 1;
        if let Some((_, _, prev_rec)) = prior_tree.piece_at_byte(prev_at) {
            start_old = eval_slice_rewind_at(
                (input, prior_tree),
                table,
                prev_at,
                prev_rec,
                any_eol,
                start_old,
                seen_l0,
            );
            if prev_rec.skeleton.ended_with_blank {
                let prev_l0 = old_text.line_start_from(prev_at);
                if prev_l0 > 0 {
                    let before_blank_at = prev_l0 - 1;
                    if let Some((_, _, before_blank_rec)) =
                        prior_tree.piece_at_byte(before_blank_at)
                    {
                        start_old = eval_slice_rewind_at(
                            (input, prior_tree),
                            table,
                            before_blank_at,
                            before_blank_rec,
                            any_eol,
                            start_old,
                            seen_l0,
                        );
                    }
                }
            }
        }
    }
    (start_old, old_l0)
}

type PreReachSpan = (usize, usize, Vec<(usize, usize)>);
type WinPreReach = (usize, usize, Vec<(usize, usize)>, Vec<(usize, usize)>);

struct SpliceWin {
    start_old: usize,
    stop_old: usize,
    start_old_pos: usize,
    edit_old_lo: usize,
    scanned: Vec<(usize, Arc<BlockPieceSkeleton>)>,
    pre_reach: Option<WinPreReach>,
}

/// Width of the Buzhash rolling CDC hash window (`32` bytes): edits within the leading
/// `CDC_SEAM_REWIND_SPAN` bytes of an intra-line CDC slice boundary step back one piece so
/// the rolling cut position re-stabilizes; semantic lookahead correctness is owned exclusively
/// by `TileTree::combined_reach_before` (`read_ahead_bytes` and `block_read_ahead`).
const CDC_SEAM_REWIND_SPAN: usize = 32;

fn unfold_edited_veils(
    prior: &DriverState,
    edits: &[CommittedEdit],
    relations: &mut RelationIndex,
    reach_stale_owners: &mut Vec<OwnerId>,
    pre_old_splices: &mut Vec<Range<usize>>,
    pre_work_splices: &mut Vec<Range<usize>>,
) -> Option<TileTree> {
    if !prior.tree.has_folded_veil() {
        return None;
    }
    let prior_doc_len = prior.text.len_bytes();
    let base_count = prior.tree.piece_count();
    if base_count == 0 {
        return None;
    }
    let mut raw_hits: Vec<usize> = Vec::new();
    for ed in edits {
        let probe_lo = ed
            .old_range
            .start
            .saturating_sub(CDC_SEAM_REWIND_SPAN)
            .min(prior_doc_len);
        let probe_hi = ed
            .old_range
            .end
            .saturating_add(CDC_SEAM_REWIND_SPAN)
            .min(prior_doc_len);
        let hit_lo = prior.tree.piece_at_byte(probe_lo).map_or(0, |(i, _, _)| i);
        let hit_hi = prior
            .tree
            .piece_at_byte(probe_hi)
            .map_or(base_count.saturating_sub(1), |(i, _, _)| i);
        prior
            .tree
            .collect_folded_veils_in(hit_lo..(hit_hi + 1), &mut raw_hits);
    }
    if raw_hits.is_empty() {
        return None;
    }
    raw_hits.sort_unstable();
    raw_hits.dedup();

    let mut w_tree = prior.tree.clone();
    let mut shift = 0usize;
    for f_idx in raw_hits {
        let w_idx = f_idx + shift;
        let Some(f_rec) = w_tree.piece_item(w_idx).cloned() else {
            continue;
        };
        let Some(fv) = f_rec.folded_veil.as_ref() else {
            continue;
        };
        let sub_len = fv.subtree.count();
        if sub_len == 0 {
            continue;
        }
        for h_slot in &f_rec.hosts {
            let lx = &h_slot.cache.lex;
            reach_stale_owners.extend(
                [lx.veil_source_owner, lx.veiled_owner, lx.veiled_end_owner]
                    .into_iter()
                    .flatten(),
            );
        }
        if f_idx + 1 < base_count {
            if let Some(after_rec) = prior.tree.piece_item(f_idx + 1) {
                reach_stale_owners.push(after_rec.owner_id);
            }
        }
        if fv.defs_epoch != prior.defs_epoch && fv.subtree.stats().is_some_and(|s| s.has_named_defs)
        {
            let mut def_offs = Vec::new();
            collect_def_offsets(&fv.subtree, &mut def_offs);
            for sub_off in def_offs {
                if let Some(sub_rec) = fv.subtree.item(sub_off) {
                    reach_stale_owners.push(sub_rec.owner_id);
                }
            }
        }
        let prev_ord = w_idx
            .checked_sub(1)
            .and_then(|i| w_tree.piece_item(i))
            .map(|r| r.max_order_key());
        let next_ord = w_tree.piece_item(w_idx + 1).map(|r| r.order_key);
        let sub_first_ord = fv.subtree.item(0).expect("first").order_key;
        let sub_last_ord = fv.subtree.item(sub_len - 1).expect("last").order_key;
        let orders_fit = prev_ord.is_none_or(|lo_ord| lo_ord < sub_first_ord)
            && next_ord.is_none_or(|hi_ord| sub_last_ord < hi_ord);
        relations.drop_owner_order(f_rec.owner_id);
        if let Some(fh) = f_rec.hosts.first() {
            relations.withdraw_host(fh.host_id);
        }
        if orders_fit {
            w_tree = w_tree.splice_subtree(w_idx..(w_idx + 1), &fv.subtree);
        } else {
            let (next_tree, fresh_orders) =
                w_tree.allocate_orders_with_re_space(w_idx..(w_idx + 1), sub_len, relations);
            w_tree = next_tree;
            let mut rebound: Vec<Arc<PieceRecord>> = Vec::with_capacity(sub_len);
            for (sub_off, ord) in fresh_orders.into_iter().enumerate() {
                let item = fv.subtree.item(sub_off).expect("sub item");
                relations.put_owner_order(item.owner_id, ord);
                if !item.skeleton.defs.is_empty() {
                    relations.refresh_owner_defs(item.owner_id, ord);
                }
                for h_slot in &item.hosts {
                    relations.update_host_order(h_slot.host_id, &ord);
                }
                rebound.push(Arc::new(item.with_order_key(ord)));
            }
            w_tree = w_tree.splice(w_idx..(w_idx + 1), &rebound);
        }
        pre_old_splices.push(f_idx..(f_idx + 1));
        pre_work_splices.push(w_idx..(w_idx + sub_len));
        shift += sub_len - 1;
    }
    Some(w_tree)
}

fn compute_edit_start_pieces(
    input: &CommitInput<'_>,
    prior_tree: &TileTree,
    table: &PhaseTable,
    closer_mask: CloserMask,
    reach_stale_owners: &mut Vec<OwnerId>,
    counters: &mut Counters,
) -> (Vec<usize>, Vec<PreReachSpan>) {
    let prior_doc_len = input.prior.text.len_bytes();
    let edit_n = input.pos_map.edits.len();
    let mut edit_starts: Vec<usize> = Vec::with_capacity(edit_n);
    let mut edit_pre_reach: Vec<PreReachSpan> = Vec::with_capacity(edit_n);
    let mut seen_l0: Vec<((usize, ElemState, bool), usize)> = Vec::new();
    for e_idx in 0..edit_n {
        let ed = &input.pos_map.edits[e_idx];
        let (hit, hit_pos, hit_rec) = prior_tree
            .piece_at_byte(ed.old_range.start.min(prior_doc_len))
            .unwrap_or((0, 0, prior_tree.piece_item(0).expect("non-vacant")));
        let mut s_old = hit;
        if hit_rec.entry_state().ends_line()
            || ed.old_range.start < hit_pos.saturating_add(CDC_SEAM_REWIND_SPAN)
        {
            s_old = s_old.saturating_sub(1);
        }
        if s_old > 0
            && prior_tree
                .piece_item(s_old)
                .is_some_and(|r| r.skeleton.ended_with_blank)
        {
            s_old -= 1;
        }
        s_old = prior_tree.skip_soft_raw_blanks_back(s_old);
        let hit_line_start;
        (s_old, hit_line_start) = rewind_multi_piece_line(
            input,
            prior_tree,
            table,
            (hit, hit_pos),
            s_old,
            &mut seen_l0,
        );
        let s_old_pos = prior_tree.piece_at(s_old).map_or(hit_pos, |(p, _)| p);
        let (reach_hits, block_hits, reach_steps) =
            prior_tree.combined_reach_before(s_old, s_old_pos, ed.old_range.start);
        counters.tree_steps += reach_steps;
        let mut reach_with_end: Vec<(usize, usize)> = Vec::with_capacity(reach_hits.len());
        for &r_idx in &reach_hits {
            if let Some((r_pos, r_rec)) = prior_tree.piece_at(r_idx) {
                let r_reach_end = r_pos + r_rec.piece_bytes() + r_rec.read_ahead_bytes;
                reach_with_end.push((r_idx, r_reach_end));
                if r_reach_end >= ed.old_range.start {
                    reach_stale_owners.push(r_rec.owner_id);
                }
            }
        }
        let checked_p = s_old;
        if let Some(&earliest_block) = block_hits.first() {
            if earliest_block < s_old {
                s_old = earliest_block;
                if let Some((s_pos, _)) = prior_tree.piece_at(s_old) {
                    if s_pos < hit_line_start {
                        (s_old, _) = rewind_multi_piece_line(
                            input,
                            prior_tree,
                            table,
                            (s_old, s_pos),
                            s_old,
                            &mut seen_l0,
                        );
                    }
                }
            }
        }
        if closer_mask.bits() != 0 {
            let closer_hits = prior_tree.collect_eof_closer_pieces(s_old, closer_mask);
            if let Some(&earliest_closer) = closer_hits.first() {
                s_old = s_old.min(earliest_closer);
            }
        }
        edit_starts.push(s_old);
        edit_pre_reach.push((checked_p, s_old_pos, reach_with_end));
    }
    for k in (0..edit_n.saturating_sub(1)).rev() {
        if edit_starts[k + 1] < edit_starts[k] {
            edit_starts[k] = edit_starts[k + 1];
        }
    }
    (edit_starts, edit_pre_reach)
}

fn retire_piece_record(
    old_rec: &PieceRecord,
    was_taken: bool,
    relations: &mut RelationIndex,
    removed_owners: &mut Vec<OwnerId>,
    reach_stale_owners: &mut Vec<OwnerId>,
) {
    if !was_taken {
        relations.drop_owner_order(old_rec.owner_id);
        if !old_rec.skeleton.defs.is_empty() {
            removed_owners.push(old_rec.owner_id);
        }
        for h in &old_rec.hosts {
            relations.withdraw_host(h.host_id);
            let lx = &h.cache.lex;
            reach_stale_owners.extend(
                [lx.veil_source_owner, lx.veiled_owner, lx.veiled_end_owner]
                    .into_iter()
                    .flatten(),
            );
        }
        if let Some(ref fv) = old_rec.folded_veil {
            let sub_n = fv.subtree.count();
            for sub_i in 0..sub_n {
                if let Some(sub_rec) = fv.subtree.item(sub_i) {
                    relations.drop_owner_order(sub_rec.owner_id);
                    if !sub_rec.skeleton.defs.is_empty() {
                        removed_owners.push(sub_rec.owner_id);
                    }
                    for sh in &sub_rec.hosts {
                        relations.withdraw_host(sh.host_id);
                    }
                }
            }
        }
    } else if !old_rec.skeleton.defs.is_empty() {
        removed_owners.push(old_rec.owner_id);
    }
}

fn wake_row_cutoff_pieces(
    table: &PhaseTable,
    tree: &TileTree,
    new_splices: &[Range<usize>],
    stale_block_pieces: &mut BTreeSet<usize>,
) {
    for new_sp in new_splices {
        let probe_p = if !new_sp.is_empty() {
            new_sp.end.saturating_sub(1)
        } else if new_sp.start < tree.piece_count() {
            new_sp.start
        } else {
            continue;
        };
        let Some(probe_rec) = tree.piece_item(probe_p) else {
            continue;
        };
        let Some(table_cols) = probe_rec.active_table_cols(table) else {
            continue;
        };
        let Some(tp) = tree.tile_of(probe_p).and_then(|t| tree.tile_pieces(t)) else {
            continue;
        };
        if tp.len() <= 1 || new_sp.end >= tp.end {
            continue;
        }
        let cutoff_opt = tree.cell_cutoff_piece(tp.clone(), table_cols);
        let mut back_p = cutoff_opt.unwrap_or(tp.end);
        while back_p > tp.start {
            back_p -= 1;
            let Some(rec) = tree.piece_item(back_p) else {
                break;
            };
            if rec
                .hosts
                .iter()
                .any(|h| h.slot.is_cell && h.cache.was_pruned)
            {
                stale_block_pieces.insert(back_p);
            } else if rec.hosts.iter().any(|h| h.slot.is_cell) {
                break;
            }
        }
        if let Some(cp) = cutoff_opt {
            if let Some(c_rec) = tree.piece_item(cp) {
                let c_base = tree.cells_before(cp);
                let cp_mismatch = c_rec.hosts.iter().enumerate().any(|(si, h)| {
                    h.slot.is_cell && (c_rec.host_is_live(table, c_base, si) == h.cache.was_pruned)
                });
                if cp_mismatch {
                    stale_block_pieces.insert(cp);
                }
            }
            let mut fwd_p = cp + 1;
            while fwd_p < tp.end {
                let Some(rec) = tree.piece_item(fwd_p) else {
                    break;
                };
                if rec
                    .hosts
                    .iter()
                    .any(|h| h.slot.is_cell && !h.cache.was_pruned)
                {
                    stale_block_pieces.insert(fwd_p);
                } else if rec.hosts.iter().any(|h| h.slot.is_cell) {
                    break;
                }
                fwd_p += 1;
            }
        }
    }
}

#[allow(clippy::too_many_lines)]
pub(crate) fn commit_transaction(
    input: CommitInput<'_>,
    ids: &mut IdSource,
    switches: FaultSwitch,
) -> (DriverState, Outcome, Counters) {
    let doc_span_end = compute_doc_span_end(&input.new_text);

    // 1. Profile switch fallback (`old_profile.id() != new_profile.id()`).
    if input.old_profile.id() != input.new_profile.id() {
        let (state, mut counters) = rebuild_all_on_text(
            input.new_text,
            doc_span_end,
            input.new_profile,
            RelationIndex::default(),
            ids,
            switches,
        );
        counters.full_fallbacks = 1;
        counters
            .fallback_reasons
            .push(FallbackReason::ProfileSwitch);

        let mut tiles = Vec::new();
        for old_t in 0..input.prior.tree.tile_count() {
            if let (Some(owner), Some(old_b)) = (
                tile_owner_in(&input.prior.tree, old_t),
                tile_bounds_in(&input.prior.tree, old_t),
            ) {
                tiles.push(TileDelta {
                    owner,
                    before: Some(old_b),
                    after: None,
                    touched_parts: Box::new([]),
                    causes: Causes::default().with(Cause::Structure),
                });
            }
        }
        for new_t in 0..state.tree.tile_count() {
            if let (Some(owner), Some(new_b)) = (
                tile_owner_in(&state.tree, new_t),
                tile_bounds_in(&state.tree, new_t),
            ) {
                tiles.push(TileDelta {
                    owner,
                    before: None,
                    after: Some(new_b),
                    touched_parts: Box::new([new_b]),
                    causes: Causes::default().with(Cause::Structure),
                });
            }
        }
        sort_tile_deltas(&mut tiles);
        return (
            state,
            Outcome {
                text_edits: input.pos_map.edits,
                tiles,
                containers: Vec::new(),
            },
            counters,
        );
    }

    // 2. Empty post-edit document fast path (`""`).
    let new_doc_len = input.new_text.len_bytes();
    if new_doc_len == 0 {
        let mut counters = Counters {
            ran_to_eof: true,
            ..Counters::default()
        };
        let mut tiles = Vec::new();
        for old_t in 0..input.prior.tree.tile_count() {
            if let (Some(owner), Some(old_b)) = (
                tile_owner_in(&input.prior.tree, old_t),
                tile_bounds_in(&input.prior.tree, old_t),
            ) {
                let mut causes = Causes::default().with(Cause::Structure);
                if edits_meet_bounds(&input.pos_map.edits, Some(old_b), None) {
                    causes = causes.with(Cause::Text);
                }
                tiles.push(TileDelta {
                    owner,
                    before: Some(old_b),
                    after: None,
                    touched_parts: Box::new([]),
                    causes,
                });
            }
        }
        counters.index_updates += input.prior.tree.piece_count();
        let state = DriverState {
            text: input.new_text,
            tree: TileTree::default(),
            relations: RelationIndex::default(),
            doc_span_end: 0,
            defs_epoch: 0,
            _sealed: (),
        };
        return (
            state,
            Outcome {
                text_edits: input.pos_map.edits,
                tiles,
                containers: Vec::new(),
            },
            counters,
        );
    }

    // 3. Previously empty document (`prior.tree.piece_count() == 0`) fast path.
    if input.prior.tree.piece_count() == 0 {
        let (state, counters) = rebuild_all_on_text(
            input.new_text,
            doc_span_end,
            input.new_profile,
            RelationIndex::default(),
            ids,
            switches,
        );
        let mut tiles = Vec::new();
        for new_t in 0..state.tree.tile_count() {
            if let (Some(owner), Some(new_b)) = (
                tile_owner_in(&state.tree, new_t),
                tile_bounds_in(&state.tree, new_t),
            ) {
                let mut causes = Causes::default().with(Cause::Structure);
                if edits_meet_bounds(&input.pos_map.edits, None, Some(new_b)) {
                    causes = causes.with(Cause::Text);
                }
                tiles.push(TileDelta {
                    owner,
                    before: None,
                    after: Some(new_b),
                    touched_parts: Box::new([new_b]),
                    causes,
                });
            }
        }
        return (
            state,
            Outcome {
                text_edits: input.pos_map.edits,
                tiles,
                containers: Vec::new(),
            },
            counters,
        );
    }

    // 4. Incremental multi-window rescan across `input.pos_map.edits` (`O(K log B + |Δpieces|)`)!
    let mut counters = Counters::default();
    let prior_doc_len = input.prior.text.len_bytes();
    let table = input.new_profile.phase_table();
    let edit_n = input.pos_map.edits.len();
    let mut relations = input.prior.relations.clone();
    let mut reach_stale_owners: Vec<OwnerId> = Vec::new();
    let mut pre_old_splices: Vec<Range<usize>> = Vec::new();
    let mut pre_work_splices: Vec<Range<usize>> = Vec::new();
    let work_prior_tree = unfold_edited_veils(
        input.prior,
        &input.pos_map.edits,
        &mut relations,
        &mut reach_stale_owners,
        &mut pre_old_splices,
        &mut pre_work_splices,
    );

    let prior_tree = work_prior_tree.as_ref().unwrap_or(&input.prior.tree);
    let prior_count = prior_tree.piece_count();

    let mut closer_mask = input
        .new_text
        .affected_lines_closer_mask(&input.pos_map.edits);
    for edit in &input.pos_map.edits {
        closer_mask = closer_mask.union(input.prior.text.closer_mask(edit.old_range));
    }

    let (edit_starts, edit_pre_reach) = compute_edit_start_pieces(
        &input,
        prior_tree,
        table,
        closer_mask,
        &mut reach_stale_owners,
        &mut counters,
    );

    let pos_map_ref = &input.pos_map;
    let mut wins: Vec<SpliceWin> = Vec::new();
    let mut cur_e = 0usize;
    let mut scan_bufs = DriverScanBufs::default();

    while cur_e < edit_n {
        let mut win_edit_old_lo = input.pos_map.edits[cur_e].old_range.start;
        let mut w_start_old = edit_starts[cur_e];
        let init_w_start_old = w_start_old;
        let mut trimmed_hits: Vec<(usize, usize)> = Vec::new();
        let (mut w_start_old_pos, w_start_rec) =
            prior_tree.piece_at(w_start_old).expect("valid start_old");
        let mut new_scan_start = if cur_e == 0 {
            if w_start_old_pos <= input.pos_map.edits[0].old_range.start {
                w_start_old_pos
            } else {
                w_start_old = 0;
                w_start_old_pos = 0;
                0
            }
        } else {
            input.pos_map.start_now(w_start_old_pos)
        };
        let mut entry = if w_start_old == 0 {
            CheckpointState::doc_start(input.new_profile.id())
        } else {
            w_start_rec.entry_state().clone()
        };

        let mut last_e = cur_e;
        while last_e + 1 < edit_n && edit_starts[last_e + 1] <= w_start_old {
            last_e += 1;
        }

        let mut new_pos = new_scan_start;
        let mut scanned_skels: Vec<(usize, Arc<BlockPieceSkeleton>)> = Vec::new();
        let mut w_stop_old = prior_count;

        while new_pos < new_doc_len {
            while last_e + 1 < edit_n {
                let next_s_pos = prior_tree
                    .piece_at(edit_starts[last_e + 1])
                    .map_or(prior_doc_len, |(p, _)| p);
                if next_s_pos < input.pos_map.edits[last_e].old_range.end {
                    last_e += 1;
                    continue;
                }
                let next_new_ceil = input.pos_map.start_now(next_s_pos);
                if new_pos >= next_new_ceil {
                    last_e += 1;
                } else {
                    break;
                }
            }

            let cur_req_end = input.pos_map.edits[last_e]
                .new_range
                .end
                .max(new_scan_start + 1)
                .min(new_doc_len);
            let cur_old_floor = input.pos_map.edits[last_e].old_range.end;
            let next_old_ceil = if last_e + 1 < edit_n {
                prior_tree
                    .piece_at(edit_starts[last_e + 1])
                    .map_or(prior_doc_len, |(p, _)| p)
            } else {
                prior_doc_len
            };

            let container_hook = |probe_new_pos: usize,
                                  containers: &[ElemState]|
             -> Option<usize> {
                if probe_new_pos < cur_req_end {
                    return None;
                }
                let old_q = pos_map_ref.new_to_old(probe_new_pos, Side::Right);
                if old_q < cur_old_floor || old_q >= next_old_ceil {
                    return None;
                }
                let (p_idx, p_pos, _) = prior_tree.piece_at_byte(old_q)?;
                if p_pos != old_q {
                    return None;
                }
                let old_run_end = prior_tree.container_run_end(p_idx, containers, prior_doc_len)?;
                let clamped_old = old_run_end.min(next_old_ceil);
                (clamped_old > old_q).then(|| pos_map_ref.old_to_new(clamped_old, Side::Left))
            };

            let prior_cut_hook = |lo_win: usize, hi_win: usize| -> Option<usize> {
                if switches.no_reuse {
                    return None;
                }
                if cur_e == last_e && lo_win < win_edit_old_lo {
                    let pre_hi = hi_win.min(win_edit_old_lo);
                    if lo_win < pre_hi {
                        if let Some((p_idx, p_pos, p_rec)) = prior_tree.piece_at_byte(lo_win) {
                            let (cand_idx, cand_old) = if p_pos >= lo_win {
                                (p_idx, p_pos)
                            } else {
                                (p_idx + 1, p_pos + p_rec.piece_bytes())
                            };
                            if cand_old >= lo_win && cand_old < pre_hi {
                                if let Some(cand_rec) = prior_tree.piece_item(cand_idx) {
                                    if !cand_rec.entry_state().ends_line() {
                                        return Some(cand_old);
                                    }
                                }
                            }
                        }
                    }
                }
                let lo = lo_win.max(cur_req_end);
                if lo >= hi_win {
                    return None;
                }
                let old_lo = pos_map_ref.new_to_old(lo, Side::Right);
                if old_lo < cur_old_floor || old_lo >= next_old_ceil {
                    return None;
                }
                let (p_idx, p_pos, p_rec) = prior_tree.piece_at_byte(old_lo)?;
                let (cand_idx, cand_old) = if p_pos >= old_lo {
                    (p_idx, p_pos)
                } else {
                    (p_idx + 1, p_pos + p_rec.piece_bytes())
                };
                if cand_old < cur_old_floor || cand_old >= next_old_ceil {
                    return None;
                }
                let cand_rec = prior_tree.piece_item(cand_idx)?;
                if cand_rec.entry_state().ends_line() {
                    return None;
                }
                let cand_new = pos_map_ref.old_to_new(cand_old, Side::Right);
                (cand_new >= lo && cand_new < hi_win).then_some(cand_new)
            };

            let skel = {
                let prose_ctx_hook = |upto: usize| -> (Vec<Bounds>, Vec<Bounds>) {
                    collect_open_prose_ctx(
                        &input.new_text,
                        Some((prior_tree, w_start_old)),
                        &scanned_skels,
                        upto,
                    )
                };
                let scan_hooks = PieceScanHooks {
                    container_run_end: Some(&container_hook),
                    prior_cut: Some(&prior_cut_hook),
                    prior_prose_ctx: Some(&prose_ctx_hook),
                };
                scan_bufs.scan_one_piece(
                    (&input.new_text, input.new_profile),
                    new_pos,
                    &entry,
                    switches,
                    scan_hooks,
                    &mut counters,
                )
            };
            if let Some((
                _,
                FlowKind::RawLeaf {
                    closer_mask: cm, ..
                },
            )) = entry.leaf
            {
                let entry_d = entry.container_depth();
                if cm != 0
                    && entry_d > 0
                    && (skel.held_depth < entry_d || skel.exit_state.container_depth() < entry_d)
                {
                    let closer_hits =
                        prior_tree.collect_eof_closer_pieces(w_start_old, CloserMask(cm));
                    if let Some(&first_hit) = closer_hits.first() {
                        if first_hit < w_start_old {
                            let mut rewind_idx = first_hit;
                            while wins.last().is_some_and(|pw| rewind_idx < pw.stop_old) {
                                if let Some(pw) = wins.pop() {
                                    rewind_idx = rewind_idx.min(pw.start_old);
                                    win_edit_old_lo = win_edit_old_lo.min(pw.edit_old_lo);
                                }
                            }
                            if wins.is_empty() {
                                win_edit_old_lo = input.pos_map.edits[0].old_range.start;
                            }
                            if let Some((r_pos, r_rec)) = prior_tree.piece_at(rewind_idx) {
                                w_start_old = rewind_idx;
                                w_start_old_pos = r_pos;
                                new_scan_start = input.pos_map.start_now(r_pos);
                                entry = if w_start_old == 0 {
                                    CheckpointState::doc_start(input.new_profile.id())
                                } else {
                                    r_rec.entry_state().clone()
                                };
                                scanned_skels.clear();
                                new_pos = new_scan_start;
                                continue;
                            }
                        }
                    }
                }
            }
            let step = skel.piece_bytes.max(1);
            let piece_start = new_pos;
            entry = skel.exit_state.clone();
            scanned_skels.push((piece_start, Arc::new(skel)));
            new_pos += step;

            while last_e + 1 < edit_n {
                let next_s_pos = prior_tree
                    .piece_at(edit_starts[last_e + 1])
                    .map_or(prior_doc_len, |(p, _)| p);
                if next_s_pos < input.pos_map.edits[last_e].old_range.end {
                    last_e += 1;
                    continue;
                }
                let next_new_ceil = input.pos_map.start_now(next_s_pos);
                if new_pos >= next_new_ceil {
                    last_e += 1;
                } else {
                    break;
                }
            }

            let post_req_end = input.pos_map.edits[last_e]
                .new_range
                .end
                .max(new_scan_start + 1)
                .min(new_doc_len);
            let post_old_floor = input.pos_map.edits[last_e].old_range.end;
            let post_old_ceil = if last_e + 1 < edit_n {
                prior_tree
                    .piece_at(edit_starts[last_e + 1])
                    .map_or(prior_doc_len, |(p, _)| p)
            } else {
                prior_doc_len
            };

            if !switches.no_reuse && new_pos >= post_req_end && new_pos < new_doc_len {
                let old_cand = input.pos_map.new_to_old(new_pos, Side::Right);
                if old_cand >= post_old_floor && old_cand < post_old_ceil {
                    if let Some((cand_idx, cand_pos, cand_rec)) = prior_tree.piece_at_byte(old_cand)
                    {
                        let valid_ceil = last_e + 1 >= edit_n || cand_idx < edit_starts[last_e + 1];
                        let ignore_doc_start = !entry.at_doc_start
                            && (cand_idx != 0 || !prior_tree.has_doc_metadata(table));
                        let tail_sidecar_open = entry.in_prose_body
                            && prior_tree
                                .peer_group_around(
                                    table,
                                    cand_idx,
                                    entry.container_depth(),
                                    prior_doc_len,
                                )
                                .is_some_and(|prose_sc| {
                                    let cl_p = prose_sc.end_piece.saturating_sub(1);
                                    cl_p >= cand_idx
                                        && prior_tree.piece_item(cl_p).is_some_and(|cl_rec| {
                                            cl_rec.seam.byte_mask.overlaps(table.tail_end_mask())
                                                && cl_rec.skeleton.block_tape.iter().any(|r| {
                                                    matches!(r.tag, RecTag::ENTER | RecTag::EXIT)
                                                        && (r.flag & EXIT_FOLDED) != 0
                                                })
                                        })
                                });
                        if valid_ceil
                            && !tail_sidecar_open
                            && cand_idx >= w_start_old
                            && cand_pos == old_cand
                            && checkpoints_match_for_reuse(
                                &entry,
                                cand_rec.entry_state(),
                                ignore_doc_start,
                            )
                        {
                            w_stop_old = cand_idx;
                            break;
                        }
                    }
                }
            }
        }

        if new_pos >= new_doc_len {
            counters.ran_to_eof = true;
            w_stop_old = prior_count;
            last_e = edit_n.saturating_sub(1);
        }

        // Trim unchanged rewound prefix/suffix pieces outside `input.pos_map.edits` so untouched
        // `PieceRecord`s and persistent `TileTree` shards are preserved directly.
        if !switches.no_reuse {
            while !scanned_skels.is_empty() && w_start_old < w_stop_old {
                let (head_new_start, ref new_sk) = scanned_skels[0];
                let Some(old_rec) = prior_tree.piece_item(w_start_old) else {
                    break;
                };
                let old_b = Bounds::new(w_start_old_pos, w_start_old_pos + old_rec.piece_bytes());
                let new_b = Bounds::new(head_new_start, head_new_start + new_sk.piece_bytes);
                let ignore_ds = !new_sk.entry_state.at_doc_start
                    && (w_start_old != 0 || !prior_tree.has_doc_metadata(table));
                let is_soft_raw_blank = matches!(
                    old_rec.entry_state().leaf,
                    Some((
                        _,
                        FlowKind::RawLeaf {
                            concrete: false,
                            ..
                        }
                    ))
                ) && (old_rec.skeleton.scope.blocks == 0
                    || !old_rec.skeleton.block_tape.iter().any(|tr| {
                        (tr.tag == RecTag::CONTENT && tr.flag != 2) || tr.tag == RecTag::LITERAL
                    }));
                if is_soft_raw_blank
                    || edits_meet_bounds(&input.pos_map.edits, Some(old_b), Some(new_b))
                    || head_new_start != input.pos_map.start_now(old_b.start)
                    || !same_block_skeleton(
                        new_sk,
                        &old_rec.skeleton,
                        ignore_ds,
                        head_new_start == old_b.start,
                    )
                {
                    break;
                }
                if old_rec.read_ahead_bytes > 0 {
                    let r_end = old_b.end + old_rec.read_ahead_bytes;
                    trimmed_hits.push((w_start_old, r_end));
                    if r_end >= win_edit_old_lo {
                        reach_stale_owners.push(old_rec.owner_id);
                    }
                }
                scanned_skels.remove(0);
                w_start_old += 1;
                w_start_old_pos = old_b.end;
            }

            let mut stop_old_pos = w_start_old_pos;
            for idx in w_start_old..w_stop_old {
                if let Some(r) = prior_tree.piece_item(idx) {
                    stop_old_pos += r.piece_bytes();
                }
            }
            while !scanned_skels.is_empty() && w_start_old < w_stop_old {
                let &(new_last_s, ref new_last_sk) = scanned_skels.last().expect("non-vacant");
                let Some(old_last_rec) = prior_tree.piece_item(w_stop_old - 1) else {
                    break;
                };
                let old_last_b = Bounds::new(
                    stop_old_pos.saturating_sub(old_last_rec.piece_bytes()),
                    stop_old_pos,
                );
                let new_last_b = Bounds::new(new_last_s, new_last_s + new_last_sk.piece_bytes);
                let ignore_ds = !new_last_sk.entry_state.at_doc_start
                    && (w_stop_old != 1 || !prior_tree.has_doc_metadata(table));
                if edits_meet_bounds(&input.pos_map.edits, Some(old_last_b), Some(new_last_b))
                    || new_last_s != input.pos_map.start_now(old_last_b.start)
                    || !same_block_skeleton(
                        new_last_sk,
                        &old_last_rec.skeleton,
                        ignore_ds,
                        new_last_s == old_last_b.start,
                    )
                {
                    break;
                }
                scanned_skels.pop();
                w_stop_old -= 1;
                stop_old_pos = old_last_b.start;
            }
        }

        let (checked_p, checked_floor, ref cached_hits) = edit_pre_reach[cur_e];
        let pre_reach = (init_w_start_old == checked_p && w_start_old >= checked_p)
            .then(|| (checked_p, checked_floor, cached_hits.clone(), trimmed_hits));
        wins.push(SpliceWin {
            start_old: w_start_old,
            stop_old: w_stop_old,
            start_old_pos: w_start_old_pos,
            edit_old_lo: win_edit_old_lo,
            scanned: scanned_skels,
            pre_reach,
        });
        cur_e = last_e + 1;
    }

    // 5. Reconcile `OwnerId`s, `HostId`s, `OrderKey`s, and `RelationIndex` across each `SpliceWin`!
    let mut tree_for_orders = prior_tree.clone();
    let mut removed_owners: Vec<OwnerId> = Vec::new();
    let mut added_defs: Vec<(OwnerId, OrderKey, Vec<DefRecord>)> = Vec::new();
    let mut old_splices: Vec<Range<usize>> = Vec::with_capacity(wins.len());
    let mut new_splices: Vec<Range<usize>> = Vec::with_capacity(wins.len());
    let mut win_old_ends: Vec<usize> = Vec::with_capacity(wins.len());
    let mut replaced_old_total = 0usize;
    let mut added_total = 0usize;

    let mut clean_host_pieces: BTreeSet<usize> = BTreeSet::new();
    let mut kept_delim_close_owners: BTreeMap<OwnerId, usize> = BTreeMap::new();
    let mut assemble_buf = AssembleBuf::default();

    for w in &mut wins {
        let cur_start = (w.start_old + added_total) - replaced_old_total;
        let cur_stop = (w.stop_old + added_total) - replaced_old_total;
        replaced_old_total += w.stop_old.saturating_sub(w.start_old);
        let mut old_at_moved_start: BTreeMap<usize, Vec<(usize, Arc<PieceRecord>)>> =
            BTreeMap::new();
        let mut old_in_window: Vec<(usize, Arc<PieceRecord>)> =
            Vec::with_capacity(w.stop_old.saturating_sub(w.start_old));
        let mut cur_old_pos = w.start_old_pos;

        for old_idx in w.start_old..w.stop_old {
            if let Some(old_rec) = prior_tree.piece_item(old_idx) {
                let old_b = Bounds::new(cur_old_pos, cur_old_pos + old_rec.piece_bytes());
                cur_old_pos = old_b.end;
                let met_edit = edits_meet_bounds(&input.pos_map.edits, Some(old_b), None);
                if !met_edit {
                    let moved_s = input.pos_map.start_now(old_b.start);
                    old_at_moved_start
                        .entry(moved_s)
                        .or_default()
                        .push((old_b.start, Arc::clone(old_rec)));
                }
                old_in_window.push((old_b.start, Arc::clone(old_rec)));
            }
        }
        win_old_ends.push(cur_old_pos);

        let mut taken_owners: BTreeSet<OwnerId> = BTreeSet::new();
        let mut bound_prior: Vec<Option<(usize, Arc<PieceRecord>)>> = vec![None; w.scanned.len()];

        for (i, &(p_start, ref sk)) in w.scanned.iter().enumerate() {
            let p_end = p_start + sk.piece_bytes;
            let met_new = edits_meet_bounds(
                &input.pos_map.edits,
                None,
                Some(Bounds::new(p_start, p_end)),
            );
            if !met_new {
                if let Some(list) = old_at_moved_start.get_mut(&p_start) {
                    if !list.is_empty() {
                        let picked = list.remove(0);
                        taken_owners.insert(picked.1.owner_id);
                        bound_prior[i] = Some(picked);
                    }
                }
            }
        }

        let mut un_cursor = 0usize;
        for slot in &mut bound_prior {
            if slot.is_none() {
                while un_cursor < old_in_window.len()
                    && taken_owners.contains(&old_in_window[un_cursor].1.owner_id)
                {
                    un_cursor += 1;
                }
                if un_cursor < old_in_window.len() {
                    let picked = (
                        old_in_window[un_cursor].0,
                        Arc::clone(&old_in_window[un_cursor].1),
                    );
                    taken_owners.insert(picked.1.owner_id);
                    *slot = Some(picked);
                    un_cursor += 1;
                }
            }
        }

        for old_idx in w.start_old..w.stop_old {
            if let Some(old_rec) = prior_tree.piece_item(old_idx) {
                retire_piece_record(
                    old_rec,
                    taken_owners.contains(&old_rec.owner_id),
                    &mut relations,
                    &mut removed_owners,
                    &mut reach_stale_owners,
                );
            }
        }

        let scanned_items = std::mem::take(&mut w.scanned);
        let (next_tree, new_orders) = tree_for_orders.allocate_orders_with_re_space(
            cur_start..cur_stop,
            scanned_items.len(),
            &mut relations,
        );
        tree_for_orders = next_tree;

        let blank_cache = Arc::new(PieceInlineCache::default());
        let mut cur_row_cells = tree_for_orders.cells_before(cur_start);
        let mut new_pieces: Vec<Arc<PieceRecord>> = Vec::with_capacity(scanned_items.len());
        for ((i, (new_p_start, skel)), ord) in scanned_items.into_iter().enumerate().zip(new_orders)
        {
            let piece_base_cells = if !skel.entry_state.mid_row() || skel.row_fresh {
                0
            } else {
                cur_row_cells
            };
            cur_row_cells = piece_base_cells + skel.row_cells;
            let prior_opt = bound_prior[i].take();
            let owner = prior_opt
                .as_ref()
                .map_or_else(|| ids.alloc_owner(), |(_, p)| p.owner_id);
            relations.put_owner_order(owner, ord);
            if !skel.defs.is_empty() {
                added_defs.push((owner, ord, skel.defs.to_vec()));
            }

            let mut all_slots_clean = !skel.host_slots.is_empty() && !switches.no_reuse;
            let hosts = if let Some((old_p_start, ref p_rec)) = prior_opt {
                let same_host_links = !skel.host_slots.is_empty()
                    && p_rec.hosts.len() == skel.host_slots.len()
                    && p_rec
                        .hosts
                        .iter()
                        .zip(skel.host_slots.iter())
                        .all(|(oh, ns)| {
                            oh.slot.linked_prev == ns.linked_prev
                                && oh.slot.linked_next == ns.linked_next
                                && oh.slot.host_delim == ns.host_delim
                                && oh.slot.trim_outer_ws == ns.trim_outer_ws
                        });
                if same_host_links {
                    kept_delim_close_owners.insert(owner, cur_start + i);
                }
                let same_piece_text = p_rec.skeleton.piece_bytes == skel.piece_bytes
                    && p_rec.skeleton.text_hash == skel.text_hash;
                let same_start = new_p_start == input.pos_map.start_now(old_p_start);
                for extra_h in p_rec.hosts.iter().skip(skel.host_slots.len()) {
                    relations.withdraw_host(extra_h.host_id);
                }
                let mut h_vec = Vec::with_capacity(skel.host_slots.len());
                for (si, slot) in skel.host_slots.iter().enumerate() {
                    let rel_len = slot.rel_bounds.end.saturating_sub(slot.rel_bounds.start);
                    let slot_live = skel.slot_is_live(table, piece_base_cells, si);
                    if let Some(old_h) = p_rec.hosts.get(si) {
                        relations.update_host_order(old_h.host_id, &ord);
                        let new_hb = Bounds::new(
                            new_p_start + slot.rel_bounds.start,
                            new_p_start + slot.rel_bounds.end,
                        );
                        let old_hb = Bounds::new(
                            old_p_start + old_h.slot.rel_bounds.start,
                            old_p_start + old_h.slot.rel_bounds.end,
                        );
                        let same_slot_shape = old_h.slot.rel_bounds == slot.rel_bounds
                            && old_h.slot.rel_holes == slot.rel_holes
                            && old_h.slot.host_delim == slot.host_delim
                            && old_h.slot.trim_outer_ws == slot.trim_outer_ws;
                        let same_slot_span = slot_live
                            && same_start
                            && !slot.linked_prev
                            && !slot.linked_next
                            && !old_h.slot.linked_prev
                            && !old_h.slot.linked_next
                            && same_slot_shape
                            && !old_h.cache.was_pruned
                            && old_h.cache.lex.rel_max_read_to <= rel_len
                            && !edits_meet_bounds(&input.pos_map.edits, Some(old_hb), Some(new_hb));
                        let same_local_slot = slot_live
                            && same_piece_text
                            && !old_h.cache.was_pruned
                            && same_slot_shape;
                        let cache = if same_local_slot || same_slot_span {
                            if !same_slot_span {
                                all_slots_clean = false;
                            }
                            Arc::clone(&old_h.cache)
                        } else {
                            all_slots_clean = false;
                            init_slot_cache(
                                (&input.new_text, table, new_doc_len),
                                (new_p_start, &skel),
                                (slot, slot_live),
                                &blank_cache,
                            )
                            .0
                        };
                        h_vec.push(PieceHostSlot {
                            host_id: old_h.host_id,
                            slot: slot.clone(),
                            cache,
                        });
                    } else {
                        all_slots_clean = false;
                        h_vec.push(PieceHostSlot {
                            host_id: ids.alloc_host(),
                            slot: slot.clone(),
                            cache: init_slot_cache(
                                (&input.new_text, table, new_doc_len),
                                (new_p_start, &skel),
                                (slot, slot_live),
                                &blank_cache,
                            )
                            .0,
                        });
                    }
                }
                h_vec.into_boxed_slice()
            } else {
                all_slots_clean = false;
                init_initial_hosts(
                    (&input.new_text, table, new_doc_len),
                    (new_p_start, &skel, piece_base_cells),
                    ids,
                    &blank_cache,
                    None,
                )
                .0
            };

            if all_slots_clean {
                clean_host_pieces.insert(cur_start + i);
            }
            new_pieces.push(Arc::new(PieceRecord::assemble_with_buf(
                owner,
                ord,
                skel,
                hosts,
                &mut assemble_buf,
            )));
        }

        let cur_end = cur_start + new_pieces.len();
        added_total += cur_end - cur_start;
        tree_for_orders = tree_for_orders.splice(cur_start..cur_stop, &new_pieces);
        old_splices.push(w.start_old..w.stop_old);
        new_splices.push(cur_start..cur_end);
    }

    counters.reused_blocks = prior_count.saturating_sub(replaced_old_total);

    let in_new_wins = |p_idx: usize| {
        new_splices.iter().any(|r| r.contains(&p_idx)) && !clean_host_pieces.contains(&p_idx)
    };

    // Update definitions in `relations` and collect remote hosts whose probed `DefKey` changed presence!
    let idx_out = if !removed_owners.is_empty() || !added_defs.is_empty() {
        relations.update_batch(&removed_owners, &added_defs)
    } else {
        crate::session::index::IndexOutcome::default()
    };
    counters.semantic_key_count += idx_out.touched_key_count;
    counters.index_updates += idx_out.mutation_count;

    let mut remote_presence_pieces: BTreeSet<usize> = BTreeSet::new();
    let mut remote_value_pieces: BTreeSet<usize> = BTreeSet::new();

    for hid in &idx_out.presence_hosts {
        if let Some(&ord) = relations.host_order_key(*hid) {
            if let Some((p_idx, _, p_rec)) = tree_for_orders.piece_at_order_key(ord) {
                if p_rec.order_key == ord && p_rec.folded_veil.is_none() && !in_new_wins(p_idx) {
                    remote_presence_pieces.insert(p_idx);
                }
            }
        }
    }
    for hid in &idx_out.value_hosts {
        if let Some(&ord) = relations.host_order_key(*hid) {
            if let Some((p_idx, _, p_rec)) = tree_for_orders.piece_at_order_key(ord) {
                if p_rec.order_key == ord && p_rec.folded_veil.is_none() {
                    remote_value_pieces.insert(p_idx);
                }
            }
        }
    }
    counters.remote_hosts = remote_presence_pieces.len();

    let mut stale_block_pieces: BTreeSet<usize> = BTreeSet::new();
    let mut partner_owners: Vec<OwnerId> = Vec::new();

    for (wi, w) in wins.iter().enumerate() {
        let new_sp = &new_splices[wi];
        let old_end_pos = win_old_ends[wi];
        for p in new_sp.clone() {
            if !clean_host_pieces.contains(&p) {
                stale_block_pieces.insert(p);
            }
        }
        if w.start_old > 0 && new_sp.start > 0 {
            if let Some(prev_rec) = prior_tree.piece_item(w.start_old - 1) {
                let prev_linked_next = prev_rec.hosts.last().is_some_and(|h| h.slot.linked_next);
                let was_linked_prev = prior_tree
                    .piece_item(w.start_old)
                    .and_then(|r| r.hosts.first())
                    .is_some_and(|h| h.slot.linked_prev);
                let now_linked_prev = tree_for_orders
                    .piece_item(new_sp.start)
                    .and_then(|r| r.hosts.first())
                    .is_some_and(|h| h.slot.linked_prev);
                if prev_rec.hosts.iter().any(|h| h.cache.fused_next)
                    || (prev_linked_next && was_linked_prev != now_linked_prev)
                {
                    stale_block_pieces.insert(new_sp.start - 1);
                }
            }
        }
        if w.stop_old < prior_count && new_sp.end < tree_for_orders.piece_count() {
            if w.stop_old > w.start_old {
                if let Some(prev_rec) = prior_tree.piece_item(w.stop_old - 1) {
                    if prev_rec.hosts.iter().any(|h| h.cache.fused_next) {
                        stale_block_pieces.insert(new_sp.end);
                    }
                }
            }
            if let Some(stop_rec) = prior_tree.piece_item(w.stop_old) {
                let still_linked_prev = new_sp.end > 0
                    && tree_for_orders
                        .piece_item(new_sp.end - 1)
                        .is_some_and(|prev| {
                            prev.hosts.last().is_some_and(|ph| ph.slot.linked_next)
                        });
                if stop_rec.hosts.iter().any(|h| {
                    ((h.cache.inline_closes > 0
                        || h.slot.linked_prev
                        || h.cache.lex.is_veiled_middle)
                        && !still_linked_prev)
                        || !h.cache.lex.lead_veiled_events.is_empty()
                }) {
                    stale_block_pieces.insert(new_sp.end);
                }
            }
        }

        let mut wake_old_rec = |rec_pos: usize, old_rec: &PieceRecord, wake_self: bool| {
            if wake_self {
                partner_owners.push(old_rec.owner_id);
            }
            let kept_new_p = (!wake_self)
                .then(|| kept_delim_close_owners.get(&old_rec.owner_id).copied())
                .flatten()
                .filter(|&np| !clean_host_pieces.contains(&np));
            for (si, old_h) in old_rec.hosts.iter().enumerate() {
                let will_reconcile_in_chain = kept_new_p.is_some_and(|new_p| {
                    tree_for_orders.chain_span_of(new_p, si).is_some_and(|cs| {
                        cs.len() > 1
                            && tree_for_orders.piece_item(cs.start).is_none_or(|lo_rec| {
                                let lo_s = if cs.start == new_p {
                                    si
                                } else {
                                    lo_rec.skeleton.host_slots.len().saturating_sub(1)
                                };
                                lo_rec.host_is_live(
                                    table,
                                    tree_for_orders.cells_before(cs.start),
                                    lo_s,
                                )
                            })
                    })
                });
                let c_ref = &old_h.cache;
                let lx = &c_ref.lex;
                if !wake_self && lx.veiled_to_rel > lx.piece_len && w.stop_old < prior_count {
                    let old_veil_end = (rec_pos + old_h.slot.rel_bounds.start + lx.veiled_to_rel)
                        .min(prior_doc_len);
                    if old_veil_end > old_end_pos && new_doc_len > 0 {
                        let new_veil_pos = input
                            .pos_map
                            .old_to_new(old_veil_end.saturating_sub(1), Side::Left)
                            .min(new_doc_len - 1);
                        if let Some((new_end_p, _, _)) = tree_for_orders.piece_at_byte(new_veil_pos)
                        {
                            if new_end_p >= new_sp.end {
                                stale_block_pieces.insert(new_end_p);
                            }
                        }
                    }
                }
                partner_owners.extend(
                    [lx.veil_source_owner, lx.veiled_owner, lx.veiled_end_owner]
                        .into_iter()
                        .flatten(),
                );
                partner_owners.extend(lx.cross_forced_mark_owners.iter().copied());
                partner_owners.extend(lx.forced_mark_source_owners.iter().copied());
                for &(_, fo, _, _) in &lx.veiled_peers {
                    partner_owners.push(fo);
                }
                for co in &c_ref.cross_bra_opens {
                    partner_owners.push(co.close_owner);
                    if let Some(eo) = co.end_owner {
                        partner_owners.push(eo);
                    }
                }
                for &(_, co) in &c_ref.cross_bra_unres {
                    partner_owners.push(co);
                }
                for &(_, co) in &c_ref.cross_bra_unclosed {
                    partner_owners.push(co);
                }
                for cb in &lx.cross_closes {
                    partner_owners.push(cb.open_owner);
                }
                for &(oo, _) in &lx.cross_unres_aims {
                    partner_owners.push(oo);
                }
                for &(oo, _) in &lx.cross_unclosed_aims {
                    partner_owners.push(oo);
                }
                for u_item in &c_ref.delim_uses {
                    if u_item.is_open || !will_reconcile_in_chain {
                        if let Some((fo, _, _)) = u_item.far_peer {
                            partner_owners.push(fo);
                        }
                    }
                }
                if !will_reconcile_in_chain {
                    for &(_, _, oo, _) in &c_ref.cross_delim_closes {
                        partner_owners.push(oo);
                    }
                }
                for cp in &c_ref.cross_peers {
                    if cp.is_open
                        || !will_reconcile_in_chain
                        || !matches!(cp.pair_id, crate::kernel::inline::CrossPairId::Delim { .. })
                    {
                        partner_owners.push(cp.far_owner);
                    }
                }
            }
        };

        let pre_hits: Vec<usize> = match w.pre_reach {
            Some((checked_p, checked_floor, ref cached_hits, ref trimmed_hits))
                if w.start_old >= checked_p && w.start_old_pos >= checked_floor =>
            {
                cached_hits
                    .iter()
                    .chain(trimmed_hits.iter())
                    .filter(|&&(idx, r_end)| idx < w.start_old && r_end >= w.start_old_pos)
                    .map(|&(idx, _)| idx)
                    .collect()
            }
            _ => {
                let (hits, pre_steps) =
                    prior_tree.reach_pieces_before(w.start_old, w.start_old_pos);
                counters.tree_steps += pre_steps;
                hits
            }
        };
        for pre_idx in pre_hits {
            if let Some((pre_pos, pre_rec)) = prior_tree.piece_at(pre_idx) {
                let r_end = pre_pos + pre_rec.piece_bytes() + pre_rec.read_ahead_bytes;
                if (wi == 0 || pre_idx >= wins[wi - 1].stop_old)
                    && r_end < w.edit_old_lo
                    && w.start_old < w.stop_old
                    && !new_sp.is_empty()
                {
                    let span_len = r_end.saturating_sub(w.start_old_pos);
                    let prefix_kept = !pre_rec.hosts.iter().any(|h| h.cache.lex.exhausted_to_end)
                        && prior_tree
                            .piece_item(w.start_old)
                            .zip(tree_for_orders.piece_item(new_sp.start))
                            .is_some_and(|(old_first, new_first)| {
                                old_first.hosts.first().is_some_and(|oh| {
                                    oh.slot.linked_prev
                                        && oh.slot.rel_bounds.start == 0
                                        && span_len < oh.slot.rel_bounds.end
                                }) && new_first.hosts.first().is_some_and(|nh| {
                                    nh.slot.linked_prev
                                        && nh.slot.rel_bounds.start == 0
                                        && span_len < nh.slot.rel_bounds.end
                                }) && !old_first
                                    .skeleton
                                    .rel_holes
                                    .iter()
                                    .any(|h| h.start <= span_len)
                                    && !new_first
                                        .skeleton
                                        .rel_holes
                                        .iter()
                                        .any(|h| h.start <= span_len)
                            });
                    if prefix_kept {
                        continue;
                    }
                }
                wake_old_rec(pre_pos, pre_rec, true);
            }
        }

        let mut had_cross_email = false;
        let mut old_piece_pos = w.start_old_pos;
        for old_idx in w.start_old..w.stop_old {
            if let Some(old_rec) = prior_tree.piece_item(old_idx) {
                if old_rec.hosts.iter().any(|h| h.cache.in_cross_email) {
                    had_cross_email = true;
                }
                wake_old_rec(old_piece_pos, old_rec, false);
                old_piece_pos += old_rec.piece_bytes();
            }
        }
        if had_cross_email {
            if w.start_old > 0 {
                if let Some(prev_rec) = prior_tree.piece_item(w.start_old - 1) {
                    partner_owners.push(prev_rec.owner_id);
                }
            }
            if w.stop_old < prior_count {
                if let Some(next_rec) = prior_tree.piece_item(w.stop_old) {
                    partner_owners.push(next_rec.owner_id);
                }
            }
        }
    }

    partner_owners.extend(reach_stale_owners);
    if !partner_owners.is_empty() {
        partner_owners.sort_unstable();
        partner_owners.dedup();
        for partner in partner_owners {
            if let Some(&ord) = relations.owner_order(partner) {
                if let Some((p_idx, _, p_rec)) = tree_for_orders.piece_at_order_key(ord) {
                    if p_rec.owner_id == partner && !in_new_wins(p_idx) {
                        stale_block_pieces.insert(p_idx);
                    }
                }
            }
        }
    }

    wake_row_cutoff_pieces(
        table,
        &tree_for_orders,
        &new_splices,
        &mut stale_block_pieces,
    );

    let has_def_edits = idx_out.touched_key_count > 0;
    let cur_defs_epoch = input
        .prior
        .defs_epoch
        .wrapping_add(u64::from(has_def_edits));
    let init_remote = remote_presence_pieces.clone();
    let prior_splices =
        (!old_splices.is_empty()).then_some((prior_tree, &mut old_splices, &mut new_splices));

    let inline_updated = run_stale_inline_hosts(
        (&input.new_text, table),
        (&mut tree_for_orders, &mut relations),
        (ids, cur_defs_epoch),
        (&stale_block_pieces, &init_remote),
        (
            prior_splices,
            Some((&mut remote_presence_pieces, &mut remote_value_pieces)),
        ),
        switches,
        &mut counters,
    );

    if !pre_old_splices.is_empty() {
        for (wo, wn) in old_splices.iter().zip(new_splices.iter()).rev() {
            record_tree_splice(
                &mut pre_old_splices,
                &mut pre_work_splices,
                wo.clone(),
                wn.len(),
            );
        }
        old_splices = pre_old_splices;
        new_splices = pre_work_splices;
    }

    // 6. Emit `Outcome { text_edits, tiles, containers }` in `O(log B + |Δpieces|)`!
    let outcome = build_incremental_outcome(
        input.prior,
        (&input.new_text, &tree_for_orders, &relations, doc_span_end),
        (table, &input.pos_map),
        (&old_splices, &new_splices),
        (
            &inline_updated,
            &remote_presence_pieces,
            &remote_value_pieces,
        ),
        has_def_edits,
        &mut counters,
    );

    let state = DriverState {
        text: input.new_text,
        tree: tree_for_orders,
        relations,
        doc_span_end,
        defs_epoch: cur_defs_epoch,
        _sealed: (),
    };
    (state, outcome, counters)
}

// === `O(log B + |Δpieces|)` `TileDelta` + `ContainerDelta` Builder ===

fn tile_owner_in(tree: &TileTree, tile_idx: usize) -> Option<OwnerId> {
    let tp = tree.tile_pieces(tile_idx)?;
    Some(tree.piece_item(tp.start)?.owner_id)
}

fn tile_bounds_in(tree: &TileTree, tile_idx: usize) -> Option<Bounds> {
    let tp = tree.tile_pieces(tile_idx)?;
    let (s, _) = tree.piece_at(tp.start)?;
    let (ls, lr) = tree.piece_at(tp.end - 1)?;
    Some(Bounds::new(s, ls + lr.piece_bytes()))
}

fn edits_meet_bounds(edits: &[CommittedEdit], was: Option<Bounds>, now: Option<Bounds>) -> bool {
    let meets = |a: Bounds, b: Bounds| a.start < b.end && b.start < a.end;
    edits.iter().any(|e| {
        was.is_some_and(|b| meets(e.old_range, b)) || now.is_some_and(|b| meets(e.new_range, b))
    })
}

fn sort_tile_deltas(tiles: &mut [TileDelta]) {
    tiles.sort_by_key(|t| {
        (
            t.after.map_or(usize::MAX, |b| b.start),
            t.before.map_or(usize::MAX, |b| b.start),
            t.owner.0,
        )
    });
}

#[allow(clippy::too_many_lines)]
fn build_incremental_outcome(
    prior: &DriverState,
    (new_text, new_tree, new_relations, new_doc_span_end): (
        &TextStore,
        &TileTree,
        &RelationIndex,
        usize,
    ),
    (table, pos_map): (&PhaseTable, &PositionMap),
    (old_splices, new_splices): (&[Range<usize>], &[Range<usize>]),
    (inline_updated, remote_presence, remote_value): (
        &BTreeSet<usize>,
        &BTreeSet<usize>,
        &BTreeSet<usize>,
    ),
    has_def_edits: bool,
    counters: &mut Counters,
) -> Outcome {
    let old_tree = &prior.tree;
    let mut cand_owners: BTreeSet<OwnerId> = BTreeSet::new();
    let mut cand_old_tiles: BTreeSet<usize> = BTreeSet::new();
    let mut cand_new_tiles: BTreeSet<usize> = BTreeSet::new();

    // Collect old tiles overlapping `old_splices` (and 1 neighbor tile on each side for cross-piece inline tile-border merges/splits).
    for old_sp in old_splices {
        let old_lo = old_sp.start.saturating_sub(1);
        let old_hi = (old_sp.end + 1).min(old_tree.piece_count());
        if old_lo < old_hi {
            if let (Some(t_lo), Some(t_hi)) =
                (old_tree.tile_of(old_lo), old_tree.tile_of(old_hi - 1))
            {
                cand_old_tiles.extend(t_lo..=t_hi);
            }
        }
    }

    // Collect new tiles overlapping `new_splices`, `inline_updated`, `remote_presence`, `remote_value`, and 1 neighbor!
    for new_sp in new_splices {
        let new_lo = new_sp.start.saturating_sub(1);
        let new_hi = (new_sp.end + 1).min(new_tree.piece_count());
        if new_lo < new_hi {
            if let (Some(t_lo), Some(t_hi)) =
                (new_tree.tile_of(new_lo), new_tree.tile_of(new_hi - 1))
            {
                cand_new_tiles.extend(t_lo..=t_hi);
            }
        }
    }
    for &p in inline_updated
        .iter()
        .chain(remote_presence.iter())
        .chain(remote_value.iter())
    {
        if let Some(t) = new_tree.tile_of(p) {
            cand_new_tiles.insert(t);
        }
        if let Some(rec) = new_tree.piece_item(p) {
            if let Some(&old_ord) = prior.relations.owner_order(rec.owner_id) {
                if let Some((old_p, _, old_rec)) = old_tree.piece_at_order_key(old_ord) {
                    if old_rec.owner_id == rec.owner_id {
                        if let Some(ot) = old_tree.tile_of(old_p) {
                            cand_old_tiles.insert(ot);
                        }
                    }
                }
            }
        }
    }

    // Output-sensitive `O(|Δtiles| log B)` discovery of old tiles absorbed into fused multi-piece new tiles,
    // and new tiles freed from split multi-piece old tiles!
    let old_doc_len = prior.text.len_bytes();
    for &nt in &cand_new_tiles {
        if let Some(owner) = tile_owner_in(new_tree, nt) {
            cand_owners.insert(owner);
        }
        if new_tree.tile_pieces(nt).is_some_and(|tp| tp.len() > 1) && old_doc_len > 0 {
            if let Some(nb) = tile_bounds_in(new_tree, nt) {
                let o_start = pos_map
                    .new_to_old(nb.start, Side::Right)
                    .min(old_doc_len.saturating_sub(1));
                let o_end = pos_map
                    .new_to_old(nb.end.saturating_sub(1), Side::Left)
                    .min(old_doc_len.saturating_sub(1));
                if let (Some((op_lo, _, _)), Some((op_hi, _, _))) = (
                    old_tree.piece_at_byte(o_start.min(o_end)),
                    old_tree.piece_at_byte(o_start.max(o_end)),
                ) {
                    if let (Some(ot_lo), Some(ot_hi)) =
                        (old_tree.tile_of(op_lo), old_tree.tile_of(op_hi))
                    {
                        for ot in ot_lo..=ot_hi {
                            cand_old_tiles.insert(ot);
                        }
                    }
                }
            }
        }
    }
    let cur_new_len = new_text.len_bytes();
    for &ot in &cand_old_tiles {
        if let Some(owner) = tile_owner_in(old_tree, ot) {
            cand_owners.insert(owner);
        }
        if old_tree.tile_pieces(ot).is_some_and(|tp| tp.len() > 1) && cur_new_len > 0 {
            if let Some(ob) = tile_bounds_in(old_tree, ot) {
                let n_start = pos_map
                    .old_to_new(ob.start, Side::Right)
                    .min(cur_new_len.saturating_sub(1));
                let n_end = pos_map
                    .old_to_new(ob.end.saturating_sub(1), Side::Left)
                    .min(cur_new_len.saturating_sub(1));
                if let (Some((np_lo, _, _)), Some((np_hi, _, _))) = (
                    new_tree.piece_at_byte(n_start.min(n_end)),
                    new_tree.piece_at_byte(n_start.max(n_end)),
                ) {
                    if let (Some(nt_lo), Some(nt_hi)) =
                        (new_tree.tile_of(np_lo), new_tree.tile_of(np_hi))
                    {
                        for nt in nt_lo..=nt_hi {
                            if let Some(owner) = tile_owner_in(new_tree, nt) {
                                cand_owners.insert(owner);
                            }
                        }
                    }
                }
            }
        }
    }

    // Collect opener owners of enclosing containers / multi-piece peer groups at splice borders (`O(depth * log B)`)
    // so opener fence tiles whose `closed` status flips (`Unclosed <-> Paired`) and surviving blank
    // tail tiles detached from or absorbed into a peer group (`CodeBlock`) are always evaluated!
    let mut old_memo = ScopeMemo::default();
    let mut new_memo = ScopeMemo::default();
    let new_doc_len = new_text.len_bytes();
    for old_sp in old_splices {
        let old_lo = old_sp.start.saturating_sub(1);
        let old_hi = (old_sp.end + 1).min(old_tree.piece_count());
        let old_hi_last = old_hi.saturating_sub(1);
        collect_outer_opener_owners(
            old_tree,
            table,
            old_lo,
            prior.doc_span_end,
            &mut old_memo,
            &mut cand_owners,
        );
        if old_hi_last != old_lo {
            let same_tile_and_cont = old_tree.tile_of(old_hi_last) == old_tree.tile_of(old_lo)
                && match (
                    old_tree.piece_item(old_lo),
                    old_tree.piece_item(old_hi_last),
                ) {
                    (Some(r0), Some(r1)) => {
                        r0.entry_state().containers == r1.entry_state().containers
                            && r0.exit_state().containers == r1.exit_state().containers
                    }
                    _ => false,
                };
            if !same_tile_and_cont {
                collect_outer_opener_owners(
                    old_tree,
                    table,
                    old_hi_last,
                    prior.doc_span_end,
                    &mut old_memo,
                    &mut cand_owners,
                );
            }
        }
        if old_sp.start > 0 {
            if let Some((old_lo_pos, old_lo_rec)) = old_tree.piece_at(old_lo) {
                let d = old_lo_rec.entry_state().container_depth();
                if let Some(old_peer) =
                    old_memo.peer_scope(old_tree, table, old_lo, d, prior.doc_span_end)
                {
                    if old_peer.bounds.end > old_lo_pos {
                        let shrunk_end_old = if new_doc_len > 0 {
                            let new_open_pos = pos_map
                                .old_to_new(old_peer.bounds.start, Side::Right)
                                .min(new_doc_len - 1);
                            new_tree
                                .piece_at_byte(new_open_pos)
                                .and_then(|(np, _, _)| {
                                    new_memo.peer_scope(new_tree, table, np, d, new_doc_span_end)
                                })
                                .map_or(old_peer.bounds.start, |np_peer| {
                                    pos_map.new_to_old(np_peer.content_end, Side::Left)
                                })
                        } else {
                            0
                        };
                        if shrunk_end_old <= old_lo_pos {
                            let p_from = old_tree
                                .piece_at_byte(shrunk_end_old)
                                .map_or(old_peer.start_piece, |(p, pos, _)| {
                                    if pos < shrunk_end_old {
                                        p + 1
                                    } else {
                                        p
                                    }
                                })
                                .max(old_peer.start_piece);
                            if p_from <= old_lo {
                                if let (Some(t_lo), Some(t_hi)) =
                                    (old_tree.tile_of(p_from), old_tree.tile_of(old_lo))
                                {
                                    for ot in t_lo..=t_hi {
                                        if let Some(ow) = tile_owner_in(old_tree, ot) {
                                            cand_owners.insert(ow);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if old_sp.end < old_tree.piece_count() {
            if let Some((old_hi_pos, old_hi_rec)) = old_tree.piece_at(old_hi_last) {
                let d = old_hi_rec.entry_state().container_depth();
                if let Some(old_peer) =
                    old_memo.peer_scope(old_tree, table, old_hi_last, d, prior.doc_span_end)
                {
                    if old_peer.bounds.start <= old_hi_pos && old_peer.bounds.end > old_hi_pos {
                        let shrunk_start_old = if new_doc_len > 0 {
                            let new_end_pos = pos_map
                                .old_to_new(old_peer.bounds.end.saturating_sub(1), Side::Left)
                                .min(new_doc_len - 1);
                            new_tree
                                .piece_at_byte(new_end_pos)
                                .and_then(|(np, _, _)| {
                                    new_memo.peer_scope(new_tree, table, np, d, new_doc_span_end)
                                })
                                .map_or(old_peer.bounds.end, |np_peer| {
                                    pos_map.new_to_old(np_peer.bounds.start, Side::Right)
                                })
                        } else {
                            prior.doc_span_end
                        };
                        if shrunk_start_old > old_hi_pos {
                            let p_to = old_tree
                                .piece_at_byte(shrunk_start_old.saturating_sub(1))
                                .map_or(old_hi_last, |(p, _, _)| p)
                                .min(old_peer.end_piece.saturating_sub(1));
                            if old_hi_last <= p_to {
                                if let (Some(t_lo), Some(t_hi)) =
                                    (old_tree.tile_of(old_hi_last), old_tree.tile_of(p_to))
                                {
                                    for ot in t_lo..=t_hi {
                                        if let Some(ow) = tile_owner_in(old_tree, ot) {
                                            cand_owners.insert(ow);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    for new_sp in new_splices {
        let new_lo = new_sp.start.saturating_sub(1);
        let new_hi = (new_sp.end + 1).min(new_tree.piece_count());
        let new_hi_last = new_hi.saturating_sub(1);
        collect_outer_opener_owners(
            new_tree,
            table,
            new_lo,
            new_doc_span_end,
            &mut new_memo,
            &mut cand_owners,
        );
        if new_hi_last != new_lo {
            let same_tile_and_cont = new_tree.tile_of(new_hi_last) == new_tree.tile_of(new_lo)
                && match (
                    new_tree.piece_item(new_lo),
                    new_tree.piece_item(new_hi_last),
                ) {
                    (Some(r0), Some(r1)) => {
                        r0.entry_state().containers == r1.entry_state().containers
                            && r0.exit_state().containers == r1.exit_state().containers
                    }
                    _ => false,
                };
            if !same_tile_and_cont {
                collect_outer_opener_owners(
                    new_tree,
                    table,
                    new_hi_last,
                    new_doc_span_end,
                    &mut new_memo,
                    &mut cand_owners,
                );
            }
        }
        if new_sp.start > 0 {
            if let Some((new_lo_pos, new_lo_rec)) = new_tree.piece_at(new_lo) {
                let d = new_lo_rec.entry_state().container_depth();
                if let Some(new_peer) =
                    new_memo.peer_scope(new_tree, table, new_lo, d, new_doc_span_end)
                {
                    if new_peer.bounds.end > new_lo_pos {
                        let prior_end_new = if old_doc_len > 0 {
                            let old_open_pos = pos_map
                                .new_to_old(new_peer.bounds.start, Side::Right)
                                .min(old_doc_len - 1);
                            old_tree
                                .piece_at_byte(old_open_pos)
                                .and_then(|(op, _, _)| {
                                    old_memo.peer_scope(old_tree, table, op, d, prior.doc_span_end)
                                })
                                .map_or(new_peer.bounds.start, |op_peer| {
                                    pos_map.old_to_new(op_peer.content_end, Side::Left)
                                })
                        } else {
                            0
                        };
                        if prior_end_new <= new_lo_pos {
                            let p_from = new_tree
                                .piece_at_byte(prior_end_new)
                                .map_or(new_peer.start_piece, |(p, pos, _)| {
                                    if pos < prior_end_new {
                                        p + 1
                                    } else {
                                        p
                                    }
                                })
                                .max(new_peer.start_piece);
                            if p_from <= new_lo {
                                if let (Some(t_lo), Some(t_hi)) =
                                    (new_tree.tile_of(p_from), new_tree.tile_of(new_lo))
                                {
                                    for nt in t_lo..=t_hi {
                                        if let Some(ow) = tile_owner_in(new_tree, nt) {
                                            cand_owners.insert(ow);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if new_sp.end < new_tree.piece_count() {
            if let Some((new_hi_pos, new_hi_rec)) = new_tree.piece_at(new_hi_last) {
                let d = new_hi_rec.entry_state().container_depth();
                if let Some(new_peer) =
                    new_memo.peer_scope(new_tree, table, new_hi_last, d, new_doc_span_end)
                {
                    if new_peer.bounds.start <= new_hi_pos && new_peer.bounds.end > new_hi_pos {
                        let prior_start_new = if old_doc_len > 0 {
                            let old_end_pos = pos_map
                                .new_to_old(new_peer.bounds.end.saturating_sub(1), Side::Left)
                                .min(old_doc_len - 1);
                            old_tree
                                .piece_at_byte(old_end_pos)
                                .and_then(|(op, _, _)| {
                                    old_memo.peer_scope(old_tree, table, op, d, prior.doc_span_end)
                                })
                                .map_or(new_peer.bounds.end, |op_peer| {
                                    pos_map.old_to_new(op_peer.bounds.start, Side::Right)
                                })
                        } else {
                            new_doc_span_end
                        };
                        if prior_start_new > new_hi_pos {
                            let p_to = new_tree
                                .piece_at_byte(prior_start_new.saturating_sub(1))
                                .map_or(new_hi_last, |(p, _, _)| p)
                                .min(new_peer.end_piece.saturating_sub(1));
                            if new_hi_last <= p_to {
                                if let (Some(t_lo), Some(t_hi)) =
                                    (new_tree.tile_of(new_hi_last), new_tree.tile_of(p_to))
                                {
                                    for nt in t_lo..=t_hi {
                                        if let Some(ow) = tile_owner_in(new_tree, nt) {
                                            cand_owners.insert(ow);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let probe_pieces = collect_scope_probes(
        new_tree,
        table,
        new_splices,
        new_doc_span_end,
        &mut new_memo,
    );
    collect_altered_shell_owners(
        prior,
        (new_text, new_tree, new_doc_span_end),
        table,
        &probe_pieces,
        (&mut old_memo, &mut new_memo),
        &mut cand_owners,
    );

    let link_value_of = |rel: &RelationIndex, label: &str| {
        rel.resolve_link(label).map(|r| (r.destination, r.title))
    };

    let mut tiles: Vec<TileDelta> = Vec::new();
    for owner in cand_owners {
        let old_tile = prior
            .relations
            .owner_order(owner)
            .and_then(|&ord| old_tree.piece_at_order_key(ord))
            .and_then(|(p, _, rec)| {
                let t = old_tree.tile_of(p)?;
                (rec.owner_id == owner && old_tree.tile_pieces(t)?.start == p).then_some(t)
            });
        let new_tile = new_relations
            .owner_order(owner)
            .and_then(|&ord| new_tree.piece_at_order_key(ord))
            .and_then(|(p, _, rec)| {
                let t = new_tree.tile_of(p)?;
                (rec.owner_id == owner && new_tree.tile_pieces(t)?.start == p).then_some(t)
            });

        match (old_tile, new_tile) {
            (None, None) => {}
            (Some(was_t), None) => {
                let old_b = tile_bounds_in(old_tree, was_t).expect("old bounds");
                let mut causes = Causes::default().with(Cause::Structure);
                if edits_meet_bounds(&pos_map.edits, Some(old_b), None) {
                    causes = causes.with(Cause::Text);
                }
                if has_def_edits
                    && tile_has_altered_link_ref(
                        old_tree,
                        table,
                        was_t,
                        &prior.relations,
                        new_relations,
                        &link_value_of,
                    )
                {
                    causes = causes.with(Cause::Reference);
                }
                tiles.push(TileDelta {
                    owner,
                    before: Some(old_b),
                    after: None,
                    touched_parts: Box::new([]),
                    causes,
                });
            }
            (None, Some(now_t)) => {
                let new_b = tile_bounds_in(new_tree, now_t).expect("new bounds");
                let mut causes = Causes::default().with(Cause::Structure);
                if edits_meet_bounds(&pos_map.edits, None, Some(new_b)) {
                    causes = causes.with(Cause::Text);
                }
                tiles.push(TileDelta {
                    owner,
                    before: None,
                    after: Some(new_b),
                    touched_parts: Box::new([new_b]),
                    causes,
                });
            }
            (Some(was_t), Some(now_t)) => {
                let old_b = tile_bounds_in(old_tree, was_t).expect("old bounds");
                let new_b = tile_bounds_in(new_tree, now_t).expect("new bounds");
                let old_tp = old_tree.tile_pieces(was_t).expect("old tp");
                let new_tp = new_tree.tile_pieces(now_t).expect("new tp");

                let text_altered = edits_meet_bounds(&pos_map.edits, Some(old_b), Some(new_b));
                let ref_altered = has_def_edits
                    && (tile_has_altered_link_ref(
                        old_tree,
                        table,
                        was_t,
                        &prior.relations,
                        new_relations,
                        &link_value_of,
                    ) || tile_has_altered_link_ref(
                        new_tree,
                        table,
                        now_t,
                        &prior.relations,
                        new_relations,
                        &link_value_of,
                    ));

                let (_, same_marks) = old_tree.same_seal(old_tp.clone(), new_tree, new_tp.clone());
                let opener_shape_same = same_tile_opener_shape(
                    (old_tree, &prior.text, prior.doc_span_end, old_tp.clone()),
                    (new_tree, new_text, new_doc_span_end, new_tp.clone()),
                    table,
                    (&mut old_memo, &mut new_memo),
                );
                let cell_cutoff_extra = find_table_cutoff_part(
                    (old_tree, old_tp.clone()),
                    (new_tree, new_tp.clone()),
                    table,
                );

                let same_structure = (old_b.end - old_b.start) == (new_b.end - new_b.start)
                    && opener_shape_same
                    && cell_cutoff_extra.is_none()
                    && (same_marks
                        || same_fused_tile_structure(
                            (&prior.text, old_tree, old_b, old_tp.clone()),
                            (new_text, new_tree, new_b, new_tp.clone()),
                            table,
                            counters,
                        ));
                let structure_altered = !same_structure;

                let mut causes = Causes::default();
                if text_altered {
                    causes = causes.with(Cause::Text);
                }
                if structure_altered {
                    causes = causes.with(Cause::Structure);
                }
                if ref_altered {
                    causes = causes.with(Cause::Reference);
                }
                if causes.is_vacant() {
                    continue;
                }

                let touched_parts = compute_touched_parts(
                    (&prior.text, old_tree, old_tp, old_b),
                    (new_text, new_tree, new_tp, new_b),
                    (table, &pos_map.edits),
                    opener_shape_same && !ref_altered,
                    cell_cutoff_extra,
                    counters,
                );
                tiles.push(TileDelta {
                    owner,
                    before: Some(old_b),
                    after: Some(new_b),
                    touched_parts,
                    causes,
                });
            }
        }
    }

    sort_tile_deltas(&mut tiles);

    let containers = compute_container_deltas(
        prior,
        (new_text, new_tree, new_relations, new_doc_span_end),
        (table, pos_map),
        &probe_pieces,
        (&mut old_memo, &mut new_memo),
        &tiles,
    );

    Outcome {
        text_edits: pos_map.edits.clone(),
        tiles,
        containers,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum FusedTileEv {
    Enter {
        rel_start: usize,
        rule: RuleId,
        flag: u16,
        word_a: u32,
        word_b: u32,
        aux_txt: Option<Box<str>>,
        aux_txt2: Option<Box<str>>,
        aux_att: Option<Attributes>,
    },
    Exit {
        rel_end: usize,
        rule: RuleId,
        folded_meta: Option<(u16, u32, u32)>,
    },
    Leaf {
        rel_start: usize,
        rel_end: usize,
        tag: RecTag,
        flag: u8,
        rule_or_depth: u16,
        txt_lo: usize,
        txt_hi: usize,
    },
}

#[derive(Debug)]
struct FusedEvStream {
    events: Vec<FusedTileEv>,
    arena: Vec<u8>,
}

impl PartialEq for FusedEvStream {
    fn eq(&self, other: &Self) -> bool {
        if self.events.len() != other.events.len() {
            return false;
        }
        for (ea, eb) in self.events.iter().zip(other.events.iter()) {
            let same = match (ea, eb) {
                (
                    FusedTileEv::Leaf {
                        rel_start: s1,
                        rel_end: e1,
                        tag: t1,
                        flag: fl1,
                        rule_or_depth: rd1,
                        txt_lo: lo1,
                        txt_hi: hi1,
                    },
                    FusedTileEv::Leaf {
                        rel_start: s2,
                        rel_end: e2,
                        tag: t2,
                        flag: fl2,
                        rule_or_depth: rd2,
                        txt_lo: lo2,
                        txt_hi: hi2,
                    },
                ) => {
                    s1 == s2
                        && e1 == e2
                        && t1 == t2
                        && fl1 == fl2
                        && rd1 == rd2
                        && self.arena[*lo1..*hi1] == other.arena[*lo2..*hi2]
                }
                _ => ea == eb,
            };
            if !same {
                return false;
            }
        }
        true
    }
}

impl Eq for FusedEvStream {}

fn append_leaf_txt(
    (store, table): (&TextStore, &PhaseTable),
    rec: &PieceRecord,
    piece_pos: usize,
    piece_raw: &mut Option<Vec<u8>>,
    trec: TapeRec,
    clean_fl: u8,
    arena: &mut Vec<u8>,
) -> (usize, usize) {
    let lo = arena.len();
    if trec.link != NONE_LINK && trec.tag.as_delimiter().is_none() {
        if let Some(s) = rec.aux.texts.get(trec.link as usize) {
            arena.extend_from_slice(s.as_bytes());
        }
        return (lo, arena.len());
    }
    let rule_spec = (trec.rule_or_depth != 0)
        .then(|| table.spec_of(RuleId(trec.rule_or_depth)))
        .flatten();
    let is_inline_delim_rule = rule_spec.is_none_or(|s| {
        matches!(
            s.phase,
            Phase::InlineLexical | Phase::Bracket | Phase::Delimiter | Phase::PostText
        )
    });
    let is_unpaired_delim = is_inline_delim_rule
        && (trec
            .tag
            .as_delimiter()
            .is_some_and(|(_, st)| st != MarkState::Paired)
            || (clean_fl & crate::kernel::probe::LONE_DELIM_LEAF) != 0);
    let is_blank_space_rule = rule_spec.is_some_and(|s| s.semantic.role == ElemRole::BlankLine);
    let need_txt = matches!(trec.tag, RecTag::CONTENT | RecTag::LITERAL)
        || (trec.tag == RecTag::SPACE && clean_fl != 0 && !is_blank_space_rule)
        || is_unpaired_delim;
    if !need_txt || trec.rel_start >= trec.rel_end {
        return (lo, lo);
    }
    let p_len = rec.piece_bytes();
    let rel_s = (trec.rel_start as usize).min(p_len);
    let rel_e = (trec.rel_end as usize).min(p_len);
    let p_raw = piece_raw.get_or_insert_with(|| {
        let mut buf = Vec::with_capacity(p_len);
        let mut chunks = store.raw_chunks(piece_pos, piece_pos + p_len);
        while let Some(chunk) = chunks.next_bytes() {
            buf.extend_from_slice(chunk);
        }
        buf
    });
    if rec.skeleton.rel_holes.is_empty() {
        arena.extend_from_slice(&p_raw[rel_s..rel_e]);
        return (lo, arena.len());
    }
    let mut sub_s = rel_s;
    for h in &rec.skeleton.rel_holes {
        if h.end <= sub_s {
            continue;
        }
        if h.start >= rel_e {
            break;
        }
        let h_lo = h.start.min(p_len);
        if sub_s < h_lo {
            arena.extend_from_slice(&p_raw[sub_s..h_lo]);
        }
        sub_s = h.end.min(rel_e);
    }
    if sub_s < rel_e {
        arena.extend_from_slice(&p_raw[sub_s..rel_e]);
    }
    (lo, arena.len())
}

fn frame_closes_on_piece(
    tree: &TileTree,
    p_idx: usize,
    rec: &PieceRecord,
    enter_idx: usize,
) -> bool {
    let mut nest_d = 0usize;
    for scan_rec in rec.tape.iter().skip(enter_idx + 1) {
        if scan_rec.tag == RecTag::ENTER {
            nest_d += 1;
        } else if scan_rec.tag == RecTag::EXIT {
            if nest_d == 0 {
                return true;
            }
            nest_d -= 1;
        }
    }
    if rec.exit_state().ends_line() {
        if let Some(next_rec) = tree.piece_item(p_idx + 1) {
            for lead_rec in next_rec
                .tape
                .iter()
                .take_while(|r| r.tag == RecTag::EXIT && (r.flag & EXIT_BEFORE_PIECE) != 0)
            {
                let _ = lead_rec;
                if nest_d == 0 {
                    return true;
                }
                nest_d -= 1;
            }
        }
    }
    false
}

struct OpenEvStack {
    runs: Vec<((usize, bool, bool, bool), usize)>,
}

impl OpenEvStack {
    const fn new() -> Self {
        Self { runs: Vec::new() }
    }
    fn push_n(&mut self, item: (usize, bool, bool, bool), count: usize) {
        if count == 0 {
            return;
        }
        if item.0 == usize::MAX {
            if let Some(top) = self.runs.last_mut() {
                if top.0 == item {
                    top.1 += count;
                    return;
                }
            }
        }
        self.runs.push((item, count));
    }
    fn push(&mut self, item: (usize, bool, bool, bool)) {
        self.push_n(item, 1);
    }
    fn last(&self) -> Option<&(usize, bool, bool, bool)> {
        self.runs.last().map(|(item, _)| item)
    }
    fn pop(&mut self) -> Option<(usize, bool, bool, bool)> {
        let top = self.runs.last_mut()?;
        let out = top.0;
        if top.1 > 1 {
            top.1 -= 1;
        } else {
            self.runs.pop();
        }
        Some(out)
    }
}

struct FusedTileCollector {
    stream: FusedEvStream,
    open_ev_stack: OpenEvStack,
    path_hdr_d: usize,
    shell_sc_d: usize,
    rel_base: usize,
    prev_no_eol: usize,
    base_cells: usize,
}

impl FusedTileCollector {
    fn new(
        store: &TextStore,
        tree: &TileTree,
        tile_bounds: Bounds,
        tp: &Range<usize>,
        start_piece: usize,
        table: &PhaseTable,
    ) -> Self {
        // `(ev_idx, is_path_shell, is_hdr_in_path, is_shell_sc)`
        let mut open_ev_stack = OpenEvStack::new();
        let mut path_hdr_d = 0usize;
        let mut shell_sc_d = 0usize;
        let mut rel_base = 0usize;
        let mut prev_no_eol = 0usize;
        let mut base_cells = 0usize;

        if start_piece > tp.start {
            if let Some((sub_pos, sub_rec)) = tree.piece_at(start_piece) {
                rel_base = sub_pos.saturating_sub(tile_bounds.start);
                base_cells = tree.cells_before(start_piece);
                if let Some((prev_pos, prev_rec)) = tree.piece_at(start_piece - 1) {
                    prev_no_eol =
                        prev_pos.saturating_sub(tile_bounds.start) + prev_rec.skeleton.piece_no_eol;
                }
                let es = sub_rec.entry_state();
                let push_leaf_seed = |lst: ElemState,
                                      stack: &mut OpenEvStack,
                                      hdr_d: &mut usize| {
                    let l_pk = table
                        .spec_of(lst.rule)
                        .and_then(|s| s.block)
                        .map(|b| (b.peer_kind)(lst));
                    let is_hdr = l_pk == Some(BlockPeerKind::Header) && es.container_depth() > 0;
                    let is_tbl = matches!(l_pk, Some(BlockPeerKind::Table { .. }));
                    let is_raw_lines = matches!(l_pk, Some(BlockPeerKind::RawLines { .. }));
                    let is_path_leaf = is_tbl
                        || (is_raw_lines
                            && tree
                                .peer_group_around(
                                    table,
                                    tp.start,
                                    es.container_depth(),
                                    store.len_bytes(),
                                )
                                .is_some_and(|sc| sc.end_piece > tp.end));
                    if is_hdr {
                        *hdr_d += 1;
                    }
                    stack.push((usize::MAX, is_path_leaf, is_hdr, false));
                };
                open_ev_stack.push_n((usize::MAX, true, false, false), es.container_depth());
                let base_rule = es.tape_leaf().map(|(st, _)| st.rule);
                if let Some((bst, _)) = es.tape_leaf() {
                    let opened_before_tile = tp.start > 0
                        && tree
                            .tail_peer_group_around(
                                table,
                                start_piece - 1,
                                es.container_depth(),
                                store.len_bytes(),
                            )
                            .is_some_and(|sc| sc.start_piece < tp.start);
                    if opened_before_tile {
                        open_ev_stack.push((usize::MAX, true, false, false));
                    } else {
                        push_leaf_seed(bst, &mut open_ev_stack, &mut path_hdr_d);
                    }
                }
                if !es.slice.at_line_border {
                    if let Some(sst) = es.slice.state {
                        if Some(sst.rule) != base_rule {
                            push_leaf_seed(sst, &mut open_ev_stack, &mut path_hdr_d);
                        }
                    }
                    if let Some(sub_st) = es.slice.sub_state {
                        let table_cols = sub_rec.active_table_cols(table);
                        if table_cols.is_none_or(|cols| base_cells < cols) {
                            push_leaf_seed(sub_st, &mut open_ev_stack, &mut path_hdr_d);
                        }
                    }
                }
                let sc_runs = tree.open_inline_sidecar_runs_at(table, tp.start, start_piece);
                for (raw_sc, count) in sc_runs {
                    let is_sc =
                        raw_sc && (path_hdr_d > 0 || es.container_depth() > 0 || shell_sc_d > 0);
                    if is_sc {
                        shell_sc_d += count;
                    }
                    open_ev_stack.push_n((usize::MAX, false, false, is_sc), count);
                }
            }
        }

        Self {
            stream: FusedEvStream {
                events: Vec::new(),
                arena: Vec::new(),
            },
            open_ev_stack,
            path_hdr_d,
            shell_sc_d,
            rel_base,
            prev_no_eol,
            base_cells,
        }
    }
}

#[allow(clippy::too_many_lines)]
fn extend_fused_tile_events(
    col: &mut FusedTileCollector,
    (store, tree, table): (&TextStore, &TileTree, &PhaseTable),
    (tile_bounds, tp, sub_tp): (Bounds, &Range<usize>, Range<usize>),
    counters: &mut Counters,
) {
    if sub_tp.start >= sub_tp.end {
        return;
    }
    counters.materialized_nodes += sub_tp.len();
    let mut events = core::mem::take(&mut col.stream.events);
    let mut arena = core::mem::take(&mut col.stream.arena);
    let mut open_ev_stack = core::mem::replace(&mut col.open_ev_stack, OpenEvStack::new());
    let mut path_hdr_d = col.path_hdr_d;
    let mut shell_sc_d = col.shell_sc_d;
    let mut rel_base = col.rel_base;
    let mut prev_no_eol = col.prev_no_eol;
    let mut base_cells = col.base_cells;

    for (offset_i, rec) in tree.records(sub_tp.start).take(sub_tp.len()).enumerate() {
        if offset_i == 0 {
            events.reserve(rec.tape.len().saturating_mul(sub_tp.len()));
            arena.reserve(rec.skeleton.piece_bytes.saturating_mul(sub_tp.len()));
        }
        let p_idx = sub_tp.start + offset_i;
        let is_last_p = p_idx + 1 == tp.end;
        let piece_pos = tile_bounds.start + rel_base;
        let mut piece_raw: Option<Vec<u8>> = None;
        if rec.skeleton.row_fresh {
            base_cells = 0;
        }
        let table_cols = rec.active_table_cols(table);
        let in_mid_cell = rec.entry_state().mid_cell_slice();
        let mut cell_ord = base_cells + usize::from(in_mid_cell);
        let mut excess_cell_depth =
            usize::from(in_mid_cell && table_cols.is_some_and(|cols| base_cells >= cols));
        let mut cur_cont_d = rec.entry_state().container_depth();

        for (t_idx, trec) in rec.tape.iter().enumerate() {
            let tag = trec.tag;
            if tag == RecTag::HOST {
                continue;
            }
            if tag == RecTag::ENTER {
                if excess_cell_depth > 0 {
                    excess_cell_depth += 1;
                    continue;
                }
                let st = rec
                    .aux
                    .states
                    .get(trec.link as usize)
                    .copied()
                    .unwrap_or(ElemState {
                        rule: RuleId(trec.rule_or_depth),
                        ..ElemState::default()
                    });
                let spec_opt = table.spec_of(st.rule);
                let pk_opt = spec_opt.and_then(|s| s.block).map(|b| (b.peer_kind)(st));
                if pk_opt == Some(BlockPeerKind::TableCell) {
                    let cur_ord = cell_ord;
                    cell_ord += 1;
                    if table_cols.is_some_and(|cols| cur_ord >= cols) {
                        excess_cell_depth = 1;
                        continue;
                    }
                }
                if (trec.flag & EXIT_FOLDED) != 0 {
                    if let Some(&FusedTileEv::Exit { rule: ex_r, .. }) = events.last() {
                        if ex_r == st.rule {
                            events.pop();
                            let prev_enter = events.iter().rposition(|ev| {
                                matches!(ev, FusedTileEv::Enter { rule: er, .. } if *er == st.rule)
                            });
                            open_ev_stack.push((
                                prev_enter.unwrap_or(usize::MAX),
                                false,
                                false,
                                false,
                            ));
                            continue;
                        }
                    }
                }

                let is_cont = spec_opt.is_some_and(|s| s.phase == Phase::Container);
                let enter_cont_d = cur_cont_d;
                if is_cont {
                    cur_cont_d += 1;
                }
                let is_tbl = matches!(pk_opt, Some(BlockPeerKind::Table { .. }));
                let is_raw_lines = matches!(pk_opt, Some(BlockPeerKind::RawLines { .. }));
                let is_def_body = matches!(pk_opt, Some(BlockPeerKind::DefBody));
                let is_def_term = matches!(pk_opt, Some(BlockPeerKind::DefTerm));
                let is_hdr = pk_opt == Some(BlockPeerKind::Header);
                let is_sidecar_meta = !is_hdr
                    && spec_opt.is_some_and(|s| {
                        s.semantic.role == ElemRole::BlockSidecar
                            || (s.semantic.role == ElemRole::InlineSidecar && st.flag != 0)
                    });

                let open_past_piece =
                    (is_cont || is_raw_lines) && !frame_closes_on_piece(tree, p_idx, rec, t_idx);
                let open_at_tile_eof = tp.end == tree.piece_count()
                    && tree.piece_item(tp.end - 1).is_some_and(|last_r| {
                        if is_cont {
                            last_r.exit_state().container_depth() > enter_cont_d
                        } else {
                            last_r.exit_state().tape_leaf().is_some()
                        }
                    });
                let open_past_tile = open_past_piece
                    && (is_last_p
                        || open_at_tile_eof
                        || if is_cont {
                            tree.container_scope_at(table, p_idx, enter_cont_d, store.len_bytes())
                                .is_some_and(|sc| sc.end_piece > tp.end)
                        } else {
                            tree.peer_group_around(table, p_idx, enter_cont_d, store.len_bytes())
                                .is_some_and(|sc| sc.end_piece > tp.end)
                        });
                let in_multi_def = (is_def_body || is_def_term)
                    && tree
                        .def_group_around(table, p_idx, enter_cont_d, store.len_bytes())
                        .is_some_and(|sc| sc.start_piece < tp.start || sc.end_piece > tp.end);
                let is_path_shell = open_past_tile
                    || (is_def_body && in_multi_def)
                    || (is_tbl
                        && (tp.len() > 1
                            || tree
                                .peer_group_around(table, p_idx, enter_cont_d, store.len_bytes())
                                .is_some_and(|sc| {
                                    sc.end_piece.saturating_sub(sc.start_piece) > 1
                                })));
                let parent_is_path = open_ev_stack.last().map_or(enter_cont_d > 0, |top| top.1);
                let is_hdr_in_path = is_hdr && parent_is_path;
                let is_shell_sc =
                    is_sidecar_meta && (path_hdr_d > 0 || parent_is_path || shell_sc_d > 0);

                if is_hdr_in_path {
                    path_hdr_d += 1;
                }
                if is_shell_sc {
                    shell_sc_d += 1;
                }

                let mask_shell_meta =
                    is_path_shell || is_hdr_in_path || is_shell_sc || (is_def_term && in_multi_def);
                let cst = spec_opt
                    .and_then(|s| s.block)
                    .map_or(st, |b| (b.canonical_tile_state)(st));
                let ev_idx = events.len();
                let (aux_txt, aux_txt2, aux_att) = if mask_shell_meta || st.aux == NONE_LINK {
                    (None, None, None)
                } else if (st.aux & (1u32 << 31)) != 0 {
                    let attr_idx = (st.aux & !(1u32 << 31)) as usize;
                    (None, None, rec.aux.attrs.get(attr_idx).cloned())
                } else {
                    (
                        rec.aux.texts.get(st.aux as usize).cloned(),
                        ((st.flag >> 8) != 0)
                            .then(|| rec.aux.texts.get((st.aux as usize) + 1).cloned())
                            .flatten(),
                        None,
                    )
                };
                events.push(FusedTileEv::Enter {
                    rel_start: rel_base + trec.rel_start as usize,
                    rule: cst.rule,
                    flag: if mask_shell_meta { 0 } else { cst.flag },
                    word_a: if (is_path_shell && !is_tbl) || is_hdr_in_path || is_shell_sc {
                        0
                    } else {
                        cst.word_a
                    },
                    word_b: if mask_shell_meta { 0 } else { cst.word_b },
                    aux_txt,
                    aux_txt2,
                    aux_att,
                });
                open_ev_stack.push((ev_idx, is_path_shell, is_hdr_in_path, is_shell_sc));
                continue;
            }

            if tag == RecTag::EXIT {
                if excess_cell_depth > 0 {
                    excess_cell_depth -= 1;
                    continue;
                }
                let mut ex_rule = RuleId(trec.rule_or_depth);
                if table
                    .spec_of(ex_rule)
                    .is_some_and(|s| s.phase == Phase::Container)
                {
                    cur_cont_d = cur_cont_d.saturating_sub(1);
                }
                let before_piece = (trec.flag & EXIT_BEFORE_PIECE) != 0;
                if before_piece && p_idx == tp.start {
                    continue;
                }
                let is_inline_or_blank_exit = table.spec_of(ex_rule).is_some_and(|s| {
                    matches!(
                        s.semantic.role,
                        ElemRole::Inline | ElemRole::InlineSidecar | ElemRole::BlankLine
                    )
                });
                let rel_end = if before_piece {
                    prev_no_eol
                } else if !is_inline_or_blank_exit {
                    rel_base + (trec.rel_end as usize).min(rec.skeleton.piece_no_eol)
                } else {
                    rel_base + trec.rel_end as usize
                };
                let is_path_or_inh = open_ev_stack
                    .last()
                    .is_none_or(|&(_, was_path, _, _)| was_path);
                let is_same_rule_exit = (trec.flag & EXIT_FOLDED) == 0
                    || rec
                        .aux
                        .states
                        .get(trec.link as usize)
                        .is_some_and(|fst| fst.rule == ex_rule);
                let skip_implicit_exit = is_last_p
                    && is_path_or_inh
                    && ((rec.skeleton.built_at_eof
                        && table
                            .spec_of(ex_rule)
                            .is_some_and(|s| s.phase == Phase::Container))
                        || (rec.skeleton.built_at_eof
                            && is_same_rule_exit
                            && !rec.skeleton.ended_with_blank
                            && (trec.rel_end as usize) >= rec.skeleton.piece_no_eol)
                        || table
                            .spec_of(ex_rule)
                            .and_then(|s| s.block)
                            .is_some_and(|b| b.shell_of.is_some()));
                if skip_implicit_exit {
                    let has_close_delim = rec.tape.iter().any(|dr| {
                        dr.rule_or_depth == ex_rule.0
                            && dr
                                .tag
                                .as_delimiter()
                                .is_some_and(|(role, _)| role == MarkRole::Close)
                    });
                    if !has_close_delim {
                        if let Some((_, _, was_hdr, was_sc)) = open_ev_stack.pop() {
                            if was_hdr {
                                path_hdr_d = path_hdr_d.saturating_sub(1);
                            }
                            if was_sc {
                                shell_sc_d = shell_sc_d.saturating_sub(1);
                            }
                        }
                        continue;
                    }
                }
                let matched_enter = open_ev_stack.pop();
                if let Some((_, _, was_hdr, was_sc)) = matched_enter {
                    if was_hdr {
                        path_hdr_d = path_hdr_d.saturating_sub(1);
                    }
                    if was_sc {
                        shell_sc_d = shell_sc_d.saturating_sub(1);
                    }
                }
                let mut folded_meta = None;
                if (trec.flag & EXIT_FOLDED) != 0 {
                    if let Some(&fst) = rec.aux.states.get(trec.link as usize) {
                        ex_rule = fst.rule;
                        let fst_hooks = table.spec_of(fst.rule).and_then(|s| s.block);
                        let fst_pk = fst_hooks.map(|b| (b.peer_kind)(fst));
                        let cfst = fst_hooks.map_or(fst, |b| (b.canonical_tile_state)(fst));
                        let fst_multi_def = matches!(
                            fst_pk,
                            Some(BlockPeerKind::DefTerm | BlockPeerKind::DefBody)
                        ) && tree
                            .def_group_around(table, p_idx, cur_cont_d, store.len_bytes())
                            .is_some_and(|sc| sc.start_piece < tp.start || sc.end_piece > tp.end);
                        let mask_folded = matched_enter
                            .is_none_or(|(_, wp, wh, ws)| wp || wh || ws)
                            || fst_multi_def;
                        let mut updated_enter = false;
                        if let Some((e_idx, false, _, _)) = matched_enter {
                            if let Some(FusedTileEv::Enter {
                                rule,
                                flag,
                                word_a,
                                word_b,
                                aux_txt,
                                aux_att,
                                ..
                            }) = events.get_mut(e_idx)
                            {
                                *rule = cfst.rule;
                                if !mask_folded {
                                    *flag = cfst.flag;
                                    *word_a = cfst.word_a;
                                    *word_b = cfst.word_b;
                                    if fst.aux != NONE_LINK {
                                        if (fst.aux & (1u32 << 31)) != 0 {
                                            let attr_idx = (fst.aux & !(1u32 << 31)) as usize;
                                            if let Some(fa) = rec.aux.attrs.get(attr_idx) {
                                                *aux_att = Some(fa.clone());
                                            }
                                        } else if let Some(ft) = rec.aux.texts.get(fst.aux as usize)
                                        {
                                            *aux_txt = Some(ft.clone());
                                        }
                                    }
                                }
                                updated_enter = true;
                            }
                        }
                        if !mask_folded && !updated_enter {
                            folded_meta = Some((cfst.flag, cfst.word_a, cfst.word_b));
                        }
                    }
                }
                events.push(FusedTileEv::Exit {
                    rel_end,
                    rule: ex_rule,
                    folded_meta,
                });
                continue;
            }

            let in_excess_cell = excess_cell_depth > 0;
            let rel_s = rel_base + trec.rel_start as usize;
            let rel_e = rel_base + trec.rel_end as usize;
            let clean_fl = trec.flag & !crate::kernel::probe::SPLIT_CONT_LEAF;
            let in_path_top = open_ev_stack
                .last()
                .is_some_and(|&(_, was_path, _, _)| was_path);
            let leaf_is_shell_meta = in_excess_cell || shell_sc_d > 0 || {
                let leaf_rule = RuleId(trec.rule_or_depth);
                trec.rule_or_depth != 0
                    && table.spec_of(leaf_rule).is_some_and(|s| {
                        let is_path_mark =
                            in_path_top && (tag == RecTag::LITERAL || tag.as_delimiter().is_some());
                        if s.phase == Phase::Container && is_path_mark {
                            return true;
                        }
                        s.block.is_some_and(|b| {
                            let leaf_pk = (b.peer_kind)(ElemState {
                                rule: leaf_rule,
                                ..ElemState::default()
                            });
                            matches!(leaf_pk, BlockPeerKind::Table { .. })
                                || (path_hdr_d > 0 && leaf_pk == BlockPeerKind::Header)
                                || (is_path_mark
                                    && matches!(
                                        leaf_pk,
                                        BlockPeerKind::RawLines { fenced: true, .. }
                                    ))
                        })
                    })
            };
            if rel_s == rel_e && leaf_is_shell_meta {
                continue;
            }
            let eff_fl = if in_excess_cell {
                if tag.as_delimiter().is_some() {
                    clean_fl & crate::kernel::probe::LONE_DELIM_LEAF
                } else {
                    0
                }
            } else if leaf_is_shell_meta {
                0
            } else {
                clean_fl
            };
            let eff_rd = if in_excess_cell && tag == RecTag::CONTENT {
                0
            } else {
                trec.rule_or_depth
            };
            let (txt_lo, txt_hi) = if leaf_is_shell_meta {
                let cur = arena.len();
                (cur, cur)
            } else {
                append_leaf_txt(
                    (store, table),
                    rec,
                    piece_pos,
                    &mut piece_raw,
                    *trec,
                    clean_fl,
                    &mut arena,
                )
            };
            let can_fuse = tag == RecTag::CONTENT
                || ((trec.flag & crate::kernel::probe::SPLIT_CONT_LEAF) != 0
                    && (matches!(tag, RecTag::SPACE | RecTag::LITERAL)
                        || tag.as_delimiter().is_some()));
            if can_fuse {
                if let Some(FusedTileEv::Leaf {
                    rel_end: ref mut prev_e,
                    tag: p_tag,
                    flag: p_fl,
                    rule_or_depth: p_rd,
                    txt_lo: ref mut prev_lo,
                    txt_hi: ref mut prev_hi,
                    ..
                }) = events.last_mut()
                {
                    if *p_tag == tag && *p_fl == eff_fl && *p_rd == eff_rd && *prev_e == rel_s {
                        *prev_e = rel_e;
                        if txt_lo < txt_hi {
                            if *prev_lo == *prev_hi {
                                *prev_lo = txt_lo;
                            }
                            *prev_hi = txt_hi;
                        }
                        continue;
                    }
                }
            }
            events.push(FusedTileEv::Leaf {
                rel_start: rel_s,
                rel_end: rel_e,
                tag,
                flag: eff_fl,
                rule_or_depth: eff_rd,
                txt_lo,
                txt_hi,
            });
        }

        prev_no_eol = rel_base + rec.skeleton.piece_no_eol;
        rel_base += rec.piece_bytes();
        base_cells += rec.skeleton.row_cells;
    }
    col.stream.events = events;
    col.stream.arena = arena;
    col.open_ev_stack = open_ev_stack;
    col.path_hdr_d = path_hdr_d;
    col.shell_sc_d = shell_sc_d;
    col.rel_base = rel_base;
    col.prev_no_eol = prev_no_eol;
    col.base_cells = base_cells;
}

fn finish_fused_tile_events(
    mut col: FusedTileCollector,
    tree: &TileTree,
    table: &PhaseTable,
    tp: &Range<usize>,
    end_piece: usize,
) -> FusedEvStream {
    if end_piece == tp.end
        && tp.end > tp.start
        && tree
            .piece_item(tp.end - 1)
            .is_some_and(|last_rec| last_rec.exit_state().ends_line())
    {
        if let Some(next_rec) = tree.piece_item(tp.end) {
            for lead_rec in next_rec
                .tape
                .iter()
                .take_while(|r| r.tag == RecTag::EXIT && (r.flag & EXIT_BEFORE_PIECE) != 0)
            {
                let mut ex_rule = RuleId(lead_rec.rule_or_depth);
                let is_path_or_inh = col
                    .open_ev_stack
                    .last()
                    .is_none_or(|&(_, was_path, _, _)| was_path);
                let matched_enter = col.open_ev_stack.pop();
                if let Some((_, _, was_hdr, was_sc)) = matched_enter {
                    if was_hdr {
                        col.path_hdr_d = col.path_hdr_d.saturating_sub(1);
                    }
                    if was_sc {
                        col.shell_sc_d = col.shell_sc_d.saturating_sub(1);
                    }
                }
                if is_path_or_inh {
                    continue;
                }
                let mut folded_meta = None;
                if (lead_rec.flag & EXIT_FOLDED) != 0 {
                    if let Some(&fst) = next_rec.aux.states.get(lead_rec.link as usize) {
                        ex_rule = fst.rule;
                        let cfst = table
                            .spec_of(fst.rule)
                            .and_then(|s| s.block)
                            .map_or(fst, |b| (b.canonical_tile_state)(fst));
                        let mut updated_enter = false;
                        if let Some((e_idx, false, _, _)) = matched_enter {
                            if let Some(FusedTileEv::Enter {
                                rule,
                                flag,
                                word_a,
                                word_b,
                                aux_txt,
                                aux_att,
                                ..
                            }) = col.stream.events.get_mut(e_idx)
                            {
                                *rule = cfst.rule;
                                *flag = cfst.flag;
                                *word_a = cfst.word_a;
                                *word_b = cfst.word_b;
                                if fst.aux != NONE_LINK {
                                    if (fst.aux & (1u32 << 31)) != 0 {
                                        let attr_idx = (fst.aux & !(1u32 << 31)) as usize;
                                        if let Some(fa) = next_rec.aux.attrs.get(attr_idx) {
                                            *aux_att = Some(fa.clone());
                                        }
                                    } else if let Some(ft) =
                                        next_rec.aux.texts.get(fst.aux as usize)
                                    {
                                        *aux_txt = Some(ft.clone());
                                    }
                                }
                                updated_enter = true;
                            }
                        }
                        if !updated_enter {
                            folded_meta = Some((cfst.flag, cfst.word_a, cfst.word_b));
                        }
                    }
                }
                col.stream.events.push(FusedTileEv::Exit {
                    rel_end: col.prev_no_eol,
                    rule: ex_rule,
                    folded_meta,
                });
            }
        }
    }
    col.stream
}

fn same_immutable_head(
    (a_stream, a): (&FusedEvStream, &FusedTileEv),
    (b_stream, b): (&FusedEvStream, &FusedTileEv),
    is_tail_ev: bool,
    has_folded: bool,
) -> bool {
    match (a, b) {
        (
            FusedTileEv::Enter {
                rel_start: s1,
                rule: r1,
                flag: f1,
                word_a: wa1,
                word_b: wb1,
                aux_txt: t1,
                aux_txt2: t2_1,
                aux_att: at1,
            },
            FusedTileEv::Enter {
                rel_start: s2,
                rule: r2,
                flag: f2,
                word_a: wa2,
                word_b: wb2,
                aux_txt: t2,
                aux_txt2: t2_2,
                aux_att: at2,
            },
        ) => {
            s1 == s2
                && (has_folded
                    || (r1 == r2
                        && f1 == f2
                        && wa1 == wa2
                        && wb1 == wb2
                        && t1 == t2
                        && t2_1 == t2_2
                        && at1 == at2))
        }
        (
            FusedTileEv::Leaf {
                rel_start: s1,
                rel_end: e1,
                tag: t1,
                flag: fl1,
                rule_or_depth: rd1,
                txt_lo: lo1,
                txt_hi: hi1,
            },
            FusedTileEv::Leaf {
                rel_start: s2,
                rel_end: e2,
                tag: t2,
                flag: fl2,
                rule_or_depth: rd2,
                txt_lo: lo2,
                txt_hi: hi2,
            },
        ) => {
            s1 == s2
                && t1 == t2
                && fl1 == fl2
                && rd1 == rd2
                && (is_tail_ev
                    || (e1 == e2 && a_stream.arena[*lo1..*hi1] == b_stream.arena[*lo2..*hi2]))
        }
        (FusedTileEv::Exit { .. }, FusedTileEv::Exit { .. }) => is_tail_ev || a == b,
        (FusedTileEv::Exit { .. }, _) | (_, FusedTileEv::Exit { .. }) => is_tail_ev,
        _ => false,
    }
}

fn same_fused_tile_structure(
    (old_store, old_tree, old_b, old_tp): (&TextStore, &TileTree, Bounds, Range<usize>),
    (new_store, new_tree, new_b, new_tp): (&TextStore, &TileTree, Bounds, Range<usize>),
    table: &PhaseTable,
    counters: &mut Counters,
) -> bool {
    if (old_b.end - old_b.start) != (new_b.end - new_b.start) {
        return false;
    }
    let old_folded = tile_folded_tail(old_tree, table, old_tp.clone());
    let new_folded = tile_folded_tail(new_tree, table, new_tp.clone());
    if old_folded != new_folded {
        return false;
    }
    let has_folded = !old_folded.is_empty();

    let max_pref = old_tp.len().min(new_tp.len());
    let mut lo = 0usize;
    let mut hi = max_pref;
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if old_tree
            .same_seal(
                old_tp.start..(old_tp.start + mid),
                new_tree,
                new_tp.start..(new_tp.start + mid),
            )
            .1
        {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let pref = lo;
    if pref == old_tp.len() && pref == new_tp.len() {
        return true;
    }
    let max_suff = old_tp
        .len()
        .saturating_sub(pref)
        .min(new_tp.len().saturating_sub(pref));
    let mut s_lo = 0usize;
    let mut s_hi = max_suff;
    while s_lo < s_hi {
        let mid = (s_lo + s_hi).div_ceil(2);
        if old_tree
            .same_seal(
                (old_tp.end - mid)..old_tp.end,
                new_tree,
                (new_tp.end - mid)..new_tp.end,
            )
            .1
        {
            s_lo = mid;
        } else {
            s_hi = mid - 1;
        }
    }
    let suff = s_lo;
    let trim_pref = pref.saturating_sub(1);
    let trim_suff = suff.saturating_sub(1);
    let old_sub = (old_tp.start + trim_pref)..(old_tp.end - trim_suff);
    let new_sub = (new_tp.start + trim_pref)..(new_tp.end - trim_suff);

    let mut cur_old = old_sub.start;
    let mut cur_new = new_sub.start;
    let mut cur_seam_matched = pref > 0;
    while cur_old < old_sub.end && cur_new < new_sub.end {
        let mut col_old =
            FusedTileCollector::new(old_store, old_tree, old_b, &old_tp, cur_old, table);
        let mut col_new =
            FusedTileCollector::new(new_store, new_tree, new_b, &new_tp, cur_new, table);
        let probe_len = 1 + usize::from(cur_seam_matched);
        let (probed_old, probed_new) =
            if old_sub.end - cur_old > probe_len && new_sub.end - cur_new > probe_len {
                let p_end_old = cur_old + probe_len;
                let p_end_new = cur_new + probe_len;
                extend_fused_tile_events(
                    &mut col_old,
                    (old_store, old_tree, table),
                    (old_b, &old_tp, cur_old..p_end_old),
                    counters,
                );
                extend_fused_tile_events(
                    &mut col_new,
                    (new_store, new_tree, table),
                    (new_b, &new_tp, cur_new..p_end_new),
                    counters,
                );
                let head_n = col_old.stream.events.len().min(col_new.stream.events.len());
                for idx in 0..head_n {
                    let is_tail_ev = idx + 1 == col_old.stream.events.len()
                        || idx + 1 == col_new.stream.events.len();
                    if !same_immutable_head(
                        (&col_old.stream, &col_old.stream.events[idx]),
                        (&col_new.stream, &col_new.stream.events[idx]),
                        is_tail_ev,
                        has_folded,
                    ) {
                        return false;
                    }
                }
                (p_end_old, p_end_new)
            } else {
                (cur_old, cur_new)
            };

        let mut p_o = cur_old + 1;
        let mut p_n = cur_new + 1;
        let mut split_run: Option<(usize, usize, usize)> = None;
        while p_o < old_sub.end && p_n < new_sub.end {
            let rem = (old_sub.end - p_o).min(new_sub.end - p_n);
            if old_tree.same_seal(p_o..(p_o + 1), new_tree, p_n..(p_n + 1)) == (true, true) {
                let mut r_lo = 1usize;
                let mut r_hi = rem;
                while r_lo < r_hi {
                    let mid = (r_lo + r_hi).div_ceil(2);
                    if old_tree.same_seal(p_o..(p_o + mid), new_tree, p_n..(p_n + mid))
                        == (true, true)
                    {
                        r_lo = mid;
                    } else {
                        r_hi = mid - 1;
                    }
                }
                let lo_seam = p_o;
                let hi_seam = p_o + r_lo - 1;
                if lo_seam + 1 < hi_seam {
                    split_run = Some((lo_seam, p_n, r_lo));
                    break;
                }
                p_o += r_lo;
                p_n += r_lo;
            } else {
                p_o += 1;
                p_n += 1;
            }
        }

        if let Some((ro, rn, run_len)) = split_run {
            let win_end_old = ro + 1;
            let win_end_new = rn + 1;
            extend_fused_tile_events(
                &mut col_old,
                (old_store, old_tree, table),
                (old_b, &old_tp, probed_old..win_end_old),
                counters,
            );
            extend_fused_tile_events(
                &mut col_new,
                (new_store, new_tree, table),
                (new_b, &new_tp, probed_new..win_end_new),
                counters,
            );
            let win_old = finish_fused_tile_events(col_old, old_tree, table, &old_tp, win_end_old);
            let win_new = finish_fused_tile_events(col_new, new_tree, table, &new_tp, win_end_new);
            if win_old != win_new {
                return false;
            }
            cur_old = ro + run_len - 1;
            cur_new = rn + run_len - 1;
            cur_seam_matched = true;
        } else {
            extend_fused_tile_events(
                &mut col_old,
                (old_store, old_tree, table),
                (old_b, &old_tp, probed_old..old_sub.end),
                counters,
            );
            extend_fused_tile_events(
                &mut col_new,
                (new_store, new_tree, table),
                (new_b, &new_tp, probed_new..new_sub.end),
                counters,
            );
            return finish_fused_tile_events(col_old, old_tree, table, &old_tp, old_sub.end)
                == finish_fused_tile_events(col_new, new_tree, table, &new_tp, new_sub.end);
        }
    }
    cur_old == old_sub.end && cur_new == new_sub.end
}

fn tile_has_altered_link_ref<F>(
    tree: &TileTree,
    table: &PhaseTable,
    tile_idx: usize,
    old_rel: &RelationIndex,
    new_rel: &RelationIndex,
    val_fn: &F,
) -> bool
where
    F: Fn(&RelationIndex, &str) -> Option<(String, Option<String>)>,
{
    let Some(tp) = tree.tile_pieces(tile_idx) else {
        return false;
    };
    let mut base_cells = 0usize;
    for rec in tree.records(tp.start).take(tp.len()) {
        if rec.skeleton.row_fresh {
            base_cells = 0;
        }
        let hit = rec.live_refers_to(table, base_cells, |key| match key {
            DefKey::LinkRef(lbl) => val_fn(old_rel, lbl) != val_fn(new_rel, lbl),
            DefKey::Footnote(_) => false,
        });
        if hit {
            return true;
        }
        base_cells += rec.skeleton.row_cells;
    }
    false
}

fn collect_outer_opener_owners(
    tree: &TileTree,
    table: &PhaseTable,
    piece_idx: usize,
    span_end: usize,
    memo: &mut ScopeMemo,
    out: &mut BTreeSet<OwnerId>,
) {
    let add_piece_tile = |p: usize, dst: &mut BTreeSet<OwnerId>| {
        if let Some(t) = tree.tile_of(p) {
            if let Some(ow) = tile_owner_in(tree, t) {
                dst.insert(ow);
            }
        }
    };
    let add_scope_border_tiles = |sc: &ScopeWindowInfo, dst: &mut BTreeSet<OwnerId>| {
        add_piece_tile(sc.start_piece.saturating_sub(1), dst);
        add_piece_tile(sc.start_piece, dst);
        if sc.start_piece + 1 < sc.end_piece {
            add_piece_tile(sc.start_piece + 1, dst);
        }
        if let Some(end_p) = sc.end_piece.checked_sub(1) {
            add_piece_tile(end_p, dst);
            if end_p > sc.start_piece {
                add_piece_tile(end_p - 1, dst);
            }
        }
        if sc.content_end > sc.bounds.start {
            if let Some((cp, _, _)) = tree.piece_at_byte(sc.content_end - 1) {
                add_piece_tile(cp, dst);
                add_piece_tile(cp + 1, dst);
            }
        }
        if sc.bounds.end > sc.bounds.start {
            if let Some((bp, _, _)) = tree.piece_at_byte(sc.bounds.end - 1) {
                add_piece_tile(bp, dst);
                add_piece_tile(bp + 1, dst);
            }
        }
    };
    let Some(rec) = tree.piece_item(piece_idx) else {
        return;
    };
    let max_d = rec
        .entry_state()
        .container_depth()
        .max(rec.exit_state().container_depth());
    for d in 0..max_d {
        if let Some(sc) = memo.cont_scope(tree, table, piece_idx, d, span_end) {
            add_scope_border_tiles(&sc, out);
        }
        let cont_hook = rec
            .entry_state()
            .containers
            .get(d)
            .or_else(|| rec.exit_state().containers.get(d))
            .and_then(|&(st, _)| {
                table
                    .spec_of(st.rule)
                    .and_then(|s| s.block)
                    .map(|b| (b.wrap_shell.is_some(), (b.peer_kind)(st)))
            });
        if let Some((has_wrap, pk)) = cont_hook {
            if has_wrap || matches!(pk, BlockPeerKind::DefBody) {
                if let Some(peers) = memo.peer_scope(tree, table, piece_idx, d, span_end) {
                    add_scope_border_tiles(&peers, out);
                }
            }
            if matches!(pk, BlockPeerKind::DefBody) {
                if let Some(def_sc) = memo.def_scope(tree, table, piece_idx, d, span_end) {
                    add_scope_border_tiles(&def_sc, out);
                }
            }
        }
    }
    let in_d = rec.entry_state().container_depth();
    let out_d = rec.exit_state().container_depth();
    let depths = if in_d == out_d {
        [Some(in_d), None]
    } else {
        [Some(in_d), Some(out_d)]
    };
    let has_second_peer =
        rec.skeleton.scope.blocks > 1 || rec.skeleton.balance != Balance::default();
    for leaf_d in depths.into_iter().flatten() {
        if let Some(peers) = memo.peer_scope(tree, table, piece_idx, leaf_d, span_end) {
            add_scope_border_tiles(&peers, out);
        }
        if has_second_peer {
            if let Some(peers) = memo.tail_peer_scope(tree, table, piece_idx, leaf_d, span_end) {
                add_scope_border_tiles(&peers, out);
            }
        }
    }
}

fn collect_piece_containers(table: &PhaseTable, rec: &PieceRecord) -> Vec<(usize, ElemState)> {
    let entry = rec.entry_state();
    let entry_d = entry.container_depth();
    let kept_d = rec.skeleton.kept_depth.min(entry_d);
    let mut cands: Vec<(usize, ElemState)> = entry
        .containers
        .iter()
        .enumerate()
        .take(kept_d)
        .map(|(d, &(st, _))| (d, st))
        .collect();
    for (d, &(st, _)) in entry.containers.iter().enumerate().skip(kept_d) {
        let closed_inside = crate::session::tree::inherited_container_exit(rec, d)
            .is_some_and(|(er, _)| (er.flag & EXIT_BEFORE_PIECE) == 0 && er.rel_end > 0);
        if closed_inside {
            cands.push((d, st));
        }
    }
    if rec.exit_state().container_depth() > kept_d {
        for (d, &(st, _)) in rec.exit_state().containers.iter().enumerate().skip(kept_d) {
            if !cands
                .iter()
                .any(|&(cd, cst)| cd == d && cst.rule == st.rule)
            {
                cands.push((d, st));
            }
        }
    }
    let mut cur_d = entry_d;
    for trec in &rec.tape {
        if trec.tag == RecTag::ENTER {
            let r_id = RuleId(trec.rule_or_depth);
            if table
                .spec_of(r_id)
                .is_some_and(|s| s.phase == Phase::Container)
            {
                let st = rec
                    .aux
                    .states
                    .get(trec.link as usize)
                    .copied()
                    .unwrap_or(ElemState {
                        rule: r_id,
                        ..ElemState::default()
                    });
                if !cands
                    .iter()
                    .any(|&(cd, cst)| cd == cur_d && cst.rule == st.rule)
                {
                    cands.push((cur_d, st));
                }
                cur_d += 1;
            }
        } else if trec.tag == RecTag::EXIT {
            let r_id = RuleId(trec.rule_or_depth);
            if table
                .spec_of(r_id)
                .is_some_and(|s| s.phase == Phase::Container)
            {
                cur_d = cur_d.saturating_sub(1);
            }
        }
    }
    cands
}

fn piece_exited_inherited_leaf_before(rec: &PieceRecord) -> bool {
    rec.entry_state().tape_leaf().is_some_and(|(st, _)| {
        rec.skeleton
            .block_tape
            .iter()
            .take_while(|tr| tr.tag != RecTag::ENTER && tr.tag != RecTag::HOST)
            .any(|tr| {
                tr.tag == RecTag::EXIT
                    && (tr.flag & EXIT_BEFORE_PIECE) != 0
                    && (tr.rule_or_depth == st.rule.0 || (tr.flag & EXIT_FOLDED) != 0)
            })
    })
}

/// Checks whether enclosing container opener shapes `(rel_opener_bounds, head_nodes)`,
/// container tail-token extent coverage, or opener closure changed on `tile`.
fn same_tile_opener_shape(
    (old_tree, old_text, old_span_end, old_tp): (&TileTree, &TextStore, usize, Range<usize>),
    (new_tree, new_text, new_span_end, new_tp): (&TileTree, &TextStore, usize, Range<usize>),
    table: &PhaseTable,
    (old_memo, new_memo): (&mut ScopeMemo, &mut ScopeMemo),
) -> bool {
    let shape_form = |memo: &mut ScopeMemo,
                      tree: &TileTree,
                      span_end: usize,
                      tp: Range<usize>|
     -> Vec<(u8, u16, bool, bool, bool, bool, bool)> {
        let Some((tile_start, first)) = tree.piece_at(tp.start) else {
            return Vec::new();
        };
        let tile_end = tree
            .piece_at(tp.end.saturating_sub(1))
            .map_or(0, |(s, r)| s + r.piece_bytes());
        let cands = collect_piece_containers(table, first);

        let mut form = Vec::new();
        for &(d, st) in &cands {
            let mut is_fenced = false;
            let cont_sc = memo.cont_scope(tree, table, tp.start, d, span_end);
            let cont_multi_piece = cont_sc
                .as_ref()
                .is_some_and(|s| s.end_piece.saturating_sub(s.start_piece) > 1);
            if let Some(bh) = table.spec_of(st.rule).and_then(|s| s.block) {
                let pk = (bh.peer_kind)(st);
                is_fenced = matches!(
                    pk,
                    BlockPeerKind::FencedBox { .. } | BlockPeerKind::RawLines { fenced: true, .. }
                );
                if bh.wrap_shell.is_some() {
                    if let Some(group) = memo.peer_scope(tree, table, tp.start, d, span_end) {
                        let multi = cont_multi_piece
                            || group.start_piece < tp.start
                            || group.end_piece > tp.end;
                        if multi {
                            form.push((
                                1,
                                st.rule.0,
                                group.start_piece == tp.start,
                                true,
                                false,
                                group.bounds.end >= tile_end,
                                false,
                            ));
                        }
                    }
                }
                if matches!(pk, BlockPeerKind::DefBody) {
                    if let Some(def_sc) = memo.def_scope(tree, table, tp.start, d, span_end) {
                        let multi = cont_multi_piece
                            || def_sc.start_piece < tp.start
                            || def_sc.end_piece > tp.end;
                        if multi {
                            form.push((
                                4,
                                st.rule.0,
                                def_sc.start_piece == tp.start,
                                true,
                                false,
                                def_sc.bounds.end >= tile_end,
                                false,
                            ));
                        }
                    }
                    continue;
                }
            }
            if let Some(sc) = cont_sc {
                let multi = cont_multi_piece || sc.start_piece < tp.start || sc.end_piece > tp.end;
                let opens_here = sc.start_piece == tp.start;
                if multi || is_fenced {
                    form.push((
                        2,
                        st.rule.0,
                        opens_here,
                        multi,
                        opens_here && is_fenced && sc.sealed,
                        if multi {
                            sc.bounds.end >= tile_end
                        } else {
                            false
                        },
                        false,
                    ));
                }
            }
        }
        // Check if this tile fuses into a multi-tile peer group (`List`, `Table`, `RawLeaf`, `Prose`, or `#id#` anchor)!
        let last_p = tp.end.saturating_sub(1);
        let cands_d = cands.last().map_or(0, |&(d, _)| d + 1);
        let head_d = first.exit_state().container_depth().max(cands_d);
        let last_cands_d = tree.piece_item(last_p).map_or(cands_d, |r| {
            collect_piece_containers(table, r)
                .last()
                .map_or(0, |&(d, _)| d + 1)
        });
        let tail_d = tree.piece_item(last_p).map_or(head_d, |r| {
            r.exit_state().container_depth().max(last_cands_d)
        });
        let head_peer = memo.peer_scope(tree, table, tp.start, head_d, span_end);
        let need_tail_peer = last_p != tp.start
            || head_d != tail_d
            || first.skeleton.scope.blocks > 1
            || first.skeleton.balance != Balance::default();
        let tail_peer = need_tail_peer
            .then(|| memo.tail_peer_scope(tree, table, last_p, tail_d, span_end))
            .flatten()
            .filter(|tp_item| {
                head_peer
                    .as_ref()
                    .is_none_or(|hp| hp.bounds != tp_item.bounds)
            });
        for (slot_tag, scope_d, group) in [(3u8, head_d, head_peer), (5u8, tail_d, tail_peer)] {
            let Some(group) = group else {
                continue;
            };
            let anchor_rec = if slot_tag == 5 {
                tree.piece_item(last_p).unwrap_or(first)
            } else {
                first
            };
            let flow_st = tree
                .piece_at(group.start_piece)
                .and_then(|(op_s, op_r)| {
                    find_flow_state_at_depth(
                        table,
                        op_r,
                        scope_d,
                        group.bounds.start.saturating_sub(op_s),
                    )
                })
                .or_else(|| find_flow_state_at_depth(table, anchor_rec, scope_d, 0))
                .or_else(|| {
                    let a_es = anchor_rec.entry_state();
                    (a_es.container_depth() == scope_d
                        && anchor_rec.skeleton.kept_depth >= scope_d
                        && !piece_exited_inherited_leaf_before(anchor_rec))
                    .then(|| a_es.tape_leaf().map(|(st, _)| st))
                    .flatten()
                });
            let is_flow_cont = flow_st.is_some_and(|st| {
                table
                    .spec_of(st.rule)
                    .is_some_and(|s| s.phase == Phase::Container)
            });
            if is_flow_cont && cands.iter().any(|&(cd, _)| cd == scope_d) {
                continue;
            }
            let flow_pk = flow_st.and_then(|st| {
                table
                    .spec_of(st.rule)
                    .and_then(|s| s.block)
                    .map(|b| (b.peer_kind)(st))
            });
            let is_multi_piece_table = matches!(flow_pk, Some(BlockPeerKind::Table { .. }))
                && group.end_piece.saturating_sub(group.start_piece) > 1;
            let multi =
                group.start_piece < tp.start || group.end_piece > tp.end || is_multi_piece_table;
            let sealed_matters = matches!(
                flow_pk,
                Some(
                    BlockPeerKind::FencedBox { .. } | BlockPeerKind::RawLines { fenced: true, .. }
                )
            );
            let depends_on_end = match flow_pk {
                Some(BlockPeerKind::ProseLines { .. }) => true,
                Some(BlockPeerKind::RawLines {
                    fenced: false,
                    closer_mask,
                    ..
                }) => {
                    (closer_mask & CloserMask::BLANK_LINE) != 0
                        && tree
                            .records(tp.start)
                            .take(tp.len())
                            .any(|r| r.skeleton.ended_with_blank || r.skeleton.piece_no_eol == 0)
                }
                _ => false,
            };
            if multi || (slot_tag == 3 && sealed_matters) {
                let opens_here = group.start_piece >= tp.start && group.start_piece < tp.end;
                if matches!(
                    flow_pk,
                    Some(BlockPeerKind::RawLines {
                        fenced: false,
                        closer_mask: 0,
                        ..
                    })
                ) && !opens_here
                    && group.bounds.end <= tile_start
                {
                    continue;
                }
                let flow_rule = flow_st.map_or(0, |s| s.rule.0);
                let covers_tile_end = if multi {
                    group.bounds.end >= tile_end
                } else {
                    false
                };
                let depends_on_content_after =
                    matches!(
                        flow_pk,
                        Some(BlockPeerKind::RawLines {
                            fenced: false,
                            closer_mask: 0,
                            ..
                        })
                    ) && tree.records(tp.start).take(tp.len()).any(|r| {
                        r.skeleton.ended_with_blank
                            || !r.skeleton.block_tape.iter().any(|tr| {
                                (tr.tag == RecTag::CONTENT && tr.flag != 2)
                                    || tr.tag == RecTag::LITERAL
                            })
                    });
                let content_covers_end = if multi && depends_on_content_after {
                    group.content_end > tile_end
                } else {
                    false
                };
                form.push((
                    slot_tag,
                    flow_rule,
                    opens_here,
                    if depends_on_end {
                        group.end_piece > tp.end
                    } else {
                        multi
                    },
                    opens_here && sealed_matters && group.sealed,
                    covers_tile_end,
                    content_covers_end,
                ));
            }
        }
        form
    };
    if shape_form(old_memo, old_tree, old_span_end, old_tp.clone())
        != shape_form(new_memo, new_tree, new_span_end, new_tp.clone())
    {
        return false;
    }
    let old_chain = cached_outer_shells(
        old_memo,
        old_tree,
        old_text,
        table,
        old_tp.start,
        old_span_end,
    );
    let new_chain = cached_outer_shells(
        new_memo,
        new_tree,
        new_text,
        table,
        new_tp.start,
        new_span_end,
    );
    let old_multi: Vec<&ShellItem> = old_chain
        .iter()
        .filter(|it| it.spans_multiple_tiles)
        .collect();
    let new_multi: Vec<&ShellItem> = new_chain
        .iter()
        .filter(|it| it.spans_multiple_tiles)
        .collect();
    old_multi.len() == new_multi.len()
        && old_multi
            .iter()
            .zip(&new_multi)
            .all(|(om, nm)| same_shell_form(&om.head, &nm.head))
}

/// Detects any disjoint `cell_cutoff_piece` part on a wide table row whose total cell count changed (`O(log B)`).
fn find_table_cutoff_part(
    (old_tree, old_tp): (&TileTree, Range<usize>),
    (new_tree, new_tp): (&TileTree, Range<usize>),
    table: &PhaseTable,
) -> Option<Bounds> {
    let first_new = new_tree.piece_item(new_tp.start)?;
    let (_, cols) = first_new.exit_state().row_slice_info(table)?;
    let table_cols = cols as usize;
    let old_cells: RowCells = old_tree.sum_as(old_tp);
    let new_cells: RowCells = new_tree.sum_as(new_tp.clone());
    if old_cells.cells == new_cells.cells {
        return None;
    }
    let min_c = old_cells.cells.min(new_cells.cells);
    let max_c = old_cells.cells.max(new_cells.cells);
    if max_c <= table_cols && min_c >= table_cols {
        return None;
    }
    let diff_cols = new_cells.cells.abs_diff(old_cells.cells);
    let lo_col = if new_cells.cells > old_cells.cells {
        table_cols
    } else {
        table_cols.saturating_sub(diff_cols)
    };
    let hi_col = lo_col + diff_cols;
    let last_p = new_tp.end.saturating_sub(1);
    let lo_p = new_tree
        .cell_cutoff_piece(new_tp.clone(), lo_col)
        .unwrap_or(last_p);
    let hi_p = if min_c < table_cols {
        last_p
    } else {
        new_tree
            .cell_cutoff_piece(new_tp, hi_col)
            .unwrap_or(last_p)
            .max(lo_p)
    };
    let (lo_s, _) = new_tree.piece_at(lo_p)?;
    let (hi_s, hi_r) = new_tree.piece_at(hi_p)?;
    Some(Bounds::new(lo_s, hi_s + hi_r.piece_bytes()))
}

type SecTok = (Option<(RuleId, u16, Box<str>)>, bool);

fn collect_sec_tokens(
    store: &TextStore,
    tree: &TileTree,
    span: Range<usize>,
    table: &PhaseTable,
) -> Vec<SecTok> {
    use crate::kernel::probe::PostTextMode;
    let sec_post_mode = |r_id: RuleId, st: ElemState| -> Option<PostTextMode> {
        let ih = table.spec_of(r_id)?.inline?;
        ih.splits_section_scope.then(|| (ih.post_text_mode)(st))
    };
    let is_sec_rule = |r_id: RuleId| {
        table
            .spec_of(r_id)
            .and_then(|s| s.inline)
            .is_some_and(|ih| ih.splits_section_scope)
    };
    let split_mask = table.section_split_mask();
    let mut out = Vec::new();
    let mut has_ink = false;
    let mut in_sec_atom_depth: Option<usize> = None;
    let mut inline_depth = 0usize;
    let mut scratch = Vec::new();
    for p_idx in span {
        let Some((p_start, rec)) = tree.piece_at(p_idx) else {
            continue;
        };
        let mut piece_raw = None;
        for trec in &rec.tape {
            if trec.tag == RecTag::ENTER {
                let r_id = RuleId(trec.rule_or_depth);
                let is_inline = table
                    .spec_of(r_id)
                    .is_some_and(|s| s.semantic.role == ElemRole::Inline);
                let st = rec
                    .aux
                    .states
                    .get(trec.link as usize)
                    .copied()
                    .unwrap_or(ElemState {
                        rule: r_id,
                        ..ElemState::default()
                    });
                if let Some(mode) = sec_post_mode(r_id, st) {
                    let txt = rec
                        .aux
                        .texts
                        .get(st.aux as usize)
                        .cloned()
                        .unwrap_or_else(|| Box::from(""));
                    out.push((Some((st.rule, st.flag, txt)), has_ink));
                    if mode == PostTextMode::Opaque && in_sec_atom_depth.is_none() {
                        in_sec_atom_depth = Some(inline_depth + 1);
                    }
                }
                if is_inline {
                    inline_depth += 1;
                }
            } else if trec.tag == RecTag::EXIT {
                let r_id = RuleId(trec.rule_or_depth);
                if table
                    .spec_of(r_id)
                    .is_some_and(|s| s.semantic.role == ElemRole::Inline)
                {
                    inline_depth = inline_depth.saturating_sub(1);
                    if in_sec_atom_depth == Some(inline_depth + 1) {
                        in_sec_atom_depth = None;
                    }
                }
            } else if in_sec_atom_depth.is_none()
                && trec.tag != RecTag::HOST
                && trec.tag != RecTag::PREFIX
                && trec.tag != RecTag::SPACE
            {
                if let Some((role, _)) = trec.tag.as_delimiter() {
                    let _ = role;
                    if !is_sec_rule(RuleId(trec.rule_or_depth)) {
                        has_ink = true;
                    }
                } else if trec.link != NONE_LINK {
                    has_ink = true;
                } else if trec.rel_start < trec.rel_end {
                    scratch.clear();
                    let (lo, hi) = append_leaf_txt(
                        (store, table),
                        rec,
                        p_start,
                        &mut piece_raw,
                        *trec,
                        0,
                        &mut scratch,
                    );
                    for &ch_b in &scratch[lo..hi] {
                        if split_mask.has(ch_b) {
                            out.push((None, has_ink));
                            has_ink = false;
                        } else if !matches!(ch_b, b' ' | b'\t' | b'\r' | b'\n') {
                            has_ink = true;
                        }
                    }
                }
            }
        }
    }
    out.push((None, has_ink));
    out
}

fn piece_block_enter_states(rec: &PieceRecord, table: &PhaseTable) -> Vec<(RuleId, u16, u32, u32)> {
    rec.skeleton
        .block_tape
        .iter()
        .filter(|tr| tr.tag == RecTag::ENTER)
        .map(|tr| {
            let st = rec
                .skeleton
                .block_aux
                .states
                .get(tr.link as usize)
                .copied()
                .unwrap_or(ElemState {
                    rule: RuleId(tr.rule_or_depth),
                    ..ElemState::default()
                });
            let cst = table
                .spec_of(st.rule)
                .and_then(|s| s.block)
                .map_or(st, |b| (b.canonical_tile_state)(st));
            (cst.rule, cst.flag, cst.word_a, cst.word_b)
        })
        .collect()
}

type SidecarFormItem = (RuleId, u16, Vec<Box<str>>, Vec<Attributes>);

fn piece_sidecar_form(rec: &PieceRecord, table: &PhaseTable) -> Vec<SidecarFormItem> {
    let mut out = Vec::new();
    for tr in &rec.tape {
        if tr.tag == RecTag::ENTER {
            let st = rec
                .aux
                .states
                .get(tr.link as usize)
                .copied()
                .unwrap_or(ElemState {
                    rule: RuleId(tr.rule_or_depth),
                    ..ElemState::default()
                });
            let spec_opt = table.spec_of(st.rule);
            let role = spec_opt.map(|s| s.semantic.role);
            let is_anc = spec_opt
                .and_then(|s| s.block)
                .is_some_and(|b| matches!((b.peer_kind)(st), BlockPeerKind::AnchorLine { .. }));
            if role == Some(ElemRole::BlockSidecar)
                || (role == Some(ElemRole::InlineSidecar) && st.flag != 0)
                || is_anc
            {
                let cst = spec_opt
                    .and_then(|s| s.block)
                    .map_or(st, |b| (b.canonical_tile_state)(st));
                out.push((
                    cst.rule,
                    cst.flag,
                    rec.aux.texts.to_vec(),
                    rec.aux.attrs.to_vec(),
                ));
            }
        } else if let Some((MarkRole::Close, dm)) = tr.tag.as_delimiter() {
            let cl_rule = RuleId(tr.rule_or_depth);
            let is_block_cl = table
                .spec_of(cl_rule)
                .is_some_and(|s| s.semantic.role == ElemRole::Block);
            if is_block_cl {
                out.push((cl_rule, u16::from(dm as u8), Vec::new(), Vec::new()));
            }
        }
    }
    out
}

fn piece_folded_tail(rec: &PieceRecord, table: &PhaseTable) -> Vec<(RuleId, u16, u32, u32)> {
    rec.skeleton
        .block_tape
        .iter()
        .filter(|tr| tr.tag == RecTag::EXIT && (tr.flag & EXIT_FOLDED) != 0)
        .map(|tr| {
            let st = rec
                .skeleton
                .block_aux
                .states
                .get(tr.link as usize)
                .copied()
                .unwrap_or(ElemState {
                    rule: RuleId(tr.rule_or_depth),
                    ..ElemState::default()
                });
            let cst = table
                .spec_of(st.rule)
                .and_then(|s| s.block)
                .map_or(st, |b| (b.canonical_tile_state)(st));
            (cst.rule, cst.flag, cst.word_a, cst.word_b)
        })
        .collect()
}

fn tile_folded_tail(
    tree: &TileTree,
    table: &PhaseTable,
    tp: Range<usize>,
) -> Vec<(RuleId, u16, u32, u32)> {
    if tp.is_empty() {
        return Vec::new();
    }
    let last_p = tp.end - 1;
    let Some(rec) = tree.piece_item(last_p) else {
        return Vec::new();
    };
    if !rec
        .skeleton
        .block_tape
        .iter()
        .any(|tr| tr.tag == RecTag::EXIT && (tr.flag & EXIT_FOLDED) != 0)
    {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut local_d = 0usize;
    let mut cur_cont_d = rec.entry_state().container_depth();
    for tr in &rec.skeleton.block_tape {
        if tr.tag == RecTag::ENTER {
            local_d += 1;
            if table
                .spec_of(RuleId(tr.rule_or_depth))
                .is_some_and(|s| s.phase == Phase::Container)
            {
                cur_cont_d += 1;
            }
        } else if tr.tag == RecTag::EXIT {
            let opened_in_last = local_d > 0;
            local_d = local_d.saturating_sub(1);
            if table
                .spec_of(RuleId(tr.rule_or_depth))
                .is_some_and(|s| s.phase == Phase::Container)
            {
                cur_cont_d = cur_cont_d.saturating_sub(1);
            }
            if (tr.flag & EXIT_FOLDED) != 0 {
                let st = rec
                    .skeleton
                    .block_aux
                    .states
                    .get(tr.link as usize)
                    .copied()
                    .unwrap_or(ElemState {
                        rule: RuleId(tr.rule_or_depth),
                        ..ElemState::default()
                    });
                let opened_in_tile = if opened_in_last {
                    true
                } else if tp.len() <= 1 {
                    false
                } else {
                    tree.tail_peer_group_around(table, last_p, cur_cont_d, usize::MAX)
                        .is_none_or(|sc| sc.start_piece >= tp.start)
                };
                if opened_in_tile {
                    let st_hooks = table.spec_of(st.rule).and_then(|s| s.block);
                    let st_pk = st_hooks.map(|b| (b.peer_kind)(st));
                    let cst = st_hooks.map_or(st, |b| (b.canonical_tile_state)(st));
                    let mask_fl = matches!(
                        st_pk,
                        Some(
                            BlockPeerKind::DefTerm
                                | BlockPeerKind::DefBody
                                | BlockPeerKind::Table { .. }
                        )
                    );
                    out.push((
                        cst.rule,
                        if mask_fl { 0 } else { cst.flag },
                        cst.word_a,
                        cst.word_b,
                    ));
                }
            }
        }
    }
    out
}

fn first_meet_pref(tree: &TileTree, tp: &Range<usize>, bounds: Bounds, r: Bounds) -> Option<usize> {
    if !(r.start < bounds.end && bounds.start < r.end) {
        return None;
    }
    let probe_pos = r.start.max(bounds.start);
    let (p, p_pos, p_rec) = tree.piece_at_byte(probe_pos)?;
    if r.start < p_pos + p_rec.piece_bytes() && p_pos < r.end && p >= tp.start {
        Some(p - tp.start)
    } else {
        None
    }
}

fn last_meet_suff(tree: &TileTree, tp: &Range<usize>, bounds: Bounds, r: Bounds) -> Option<usize> {
    if !(r.start < bounds.end && bounds.start < r.end) {
        return None;
    }
    let probe_pos = if r.start < r.end {
        r.end.min(bounds.end) - 1
    } else {
        r.start
    };
    let (p, p_pos, p_rec) = tree.piece_at_byte(probe_pos)?;
    if r.start < p_pos + p_rec.piece_bytes() && p_pos < r.end && p < tp.end {
        Some(tp.end - 1 - p)
    } else {
        None
    }
}

fn piece_has_inline_sc(rec: &PieceRecord, table: &PhaseTable) -> bool {
    rec.tape.iter().any(|tr| {
        tr.tag == RecTag::ENTER
            && table
                .spec_of(RuleId(tr.rule_or_depth))
                .is_some_and(|s| s.semantic.role == ElemRole::InlineSidecar)
    })
}

fn diff_spans_have_inline_sc(
    old_tree: &TileTree,
    old_span: Range<usize>,
    new_tree: &TileTree,
    new_span: Range<usize>,
    table: &PhaseTable,
    counters: &mut Counters,
) -> bool {
    if !old_tree.span_has_aux_states(old_span.clone())
        && !new_tree.span_has_aux_states(new_span.clone())
    {
        return false;
    }
    let mut p_o = old_span.start;
    let mut p_n = new_span.start;
    while p_o < old_span.end && p_n < new_span.end {
        if !old_tree.span_has_aux_states(p_o..old_span.end)
            && !new_tree.span_has_aux_states(p_n..new_span.end)
        {
            return false;
        }
        let rem = (old_span.end - p_o).min(new_span.end - p_n);
        if old_tree
            .same_seal(p_o..(p_o + 1), new_tree, p_n..(p_n + 1))
            .1
        {
            let mut r_lo = 1usize;
            let mut r_hi = rem;
            while r_lo < r_hi {
                let mid = (r_lo + r_hi).div_ceil(2);
                if old_tree
                    .same_seal(p_o..(p_o + mid), new_tree, p_n..(p_n + mid))
                    .1
                {
                    r_lo = mid;
                } else {
                    r_hi = mid - 1;
                }
            }
            p_o += r_lo;
            p_n += r_lo;
            continue;
        }
        counters.materialized_nodes += 2;
        if old_tree
            .piece_item(p_o)
            .is_some_and(|r| piece_has_inline_sc(r, table))
            || new_tree
                .piece_item(p_n)
                .is_some_and(|r| piece_has_inline_sc(r, table))
        {
            return true;
        }
        p_o += 1;
        p_n += 1;
    }
    if p_o < old_span.end {
        let mut old_hits = Vec::new();
        old_tree.collect_aux_state_pieces(p_o..old_span.end, &mut old_hits);
        for hit_o in old_hits {
            counters.materialized_nodes += 1;
            if old_tree
                .piece_item(hit_o)
                .is_some_and(|r| piece_has_inline_sc(r, table))
            {
                return true;
            }
        }
    }
    if p_n < new_span.end {
        let mut new_hits = Vec::new();
        new_tree.collect_aux_state_pieces(p_n..new_span.end, &mut new_hits);
        for hit_n in new_hits {
            counters.materialized_nodes += 1;
            if new_tree
                .piece_item(hit_n)
                .is_some_and(|r| piece_has_inline_sc(r, table))
            {
                return true;
            }
        }
    }
    false
}

fn diff_spans_have_sec_edit(
    (old_store, old_tree, old_span): (&TextStore, &TileTree, Range<usize>),
    (new_store, new_tree, new_span): (&TextStore, &TileTree, Range<usize>),
    table: &PhaseTable,
    counters: &mut Counters,
) -> bool {
    if old_span.len().abs_diff(new_span.len()) > 8 {
        return true;
    }
    let mut cur_o = old_span.start;
    let mut cur_n = new_span.start;
    while cur_o < old_span.end && cur_n < new_span.end {
        let mut p_o = cur_o;
        let mut p_n = cur_n;
        let mut split_run: Option<(usize, usize, usize)> = None;
        while p_o < old_span.end && p_n < new_span.end {
            let rem = (old_span.end - p_o).min(new_span.end - p_n);
            if rem >= 2
                && old_tree
                    .same_seal(p_o..(p_o + 2), new_tree, p_n..(p_n + 2))
                    .1
            {
                let mut r_lo = 2usize;
                let mut r_hi = rem;
                while r_lo < r_hi {
                    let mid = (r_lo + r_hi).div_ceil(2);
                    if old_tree
                        .same_seal(p_o..(p_o + mid), new_tree, p_n..(p_n + mid))
                        .1
                    {
                        r_lo = mid;
                    } else {
                        r_hi = mid - 1;
                    }
                }
                split_run = Some((p_o, p_n, r_lo));
                break;
            }
            p_o += 1;
            p_n += 1;
        }
        if let Some((ro, rn, run_len)) = split_run {
            let old_end = (ro + 1).min(old_span.end);
            let new_end = (rn + 1).min(new_span.end);
            counters.materialized_nodes += (old_end - cur_o) + (new_end - cur_n);
            let o_sec = collect_sec_tokens(old_store, old_tree, cur_o..old_end, table);
            let n_sec = collect_sec_tokens(new_store, new_tree, cur_n..new_end, table);
            if o_sec != n_sec {
                return true;
            }
            cur_o = ro + run_len - 1;
            cur_n = rn + run_len - 1;
            if cur_o + 1 == old_span.end && cur_n + 1 == new_span.end {
                return false;
            }
        } else {
            counters.materialized_nodes += (old_span.end - cur_o) + (new_span.end - cur_n);
            let o_sec = collect_sec_tokens(old_store, old_tree, cur_o..old_span.end, table);
            let n_sec = collect_sec_tokens(new_store, new_tree, cur_n..new_span.end, table);
            return o_sec != n_sec;
        }
    }
    cur_o != old_span.end || cur_n != new_span.end
}

fn find_line_open_piece(tree: &TileTree, tp: &Range<usize>, p_idx: usize) -> usize {
    tree.prev_line_end_piece(tp.start, p_idx)
        .map_or(tp.start, |le| le + 1)
}

fn find_line_close_piece(tree: &TileTree, tp: &Range<usize>, p_idx: usize) -> usize {
    let hi = tp.end.saturating_sub(1);
    if p_idx >= hi {
        return hi;
    }
    tree.next_line_end_piece(p_idx, hi).unwrap_or(hi)
}

/// Computes minimal disjoint `touched_parts` inside `new_tp` by trimming identical prefix/suffix
/// pieces in `O(log B + |Δpieces|)`.
#[allow(clippy::too_many_lines)]
fn compute_touched_parts(
    (old_store, old_tree, old_tp, old_bounds): (&TextStore, &TileTree, Range<usize>, Bounds),
    (new_store, new_tree, new_tp, new_bounds): (&TextStore, &TileTree, Range<usize>, Bounds),
    (table, edits): (&PhaseTable, &[CommittedEdit]),
    can_trim: bool,
    extra_part: Option<Bounds>,
    counters: &mut Counters,
) -> Box<[Bounds]> {
    if !can_trim || new_tp.len() <= 1 || old_tp.len() <= 1 {
        return Box::new([new_bounds]);
    }
    if let (Some(old_last), Some(new_last)) = (
        old_tree.piece_item(old_tp.end - 1),
        new_tree.piece_item(new_tp.end - 1),
    ) {
        if piece_folded_tail(old_last, table) != piece_folded_tail(new_last, table) {
            return Box::new([new_bounds]);
        }
    }

    // Binary search longest identical prefix `0..pref_len`.
    let max_pref = old_tp.len().min(new_tp.len());
    let mut lo = 0usize;
    let mut hi = max_pref;
    while lo < hi {
        counters.tree_steps += 1;
        let mid = (lo + hi).div_ceil(2);
        if old_tree
            .same_seal(
                old_tp.start..(old_tp.start + mid),
                new_tree,
                new_tp.start..(new_tp.start + mid),
            )
            .1
        {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut pref = lo;
    // Never trim prefix pieces intersecting `edits` (`O(K log B)`).
    for ed in edits {
        if let Some(lim) = first_meet_pref(old_tree, &old_tp, old_bounds, ed.old_range) {
            pref = pref.min(lim);
        }
        if let Some(lim) = first_meet_pref(new_tree, &new_tp, new_bounds, ed.new_range) {
            pref = pref.min(lim);
        }
    }

    // Binary search longest identical suffix `0..suff_len` disjoint from `pref`.
    let max_suff = old_tp
        .len()
        .saturating_sub(pref)
        .min(new_tp.len().saturating_sub(pref));
    let mut s_lo = 0usize;
    let mut s_hi = max_suff;
    while s_lo < s_hi {
        counters.tree_steps += 1;
        let mid = (s_lo + s_hi).div_ceil(2);
        if old_tree
            .same_seal(
                (old_tp.end - mid)..old_tp.end,
                new_tree,
                (new_tp.end - mid)..new_tp.end,
            )
            .1
        {
            s_lo = mid;
        } else {
            s_hi = mid - 1;
        }
    }
    let mut suff = s_lo;
    // Never trim suffix pieces intersecting `edits` (`O(K log B)`).
    for ed in edits {
        if let Some(lim) = last_meet_suff(old_tree, &old_tp, old_bounds, ed.old_range) {
            suff = suff.min(lim);
        }
        if let Some(lim) = last_meet_suff(new_tree, &new_tp, new_bounds, ed.new_range) {
            suff = suff.min(lim);
        }
    }

    if pref + suff >= new_tp.len() {
        if pref > 0 {
            pref -= 1;
        } else {
            suff = suff.saturating_sub(1);
        }
    }

    if pref > 0 && old_tp.start + pref < old_tp.end {
        let old_mid_e = old_tp
            .end
            .saturating_sub(suff)
            .max(old_tp.start + pref + 1)
            .min(old_tp.end);
        let old_snap = old_tree.snap_split_delim_pieces(&old_tp, old_tp.start + pref, old_mid_e);
        pref = pref.min(old_snap.start - old_tp.start);
    }
    if suff > 0 && pref < old_tp.len().saturating_sub(suff) {
        let old_mid_s = (old_tp.start + pref).min(old_tp.end);
        let old_mid_e = old_tp.end - suff;
        let old_snap = old_tree.snap_split_delim_pieces(&old_tp, old_mid_s, old_mid_e);
        suff = suff.min(old_tp.end - old_snap.end);
    }
    if pref > 0 || suff > 0 {
        let new_mid_s = new_tp.start + pref;
        let new_mid_e = (new_tp.end - suff).max(new_mid_s + 1).min(new_tp.end);
        let new_snap = new_tree.snap_split_delim_pieces(&new_tp, new_mid_s, new_mid_e);
        pref = pref.min(new_snap.start - new_tp.start);
        suff = suff.min(new_tp.end - new_snap.end);
    }

    // Expand `[mid_start_p .. mid_end_p)` across any enclosing multi-piece non-`Phase::Delimiter`
    // inline frame (`Phase::Bracket`, `Phase::InlineLexical`, `Phase::PostText` — e.g. `Link`,
    // `Embed`, `Citations`, `Code`, `Formula`), or `Phase::Delimiter` frame when an
    // `ElemRole::InlineSidecar` was edited, in `O((1 + k) log B)`.
    if pref > 0 || suff > 0 {
        let cur_mid_s = new_tp.start + pref;
        let cur_mid_e = (new_tp.end - suff).max(cur_mid_s + 1).min(new_tp.end);
        let old_mid_s = (old_tp.start + pref).min(old_tp.end);
        let old_mid_e = old_tp.end.saturating_sub(suff).max(old_mid_s);
        let has_open_frames = (pref > 0
            && new_tree.inline_open_before(new_tp.start, cur_mid_s) > 0)
            || (suff > 0
                && cur_mid_e < new_tp.end
                && new_tree.inline_open_before(new_tp.start, cur_mid_e) > 0);
        if has_open_frames {
            let has_sc = diff_spans_have_inline_sc(
                old_tree,
                old_mid_s..old_mid_e,
                new_tree,
                cur_mid_s..cur_mid_e,
                table,
                counters,
            );
            let skip_delims = !has_sc;
            let mut cached_sec_edit: Option<bool> = None;

            if pref > 0
                && (!skip_delims || new_tree.non_delim_open_before(new_tp.start, cur_mid_s) > 0)
            {
                let (ms, _) = new_tree.piece_at(cur_mid_s).expect("cur_mid_s");
                let seeds_start = new_tree.open_inline_seeds_at_mode(
                    table,
                    new_tp.start,
                    cur_mid_s,
                    ms,
                    skip_delims,
                );
                for (st, _, start_b) in seeds_start {
                    let expand = table.spec_of(st.rule).is_some_and(|s| {
                        if matches!(s.phase, Phase::Delimiter) {
                            has_sc
                        } else if s.inline.is_some_and(|ih| ih.splits_section_scope) {
                            has_sc
                                || *cached_sec_edit.get_or_insert_with(|| {
                                    diff_spans_have_sec_edit(
                                        (old_store, old_tree, old_mid_s..old_mid_e),
                                        (new_store, new_tree, cur_mid_s..cur_mid_e),
                                        table,
                                        counters,
                                    )
                                })
                        } else {
                            true
                        }
                    });
                    if expand {
                        if let Some((op_p, _, _)) = new_tree.piece_at_byte(start_b) {
                            pref = pref.min(op_p.saturating_sub(new_tp.start));
                        }
                    }
                }
            }

            let next_mid_s = new_tp.start + pref;
            let next_mid_e = (new_tp.end - suff).max(next_mid_s + 1).min(new_tp.end);
            if suff > 0
                && next_mid_e < new_tp.end
                && (!skip_delims || new_tree.non_delim_open_before(new_tp.start, next_mid_e) > 0)
            {
                let (me_pos, _) = new_tree.piece_at(next_mid_e).expect("next_mid_e");
                let seeds_end = new_tree.open_inline_seeds_at_mode(
                    table,
                    new_tp.start,
                    next_mid_e,
                    me_pos,
                    skip_delims,
                );
                let ends_after = new_tree.open_inline_ends_after_mode(
                    table,
                    next_mid_e,
                    new_tp.end,
                    me_pos,
                    skip_delims,
                );
                for ((st, _, _), &end_b) in seeds_end.iter().rev().zip(ends_after.iter()) {
                    let expand = table.spec_of(st.rule).is_some_and(|s| {
                        if matches!(s.phase, Phase::Delimiter) {
                            has_sc
                        } else if s.inline.is_some_and(|ih| ih.splits_section_scope) {
                            has_sc
                                || *cached_sec_edit.get_or_insert_with(|| {
                                    diff_spans_have_sec_edit(
                                        (old_store, old_tree, old_mid_s..old_mid_e),
                                        (new_store, new_tree, cur_mid_s..cur_mid_e),
                                        table,
                                        counters,
                                    )
                                })
                        } else {
                            true
                        }
                    });
                    if expand {
                        if let Some((cl_p, _, _)) =
                            new_tree.piece_at_byte(end_b.saturating_sub(1).max(me_pos))
                        {
                            let mut cl_end = (cl_p + 1).min(new_tp.end);
                            if cl_end < new_tp.end {
                                let next_starts_sc =
                                    new_tree.piece_item(cl_end).is_some_and(|nr| {
                                        nr.tape.first().is_some_and(|tr| {
                                            tr.tag == RecTag::ENTER
                                                && tr.rel_start == 0
                                                && table
                                                    .spec_of(RuleId(tr.rule_or_depth))
                                                    .is_some_and(|s| {
                                                        s.semantic.role == ElemRole::InlineSidecar
                                                    })
                                        })
                                    });
                                if next_starts_sc {
                                    cl_end += 1;
                                }
                            }
                            suff = suff.min(new_tp.end.saturating_sub(cl_end));
                        }
                    }
                }
            }
        }
    }

    // If `pref` ends mid-line (`!ends_line()`), verify the line's closing sidecars did not change!
    if pref > 0
        && new_tree
            .piece_item(new_tp.start + pref - 1)
            .is_some_and(|r| !r.exit_state().ends_line())
    {
        let old_cl = find_line_close_piece(old_tree, &old_tp, old_tp.start + pref - 1);
        let new_cl = find_line_close_piece(new_tree, &new_tp, new_tp.start + pref - 1);
        let same_tail_sc = match (old_tree.piece_item(old_cl), new_tree.piece_item(new_cl)) {
            (Some(or), Some(nr)) => piece_sidecar_form(or, table) == piece_sidecar_form(nr, table),
            _ => false,
        };
        if !same_tail_sc {
            pref = find_line_open_piece(new_tree, &new_tp, new_tp.start + pref - 1) - new_tp.start;
        }
    }

    // If `suff` begins mid-line (`!ends_line()` on preceding piece), verify the line's opening block state
    // and closing sidecars did not change!
    if suff > 0 {
        let before_suff = new_tp.end - suff - 1;
        if new_tree
            .piece_item(before_suff)
            .is_some_and(|r| !r.exit_state().ends_line())
        {
            let old_open_p = find_line_open_piece(old_tree, &old_tp, old_tp.end - suff);
            let new_open_p = find_line_open_piece(new_tree, &new_tp, new_tp.end - suff);
            let old_cl = find_line_close_piece(old_tree, &old_tp, old_tp.end - suff);
            let new_cl = find_line_close_piece(new_tree, &new_tp, new_tp.end - suff);
            let same_line_shell = match (
                old_tree.piece_item(old_open_p),
                new_tree.piece_item(new_open_p),
                old_tree.piece_item(old_cl),
                new_tree.piece_item(new_cl),
            ) {
                (Some(oo), Some(no), Some(oc), Some(nc)) => {
                    piece_block_enter_states(oo, table) == piece_block_enter_states(no, table)
                        && piece_sidecar_form(oc, table) == piece_sidecar_form(nc, table)
                }
                _ => false,
            };
            if !same_line_shell {
                let nc_ends_line = new_tree
                    .piece_item(new_cl)
                    .is_some_and(|r| r.exit_state().ends_line());
                suff = if nc_ends_line {
                    new_tp.end.saturating_sub(new_cl + 1)
                } else {
                    0
                };
            }
        }
    }

    if pref + suff >= new_tp.len() {
        // At least 1 sub-part must be reported for a changed tile.
        if pref > 0 {
            pref -= 1;
        } else {
            suff = suff.saturating_sub(1);
        }
    }
    if pref == 0 && suff == 0 {
        return Box::new([new_bounds]);
    }

    let mut mid_start_p = new_tp.start + pref;
    let mut mid_end_p = (new_tp.end - suff).max(mid_start_p + 1).min(new_tp.end);
    if let Some(ext) = extra_part {
        let clamp_hi = new_bounds.end.saturating_sub(1).max(new_bounds.start);
        if let Some((ep_lo, _, _)) =
            new_tree.piece_at_byte(ext.start.clamp(new_bounds.start, clamp_hi))
        {
            mid_start_p = mid_start_p.min(ep_lo.max(new_tp.start));
        }
        if ext.end > new_bounds.start {
            if let Some((ep_hi, _, _)) =
                new_tree.piece_at_byte(ext.end.saturating_sub(1).clamp(new_bounds.start, clamp_hi))
            {
                mid_end_p = mid_end_p.max((ep_hi + 1).min(new_tp.end));
            }
        }
    }
    let snapped = new_tree.snap_split_delim_pieces(&new_tp, mid_start_p, mid_end_p);
    let (ms, _) = new_tree.piece_at(snapped.start).expect("mid_start");
    let (me_s, me_r) = new_tree.piece_at(snapped.end - 1).expect("mid_end");
    Box::new([Bounds::new(ms, me_s + me_r.piece_bytes())])
}

#[derive(Default)]
struct ScopeMemo {
    shells: BTreeMap<usize, Vec<ShellItem>>,
    cont_exact: BTreeMap<(usize, usize), Option<ScopeWindowInfo>>,
    cont_inner: Vec<(usize, Range<usize>, ScopeWindowInfo)>,
    peer_exact: BTreeMap<(usize, usize), Option<ScopeWindowInfo>>,
    peer_inner: Vec<(usize, Range<usize>, ScopeWindowInfo)>,
    tail_peer: BTreeMap<(usize, usize), Option<ScopeWindowInfo>>,
    def_peer: BTreeMap<(usize, usize), Option<ScopeWindowInfo>>,
}

impl ScopeMemo {
    fn cont_scope(
        &mut self,
        tree: &TileTree,
        table: &PhaseTable,
        piece_idx: usize,
        depth: usize,
        span_end: usize,
    ) -> Option<ScopeWindowInfo> {
        if let Some(res) = self.cont_exact.get(&(piece_idx, depth)) {
            return res.clone();
        }
        for (d, inner_span, sc) in &self.cont_inner {
            if *d == depth && inner_span.contains(&piece_idx) {
                return Some(sc.clone());
            }
        }
        let res = tree.container_scope_at(table, piece_idx, depth, span_end);
        self.cont_exact.insert((piece_idx, depth), res.clone());
        if let Some(ref sc) = res {
            if sc.start_piece + 2 < sc.end_piece {
                self.cont_inner
                    .push((depth, (sc.start_piece + 1)..(sc.end_piece - 1), sc.clone()));
            }
        }
        res
    }

    fn peer_scope(
        &mut self,
        tree: &TileTree,
        table: &PhaseTable,
        piece_idx: usize,
        depth: usize,
        span_end: usize,
    ) -> Option<ScopeWindowInfo> {
        if let Some(res) = self.peer_exact.get(&(piece_idx, depth)) {
            return res.clone();
        }
        for (d, inner_span, sc) in &self.peer_inner {
            if *d == depth && inner_span.contains(&piece_idx) {
                return Some(sc.clone());
            }
        }
        let res = tree.peer_group_around(table, piece_idx, depth, span_end);
        self.peer_exact.insert((piece_idx, depth), res.clone());
        if let Some(ref sc) = res {
            if sc.start_piece + 2 < sc.end_piece {
                self.peer_inner
                    .push((depth, (sc.start_piece + 1)..(sc.end_piece - 1), sc.clone()));
            }
        }
        res
    }

    fn tail_peer_scope(
        &mut self,
        tree: &TileTree,
        table: &PhaseTable,
        piece_idx: usize,
        depth: usize,
        span_end: usize,
    ) -> Option<ScopeWindowInfo> {
        self.tail_peer
            .entry((piece_idx, depth))
            .or_insert_with(|| tree.tail_peer_group_around(table, piece_idx, depth, span_end))
            .clone()
    }

    fn def_scope(
        &mut self,
        tree: &TileTree,
        table: &PhaseTable,
        piece_idx: usize,
        depth: usize,
        span_end: usize,
    ) -> Option<ScopeWindowInfo> {
        self.def_peer
            .entry((piece_idx, depth))
            .or_insert_with(|| tree.def_group_around(table, piece_idx, depth, span_end))
            .clone()
    }
}

fn cached_outer_shells<'a>(
    memo: &'a mut ScopeMemo,
    tree: &TileTree,
    store: &TextStore,
    table: &PhaseTable,
    tp_start: usize,
    span_end: usize,
) -> &'a [ShellItem] {
    if !memo.shells.contains_key(&tp_start) {
        let built = extract_outer_shells(memo, tree, store, table, tp_start, span_end);
        memo.shells.insert(tp_start, built);
    }
    memo.shells.get(&tp_start).map_or(&[], Vec::as_slice)
}

fn collect_scope_probes(
    new_tree: &TileTree,
    table: &PhaseTable,
    new_splices: &[Range<usize>],
    new_doc_span_end: usize,
    memo: &mut ScopeMemo,
) -> BTreeSet<usize> {
    let mut probe_pieces: BTreeSet<usize> = BTreeSet::new();
    let new_count = new_tree.piece_count();
    if new_count == 0 {
        return probe_pieces;
    }
    for new_sp in new_splices {
        let lo = new_sp.start.saturating_sub(1);
        let hi = (new_sp.end + 1).min(new_count);
        for p in lo..hi {
            probe_pieces.insert(p);
        }
        if let Some(first_t) = new_tree.tile_of(new_sp.start.min(new_count - 1)) {
            if first_t > 0 {
                if let Some(prev_tp) = new_tree.tile_pieces(first_t - 1) {
                    probe_pieces.insert(prev_tp.start);
                }
            }
        }
        if let Some(last_t) = new_tree.tile_of(new_sp.end.saturating_sub(1).min(new_count - 1)) {
            if let Some(next_tp) = new_tree.tile_pieces(last_t + 1) {
                probe_pieces.insert(next_tp.start);
            }
        }
        let hi_last = hi.saturating_sub(1);
        let skip_second = hi_last == lo
            || (new_tree.tile_of(hi_last) == new_tree.tile_of(lo)
                && match (new_tree.piece_item(lo), new_tree.piece_item(hi_last)) {
                    (Some(r0), Some(r1)) => {
                        r0.entry_state().containers == r1.entry_state().containers
                            && r0.exit_state().containers == r1.exit_state().containers
                    }
                    _ => false,
                });
        let add_scope_ends = |sc: &ScopeWindowInfo, dst: &mut BTreeSet<usize>| {
            if sc.start_piece < sc.end_piece {
                dst.insert(sc.start_piece);
                dst.insert(sc.end_piece - 1);
            }
            if sc.start_piece + 1 < sc.end_piece {
                dst.insert(sc.start_piece + 1);
                dst.insert(sc.end_piece.saturating_sub(2).max(sc.start_piece));
            }
        };
        let seeds: &[usize] = if skip_second { &[lo] } else { &[lo, hi_last] };
        for &seed_p in seeds {
            probe_pieces.insert(seed_p);
            if let Some(rec) = new_tree.piece_item(seed_p) {
                let max_d = rec
                    .entry_state()
                    .container_depth()
                    .max(rec.exit_state().container_depth());
                for d in 0..max_d {
                    if let Some(sc) = memo.cont_scope(new_tree, table, seed_p, d, new_doc_span_end)
                    {
                        add_scope_ends(&sc, &mut probe_pieces);
                    }
                    let cont_hook = rec
                        .entry_state()
                        .containers
                        .get(d)
                        .or_else(|| rec.exit_state().containers.get(d))
                        .and_then(|&(st, _)| {
                            table
                                .spec_of(st.rule)
                                .and_then(|s| s.block)
                                .map(|b| (b.wrap_shell.is_some(), (b.peer_kind)(st)))
                        });
                    if let Some((has_wrap, pk)) = cont_hook {
                        if has_wrap || matches!(pk, BlockPeerKind::DefBody) {
                            if let Some(peers) =
                                memo.peer_scope(new_tree, table, seed_p, d, new_doc_span_end)
                            {
                                add_scope_ends(&peers, &mut probe_pieces);
                            }
                        }
                        if matches!(pk, BlockPeerKind::DefBody) {
                            if let Some(def_sc) =
                                memo.def_scope(new_tree, table, seed_p, d, new_doc_span_end)
                            {
                                add_scope_ends(&def_sc, &mut probe_pieces);
                            }
                        }
                    }
                }
                let in_d = rec.entry_state().container_depth();
                let out_d = rec.exit_state().container_depth();
                let depths = if in_d == out_d {
                    [Some(in_d), None]
                } else {
                    [Some(in_d), Some(out_d)]
                };
                let has_second_peer =
                    rec.skeleton.scope.blocks > 1 || rec.skeleton.balance != Balance::default();
                for leaf_d in depths.into_iter().flatten() {
                    if let Some(peers) =
                        memo.peer_scope(new_tree, table, seed_p, leaf_d, new_doc_span_end)
                    {
                        add_scope_ends(&peers, &mut probe_pieces);
                    }
                    if has_second_peer {
                        if let Some(peers) =
                            memo.tail_peer_scope(new_tree, table, seed_p, leaf_d, new_doc_span_end)
                        {
                            add_scope_ends(&peers, &mut probe_pieces);
                        }
                    }
                }
            }
        }
    }
    probe_pieces
}

fn collect_altered_shell_owners(
    prior: &DriverState,
    (new_text, new_tree, new_doc_span_end): (&TextStore, &TileTree, usize),
    table: &PhaseTable,
    probe_pieces: &BTreeSet<usize>,
    (old_memo, new_memo): (&mut ScopeMemo, &mut ScopeMemo),
    cand_owners: &mut BTreeSet<OwnerId>,
) {
    let new_count = new_tree.piece_count();
    if new_count == 0 || prior.tree.piece_count() == 0 {
        return;
    }
    let mut probed_tiles: BTreeSet<OwnerId> = BTreeSet::new();
    let mut sweep_bounds: Vec<Bounds> = Vec::new();
    let mut old_sweep_bounds: Vec<Bounds> = Vec::new();

    for &p_idx in probe_pieces {
        let Some(t_idx) = new_tree.tile_of(p_idx) else {
            continue;
        };
        let Some(new_tp) = new_tree.tile_pieces(t_idx) else {
            continue;
        };
        let Some(first_new) = new_tree.piece_item(new_tp.start) else {
            continue;
        };
        let tile_owner = first_new.owner_id;
        if !probed_tiles.insert(tile_owner) {
            continue;
        }
        let Some(&old_ord) = prior.relations.owner_order(tile_owner) else {
            continue;
        };
        let Some((old_tp_start, _, old_rec)) = prior.tree.piece_at_order_key(old_ord) else {
            continue;
        };
        if old_rec.owner_id != tile_owner {
            continue;
        }
        let Some(old_t_idx) = prior.tree.tile_of(old_tp_start) else {
            continue;
        };
        if prior
            .tree
            .tile_pieces(old_t_idx)
            .is_none_or(|otp| otp.start != old_tp_start)
        {
            continue;
        }

        let new_chain = cached_outer_shells(
            new_memo,
            new_tree,
            new_text,
            table,
            new_tp.start,
            new_doc_span_end,
        );
        let old_chain = cached_outer_shells(
            old_memo,
            &prior.tree,
            &prior.text,
            table,
            old_tp_start,
            prior.doc_span_end,
        );
        let new_multi: Vec<&ShellItem> = new_chain
            .iter()
            .filter(|it| it.spans_multiple_tiles)
            .collect();
        let old_multi: Vec<&ShellItem> = old_chain
            .iter()
            .filter(|it| it.spans_multiple_tiles)
            .collect();

        for (depth_idx, &item) in new_multi.iter().enumerate() {
            let altered_form = old_multi
                .get(depth_idx)
                .is_none_or(|old_item| !same_shell_form(&old_item.head, &item.head));
            if altered_form {
                if !sweep_bounds.contains(&item.bounds) {
                    sweep_bounds.push(item.bounds);
                }
                if let Some(&old_item) = old_multi.get(depth_idx) {
                    if !old_sweep_bounds.contains(&old_item.bounds) {
                        old_sweep_bounds.push(old_item.bounds);
                    }
                }
            }
        }
        if old_multi.len() > new_multi.len() {
            for &old_item in &old_multi[new_multi.len()..] {
                if !old_sweep_bounds.contains(&old_item.bounds) {
                    old_sweep_bounds.push(old_item.bounds);
                }
            }
        }
    }

    let doc_bytes = new_text.len_bytes();
    if doc_bytes > 0 {
        for sb in sweep_bounds {
            if sb.start >= sb.end {
                continue;
            }
            let Some((p_lo, _, _)) = new_tree.piece_at_byte(sb.start.min(doc_bytes - 1)) else {
                continue;
            };
            let Some((p_hi, _, _)) =
                new_tree.piece_at_byte(sb.end.saturating_sub(1).min(doc_bytes - 1))
            else {
                continue;
            };
            if let (Some(t_lo), Some(t_hi)) = (new_tree.tile_of(p_lo), new_tree.tile_of(p_hi)) {
                for t in t_lo..=t_hi {
                    if let Some(ow) = tile_owner_in(new_tree, t) {
                        cand_owners.insert(ow);
                    }
                }
            }
        }
    }

    let old_doc_bytes = prior.text.len_bytes();
    if old_doc_bytes > 0 {
        for sb in old_sweep_bounds {
            if sb.start >= sb.end {
                continue;
            }
            let Some((p_lo, _, _)) = prior.tree.piece_at_byte(sb.start.min(old_doc_bytes - 1))
            else {
                continue;
            };
            let Some((p_hi, _, _)) = prior
                .tree
                .piece_at_byte(sb.end.saturating_sub(1).min(old_doc_bytes - 1))
            else {
                continue;
            };
            if let (Some(t_lo), Some(t_hi)) = (prior.tree.tile_of(p_lo), prior.tree.tile_of(p_hi)) {
                for t in t_lo..=t_hi {
                    if let Some(ow) = tile_owner_in(&prior.tree, t) {
                        cand_owners.insert(ow);
                    }
                }
            }
        }
    }
}

fn collect_table_delim_holes(
    tree: &TileTree,
    doc_len: usize,
    shell_b: Bounds,
    delim_b: Bounds,
) -> crate::text::HoleList {
    let mut holes = crate::text::HoleList::new();
    if doc_len == 0 {
        return holes;
    }
    let mut op_end = shell_b.start;
    if shell_b.start < doc_len {
        if let Some((_, op_s, op_rec)) = tree.piece_at_byte(shell_b.start) {
            op_end = op_s + op_rec.piece_bytes();
            for &h in &op_rec.skeleton.rel_holes {
                holes.push_merged(Bounds::new(op_s + h.start, op_s + h.end));
            }
        }
    }
    if delim_b.start >= op_end && delim_b.start < doc_len {
        if let Some((_, d_s, d_rec)) = tree.piece_at_byte(delim_b.start) {
            for &h in &d_rec.skeleton.rel_holes {
                holes.push_merged(Bounds::new(d_s + h.start, d_s + h.end));
            }
        }
    }
    holes
}

fn same_table_shell_columns(
    (prior, table, pos_map): (&DriverState, &PhaseTable, &PositionMap),
    (new_text, new_tree): (&TextStore, &TileTree),
    old_item: &ShellItem,
    item: &ShellItem,
) -> bool {
    match (old_item.table_state, item.table_state) {
        (None, None) => true,
        (Some(old_st), Some(new_st)) => {
            if old_st.rule != new_st.rule
                || old_st.word_a != new_st.word_a
                || (old_st.flag & 2) != (new_st.flag & 2)
            {
                return false;
            }
            let Some(bh) = table.spec_of(new_st.rule).and_then(|s| s.block) else {
                return true;
            };
            let (Some(delim_fn), Some(same_fn)) = (bh.table_delim_bounds, bh.same_table_columns)
            else {
                return true;
            };
            let old_d = delim_fn(&prior.text, old_item.bounds, old_st);
            let new_d = delim_fn(new_text, item.bounds, new_st);
            let old_len = old_d.end.saturating_sub(old_d.start);
            let new_len = new_d.end.saturating_sub(new_d.start);
            let old_holes = collect_table_delim_holes(
                &prior.tree,
                prior.text.len_bytes(),
                old_item.bounds,
                old_d,
            );
            let new_holes =
                collect_table_delim_holes(new_tree, new_text.len_bytes(), item.bounds, new_d);
            if old_len == new_len
                && !edits_meet_bounds(&pos_map.edits, Some(old_d), Some(new_d))
                && old_holes.as_slice().is_empty()
                && new_holes.as_slice().is_empty()
            {
                return true;
            }
            let mut kept_pref = if pos_map.old_to_new(old_d.start, Side::Right) == new_d.start {
                old_len.min(new_len)
            } else {
                0
            };
            let mut kept_suff = if pos_map.old_to_new(old_d.end, Side::Left) == new_d.end {
                old_len.min(new_len)
            } else {
                0
            };
            for ed in &pos_map.edits {
                let touches_old =
                    ed.old_range.start <= old_d.end && ed.old_range.end >= old_d.start;
                let touches_new =
                    ed.new_range.start <= new_d.end && ed.new_range.end >= new_d.start;
                if touches_old || touches_new {
                    kept_pref = kept_pref
                        .min(ed.old_range.start.saturating_sub(old_d.start))
                        .min(ed.new_range.start.saturating_sub(new_d.start));
                    kept_suff = kept_suff
                        .min(old_d.end.saturating_sub(ed.old_range.end))
                        .min(new_d.end.saturating_sub(ed.new_range.end));
                }
            }
            kept_suff = kept_suff
                .min(old_len.saturating_sub(kept_pref))
                .min(new_len.saturating_sub(kept_pref));
            same_fn(
                (&prior.text, old_d, old_holes.as_slice(), old_st),
                (new_text, new_d, new_holes.as_slice(), new_st),
                (kept_pref, kept_suff),
            )
        }
        _ => false,
    }
}

#[allow(clippy::too_many_lines, clippy::cast_possible_truncation)]
fn compute_container_deltas(
    prior: &DriverState,
    (new_text, new_tree, new_relations, new_doc_span_end): (
        &TextStore,
        &TileTree,
        &RelationIndex,
        usize,
    ),
    (table, pos_map): (&PhaseTable, &PositionMap),
    probe_pieces: &BTreeSet<usize>,
    (old_memo, new_memo): (&mut ScopeMemo, &mut ScopeMemo),
    tiles: &[TileDelta],
) -> Vec<ContainerDelta> {
    let new_count = new_tree.piece_count();
    if new_count == 0 || prior.tree.piece_count() == 0 {
        return Vec::new();
    }
    let structure_owners: BTreeSet<OwnerId> = tiles
        .iter()
        .filter(|t| t.causes.has(Cause::Structure))
        .map(|t| t.owner)
        .collect();

    let _ = new_relations;
    let _ = ShellField::Anchor;
    let mut probed_tiles: BTreeSet<OwnerId> = BTreeSet::new();
    let mut acc: BTreeMap<(OwnerId, u16), (Bounds, ShellFields)> = BTreeMap::new();

    for &p_idx in probe_pieces {
        let Some(t_idx) = new_tree.tile_of(p_idx) else {
            continue;
        };
        let Some(new_tp) = new_tree.tile_pieces(t_idx) else {
            continue;
        };
        let Some(first_new) = new_tree.piece_item(new_tp.start) else {
            continue;
        };
        let tile_owner = first_new.owner_id;
        if structure_owners.contains(&tile_owner) || !probed_tiles.insert(tile_owner) {
            continue;
        }
        let Some(&old_ord) = prior.relations.owner_order(tile_owner) else {
            continue;
        };
        let Some((old_tp_start, _, old_rec)) = prior.tree.piece_at_order_key(old_ord) else {
            continue;
        };
        if old_rec.owner_id != tile_owner {
            continue;
        }
        let Some(old_t_idx) = prior.tree.tile_of(old_tp_start) else {
            continue;
        };
        if prior
            .tree
            .tile_pieces(old_t_idx)
            .is_none_or(|otp| otp.start != old_tp_start)
        {
            continue;
        }

        let new_chain = cached_outer_shells(
            new_memo,
            new_tree,
            new_text,
            table,
            new_tp.start,
            new_doc_span_end,
        );
        let old_chain = cached_outer_shells(
            old_memo,
            &prior.tree,
            &prior.text,
            table,
            old_tp_start,
            prior.doc_span_end,
        );
        let new_multi: Vec<&ShellItem> = new_chain
            .iter()
            .filter(|it| it.spans_multiple_tiles)
            .collect();
        let old_multi: Vec<&ShellItem> = old_chain
            .iter()
            .filter(|it| it.spans_multiple_tiles)
            .collect();

        for (depth_idx, &item) in new_multi.iter().enumerate() {
            let Some(&old_item) = old_multi.get(depth_idx) else {
                continue;
            };
            if !same_shell_form(&old_item.head, &item.head) {
                continue;
            }
            let same_cols = same_table_shell_columns(
                (prior, table, pos_map),
                (new_text, new_tree),
                old_item,
                item,
            );
            let altered = diff_shell_fields(&old_item.head, &item.head, same_cols);
            if !altered.is_vacant() {
                let depth_u16 = depth_idx as u16;
                let slot = acc
                    .entry((item.opener_owner, depth_u16))
                    .or_insert((item.bounds, ShellFields::NONE));
                slot.0 = item.bounds;
                slot.1 = slot.1.union(altered);
            }
        }
    }

    let mut out: Vec<ContainerDelta> = acc
        .into_iter()
        .map(
            |((opener_owner, depth), (bounds, altered_fields))| ContainerDelta {
                opener_owner,
                bounds,
                depth,
                altered_fields,
            },
        )
        .collect();
    out.sort_by_key(|c| (c.bounds.start, c.depth, c.opener_owner.0));
    out
}

struct ShellItem {
    opener_owner: OwnerId,
    bounds: Bounds,
    spans_multiple_tiles: bool,
    head: NodeHead,
    table_state: Option<ElemState>,
}

#[allow(clippy::too_many_lines)]
fn extract_outer_shells(
    memo: &mut ScopeMemo,
    tree: &TileTree,
    store: &TextStore,
    table: &PhaseTable,
    piece_idx: usize,
    doc_span_end: usize,
) -> Vec<ShellItem> {
    let Some((piece_start, rec)) = tree.piece_at(piece_idx) else {
        return Vec::new();
    };
    let mut items: Vec<ShellItem> = Vec::new();

    let is_multi_tile = |sc: &ScopeWindowInfo| -> bool {
        if sc.end_piece.saturating_sub(sc.start_piece) <= 1 {
            return false;
        }
        tree.tile_of(sc.start_piece) != tree.tile_of(sc.end_piece - 1)
    };

    // 1. Enclosing `entry.containers` (`0..kept_d` + any closing inside `piece_idx`), plus any `Phase::Container` opened on `piece_idx` itself!
    let check_containers = collect_piece_containers(table, rec);

    for &(d, c_st) in &check_containers {
        let Some(bh) = table.spec_of(c_st.rule).and_then(|s| s.block) else {
            continue;
        };
        let cont_sc = memo.cont_scope(tree, table, piece_idx, d, doc_span_end);
        let cont_multi_piece = cont_sc
            .as_ref()
            .is_some_and(|s| s.end_piece.saturating_sub(s.start_piece) > 1);
        if let Some(wrap_fn) = bh.wrap_shell {
            if let Some(group) = memo.peer_scope(tree, table, piece_idx, d, doc_span_end) {
                if let Some(op_rec) = tree.piece_item(group.start_piece) {
                    let first_st = find_enter_state_at_depth(table, op_rec, d, c_st.rule)
                        .map_or(c_st, |(_, s)| s);
                    let mut shell = Node::new(wrap_fn(first_st, !group.loose), Bounds::new(0, 0));
                    shell.anchor = resolve_anchor_in_tree(tree, table, &group);
                    items.push(ShellItem {
                        opener_owner: op_rec.owner_id,
                        bounds: group.bounds,
                        spans_multiple_tiles: cont_multi_piece || is_multi_tile(&group),
                        head: NodeHead {
                            shell,
                            slot: 0,
                            closed: true,
                            opener: None,
                        },
                        table_state: None,
                    });
                }
            }
        }
        if matches!((bh.peer_kind)(c_st), BlockPeerKind::DefBody) {
            if let Some(def_sc) = memo.def_scope(tree, table, piece_idx, d, doc_span_end) {
                if let Some(op_rec) = tree.piece_item(def_sc.start_piece) {
                    let shell = Node::new(
                        Kind::Definition {
                            term: Vec::new(),
                            bodies: Vec::new(),
                            compact: def_sc.def_compact,
                        },
                        Bounds::new(0, 0),
                    );
                    items.push(ShellItem {
                        opener_owner: op_rec.owner_id,
                        bounds: def_sc.bounds,
                        spans_multiple_tiles: cont_multi_piece || is_multi_tile(&def_sc),
                        head: NodeHead {
                            shell,
                            slot: def_sc.def_body_slot,
                            closed: true,
                            opener: None,
                        },
                        table_state: None,
                    });
                }
            }
            continue;
        }
        if let Some(sc) = cont_sc {
            if let Some((op_start, op_rec)) = tree.piece_at(sc.start_piece) {
                if let Some(built) =
                    build_shell_from_opener(tree, store, table, (op_start, op_rec), (d, c_st), &sc)
                {
                    items.push(ShellItem {
                        opener_owner: op_rec.owner_id,
                        bounds: sc.bounds,
                        spans_multiple_tiles: cont_multi_piece || is_multi_tile(&sc),
                        head: built.0,
                        table_state: built.1,
                    });
                }
            }
        }
    }

    // 2. Peer-fused leaf/table/anchored block at `rec.exit_state().container_depth()`.
    let cands_d = check_containers.last().map_or(0, |&(d, _)| d + 1);
    let leaf_d = rec.exit_state().container_depth().max(cands_d);
    let had_cont = check_containers.iter().any(|&(cd, _)| cd == leaf_d);
    let head_peer = memo.peer_scope(tree, table, piece_idx, leaf_d, doc_span_end);
    let need_tail_peer =
        rec.skeleton.scope.blocks > 1 || rec.skeleton.balance != Balance::default();
    let tail_peer = need_tail_peer
        .then(|| memo.tail_peer_scope(tree, table, piece_idx, leaf_d, doc_span_end))
        .flatten()
        .filter(|tp_item| {
            head_peer
                .as_ref()
                .is_none_or(|hp| hp.bounds != tp_item.bounds)
        });
    for group in [head_peer, tail_peer].into_iter().flatten() {
        let is_multi_piece = group.end_piece.saturating_sub(group.start_piece) > 1;
        if is_multi_tile(&group) || is_multi_piece {
            if let Some((op_start, op_rec)) = tree.piece_at(group.start_piece) {
                let present = items
                    .iter()
                    .any(|it| it.opener_owner == op_rec.owner_id && it.bounds == group.bounds);
                if present {
                    continue;
                }
                let rel_s = group.bounds.start.saturating_sub(op_start);
                if let Some(l_st) = find_flow_state_at_depth(table, op_rec, leaf_d, rel_s) {
                    let l_spec = table.spec_of(l_st.rule);
                    let is_cont = l_spec.is_some_and(|s| s.phase == Phase::Container);
                    let l_pk = l_spec.and_then(|s| s.block).map(|b| (b.peer_kind)(l_st));
                    if matches!(
                        l_pk,
                        Some(BlockPeerKind::RawLines {
                            fenced: false,
                            closer_mask: 0,
                            ..
                        })
                    ) && group.start_piece < piece_idx
                        && group.bounds.end <= piece_start
                    {
                        continue;
                    }
                    let is_table = matches!(l_pk, Some(BlockPeerKind::Table { .. }));
                    if !is_multi_tile(&group) && !is_table {
                        continue;
                    }
                    // Check if `l_st` also has a `wrap_shell` (e.g. `List` when `piece_idx` is `#list#` after `List`)!
                    if let Some(wrap_fn) = l_spec.and_then(|s| s.block).and_then(|b| b.wrap_shell) {
                        let mut shell = Node::new(wrap_fn(l_st, !group.loose), Bounds::new(0, 0));
                        shell.anchor = resolve_anchor_in_tree(tree, table, &group);
                        items.push(ShellItem {
                            opener_owner: op_rec.owner_id,
                            bounds: group.bounds,
                            spans_multiple_tiles: true,
                            head: NodeHead {
                                shell,
                                slot: 0,
                                closed: true,
                                opener: None,
                            },
                            table_state: None,
                        });
                    } else if !(is_cont
                        && (had_cont || !group.anchored || group.start_piece >= piece_idx))
                    {
                        if let Some(built) = build_shell_from_opener(
                            tree,
                            store,
                            table,
                            (op_start, op_rec),
                            (leaf_d, l_st),
                            &group,
                        ) {
                            items.push(ShellItem {
                                opener_owner: op_rec.owner_id,
                                bounds: group.bounds,
                                spans_multiple_tiles: true,
                                head: built.0,
                                table_state: built.1,
                            });
                        }
                    }
                }
            }
        }
    }

    items
}
