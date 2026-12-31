//! Persistent shift-invariant piece tree (`TileTree`) and `O(log B)` lookahead/host adapters (`L4`).
//!
//! Every [`PieceRecord`] stores piece-relative syntax tapes (`0..=piece_bytes`), normalized
//! shift-invariant boundary [`CheckpointState`]s, and `Arc`-shared [`PieceInlineCache`]s.
//! Absolute document byte offsets exist nowhere inside [`PieceRecord`], so untouched pieces
//! across BOF, middle, and EOF edits remain pointer-identical (`O(1)` subtree sharing).

use crate::ast::{Attributes, Bounds};
use crate::contract::{
    DefKey, DefRecord, ElemState, HostId, MarkRole, MarkState, Miss, OwnerId, Phase, ProfileId,
    RecTag, RuleId, TapeAux, TapeRec, EXIT_FOLDED, NONE_LINK,
};
use crate::kernel::inline::{
    build_veiled_mid_piece_cache, BareMark, HostPieceAccess, HostPieceRef, PieceInlineCache,
};
use crate::kernel::probe::{
    is_hole_rec, BlockPeerKind, BraState, ByteMask, DelimState, DraftEvent, ElemRole, FlowKind,
    PrefixLeaf, SliceResume, SpanOps, UrlExtent, EXIT_BEFORE_PIECE, SPLIT_CONT_LEAF,
};
use crate::kernel::run::PieceScanRef;
use crate::kernel::seam::{
    compose_bra_tree_span, BraTransfer, DelimTransfer, HasSeamPiece, PieceSeam, SeamTreeCtx,
    WideTickIndex, VEILED_MID_BRA, VEILED_MID_DELIM,
};
use crate::kernel::table::PhaseTable;
use crate::kernel::walk::{SectionToken, TapeWalker};
use crate::session::index::{OrderKey, RelationIndex};
pub(crate) use crate::session::scope::token_leaf_fusion;
use crate::session::scope::{
    peer_fuses, token_side_of, Balance, Bares, Blocks, BodyRun, Bytes, DefRun, Depths, HeldDrop,
    InlineFrames, LeftBorder, NonDelimFrames, Orders, Peers, ReachSpan, RightBorder, RowCells,
    ScopeStats, Seal, Seals, Side, TextSeals, TileSpanStats, TileStats, Tiles, TokenRun, Tokens,
    VeilSpec, VeilTag,
};
use crate::sum::{SumTree, TreeItem, View, Visit, Walk};
use crate::text::{CloserMask, HoleList, HoleSlice, TextStore};
use crate::util::parts::{strip_line_end, StrMark};
use std::ops::Range;
use std::sync::Arc;

/// Normalizes an [`ElemState`] for shift-invariant boundary comparison (`aux = NONE_LINK`).
#[inline]
#[must_use]
pub const fn normalize_state(mut state: ElemState) -> ElemState {
    state.aux = NONE_LINK;
    state
}

fn encode_flow_kind(flow: FlowKind) -> u64 {
    match flow {
        FlowKind::Container { indent_cols } => 1 | (u64::from(indent_cols) << 8),
        FlowKind::ContainerHeader => 2,
        FlowKind::OneLine => 3,
        FlowKind::Prose => 4,
        FlowKind::RawLeaf {
            concrete,
            closer_mask,
        } => 5 | (u64::from(concrete) << 9) | (u64::from(closer_mask) << 16),
        FlowKind::TableRows => 6,
    }
}

fn mix_u64(mut h: u64, val: u64) -> u64 {
    h ^= val;
    h = h.wrapping_mul(0x0000_0100_0000_01B3);
    h ^ (h >> 29)
}

fn mix_state(mut h: u64, state: ElemState) -> u64 {
    h = mix_u64(h, u64::from(state.rule.0));
    h = mix_u64(h, u64::from(state.flag));
    h = mix_u64(h, u64::from(state.word_a));
    mix_u64(h, u64::from(state.word_b))
}

fn mix_slice_resume(mut h: u64, slice: SliceResume) -> u64 {
    h = mix_u64(
        h,
        u64::from(slice.at_line_border) | (u64::from(slice.mid_inline_host) << 1),
    );
    if let Some(st) = slice.state {
        h = mix_u64(h, 1);
        h = mix_state(h, st);
    } else {
        h = mix_u64(h, 0);
    }
    if let Some(sub) = slice.sub_state {
        h = mix_u64(h, 1);
        h = mix_state(h, sub);
    } else {
        h = mix_u64(h, 0);
    }
    h
}

/// Shift-invariant parser state at a piece boundary (`0` byte offsets).
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug)]
pub struct CheckpointState {
    pub profile_id: ProfileId,
    pub at_doc_start: bool,
    pub slice: SliceResume,
    pub containers: Arc<[(ElemState, FlowKind)]>,
    pub leaf: Option<(ElemState, FlowKind)>,
    pub in_prose_body: bool,
    pub peers_at_depth: Arc<[Option<ElemState>]>,
    pub blanks_at_depth: Arc<[bool]>,
    pub headed_at_depth: Arc<[bool]>,
    pub state_hash: u64,
}

impl PartialEq for CheckpointState {
    fn eq(&self, other: &Self) -> bool {
        self.state_hash == other.state_hash
            && self.profile_id == other.profile_id
            && self.at_doc_start == other.at_doc_start
            && self.slice == other.slice
            && self.leaf == other.leaf
            && self.in_prose_body == other.in_prose_body
            && (Arc::ptr_eq(&self.containers, &other.containers)
                || *self.containers == *other.containers)
            && (Arc::ptr_eq(&self.peers_at_depth, &other.peers_at_depth)
                || *self.peers_at_depth == *other.peers_at_depth)
            && (Arc::ptr_eq(&self.blanks_at_depth, &other.blanks_at_depth)
                || *self.blanks_at_depth == *other.blanks_at_depth)
            && (Arc::ptr_eq(&self.headed_at_depth, &other.headed_at_depth)
                || *self.headed_at_depth == *other.headed_at_depth)
    }
}

impl Eq for CheckpointState {}

/// Input bundle for [`CheckpointState::from_parts`].
pub struct CheckpointParts<'a> {
    pub profile_id: ProfileId,
    pub at_doc_start: bool,
    pub slice: SliceResume,
    pub containers: &'a [(ElemState, FlowKind)],
    pub leaf: Option<(ElemState, FlowKind)>,
    pub in_prose_body: bool,
    pub peers_at_depth: &'a [Option<ElemState>],
    pub blanks_at_depth: &'a [bool],
    pub headed_at_depth: &'a [bool],
}

impl CheckpointState {
    /// Initial checkpoint at byte `0` of a document.
    #[must_use]
    pub fn doc_start(profile_id: ProfileId) -> Self {
        Self::from_parts(&CheckpointParts {
            profile_id,
            at_doc_start: true,
            slice: SliceResume::LINE_START,
            containers: &[],
            leaf: None,
            in_prose_body: false,
            peers_at_depth: &[None],
            blanks_at_depth: &[false],
            headed_at_depth: &[false],
        })
    }

    #[must_use]
    pub fn from_parts(parts: &CheckpointParts<'_>) -> Self {
        Self::from_parts_with_prior(None, parts)
    }

    #[must_use]
    pub fn from_parts_with_prior(prior: Option<&Self>, parts: &CheckpointParts<'_>) -> Self {
        let norm_slice = SliceResume {
            state: parts.slice.state.map(normalize_state),
            sub_state: parts.slice.sub_state.map(normalize_state),
            at_line_border: parts.slice.at_line_border,
            mid_inline_host: parts.slice.mid_inline_host,
        };
        let depth = parts.containers.len();
        let same_containers = prior.is_some_and(|p| {
            p.containers.len() == depth
                && p.containers
                    .iter()
                    .zip(parts.containers.iter())
                    .all(|(&(ps, pf), &(rs, rf))| ps == normalize_state(rs) && pf == rf)
        });
        let norm_containers: Arc<[(ElemState, FlowKind)]> = if same_containers {
            Arc::clone(&prior.expect("checked Some").containers)
        } else {
            parts
                .containers
                .iter()
                .map(|&(st, fl)| (normalize_state(st), fl))
                .collect::<Arc<_>>()
        };
        let norm_leaf = parts.leaf.map(|(st, fl)| (normalize_state(st), fl));
        let peer_at = |d: usize| -> Option<ElemState> {
            parts
                .peers_at_depth
                .get(d)
                .copied()
                .flatten()
                .map(normalize_state)
        };
        let blank_at =
            |d: usize| -> bool { parts.blanks_at_depth.get(d).copied().unwrap_or(false) };
        let headed_at =
            |d: usize| -> bool { parts.headed_at_depth.get(d).copied().unwrap_or(false) };

        let same_peers = prior.is_some_and(|p| {
            p.peers_at_depth.len() == depth + 1
                && (0..=depth).all(|d| p.peers_at_depth[d] == peer_at(d))
        });
        let norm_peers: Arc<[Option<ElemState>]> = if same_peers {
            Arc::clone(&prior.expect("checked Some").peers_at_depth)
        } else {
            (0..=depth).map(peer_at).collect::<Arc<_>>()
        };

        let same_blanks = prior.is_some_and(|p| {
            p.blanks_at_depth.len() == depth + 1
                && (0..=depth).all(|d| p.blanks_at_depth[d] == blank_at(d))
        });
        let norm_blanks: Arc<[bool]> = if same_blanks {
            Arc::clone(&prior.expect("checked Some").blanks_at_depth)
        } else {
            (0..=depth).map(blank_at).collect::<Arc<_>>()
        };

        let same_headed = prior.is_some_and(|p| {
            p.headed_at_depth.len() == depth + 1
                && (0..=depth).all(|d| p.headed_at_depth[d] == headed_at(d))
        });
        let norm_headed: Arc<[bool]> = if same_headed {
            Arc::clone(&prior.expect("checked Some").headed_at_depth)
        } else {
            (0..=depth).map(headed_at).collect::<Arc<_>>()
        };

        let mut h: u64 = 0xCBF2_9CE4_8422_2325;
        h = mix_u64(h, parts.profile_id.0);
        h = mix_u64(
            h,
            u64::from(parts.at_doc_start) | (u64::from(parts.in_prose_body) << 1),
        );
        h = mix_slice_resume(h, norm_slice);
        h = mix_u64(h, norm_containers.len() as u64);
        for &(st, fl) in norm_containers.iter() {
            h = mix_state(h, st);
            h = mix_u64(h, encode_flow_kind(fl));
        }
        if let Some((st, fl)) = norm_leaf {
            h = mix_u64(h, 1);
            h = mix_state(h, st);
            h = mix_u64(h, encode_flow_kind(fl));
        } else {
            h = mix_u64(h, 0);
        }
        for (&p_opt, (&bl, &hd)) in norm_peers
            .iter()
            .zip(norm_blanks.iter().zip(norm_headed.iter()))
        {
            if let Some(p) = p_opt {
                h = mix_u64(h, 1);
                h = mix_state(h, p);
            } else {
                h = mix_u64(h, 0);
            }
            h = mix_u64(h, u64::from(bl) | (u64::from(hd) << 1));
        }

        Self {
            profile_id: parts.profile_id,
            at_doc_start: parts.at_doc_start,
            slice: norm_slice,
            containers: norm_containers,
            leaf: norm_leaf,
            in_prose_body: parts.in_prose_body,
            peers_at_depth: norm_peers,
            blanks_at_depth: norm_blanks,
            headed_at_depth: norm_headed,
            state_hash: h,
        }
    }

    #[inline]
    #[must_use]
    pub const fn ends_line(&self) -> bool {
        self.slice.at_line_border
    }

    #[inline]
    #[must_use]
    pub const fn mid_row(&self) -> bool {
        !self.slice.is_line_start() && matches!(self.leaf, Some((_, FlowKind::TableRows)))
    }

    #[inline]
    #[must_use]
    pub const fn inline_slice_state(&self) -> Option<ElemState> {
        if self.slice.mid_inline_host && self.slice.sub_state.is_none() {
            self.slice.state
        } else {
            None
        }
    }

    #[inline]
    #[must_use]
    pub const fn mid_cell_slice(&self) -> bool {
        self.slice.sub_state.is_some()
    }

    #[inline]
    #[must_use]
    pub fn row_slice_info(&self, table: &PhaseTable) -> Option<(bool, u32)> {
        let st = self.slice.state?;
        let pk = table
            .spec_of(st.rule)
            .and_then(|s| s.block)
            .map(|b| (b.peer_kind)(st))?;
        match pk {
            BlockPeerKind::TableRow { is_head, cols } => Some((is_head, cols)),
            _ => None,
        }
    }

    #[inline]
    #[must_use]
    pub fn container_depth(&self) -> usize {
        self.containers.len()
    }

    #[inline]
    #[must_use]
    pub const fn tape_leaf(&self) -> Option<(ElemState, FlowKind)> {
        match self.leaf {
            Some((_, FlowKind::Prose)) if !self.in_prose_body => None,
            Some((_, FlowKind::OneLine | FlowKind::ContainerHeader)) => None,
            other => other,
        }
    }

    /// Exact count of non-container frames open on the block tape at piece entry (`0..=3`).
    #[inline]
    #[must_use]
    pub const fn inherited_tape_leaves(&self) -> usize {
        let base_rule = match self.tape_leaf() {
            Some((st, _)) => Some(st.rule.0),
            None => None,
        };
        let mut count = if base_rule.is_some() { 1 } else { 0 };
        if !self.slice.at_line_border {
            if let Some(s_st) = self.slice.state {
                let same_as_base = match base_rule {
                    Some(br) => br == s_st.rule.0,
                    None => false,
                };
                if !same_as_base {
                    count += 1;
                }
            }
            if self.slice.sub_state.is_some() {
                count += 1;
            }
        }
        count
    }

    pub(crate) fn matches_for_reuse(&self, other: &Self, skip_doc_start: bool) -> bool {
        if self == other {
            return true;
        }
        let same_ds = skip_doc_start || self.at_doc_start == other.at_doc_start;
        same_ds
            && self.profile_id == other.profile_id
            && self.slice == other.slice
            && self.containers == other.containers
            && self.in_prose_body == other.in_prose_body
            && self.leaf == other.leaf
            && self.peers_at_depth == other.peers_at_depth
            && self.blanks_at_depth == other.blanks_at_depth
            && self.headed_at_depth == other.headed_at_depth
    }
}

/// Piece-relative inline host slot scheduled during block scanning.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BlockHostSlot {
    pub rel_bounds: Bounds,
    pub rel_holes: Box<[Bounds]>,
    pub rel_hole_leaves: Box<[PrefixLeaf]>,
    pub host_delim: Option<u8>,
    pub trim_outer_ws: bool,
    pub linked_prev: bool,
    pub linked_next: bool,
    pub is_cell: bool,
    pub tape_pos: u32,
}

/// Concrete inline host slot with its resolved [`PieceInlineCache`].
#[derive(Clone, Debug)]
pub struct PieceHostSlot {
    pub host_id: HostId,
    pub slot: BlockHostSlot,
    pub cache: Arc<PieceInlineCache>,
}

impl PieceHostSlot {
    pub(crate) fn cache_is_unlinked_plain(&self, rel_len: usize, has_ws: bool) -> bool {
        !self.cache.was_pruned
            && !self.cache.in_cross_email
            && !self.cache.email_stats.has_at
            && self.cache.delim_transfer.had_wb == has_ws
            && self.cache.lex.piece_len == rel_len
            && self.cache.bares.is_empty()
            && self.cache.lex.probed_defs.is_empty()
            && self.cache.rel_events.len() == usize::from(rel_len > 0)
            && (rel_len == 0
                || matches!(
                    self.cache.rel_events[0],
                    DraftEvent::Leaf {
                        bounds,
                        tag: RecTag::CONTENT,
                        flag: 0,
                        rule_or_depth: 0,
                        text_slot: NONE_LINK,
                    } if bounds == Bounds::new(0, rel_len)
                ))
    }
}

/// Immutable block-level skeleton of a piece `[0..piece_bytes)`.
#[derive(Clone, Debug)]
pub struct BlockPieceSkeleton {
    pub piece_bytes: usize,
    pub piece_no_eol: usize,
    pub text_hash: u64,
    pub block_read_ahead: usize,
    pub built_at_eof: bool,
    pub entry_state: CheckpointState,
    pub exit_state: CheckpointState,
    pub kept_depth: usize,
    pub held_depth: usize,
    pub ended_with_blank: bool,
    pub tail_blank_quotes: Option<u16>,
    pub row_cells: usize,
    pub row_fresh: bool,
    pub eof_closers: CloserMask,
    pub balance: Balance,
    pub scope: ScopeStats,
    pub first_anchor_end: Option<usize>,
    pub defs: Box<[DefRecord]>,
    pub block_tape: Box<[TapeRec]>,
    pub block_aux: TapeAux,
    pub rel_holes: Box<[Bounds]>,
    pub raw_seam: PieceSeam,
    pub host_slots: Box<[BlockHostSlot]>,
}

impl BlockPieceSkeleton {
    pub(crate) fn from_scan(
        (store, table): (&TextStore, &PhaseTable),
        bounds: Bounds,
        entry: &CheckpointState,
        scan_ref: PieceScanRef<'_>,
        (holes_buf, seam_holes_buf): (&mut Vec<Bounds>, &mut Vec<Bounds>),
    ) -> Self {
        let exit_state = CheckpointState::from_parts_with_prior(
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
        let defs: Box<[DefRecord]> = if scan_ref.defs.is_empty() {
            Box::new([])
        } else {
            let mut defs_vec = Vec::with_capacity(scan_ref.defs.len());
            for mut def in scan_ref.defs.drain(..) {
                let rel_start = def.bounds.start.saturating_sub(bounds.start);
                let rel_end = def.bounds.end.saturating_sub(bounds.start).max(rel_start);
                def.bounds = Bounds::new(rel_start, rel_end);
                defs_vec.push(def);
            }
            defs_vec.into_boxed_slice()
        };
        let kept_depth = scan_ref.kept_depth;
        let held_depth = scan_ref.held_depth;
        let ended_with_blank = scan_ref.ended_with_blank;
        let tail_blank_quotes = scan_ref.tail_blank_quotes;
        let row_cells = scan_ref.row_cells;
        let row_fresh = scan_ref.row_fresh;
        let block_read_ahead = scan_ref.block_read_ahead;
        let eof_closers = CloserMask(scan_ref.eof_closers);
        let block_tape = scan_ref.tape;
        let block_aux = scan_ref.aux;
        let entry_state = entry.clone();
        let piece_bytes = bounds.end.saturating_sub(bounds.start);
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
        let (balance, scope, first_anchor_end) = compute_scope_and_balance(
            table,
            (piece_bytes, piece_no_eol),
            &entry_state,
            &exit_state,
            kept_depth,
            (ended_with_blank, tail_blank_quotes),
            (&block_tape, &block_aux),
        );

        Self {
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

    pub(crate) fn is_sole_host_piece(&self) -> bool {
        self.block_tape.len() == 1 && self.block_tape[0].tag == RecTag::HOST
    }

    pub(crate) fn without_tail_block_sidecars(
        skel: &Arc<Self>,
        table: &PhaseTable,
        rel_no_eol: usize,
    ) -> Arc<Self> {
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

    pub(crate) fn has_folded_block_event(&self) -> bool {
        self.block_tape
            .iter()
            .any(|r| matches!(r.tag, RecTag::ENTER | RecTag::EXIT) && (r.flag & EXIT_FOLDED) != 0)
    }

    pub(crate) fn has_concrete_raw_content(&self) -> bool {
        self.scope.blocks != 0
            && self
                .block_tape
                .iter()
                .any(|tr| (tr.tag == RecTag::CONTENT && tr.flag != 2) || tr.tag == RecTag::LITERAL)
    }

    pub(crate) fn matches_for_reuse(
        &self,
        old_s: &Self,
        skip_doc_start: bool,
        allow_defs: bool,
    ) -> bool {
        if !allow_defs && (!self.defs.is_empty() || !old_s.defs.is_empty()) {
            return false;
        }
        let Self {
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
        } = *self;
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
            && entry_state.matches_for_reuse(&old_s.entry_state, skip_doc_start)
            && exit_state.matches_for_reuse(&old_s.exit_state, false)
    }

    /// Resolves the enclosing table column count when this skeleton contains table row cells.
    #[must_use]
    pub fn active_table_cols(&self, table: &PhaseTable) -> Option<usize> {
        if let Some((_, cols)) = self.entry_state.row_slice_info(table) {
            return Some(cols as usize);
        }
        if let Some((st, _)) = self.entry_state.leaf {
            if let Some(BlockPeerKind::Table { cols }) = table
                .spec_of(st.rule)
                .and_then(|s| s.block)
                .map(|b| (b.peer_kind)(st))
            {
                return Some(cols as usize);
            }
        }
        for trec in &self.block_tape {
            let st_opt = if trec.tag == RecTag::ENTER
                || (trec.tag == RecTag::EXIT && (trec.flag & EXIT_FOLDED) != 0)
            {
                self.block_aux.states.get(trec.link as usize).copied()
            } else {
                None
            };
            if let Some(st) = st_opt {
                if let Some(pk) = table
                    .spec_of(st.rule)
                    .and_then(|s| s.block)
                    .map(|b| (b.peer_kind)(st))
                {
                    match pk {
                        BlockPeerKind::Table { cols } => return Some(cols as usize),
                        BlockPeerKind::TableRow { .. } if st.word_a > 0 => {
                            return Some(st.word_a as usize);
                        }
                        _ => {}
                    }
                }
            }
        }
        for st_opt in self.entry_state.peers_at_depth.iter().rev() {
            if let Some(st) = *st_opt {
                if let Some(BlockPeerKind::Table { cols }) = table
                    .spec_of(st.rule)
                    .and_then(|s| s.block)
                    .map(|b| (b.peer_kind)(st))
                {
                    return Some(cols as usize);
                }
            }
        }
        None
    }

    /// True if `host_slots[slot_idx]` materializes in the AST (i.e. is not an excess table cell `>= table_cols`).
    #[must_use]
    pub fn slot_is_live(&self, table: &PhaseTable, base_cells: usize, slot_idx: usize) -> bool {
        let Some(slot) = self.host_slots.get(slot_idx) else {
            return false;
        };
        if !slot.is_cell {
            return true;
        }
        let Some(limit) = self.active_table_cols(table) else {
            return true;
        };
        let t_pos = (slot.tape_pos as usize).min(self.block_tape.len());
        let mut cur_col = base_cells;
        for trec in &self.block_tape[..t_pos] {
            if trec.tag == RecTag::ENTER {
                let pk = table
                    .spec_of(RuleId(trec.rule_or_depth))
                    .and_then(|s| s.block)
                    .map(|b| {
                        (b.peer_kind)(ElemState {
                            rule: RuleId(trec.rule_or_depth),
                            ..ElemState::default()
                        })
                    });
                if matches!(pk, Some(BlockPeerKind::TableRow { .. })) {
                    cur_col = 0;
                }
            } else if trec.tag == RecTag::EXIT && (trec.flag & EXIT_BEFORE_PIECE) == 0 {
                let pk = table
                    .spec_of(RuleId(trec.rule_or_depth))
                    .and_then(|s| s.block)
                    .map(|b| {
                        (b.peer_kind)(ElemState {
                            rule: RuleId(trec.rule_or_depth),
                            ..ElemState::default()
                        })
                    });
                if matches!(pk, Some(BlockPeerKind::TableCell)) {
                    cur_col += 1;
                }
            }
        }
        cur_col < limit
    }
}

/// Immutable, shift-invariant piece unit stored in [`TileTree`].
#[derive(Clone, Debug)]
pub struct PieceRecord {
    pub owner_id: OwnerId,
    pub order_key: OrderKey,
    pub skeleton: Arc<BlockPieceSkeleton>,
    pub hosts: Box<[PieceHostSlot]>,
    pub tape: Box<[TapeRec]>,
    pub aux: TapeAux,
    pub seam: PieceSeam,
    pub read_ahead_bytes: usize,
    pub piece_mark: u64,
    pub cached_stats: TileStats,
}

impl PieceRecord {
    #[inline]
    #[must_use]
    pub fn piece_bytes(&self) -> usize {
        self.skeleton.piece_bytes
    }

    #[inline]
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub fn veiled_tape_rec(&self, spec: VeilSpec) -> TapeRec {
        TapeRec {
            tag: spec.tag,
            flag: spec.flag,
            rule_or_depth: spec.rule_or_depth,
            rel_start: 0,
            rel_end: self.skeleton.piece_bytes as u32,
            link: NONE_LINK,
        }
    }

    #[inline]
    pub fn effective_tape<'a>(
        &'a self,
        tag: VeilTag,
        scratch: &'a mut [TapeRec; 1],
    ) -> &'a [TapeRec] {
        if let Some(spec) = tag.as_spec() {
            if self.skeleton.piece_bytes == 0 {
                &[]
            } else {
                scratch[0] = self.veiled_tape_rec(spec);
                scratch.as_slice()
            }
        } else {
            &self.tape
        }
    }

    #[inline]
    #[must_use]
    pub const fn is_all_veiled_mid(&self, tag: VeilTag) -> bool {
        tag.as_spec().is_some() || self.cached_stats.all_veiled_mid
    }

    #[inline]
    #[must_use]
    pub const fn is_all_veil_foldable(&self, _tag: VeilTag) -> bool {
        self.cached_stats.all_veil_foldable
    }

    #[inline]
    #[must_use]
    pub const fn is_all_plain_prose(&self, tag: VeilTag) -> bool {
        tag.as_spec().is_none() && self.cached_stats.all_plain_prose
    }

    #[inline]
    #[must_use]
    pub const fn has_aux_states_with_tag(&self, tag: VeilTag) -> bool {
        tag.as_spec().is_none() && self.cached_stats.has_aux_states
    }

    #[inline]
    #[must_use]
    pub const fn has_cross_bra_opens_with_tag(&self, tag: VeilTag) -> bool {
        tag.as_spec().is_none() && self.cached_stats.has_cross_bra_opens
    }

    #[inline]
    #[must_use]
    pub fn effective_tokens(&self, tag: VeilTag) -> TokenRun {
        if let Some(spec) = tag.as_spec() {
            if self.skeleton.piece_bytes == 0 {
                TokenRun::default()
            } else {
                let (can_fuse, norm_rule) =
                    token_leaf_fusion(spec.tag, spec.flag, spec.rule_or_depth);
                let side = token_side_of(spec.tag, norm_rule);
                if can_fuse && side.is_some() {
                    TokenRun::of(1, side, side)
                } else {
                    TokenRun::of(1, None, None)
                }
            }
        } else {
            self.cached_stats.tokens
        }
    }

    #[inline]
    #[must_use]
    pub fn entry_state(&self) -> &CheckpointState {
        &self.skeleton.entry_state
    }

    #[inline]
    #[must_use]
    pub fn exit_state(&self) -> &CheckpointState {
        &self.skeleton.exit_state
    }

    pub(crate) fn has_inline_sidecar(&self, table: &PhaseTable) -> bool {
        self.cached_stats.has_host_sidecar
            || (!self.skeleton.block_aux.states.is_empty()
                && self.skeleton.block_tape.iter().any(|tr| {
                    tr.tag == RecTag::ENTER
                        && table
                            .spec_of(RuleId(tr.rule_or_depth))
                            .is_some_and(|s| s.semantic.role == ElemRole::InlineSidecar)
                }))
    }

    pub(crate) fn starts_with_inline_sidecar(&self, table: &PhaseTable) -> bool {
        self.cached_stats.has_aux_states
            && self.tape.first().is_some_and(|tr| {
                tr.tag == RecTag::ENTER
                    && tr.rel_start == 0
                    && table
                        .spec_of(RuleId(tr.rule_or_depth))
                        .is_some_and(|s| s.semantic.role == ElemRole::InlineSidecar)
            })
    }

    /// Assembles a complete [`PieceRecord`] from its [`BlockPieceSkeleton`] and [`PieceHostSlot`]s,
    /// computing exact [`TileStats`], [`TokenRun`], [`Bares`], [`Seal`], and
    /// [`SeamStats`](crate::kernel::seam::SeamStats).
    #[must_use]
    pub fn assemble(
        table: &PhaseTable,
        owner_id: OwnerId,
        order_key: OrderKey,
        skeleton: Arc<BlockPieceSkeleton>,
        hosts: Box<[PieceHostSlot]>,
    ) -> Self {
        let mut buf = AssembleBuf::default();
        Self::assemble_with_buf(table, owner_id, order_key, skeleton, hosts, &mut buf)
    }

    /// Assembles a [`PieceRecord`] using reusable scratch buffers (`0` freed temporary chunks
    /// and `0` `into_boxed_slice` shrink splits per piece).
    #[must_use]
    #[allow(
        clippy::too_many_lines,
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap
    )]
    pub fn assemble_with_buf(
        table: &PhaseTable,
        owner_id: OwnerId,
        order_key: OrderKey,
        skeleton: Arc<BlockPieceSkeleton>,
        hosts: Box<[PieceHostSlot]>,
        buf: &mut AssembleBuf,
    ) -> Self {
        let piece_bytes = skeleton.piece_bytes;
        let piece_no_eol = skeleton.piece_no_eol.min(piece_bytes);
        let mut extra_states = 0usize;
        let mut extra_texts = 0usize;
        let mut extra_attrs = 0usize;
        let mut host_recs = 0usize;
        for h_item in &hosts {
            let (h_recs, h_states) = count_host_splice(h_item, (piece_bytes, piece_no_eol));
            host_recs += h_recs;
            extra_states += h_states;
            extra_texts += h_item.cache.out_texts.len();
            extra_attrs += h_item.cache.out_attrs.len();
        }
        let non_host_recs = skeleton
            .block_tape
            .iter()
            .filter(|r| r.tag != RecTag::HOST)
            .count();

        let mut aux_states: Vec<ElemState> =
            Vec::with_capacity(skeleton.block_aux.states.len() + extra_states);
        aux_states.extend_from_slice(&skeleton.block_aux.states);
        let mut aux_mates: Vec<u32> = skeleton.block_aux.mates.to_vec();
        let mut aux_texts: Vec<Box<str>> =
            Vec::with_capacity(skeleton.block_aux.texts.len() + extra_texts);
        aux_texts.extend(skeleton.block_aux.texts.iter().cloned());
        let mut aux_attrs: Vec<Attributes> =
            Vec::with_capacity(skeleton.block_aux.attrs.len() + extra_attrs);
        aux_attrs.extend(skeleton.block_aux.attrs.iter().cloned());

        let exact_tape_len = non_host_recs + host_recs;
        let mut tape: Vec<TapeRec> = Vec::with_capacity(exact_tape_len);
        buf.remap.clear();
        buf.remap.resize(skeleton.block_tape.len(), NONE_LINK);

        let mut host_idx = 0usize;
        for (b_idx, rec) in skeleton.block_tape.iter().copied().enumerate() {
            while host_idx < hosts.len() && (hosts[host_idx].slot.tape_pos as usize) == b_idx {
                splice_host_cache_into_tape(
                    &hosts[host_idx],
                    (piece_bytes, piece_no_eol),
                    &mut tape,
                    (&mut aux_states, &mut aux_texts, &mut aux_attrs),
                    (&mut buf.enter_stack, &mut buf.delim_stack),
                );
                host_idx += 1;
            }
            if rec.tag != RecTag::HOST {
                let out_pos = tape.len();
                buf.remap[b_idx] = out_pos as u32;
                tape.push(rec);
            }
        }
        while host_idx < hosts.len() {
            splice_host_cache_into_tape(
                &hosts[host_idx],
                (piece_bytes, piece_no_eol),
                &mut tape,
                (&mut aux_states, &mut aux_texts, &mut aux_attrs),
                (&mut buf.enter_stack, &mut buf.delim_stack),
            );
            host_idx += 1;
        }
        debug_assert_eq!(tape.len(), exact_tape_len);

        for mate in &mut aux_mates {
            if *mate != NONE_LINK {
                if let Some(&mapped) = buf.remap.get(*mate as usize) {
                    *mate = mapped;
                }
            }
        }
        for &out_u32 in &buf.remap {
            if out_u32 != NONE_LINK {
                let rec = &mut tape[out_u32 as usize];
                let needs_remap = (rec.tag == RecTag::EXIT && (rec.flag & EXIT_FOLDED) == 0)
                    || rec.tag.as_delimiter().is_some();
                if needs_remap && rec.link != NONE_LINK {
                    if let Some(&mapped) = buf.remap.get(rec.link as usize) {
                        rec.link = mapped;
                    }
                }
            }
        }

        let aux = TapeAux {
            states: aux_states.into_boxed_slice(),
            mates: aux_mates.into_boxed_slice(),
            texts: aux_texts.into_boxed_slice(),
            attrs: aux_attrs.into_boxed_slice(),
        };

        let mut seam = skeleton.raw_seam.clone();
        let mut inline_net: i32 = 0;
        let mut inline_frames = Balance::default();
        let mut non_delim_frames = Balance::default();
        let mut max_inline_ahead = 0usize;
        let mut bares = Bares {
            live: piece_bytes > 0,
            ..Bares::default()
        };
        let mut prev_close_end: Option<usize> = None;
        let mut has_host_sidecar = false;

        for h in &hosts {
            let c = &h.cache;
            inline_net += (c.inline_opens as i32) - (c.inline_closes as i32);
            non_delim_frames = non_delim_frames.combine(Balance {
                closes: c.non_delim_closes,
                opens: c.non_delim_opens,
            });
            for ev in &c.rel_events {
                match *ev {
                    DraftEvent::Enter { state, .. } => {
                        if !has_host_sidecar
                            && table.spec_of(state.rule).is_some_and(|s| {
                                matches!(
                                    s.semantic.role,
                                    ElemRole::InlineSidecar | ElemRole::BlockSidecar
                                )
                            })
                        {
                            has_host_sidecar = true;
                        }
                        inline_frames = inline_frames.combine(Balance {
                            closes: 0,
                            opens: 1,
                        });
                    }
                    DraftEvent::Exit { rule, .. } => {
                        if !has_host_sidecar
                            && table.spec_of(rule).is_some_and(|s| {
                                matches!(
                                    s.semantic.role,
                                    ElemRole::InlineSidecar | ElemRole::BlockSidecar
                                )
                            })
                        {
                            has_host_sidecar = true;
                        }
                        inline_frames = inline_frames.combine(Balance {
                            closes: 1,
                            opens: 0,
                        });
                    }
                    DraftEvent::Leaf { .. } | DraftEvent::Host(_) => {}
                }
            }
            let host_base = h.slot.rel_bounds.start;
            let host_rel_ahead = (host_base + c.lex.rel_max_read_to.max(c.lex.veiled_to_rel))
                .saturating_sub(piece_bytes);
            max_inline_ahead = max_inline_ahead.max(host_rel_ahead);
            for b in &c.bares {
                let rel_s = host_base + b.rel.start;
                let rel_e = host_base + b.rel.end;
                bares.marks = true;
                match b.mark {
                    BareMark::Open { plain, .. } => {
                        bares.balance = bares.balance.combine(Balance {
                            closes: 0,
                            opens: 1,
                        });
                        bares.unresolved += 1;
                        if plain {
                            if rel_s == 0 {
                                bares.lead_open = true;
                            }
                            if prev_close_end == Some(rel_s) {
                                bares.abut = true;
                            }
                        }
                        prev_close_end = None;
                    }
                    BareMark::Close => {
                        bares.balance = bares.balance.combine(Balance {
                            closes: 1,
                            opens: 0,
                        });
                        bares.unresolved += 1;
                        if piece_bytes > 0 && rel_e == piece_bytes {
                            bares.tail_close = true;
                        }
                        prev_close_end = Some(rel_e);
                    }
                    BareMark::NoteOpen | BareMark::NoteClose => {
                        bares.notes = true;
                        prev_close_end = None;
                    }
                    BareMark::Link => {
                        prev_close_end = None;
                    }
                }
            }
        }

        seam.has_exhausted_inline = hosts.iter().any(|h| h.cache.lex.exhausted_to_end);
        seam.has_veiled_lead = hosts.iter().any(|h| {
            (h.slot.linked_prev || h.slot.linked_next)
                && (h.cache.lex.is_veiled_middle
                    || h.cache.lex.has_non_content_veil
                    || !h.cache.lex.lead_veiled_events.is_empty())
        });
        seam.has_veiled_tail = hosts.iter().any(|h| {
            (h.slot.linked_prev || h.slot.linked_next)
                && h.cache.lex.veiled_skips_mid
                && h.cache.lex.veiled_to_rel > h.cache.lex.piece_len
                && h.cache.lex.veiled_end_owner.is_some()
        });
        let mut linked_count = 0usize;
        let mut linked_slot: Option<&PieceHostSlot> = None;
        for h in &hosts {
            if h.slot.linked_prev || h.slot.linked_next {
                linked_count += 1;
                linked_slot = Some(h);
            }
        }
        if linked_count == 1 {
            if let Some(hl) = linked_slot {
                seam.bra = hl.cache.lex.bra_transfer.clone();
                seam.delim = hl.cache.delim_transfer.clone();
                if hl.cache.lex.piece_len > 0 || piece_bytes == 0 {
                    seam.email = hl.cache.email_stats;
                }
            }
        } else if hosts.iter().any(|h| h.cache.email_stats.has_at) {
            seam.email.has_at = true;
            seam.email.lead_has_at |= seam.email.lead_email_len > 0;
            seam.email.tail_has_at |= seam.email.tail_email_len > 0;
        }
        let all_mid_chain = skeleton.host_slots.len() == 1
            && skeleton.host_slots[0].linked_prev
            && skeleton.host_slots[0].linked_next;
        let has_line_end = skeleton.exit_state.ends_line();
        let all_plain_prose = all_mid_chain
            && hosts.len() == 1
            && skeleton.rel_holes.is_empty()
            && cache_is_plain_content(&hosts[0], piece_bytes);
        let has_named_defs = hosts.iter().any(|h| {
            !h.cache.named_defs.is_empty()
                || !h.cache.lex.probed_defs.is_empty()
                || !h.cache.lex.unresolved_defs.is_empty()
        });
        let all_veiled_mid =
            all_mid_chain && hosts.len() == 1 && hosts[0].cache.lex.is_veiled_middle;
        let all_veil_foldable = piece_bytes > 0
            && all_mid_chain
            && !has_line_end
            && hosts.len() == 1
            && hosts[0].cache.email_stats == skeleton.raw_seam.email
            && skeleton.rel_holes.is_empty()
            && skeleton.defs.is_empty()
            && skeleton.block_tape.len() == 1
            && skeleton.block_tape[0].tag == RecTag::HOST
            && cache_is_veil_foldable(&hosts[0], piece_bytes, inline_frames);
        let has_cross_bra_opens = hosts.iter().any(|h| !h.cache.cross_bra_opens.is_empty());
        let has_live_cell = hosts.iter().any(|h| h.slot.is_cell && !h.cache.was_pruned);
        let has_pruned_cell = hosts.iter().any(|h| h.slot.is_cell && h.cache.was_pruned);

        let read_ahead_bytes = max_inline_ahead;
        let tape_box = tape.into_boxed_slice();
        let has_aux_states = !skeleton.block_aux.states.is_empty() || has_host_sidecar;
        let all_space_tape = hosts.is_empty()
            && !has_aux_states
            && tape_box
                .iter()
                .all(|tr| matches!(tr.tag, RecTag::SPACE | RecTag::PREFIX));
        let all_soft_raw_blank = matches!(
            skeleton.entry_state.leaf,
            Some((
                _,
                crate::kernel::probe::FlowKind::RawLeaf {
                    concrete: false,
                    ..
                }
            ))
        ) && (skeleton.scope.blocks == 0
            || !skeleton.block_tape.iter().any(|tr| {
                (tr.tag == RecTag::CONTENT && tr.flag != 2) || tr.tag == RecTag::LITERAL
            }));
        let tokens = compute_piece_token_run(&tape_box, piece_bytes, &skeleton.entry_state);
        let text_seal = Seal::of(piece_bytes, skeleton.text_hash);
        let (piece_mark, piece_seal) = if all_veiled_mid && piece_bytes > 0 && tape_box.len() == 1 {
            let tr = tape_box[0];
            let v_seal = Seal::veiled(text_seal, tr.tag, tr.flag, tr.rule_or_depth);
            (v_seal.mark(), v_seal)
        } else {
            let pm = compute_piece_mark(piece_bytes, skeleton.text_hash, &tape_box, &aux, &hosts);
            (pm, Seal::of(piece_bytes, pm))
        };
        let at_tile_border = skeleton.exit_state.ends_line();
        let tiles = TileSpanStats::of_piece(inline_net, at_tile_border);
        let entry_depth = skeleton.entry_state.container_depth();
        let drop = entry_depth.saturating_sub(skeleton.held_depth) as u32;
        let held = HeldDrop {
            container_balance: skeleton.balance,
            drop,
        };
        let seam_stats = seam.to_seam_stats(piece_bytes);

        let cached_stats = TileStats {
            live: true,
            all_mid_chain,
            has_line_end,
            has_aux_states,
            has_host_sidecar,
            all_space_tape,
            all_soft_raw_blank,
            all_plain_prose,
            has_veiled_tag: false,
            all_veiled_tag: false,
            all_veiled_mid,
            all_veil_foldable,
            has_named_defs,
            has_cross_bra_opens,
            has_cross_inline_frame: inline_frames != Balance::default() || all_veiled_mid,
            has_live_cell,
            has_pruned_cell,
            seam: seam_stats,
            tiles,
            inline_frames,
            non_delim_frames,
            balance: skeleton.balance,
            held,
            last_tail_quotes: skeleton.tail_blank_quotes,
            first_anchor_end: skeleton.first_anchor_end,
            scope: skeleton.scope,
            seal: piece_seal,
            text_seal,
            tokens,
            row: RowCells {
                cells: skeleton.row_cells,
                fresh: skeleton.row_fresh,
            },
            bares,
            reach: ReachSpan {
                bytes: piece_bytes,
                max_block_over: skeleton.block_read_ahead,
                max_over: read_ahead_bytes,
            },
            eof_closers: skeleton.eof_closers,
            last_order: Some(order_key),
        };

        Self {
            owner_id,
            order_key,
            skeleton,
            hosts,
            tape: tape_box,
            aux,
            seam,
            read_ahead_bytes,
            piece_mark,
            cached_stats,
        }
    }

    /// Rebinds `order_key` in place (used during local Bender et al. tag-range re-spacing).
    #[must_use]
    pub fn with_order_key(&self, order_key: OrderKey) -> Self {
        let mut next = self.clone();
        next.order_key = order_key;
        next.cached_stats.last_order = Some(order_key);
        next
    }

    /// Resolves the enclosing table column count when this piece contains table row cells.
    #[must_use]
    pub fn active_table_cols(&self, table: &PhaseTable) -> Option<usize> {
        self.skeleton.active_table_cols(table)
    }

    /// True if `hosts[host_idx]` materializes in the AST (i.e. is not an excess table cell `>= table_cols`).
    #[must_use]
    pub fn host_is_live(&self, table: &PhaseTable, base_cells: usize, host_idx: usize) -> bool {
        host_idx < self.hosts.len() && self.skeleton.slot_is_live(table, base_cells, host_idx)
    }

    /// True if any live [`PieceHostSlot`] in this piece named a definition satisfying `pred`.
    #[must_use]
    pub fn live_refers_to(
        &self,
        table: &PhaseTable,
        base_cells: usize,
        mut pred: impl FnMut(&DefKey) -> bool,
    ) -> bool {
        self.hosts.iter().enumerate().any(|(hi, h)| {
            self.host_is_live(table, base_cells, hi) && h.cache.named_defs.iter().any(&mut pred)
        })
    }

    /// True if any [`PieceHostSlot`] in this piece named a definition satisfying `pred`.
    #[must_use]
    pub fn refers_to(&self, mut pred: impl FnMut(&DefKey) -> bool) -> bool {
        self.hosts
            .iter()
            .any(|h| h.cache.named_defs.iter().any(&mut pred))
    }
}

/// Reusable scratch buffers for [`PieceRecord::assemble_with_buf`].
#[derive(Default)]
pub struct AssembleBuf {
    remap: Vec<u32>,
    enter_stack: Vec<usize>,
    delim_stack: Vec<usize>,
}

fn count_host_splice(
    host: &PieceHostSlot,
    (piece_bytes, piece_no_eol): (usize, usize),
) -> (usize, usize) {
    let holes = &host.slot.rel_holes;
    let hole_leaves = &host.slot.rel_hole_leaves;
    let mut h_cur = 0usize;
    let mut recs = 0usize;
    let mut states = 0usize;
    let count_hole_span = |hb: Bounds, recs: &mut usize| {
        if hb.start < hb.end && hb.end <= piece_bytes {
            crate::kernel::run::for_each_hole_leaf(hole_leaves, hb, |b, _, _, _| {
                if b.start < b.end && b.end <= piece_bytes {
                    *recs += 1;
                }
            });
        }
    };
    let count_holes_before = |h_cur: &mut usize, limit: usize, recs: &mut usize| {
        while *h_cur < holes.len() && holes[*h_cur].end <= limit {
            count_hole_span(holes[*h_cur], recs);
            *h_cur += 1;
        }
    };

    let host_base = host.slot.rel_bounds.start;
    for ev in &host.cache.rel_events {
        match *ev {
            DraftEvent::Enter { start, .. } => {
                let rel_s = (host_base + start).min(piece_bytes);
                count_holes_before(&mut h_cur, rel_s, &mut recs);
                states += 1;
                recs += 1;
            }
            DraftEvent::Exit { end, .. } => {
                let rel_e = (host_base + end).min(piece_bytes);
                count_holes_before(&mut h_cur, rel_e, &mut recs);
                recs += 1;
            }
            DraftEvent::Leaf {
                bounds,
                tag,
                text_slot,
                ..
            } => {
                let is_zero_dec =
                    text_slot != NONE_LINK && tag == RecTag::CONTENT && bounds.start == bounds.end;
                let mut cur_s = (host_base + bounds.start).min(piece_bytes);
                let end_e = (host_base + bounds.end).min(piece_bytes);
                count_holes_before(&mut h_cur, cur_s, &mut recs);
                if is_zero_dec {
                    recs += 1;
                } else {
                    while h_cur < holes.len() && holes[h_cur].start < end_e {
                        let hb = holes[h_cur];
                        if cur_s < hb.start {
                            recs += 1;
                        }
                        count_hole_span(hb, &mut recs);
                        cur_s = hb.end.max(cur_s).min(piece_bytes);
                        h_cur += 1;
                    }
                    if cur_s < end_e {
                        recs += 1;
                    }
                }
            }
            DraftEvent::Host(_) => {}
        }
    }
    while h_cur < holes.len() {
        count_hole_span(holes[h_cur], &mut recs);
        h_cur += 1;
    }
    let covered_end = (host_base + host.cache.lex.piece_len).min(piece_bytes);
    let slot_end = host.slot.rel_bounds.end.min(piece_bytes);
    let no_eol_end = piece_no_eol.clamp(covered_end, slot_end);
    if covered_end < no_eol_end {
        recs += 1;
    }
    if no_eol_end < slot_end {
        recs += 1;
    }
    (recs, states)
}

#[allow(clippy::cast_possible_truncation)]
fn splice_host_cache_into_tape(
    host: &PieceHostSlot,
    (piece_bytes, piece_no_eol): (usize, usize),
    tape: &mut Vec<TapeRec>,
    (aux_states, aux_texts, aux_attrs): (
        &mut Vec<ElemState>,
        &mut Vec<Box<str>>,
        &mut Vec<Attributes>,
    ),
    (enter_stack, open_delim_stack): (&mut Vec<usize>, &mut Vec<usize>),
) {
    let text_base = aux_texts.len() as u32;
    let attr_base = aux_attrs.len() as u32;
    aux_texts.extend(host.cache.out_texts.iter().cloned());
    aux_attrs.extend(host.cache.out_attrs.iter().cloned());

    let holes = &host.slot.rel_holes;
    let hole_leaves = &host.slot.rel_hole_leaves;
    let mut h_cur = 0usize;
    let push_hole_span = |tape: &mut Vec<TapeRec>, hb: Bounds| {
        if hb.start < hb.end && hb.end <= piece_bytes {
            crate::kernel::run::for_each_hole_leaf(hole_leaves, hb, |b, tag, flag, depth| {
                if b.start < b.end && b.end <= piece_bytes {
                    tape.push(TapeRec {
                        rel_start: b.start as u32,
                        rel_end: b.end as u32,
                        tag,
                        flag,
                        rule_or_depth: depth,
                        link: NONE_LINK,
                    });
                }
            });
        }
    };
    let emit_holes_before = |tape: &mut Vec<TapeRec>, h_cur: &mut usize, limit: usize| {
        while *h_cur < holes.len() && holes[*h_cur].end <= limit {
            push_hole_span(tape, holes[*h_cur]);
            *h_cur += 1;
        }
    };

    let host_base = host.slot.rel_bounds.start;
    enter_stack.clear();
    open_delim_stack.clear();
    for ev in &host.cache.rel_events {
        match *ev {
            DraftEvent::Enter { start, mut state } => {
                let rel_s = (host_base + start).min(piece_bytes);
                emit_holes_before(tape, &mut h_cur, rel_s);
                if state.aux != NONE_LINK {
                    if (state.aux & (1u32 << 31)) != 0 {
                        let raw = state.aux & !(1u32 << 31);
                        state.aux = (1u32 << 31) | (attr_base + raw);
                    } else {
                        state.aux += text_base;
                    }
                }
                let st_idx = aux_states.len() as u32;
                aux_states.push(state);
                let rec_pos = tape.len();
                tape.push(TapeRec {
                    rel_start: rel_s as u32,
                    rel_end: rel_s as u32,
                    tag: RecTag::ENTER,
                    flag: 0,
                    rule_or_depth: state.rule.0,
                    link: st_idx,
                });
                enter_stack.push(rec_pos);
            }
            DraftEvent::Exit { end, rule } => {
                let rel_e = (host_base + end).min(piece_bytes);
                emit_holes_before(tape, &mut h_cur, rel_e);
                let open_pos = enter_stack.pop();
                let exit_pos = tape.len() as u32;
                if let Some(op) = open_pos {
                    tape[op].rel_end = rel_e as u32;
                }
                tape.push(TapeRec {
                    rel_start: open_pos.map_or(rel_e as u32, |op| tape[op].rel_start),
                    rel_end: rel_e as u32,
                    tag: RecTag::EXIT,
                    flag: 0,
                    rule_or_depth: rule.0,
                    link: open_pos.map_or(exit_pos, |op| op as u32),
                });
            }
            DraftEvent::Leaf {
                bounds,
                tag,
                flag,
                rule_or_depth,
                text_slot,
            } => {
                let mapped_slot = if text_slot == NONE_LINK {
                    NONE_LINK
                } else {
                    text_base + text_slot
                };
                let is_zero_dec = mapped_slot != NONE_LINK
                    && tag == RecTag::CONTENT
                    && bounds.start == bounds.end;
                let mut cur_s = (host_base + bounds.start).min(piece_bytes);
                let end_e = (host_base + bounds.end).min(piece_bytes);
                emit_holes_before(tape, &mut h_cur, cur_s);
                let mut first_leaf_pos: Option<usize> = None;
                if is_zero_dec {
                    first_leaf_pos = Some(tape.len());
                    tape.push(TapeRec {
                        rel_start: cur_s as u32,
                        rel_end: cur_s as u32,
                        tag,
                        flag,
                        rule_or_depth,
                        link: mapped_slot,
                    });
                } else {
                    let mut cur_slot = mapped_slot;
                    while h_cur < holes.len() && holes[h_cur].start < end_e {
                        let hb = holes[h_cur];
                        if cur_s < hb.start {
                            if first_leaf_pos.is_none() {
                                first_leaf_pos = Some(tape.len());
                            }
                            tape.push(TapeRec {
                                rel_start: cur_s as u32,
                                rel_end: hb.start.min(piece_bytes) as u32,
                                tag,
                                flag,
                                rule_or_depth,
                                link: cur_slot,
                            });
                            cur_slot = NONE_LINK;
                        }
                        push_hole_span(tape, hb);
                        cur_s = hb.end.max(cur_s).min(piece_bytes);
                        h_cur += 1;
                    }
                    if cur_s < end_e {
                        if first_leaf_pos.is_none() {
                            first_leaf_pos = Some(tape.len());
                        }
                        tape.push(TapeRec {
                            rel_start: cur_s as u32,
                            rel_end: end_e as u32,
                            tag,
                            flag,
                            rule_or_depth,
                            link: cur_slot,
                        });
                    }
                }
                if let (Some(leaf_pos), Some((role, MarkState::Paired))) =
                    (first_leaf_pos, tag.as_delimiter())
                {
                    match role {
                        MarkRole::Open => open_delim_stack.push(leaf_pos),
                        MarkRole::Close | MarkRole::Inner => {
                            if let Some(open_pos) = open_delim_stack.pop() {
                                tape[open_pos].link = leaf_pos as u32;
                                tape[leaf_pos].link = open_pos as u32;
                            }
                        }
                    }
                }
            }
            DraftEvent::Host(_) => {}
        }
    }
    while h_cur < holes.len() {
        push_hole_span(tape, holes[h_cur]);
        h_cur += 1;
    }
    let covered_end = (host_base + host.cache.lex.piece_len).min(piece_bytes);
    let slot_end = host.slot.rel_bounds.end.min(piece_bytes);
    let no_eol_end = piece_no_eol.clamp(covered_end, slot_end);
    if covered_end < no_eol_end {
        tape.push(TapeRec {
            rel_start: covered_end as u32,
            rel_end: no_eol_end as u32,
            tag: RecTag::SPACE,
            flag: 2,
            rule_or_depth: 0,
            link: NONE_LINK,
        });
    }
    if no_eol_end < slot_end {
        tape.push(TapeRec {
            rel_start: no_eol_end as u32,
            rel_end: slot_end as u32,
            tag: RecTag::SPACE,
            flag: 2,
            rule_or_depth: 0,
            link: NONE_LINK,
        });
    }
}

/// Computes the exact fused [`TokenRun`] over `[0..piece_bytes)` from `tape`.
#[must_use]
pub fn compute_piece_token_run(
    tape: &[TapeRec],
    piece_bytes: usize,
    entry: &CheckpointState,
) -> TokenRun {
    let _ = entry;
    if piece_bytes == 0 {
        return TokenRun::default();
    }
    let mut pos = 0usize;
    let mut count = 0usize;
    let mut first_side: Option<Side> = None;
    let mut last_side: Option<Side> = None;
    let mut prev_tag_rule: Option<(u8, u16)> = None;

    let mut push_run = |s: usize, e: usize, tag: RecTag, flag: u8, rule_or_depth: u16| {
        if s >= e {
            return;
        }
        let (can_fuse_local, norm_rule) = token_leaf_fusion(tag, flag, rule_or_depth);
        let key = (tag.0, norm_rule);
        if can_fuse_local && prev_tag_rule == Some(key) {
            if e == piece_bytes {
                last_side = token_side_of(tag, key.1);
            }
            return;
        }
        count += 1;
        prev_tag_rule = if tag == RecTag::CONTENT
            || tag == RecTag::SPACE
            || tag == RecTag::LITERAL
            || tag.as_delimiter().is_some()
        {
            Some(key)
        } else {
            None
        };
        if s == 0 && can_fuse_local {
            first_side = token_side_of(tag, key.1);
        }
        if e == piece_bytes {
            last_side = token_side_of(tag, key.1);
        } else {
            last_side = None;
        }
    };

    for rec in tape {
        if rec.tag == RecTag::ENTER || rec.tag == RecTag::HOST {
            continue;
        }
        if rec.tag == RecTag::EXIT {
            if (rec.flag & EXIT_BEFORE_PIECE) == 0 {
                let re = (rec.rel_end as usize).min(piece_bytes);
                if pos < re {
                    push_run(pos, re, RecTag::SPACE, 0, 0);
                    pos = re;
                }
            }
            continue;
        }
        let rs = (rec.rel_start as usize).min(piece_bytes);
        let re = (rec.rel_end as usize).min(piece_bytes);
        if rs >= re {
            continue;
        }
        if pos < rs {
            push_run(pos, rs, RecTag::SPACE, 0, 0);
            pos = rs;
        }
        if pos < re {
            push_run(pos, re, rec.tag, rec.flag, rec.rule_or_depth);
            pos = re;
        }
    }
    if pos < piece_bytes {
        push_run(pos, piece_bytes, RecTag::SPACE, 0, 0);
    }

    TokenRun::of(count, first_side, last_side)
}

fn mix_str_bytes(mut h: u64, txt: &str) -> u64 {
    h = mix_u64(h, txt.len() as u64);
    for &b in txt.as_bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}

fn mix_attrs_val(mut h: u64, at: &Attributes) -> u64 {
    h = mix_u64(h, at.classes.len() as u64);
    for cls in &at.classes {
        h = mix_str_bytes(h, cls);
    }
    h = mix_u64(h, at.records.len() as u64);
    for rec in &at.records {
        h = mix_str_bytes(h, &rec.name);
        h = mix_str_bytes(h, &rec.value);
    }
    h
}

#[allow(clippy::cast_possible_truncation)]
fn compute_piece_mark(
    piece_bytes: usize,
    text_hash: u64,
    tape: &[TapeRec],
    aux: &TapeAux,
    hosts: &[PieceHostSlot],
) -> u64 {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    h = mix_u64(h, piece_bytes as u64);
    h = mix_u64(h, text_hash);
    let has_exit_before = tape
        .iter()
        .any(|r| r.tag == RecTag::EXIT && (r.flag & EXIT_BEFORE_PIECE) != 0);
    let remap: Vec<u32> = if has_exit_before {
        let mut out = Vec::with_capacity(tape.len());
        let mut cur = 0u32;
        for r in tape {
            out.push(cur);
            if !(r.tag == RecTag::EXIT && (r.flag & EXIT_BEFORE_PIECE) != 0) {
                cur += 1;
            }
        }
        out
    } else {
        Vec::new()
    };
    let eff_len = if has_exit_before {
        tape.iter()
            .filter(|r| !(r.tag == RecTag::EXIT && (r.flag & EXIT_BEFORE_PIECE) != 0))
            .count()
    } else {
        tape.len()
    };
    h = mix_u64(h, eff_len as u64);
    for (t_idx, rec) in tape.iter().enumerate() {
        if rec.tag == RecTag::EXIT && (rec.flag & EXIT_BEFORE_PIECE) != 0 {
            continue;
        }
        let packed = (u64::from(rec.rel_start) << 32) | u64::from(rec.rel_end);
        h = mix_u64(h, packed);
        let is_state_link =
            rec.tag == RecTag::ENTER || (rec.tag == RecTag::EXIT && (rec.flag & EXIT_FOLDED) != 0);
        let is_pos_link =
            !is_state_link && (rec.tag == RecTag::EXIT || rec.tag.as_delimiter().is_some());
        let link_meta = if is_pos_link {
            if has_exit_before && rec.link != NONE_LINK {
                remap.get(rec.link as usize).copied().unwrap_or(rec.link)
            } else {
                rec.link
            }
        } else {
            u32::from(rec.link != NONE_LINK)
        };
        let (eff_flag, eff_rule) = if rec.tag == RecTag::SPACE {
            let split_bit = rec.flag & SPLIT_CONT_LEAF;
            let raw_f = rec.flag & !SPLIT_CONT_LEAF;
            let norm_f = if raw_f == 2 { 0 } else { raw_f } | split_bit;
            let norm_r = if split_bit != 0 { rec.rule_or_depth } else { 0 };
            (norm_f, norm_r)
        } else if rec.tag == RecTag::CONTENT {
            (rec.flag, 0)
        } else {
            (rec.flag, rec.rule_or_depth)
        };
        let meta = u64::from(rec.tag.0)
            | (u64::from(eff_flag) << 8)
            | (u64::from(eff_rule) << 16)
            | (u64::from(link_meta) << 32);
        h = mix_u64(h, meta);
        let _ = t_idx;
        if rec.tag == RecTag::ENTER {
            if let Some(&st) = aux.states.get(rec.link as usize) {
                h = mix_state(h, st);
                if st.aux != NONE_LINK {
                    if (st.aux & (1u32 << 31)) != 0 {
                        let attr_idx = (st.aux & !(1u32 << 31)) as usize;
                        if let Some(at) = aux.attrs.get(attr_idx) {
                            h = mix_attrs_val(h, at);
                        }
                    } else if let Some(txt) = aux.texts.get(st.aux as usize) {
                        h = mix_str_bytes(h, txt);
                    }
                }
            }
        } else if !is_state_link && !is_pos_link && rec.link != NONE_LINK {
            if let Some(txt) = aux.texts.get(rec.link as usize) {
                h = mix_str_bytes(h, txt);
            }
        }
    }
    for slot in hosts {
        h = mix_u64(
            h,
            (u64::from(slot.cache.inline_opens) << 32)
                | (u64::from(slot.cache.inline_closes) << 1)
                | u64::from(slot.cache.fused_next),
        );
        for cb in &slot.cache.lex.cross_closes {
            for txt in &cb.aux_texts {
                h = mix_str_bytes(h, txt);
            }
        }
        for co in &slot.cache.cross_bra_opens {
            h = mix_state(h, co.state);
            for txt in &co.aux_texts {
                h = mix_str_bytes(h, txt);
            }
            if let Some(ref att) = co.aux_attr {
                h = mix_attrs_val(h, att);
            }
        }
    }
    h
}

impl TreeItem for PieceRecord {
    type Stats = TileStats;
    type Tag = VeilTag;
    const HAS_TAG: bool = true;

    fn stats(&self) -> TileStats {
        self.cached_stats.clone()
    }

    #[inline]
    fn with_stats<R>(&self, f: impl FnOnce(&TileStats) -> R) -> R {
        f(&self.cached_stats)
    }

    #[inline]
    fn compose_tag(outer: VeilTag, inner: VeilTag) -> VeilTag {
        VeilTag::compose(outer, inner)
    }

    #[inline]
    fn normalize_item_tag(tag: VeilTag) -> VeilTag {
        match tag {
            VeilTag::Clear | VeilTag::Keep => VeilTag::Keep,
            VeilTag::Set(spec) => VeilTag::Set(spec),
        }
    }

    #[inline]
    fn is_clear_tag(tag: VeilTag) -> bool {
        matches!(tag, VeilTag::Clear)
    }

    #[inline]
    fn stats_has_tag(stats: &TileStats) -> bool {
        stats.has_veiled_tag
    }

    #[inline]
    fn tag_stats(base: &TileStats, tag: VeilTag) -> TileStats {
        match tag {
            VeilTag::Keep | VeilTag::Clear => base.clone(),
            VeilTag::Set(spec) => base.as_veiled(spec),
        }
    }
}

impl HasSeamPiece for PieceRecord {
    #[inline]
    fn piece_len(&self) -> usize {
        self.skeleton.piece_bytes
    }

    #[inline]
    fn piece_seam(&self) -> &PieceSeam {
        &self.seam
    }

    #[inline]
    fn piece_rel_holes(&self) -> &[Bounds] {
        &self.skeleton.rel_holes
    }

    #[inline]
    fn piece_bra(&self, tag: VeilTag) -> &BraTransfer {
        if tag.as_spec().is_some() {
            &VEILED_MID_BRA
        } else {
            &self.seam.bra
        }
    }

    #[inline]
    fn piece_delim(&self, tag: VeilTag) -> &DelimTransfer {
        if tag.as_spec().is_some() {
            &VEILED_MID_DELIM
        } else {
            &self.seam.delim
        }
    }

    #[inline]
    fn piece_has_exhausted_inline(&self, tag: VeilTag) -> bool {
        tag.as_spec().is_none() && self.seam.has_exhausted_inline
    }

    #[inline]
    fn piece_has_veiled_lead(&self, tag: VeilTag) -> bool {
        tag.as_spec().is_some() || self.seam.has_veiled_lead
    }

    #[inline]
    fn piece_has_veiled_tail(&self, tag: VeilTag) -> bool {
        tag.as_spec().is_none() && self.seam.has_veiled_tail
    }
}

/// Summary of an enclosing container resolved in `O(log B)` around a piece window.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScopeWindowInfo {
    pub start_piece: usize,
    pub end_piece: usize,
    pub bounds: Bounds,
    pub content_end: usize,
    pub sealed: bool,
    pub loose: bool,
    pub def_compact: bool,
    pub anchored: bool,
    pub def_body_slot: u32,
}

/// Persistent `SumTree` of [`PieceRecord`]s (`L4`).
#[derive(Clone, Debug, Default)]
pub struct TileTree {
    tree: SumTree<PieceRecord>,
    wide_ticks: WideTickIndex,
}

impl TileTree {
    #[must_use]
    pub fn from_pieces(pieces: &[Arc<PieceRecord>]) -> Self {
        Self {
            tree: SumTree::from_items(pieces),
            wide_ticks: WideTickIndex::default(),
        }
    }

    #[inline]
    #[must_use]
    pub fn inner(&self) -> &SumTree<PieceRecord> {
        &self.tree
    }

    #[inline]
    #[must_use]
    pub fn piece_count(&self) -> usize {
        self.tree.count()
    }

    #[inline]
    #[must_use]
    pub fn len_bytes(&self) -> usize {
        self.tree.stats().map_or(0, |s| s.seam.bytes)
    }

    #[inline]
    #[must_use]
    pub fn tile_count(&self) -> usize {
        if self.tree.is_vacant() {
            0
        } else {
            self.tree.all::<Tiles>().count().max(1)
        }
    }

    #[must_use]
    pub fn piece_item(&self, index: usize) -> Option<&Arc<PieceRecord>> {
        self.tree.item(index)
    }

    #[must_use]
    pub fn piece_with_tag(&self, index: usize) -> Option<(&Arc<PieceRecord>, VeilTag)> {
        let place = self.tree.place::<()>(index)?;
        Some((place.item, place.tag))
    }

    /// Returns `(piece_start_byte, &Arc<PieceRecord>)` in `O(log B)`.
    #[must_use]
    pub fn piece_at(&self, index: usize) -> Option<(usize, &Arc<PieceRecord>)> {
        let place = self.tree.place::<Bytes>(index)?;
        Some((place.before.0, place.item))
    }

    /// Returns `(piece_start_byte, &Arc<PieceRecord>, VeilTag)` in `O(log B)`.
    #[must_use]
    pub fn piece_at_with_tag(&self, index: usize) -> Option<(usize, &Arc<PieceRecord>, VeilTag)> {
        let place = self.tree.place::<Bytes>(index)?;
        Some((place.before.0, place.item, place.tag))
    }

    /// Returns `(piece_index, piece_start_byte, &Arc<PieceRecord>)` containing `offset`
    /// (clamping `offset == len_bytes` to the final piece when non-vacant) in `O(log B)`.
    #[must_use]
    pub fn piece_at_byte(&self, offset: usize) -> Option<(usize, usize, &Arc<PieceRecord>)> {
        let count = self.tree.count();
        if count == 0 {
            return None;
        }
        let total = self.len_bytes();
        if offset > total {
            return None;
        }
        if offset == total {
            let last = count - 1;
            let (start, rec) = self.piece_at(last)?;
            return Some((last, start, rec));
        }
        let found = self.tree.seek::<Bytes>(|b| b.0 > offset)?;
        Some((found.index, found.before.0, found.item))
    }

    /// Appends every `skeleton.rel_holes` span intersecting `span` into `out` in `O(log B + h)`,
    /// skipping hole-free interior subtrees via `SeamSummary::has_holes`.
    pub fn collect_span_holes(&self, span: Bounds, out: &mut crate::text::HoleList) {
        if span.start >= span.end {
            return;
        }
        let Some((start_idx, mut cur_pos, _)) = self.piece_at_byte(span.start) else {
            return;
        };
        self.tree.walk(start_idx, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if cur_pos >= span.end {
                    Walk::Stop
                } else if cur_pos >= span.start
                    && cur_pos + stats.seam.bytes <= span.end
                    && !stats.seam.has_holes
                {
                    cur_pos += stats.seam.bytes;
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item { item, .. } => {
                if cur_pos >= span.end {
                    Walk::Stop
                } else {
                    let p_len = item.piece_bytes();
                    if cur_pos + p_len > span.start {
                        for &rh in &item.skeleton.rel_holes {
                            let abs_s = (cur_pos + rh.start).max(span.start);
                            let abs_e = (cur_pos + rh.end).min(span.end);
                            if abs_s < abs_e {
                                out.push_merged(Bounds::new(abs_s, abs_e));
                            }
                        }
                    }
                    cur_pos += p_len;
                    Walk::Pass
                }
            }
        });
    }

    /// Returns `(piece_index, piece_start_byte, &Arc<PieceRecord>)` matching `key` in `O(log B)`.
    #[must_use]
    pub fn piece_at_order_key(&self, key: OrderKey) -> Option<(usize, usize, &Arc<PieceRecord>)> {
        let found = self
            .tree
            .seek::<(Orders, Bytes)>(|(ord, _)| ord.0.is_some_and(|k| k >= key))?;
        (found.item.order_key == key).then_some((found.index, found.before.1 .0, found.item))
    }

    /// Returns the tile index (`0..tile_count()`) owning `piece_index` in `O(log B)`.
    #[must_use]
    pub fn tile_of(&self, piece_index: usize) -> Option<usize> {
        let place = self.tree.place::<Tiles>(piece_index)?;
        let tiles_before = place.before.count();
        let total = self.tile_count();
        Some(tiles_before.min(total.saturating_sub(1)))
    }

    /// Returns the contiguous piece index span `start..end` of `tile_index` in `O(log B)`.
    #[must_use]
    pub fn tile_pieces(&self, tile_index: usize) -> Option<Range<usize>> {
        let total_tiles = self.tile_count();
        if tile_index >= total_tiles {
            return None;
        }
        let count = self.tree.count();
        let start = if tile_index == 0 {
            0
        } else {
            self.tree
                .seek::<Tiles>(|t| t.count() >= tile_index)
                .map_or(0, |f| (f.index + 1).min(count))
        };
        let end = if tile_index + 1 >= total_tiles {
            count
        } else {
            self.tree
                .seek::<Tiles>(|t| t.count() > tile_index)
                .map_or(count, |f| (f.index + 1).min(count))
        };
        (start < end).then_some(start..end)
    }

    /// Expands `p_lo..p_hi` within `tile_pieces` across piece seams that split a single multi-byte
    /// delimiter leaf (`SPLIT_CONT_LEAF`).
    #[must_use]
    pub(crate) fn snap_split_delim_pieces(
        &self,
        tile_pieces: &Range<usize>,
        mut p_lo: usize,
        mut p_hi: usize,
    ) -> Range<usize> {
        let starts_split_delim = |p: usize| -> bool {
            self.piece_with_tag(p).is_some_and(|(rec, v_tag)| {
                let mut scratch = [TapeRec {
                    tag: RecTag::SPACE,
                    flag: 0,
                    rule_or_depth: 0,
                    rel_start: 0,
                    rel_end: 0,
                    link: NONE_LINK,
                }];
                rec.effective_tape(v_tag, &mut scratch)
                    .iter()
                    .find(|tr| tr.tag != RecTag::ENTER && tr.tag != RecTag::EXIT)
                    .is_some_and(|tr| {
                        tr.rel_start == 0
                            && (tr.flag & SPLIT_CONT_LEAF) != 0
                            && (tr.tag.as_delimiter().is_some()
                                || (!rec.is_all_veiled_mid(v_tag) && tr.tag == RecTag::LITERAL))
                    })
            })
        };
        while p_lo > tile_pieces.start && starts_split_delim(p_lo) {
            p_lo -= 1;
        }
        while p_hi < tile_pieces.end && starts_split_delim(p_hi) {
            p_hi += 1;
        }
        p_lo..p_hi
    }

    /// Exact fused token count of `tile_pieces` in `O(log B)`.
    #[must_use]
    pub(crate) fn tile_token_count(&self, tile_pieces: Range<usize>) -> usize {
        if tile_pieces.is_empty() {
            return 0;
        }
        self.tree
            .sum_range::<Tokens>(tile_pieces.start, tile_pieces.end)
            .0
            .count
    }

    #[must_use]
    pub(crate) fn span_all_veiled_mid(&self, span: Range<usize>) -> bool {
        let lo = span.start.min(self.tree.count());
        let hi = span.end.min(self.tree.count());
        if lo >= hi {
            return false;
        }
        let mut ok = true;
        self.tree.walk(lo, &mut |visit| match visit {
            Visit::Tree { stats, first, .. } => {
                let tree_end = first + stats.seam.pieces;
                if first >= hi {
                    Walk::Stop
                } else if first >= lo && tree_end <= hi {
                    if stats.all_veiled_mid {
                        Walk::Pass
                    } else {
                        ok = false;
                        Walk::Stop
                    }
                } else {
                    Walk::Open
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if index >= hi {
                    Walk::Stop
                } else if item.is_all_veiled_mid(tag) {
                    Walk::Pass
                } else {
                    ok = false;
                    Walk::Stop
                }
            }
        });
        ok
    }

    #[must_use]
    pub(crate) fn span_all_mid_chain(&self, span: Range<usize>) -> bool {
        let lo = span.start;
        let hi = span.end;
        if lo >= hi {
            return false;
        }
        let mut ok = true;
        self.tree.walk(lo, &mut |visit| match visit {
            Visit::Tree { stats, first, .. } => {
                let tree_end = first + stats.seam.pieces;
                if first >= hi {
                    Walk::Stop
                } else if first >= lo && tree_end <= hi {
                    if stats.all_mid_chain && stats.non_delim_frames == Balance::default() {
                        Walk::Pass
                    } else {
                        ok = false;
                        Walk::Stop
                    }
                } else {
                    Walk::Open
                }
            }
            Visit::Item { item, index, .. } => {
                if index >= hi {
                    Walk::Stop
                } else if item.cached_stats.all_mid_chain
                    && item.cached_stats.non_delim_frames == Balance::default()
                {
                    Walk::Pass
                } else {
                    ok = false;
                    Walk::Stop
                }
            }
        });
        ok
    }

    /// Resolves the contiguous multi-piece inline host chain `lo..hi` containing `(piece_idx, slot_idx)`
    /// in `O(log B)` by skipping `all_mid_chain` subtrees.
    #[must_use]
    pub fn chain_span_of(&self, piece_idx: usize, slot_idx: usize) -> Option<Range<usize>> {
        let rec = self.piece_item(piece_idx)?;
        let slot = rec
            .hosts
            .get(slot_idx)
            .map(|h| &h.slot)
            .or_else(|| rec.skeleton.host_slots.get(slot_idx))?;
        if !slot.linked_prev && !slot.linked_next {
            return Some(piece_idx..piece_idx + 1);
        }

        let mut lo = piece_idx;
        if slot.linked_prev && piece_idx > 0 {
            self.tree.walk_back(piece_idx, &mut |visit| match visit {
                Visit::Tree { stats, first, .. } => {
                    if stats.all_mid_chain {
                        lo = first;
                        Walk::Pass
                    } else {
                        Walk::Open
                    }
                }
                Visit::Item { item, index, .. } => {
                    let last_s = item
                        .hosts
                        .last()
                        .map(|h| &h.slot)
                        .or_else(|| item.skeleton.host_slots.last());
                    if let Some(s) = last_s {
                        if s.linked_next {
                            lo = index;
                            if s.linked_prev {
                                return Walk::Pass;
                            }
                        }
                    }
                    Walk::Stop
                }
            });
        }

        let mut hi = piece_idx + 1;
        if slot.linked_next && hi < self.piece_count() {
            self.tree.walk(piece_idx + 1, &mut |visit| match visit {
                Visit::Tree {
                    stats,
                    first,
                    count,
                    ..
                } => {
                    if stats.all_mid_chain {
                        hi = first + count;
                        Walk::Pass
                    } else {
                        Walk::Open
                    }
                }
                Visit::Item { item, index, .. } => {
                    let first_s = item
                        .hosts
                        .first()
                        .map(|h| &h.slot)
                        .or_else(|| item.skeleton.host_slots.first());
                    if let Some(s) = first_s {
                        if s.linked_prev {
                            hi = index + 1;
                            if s.linked_next {
                                return Walk::Pass;
                            }
                        }
                    }
                    Walk::Stop
                }
            });
        }
        Some(lo..hi)
    }

    /// Composes `BraState` across `[chain_start .. piece_idx)` in `O(log B)`.
    #[must_use]
    pub fn compose_bra_in_chain(&self, chain_start: usize, piece_idx: usize) -> BraState {
        let mut st = BraState::default();
        if chain_start >= piece_idx {
            return st;
        }
        let mut next = chain_start;
        if let Some((rec0, first_tag)) = self.piece_with_tag(chain_start) {
            let one_linked = first_tag.as_spec().is_none()
                && rec0.hosts.len() == 1
                && rec0.hosts[0].slot.linked_next;
            if !one_linked {
                if first_tag.as_spec().is_some() {
                    st.entries = VEILED_MID_BRA.compose_on(&st.entries).unwrap_or_default();
                    st.lex_mode = 0;
                } else if let Some(h0) = rec0.hosts.last() {
                    st.entries = h0
                        .cache
                        .lex
                        .bra_transfer
                        .compose_on(&st.entries)
                        .unwrap_or_default();
                    st.lex_mode = h0.cache.lex.exit_bras.lex_mode;
                }
                next = chain_start + 1;
            }
        }
        if next < piece_idx {
            compose_bra_tree_span(&self.tree, next, piece_idx, &mut st.entries);
            if let Some((rec_last, tag_last)) = self.piece_with_tag(piece_idx - 1) {
                if tag_last.as_spec().is_some() {
                    st.lex_mode = 0;
                } else {
                    let slot_opt = if piece_idx - 1 == chain_start {
                        rec_last.hosts.last()
                    } else {
                        rec_last.hosts.first()
                    };
                    if let Some(hl) = slot_opt {
                        st.lex_mode = hl.cache.lex.exit_bras.lex_mode;
                    }
                }
            }
        }
        st
    }

    fn veiled_end_piece(&self, v_idx: usize, slot_h: &PieceHostSlot) -> Option<usize> {
        let lx = &slot_h.cache.lex;
        if lx.veiled_to_rel <= lx.piece_len || lx.veiled_end_owner.is_none() {
            return None;
        }
        let (v_start, _) = self.piece_at(v_idx)?;
        let end_pos = (v_start + slot_h.slot.rel_bounds.start + lx.veiled_to_rel)
            .saturating_sub(1)
            .min(self.len_bytes().saturating_sub(1));
        let (end_idx, _, _) = self.piece_at_byte(end_pos)?;
        (end_idx > v_idx).then_some(end_idx)
    }

    pub(crate) fn has_veiled_tail_in(&self, span: Range<usize>) -> bool {
        if span.start >= span.end {
            return false;
        }
        let mut found = false;
        self.tree.walk(span.start, &mut |visit| match visit {
            Visit::Tree { stats, first, .. } => {
                if first >= span.end {
                    Walk::Stop
                } else if stats.seam.has_veiled_tail {
                    Walk::Open
                } else {
                    Walk::Pass
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if index >= span.end {
                    Walk::Stop
                } else if item.piece_has_veiled_tail(tag) {
                    found = true;
                    Walk::Stop
                } else {
                    Walk::Pass
                }
            }
        });
        found
    }

    pub(crate) fn compose_delim_veiled_span(
        &self,
        lo: usize,
        hi: usize,
        entries: &mut crate::sum::SumTree<crate::kernel::probe::DelimEntry>,
    ) {
        let mut cur = lo;
        while cur < hi {
            let prev_cur = cur;
            self.tree.walk(cur, &mut |visit| match visit {
                Visit::Tree {
                    stats,
                    first,
                    count,
                    ..
                } => {
                    if first >= hi {
                        Walk::Stop
                    } else if first == cur && first + count <= hi && !stats.seam.has_veiled_tail {
                        *entries = stats.seam.delim.compose_on(entries).unwrap_or_default();
                        cur = first + count;
                        Walk::Pass
                    } else {
                        Walk::Open
                    }
                }
                Visit::Item {
                    item, index, tag, ..
                } => {
                    if index >= hi {
                        return Walk::Stop;
                    }
                    *entries = item
                        .piece_delim(tag)
                        .compose_on(entries)
                        .unwrap_or_default();
                    if item.piece_has_veiled_tail(tag) {
                        if let Some(h_first) = item.hosts.first() {
                            if let Some(end_idx) = self.veiled_end_piece(index, h_first) {
                                cur = end_idx.min(hi);
                                return Walk::Stop;
                            }
                        }
                    }
                    cur = index + 1;
                    Walk::Pass
                }
            });
            if cur <= prev_cur {
                break;
            }
        }
    }

    /// Composes `DelimState` across `[chain_start .. piece_idx)` in `O(log B)`.
    #[must_use]
    pub fn compose_delim_in_chain(&self, chain_start: usize, piece_idx: usize) -> DelimState {
        let mut st = DelimState::default();
        if chain_start >= piece_idx {
            return st;
        }
        let mut fm_found: Option<usize> = None;
        self.tree.walk_back(piece_idx, &mut |visit| match visit {
            Visit::Tree {
                stats,
                first,
                count,
                ..
            } => {
                if first + count <= chain_start {
                    Walk::Stop
                } else if first > chain_start && !stats.seam.delim.mutates_floor_meta {
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if index < chain_start {
                    return Walk::Stop;
                }
                let mutates = if index == chain_start {
                    tag.as_spec().is_none()
                        && item
                            .hosts
                            .last()
                            .is_some_and(|h| h.cache.delim_transfer.mutates_floor_meta)
                } else {
                    item.piece_delim(tag).mutates_floor_meta
                };
                if mutates {
                    fm_found = Some(index);
                    Walk::Stop
                } else {
                    Walk::Pass
                }
            }
        });

        let mut cur = chain_start;
        if let Some(fm_idx) = fm_found {
            let fm_slot = self.piece_with_tag(fm_idx).and_then(|(rec, f_tag)| {
                f_tag.as_spec().is_none().then(|| {
                    if fm_idx == chain_start {
                        rec.hosts.last()
                    } else {
                        rec.hosts.first()
                    }
                })?
            });
            if let Some(slot_h) = fm_slot.filter(|s| s.cache.has_delim_checkpoint) {
                st = slot_h.cache.exit_delims.clone();
                cur = self
                    .veiled_end_piece(fm_idx, slot_h)
                    .map_or(fm_idx + 1, |ei| ei.min(piece_idx));
            }
        }
        if cur == chain_start && cur < piece_idx {
            if let Some((rec0, first_tag)) = self.piece_with_tag(chain_start) {
                let one_unveiled = first_tag.as_spec().is_none()
                    && rec0.hosts.len() == 1
                    && rec0.hosts[0].slot.linked_next
                    && !rec0.seam.has_veiled_tail
                    && rec0.hosts[0].cache.lex.veiled_to_rel <= rec0.hosts[0].cache.lex.piece_len;
                if !one_unveiled {
                    if first_tag.as_spec().is_some() {
                        st.entries = VEILED_MID_DELIM.compose_on(&st.entries).unwrap_or_default();
                        cur = chain_start + 1;
                    } else if let Some(h0) = rec0.hosts.last() {
                        st.entries = h0
                            .cache
                            .delim_transfer
                            .compose_on(&st.entries)
                            .unwrap_or_default();
                        cur = self
                            .veiled_end_piece(chain_start, h0)
                            .map_or(chain_start + 1, |ei| ei.min(piece_idx));
                    } else {
                        cur = chain_start + 1;
                    }
                }
            } else {
                cur = chain_start + 1;
            }
        }
        if cur < piece_idx {
            self.compose_delim_veiled_span(cur, piece_idx, &mut st.entries);
        }
        st
    }

    pub fn records(&self, from_piece: usize) -> impl Iterator<Item = &Arc<PieceRecord>> {
        self.tree.items(from_piece)
    }

    pub fn records_with_tag(
        &self,
        from_piece: usize,
    ) -> impl Iterator<Item = (&Arc<PieceRecord>, VeilTag)> {
        self.tree.items_with_tag(from_piece)
    }

    /// Returns `true` when at least one piece in the tree opens, closes, or veils a cross-piece inline frame (`O(1)`).
    #[must_use]
    #[inline]
    pub(crate) fn has_cross_inline_frames(&self) -> bool {
        self.tree
            .stats()
            .is_some_and(|stats| stats.has_cross_inline_frame)
    }

    /// Returns the number of cross-piece inline frames open at `piece_idx` (opened in
    /// `[tile_start_piece .. piece_idx)`) in `O(log B)`.
    #[must_use]
    pub(crate) fn inline_open_before(&self, tile_start_piece: usize, piece_idx: usize) -> usize {
        if tile_start_piece >= piece_idx || !self.has_cross_inline_frames() {
            return 0;
        }
        self.tree
            .sum_range::<InlineFrames>(tile_start_piece, piece_idx)
            .0
            .opens as usize
    }

    /// Returns the number of non-delimiter cross-piece inline frames open at `piece_idx`
    /// (opened in `[tile_start_piece .. piece_idx)`) in `O(log B)`.
    #[must_use]
    pub(crate) fn non_delim_open_before(&self, tile_start_piece: usize, piece_idx: usize) -> usize {
        if tile_start_piece >= piece_idx || !self.has_cross_inline_frames() {
            return 0;
        }
        self.tree
            .sum_range::<NonDelimFrames>(tile_start_piece, piece_idx)
            .0
            .opens as usize
    }

    /// Projects section-splitting tokens across `span` via [`TapeWalker::collect_section_tokens`].
    pub(crate) fn collect_section_tokens(
        &self,
        store: &TextStore,
        span: Range<usize>,
        table: &PhaseTable,
    ) -> Vec<SectionToken> {
        if span.start >= span.end {
            return Vec::new();
        }
        let Some((mut cur_pos, _, _)) = self.piece_at_with_tag(span.start) else {
            return Vec::new();
        };
        let vacant_aux = TapeAux::default();
        let recs: Vec<(&Arc<PieceRecord>, VeilTag)> =
            self.records_with_tag(span.start).take(span.len()).collect();
        let mut veiled_scratch: Vec<[TapeRec; 1]> = vec![
            [TapeRec {
                tag: RecTag::SPACE,
                flag: 0,
                rule_or_depth: 0,
                rel_start: 0,
                rel_end: 0,
                link: NONE_LINK,
            }];
            recs.len()
        ];
        let mut slices: Vec<(Bounds, &[TapeRec], &TapeAux, &[Bounds])> =
            Vec::with_capacity(recs.len());
        for ((rec, v_tag), sc) in recs.into_iter().zip(veiled_scratch.iter_mut()) {
            let p_len = rec.piece_bytes();
            let bounds = Bounds::new(cur_pos, cur_pos + p_len);
            cur_pos += p_len;
            let tape_slice = rec.effective_tape(v_tag, sc);
            let aux_ref = if v_tag.as_spec().is_some() {
                &vacant_aux
            } else {
                &rec.aux
            };
            slices.push((bounds, tape_slice, aux_ref, &rec.skeleton.rel_holes));
        }
        TapeWalker::collect_section_tokens(store, table, slices)
    }

    #[must_use]
    pub(crate) fn inline_balance_in(&self, span: Range<usize>) -> Balance {
        if span.is_empty() || !self.has_cross_inline_frames() {
            return Balance::default();
        }
        self.tree.sum_range::<InlineFrames>(span.start, span.end).0
    }

    /// Resolves cross-piece inline frames open at `piece_idx` (opened in
    /// `[tile_start_piece .. piece_idx)`) in outermost-to-innermost order in `O((1 + k) log B)`.
    pub(crate) fn open_inline_seeds_at_mode<'a>(
        &'a self,
        table: &PhaseTable,
        tile_start_piece: usize,
        piece_idx: usize,
        piece_start_pos: usize,
        skip_delims: bool,
    ) -> Vec<(ElemState, &'a TapeAux, usize)> {
        self.open_inline_seeds_at_limited(
            table,
            tile_start_piece,
            piece_idx,
            piece_start_pos,
            skip_delims,
            None,
        )
    }

    pub(crate) fn open_inline_seeds_at_limited<'a>(
        &'a self,
        table: &PhaseTable,
        tile_start_piece: usize,
        piece_idx: usize,
        piece_start_pos: usize,
        skip_delims: bool,
        max_seeds: Option<usize>,
    ) -> Vec<(ElemState, &'a TapeAux, usize)> {
        if tile_start_piece >= piece_idx || max_seeds == Some(0) || !self.has_cross_inline_frames()
        {
            return Vec::new();
        }
        let mut rem_closes: u32 = 0;
        let mut cur_pos = piece_start_pos;
        let mut out: Vec<(ElemState, &'a TapeAux, usize)> =
            Vec::with_capacity(max_seeds.unwrap_or(8).min(64));
        let mut local_opens: Vec<(ElemState, &'a TapeAux, usize)> = Vec::new();
        self.tree.walk_back(piece_idx, &mut |visit| match visit {
            Visit::Tree {
                stats,
                first,
                count,
                ..
            } => {
                if first + count <= tile_start_piece {
                    return Walk::Stop;
                }
                if first < tile_start_piece {
                    return Walk::Open;
                }
                let st = if skip_delims {
                    stats.non_delim_frames
                } else {
                    stats.inline_frames
                };
                if st.opens <= rem_closes {
                    rem_closes = (rem_closes - st.opens) + st.closes;
                    cur_pos = cur_pos.saturating_sub(stats.seam.bytes);
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if index < tile_start_piece {
                    return Walk::Stop;
                }
                let p_start = cur_pos.saturating_sub(item.piece_bytes());
                cur_pos = p_start;
                if tag.as_spec().is_some() {
                    return Walk::Pass;
                }
                local_opens.clear();
                let mut local_closes: u32 = 0;
                for trec in &item.tape {
                    if trec.tag == RecTag::ENTER {
                        let rule = RuleId(trec.rule_or_depth);
                        if is_counted_inline_frame(table, rule, skip_delims) {
                            let elem_st =
                                item.aux.states.get(trec.link as usize).copied().unwrap_or(
                                    ElemState {
                                        rule,
                                        ..ElemState::default()
                                    },
                                );
                            local_opens.push((
                                elem_st,
                                &item.aux,
                                p_start + (trec.rel_start as usize),
                            ));
                        }
                    } else if trec.tag == RecTag::EXIT {
                        let rule = RuleId(trec.rule_or_depth);
                        if is_counted_inline_frame(table, rule, skip_delims)
                            && local_opens.pop().is_none()
                        {
                            local_closes += 1;
                        }
                    }
                }
                let take = (rem_closes as usize).min(local_opens.len());
                let kept = local_opens.len() - take;
                for &(elem_st, aux_ref, s_pos) in local_opens[..kept].iter().rev() {
                    out.push((elem_st, aux_ref, s_pos));
                    if max_seeds.is_some_and(|lim| out.len() >= lim) {
                        return Walk::Stop;
                    }
                }
                rem_closes = (rem_closes - u32::try_from(take).unwrap_or(0)) + local_closes;
                Walk::Pass
            }
        });
        out.reverse();
        out
    }

    /// Resolves the single cross-piece inline [`ElemState`] open at `piece_idx` immediately above
    /// `skip_closes` inner open frames in `O(log B + 1 piece)`.
    pub(crate) fn outer_inline_state_at_skip(
        &self,
        table: &PhaseTable,
        tile_start_piece: usize,
        piece_idx: usize,
        skip_closes: u32,
    ) -> Option<ElemState> {
        if tile_start_piece >= piece_idx || !self.has_cross_inline_frames() {
            return None;
        }
        let mut rem_closes = skip_closes;
        let mut found_state: Option<ElemState> = None;
        let mut local_opens: Vec<ElemState> = Vec::new();
        self.tree.walk_back(piece_idx, &mut |visit| match visit {
            Visit::Tree {
                stats,
                first,
                count,
                ..
            } => {
                if first + count <= tile_start_piece {
                    return Walk::Stop;
                }
                if first < tile_start_piece {
                    return Walk::Open;
                }
                let st = stats.inline_frames;
                if st.opens <= rem_closes {
                    rem_closes = (rem_closes - st.opens) + st.closes;
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if index < tile_start_piece {
                    return Walk::Stop;
                }
                if tag.as_spec().is_some() {
                    return Walk::Pass;
                }
                local_opens.clear();
                let mut local_closes: u32 = 0;
                for trec in &item.tape {
                    if trec.tag == RecTag::ENTER {
                        let rule = RuleId(trec.rule_or_depth);
                        if is_counted_inline_frame(table, rule, false) {
                            let elem_st =
                                item.aux.states.get(trec.link as usize).copied().unwrap_or(
                                    ElemState {
                                        rule,
                                        ..ElemState::default()
                                    },
                                );
                            local_opens.push(elem_st);
                        }
                    } else if trec.tag == RecTag::EXIT {
                        let rule = RuleId(trec.rule_or_depth);
                        if is_counted_inline_frame(table, rule, false)
                            && local_opens.pop().is_none()
                        {
                            local_closes += 1;
                        }
                    }
                }
                let take = (rem_closes as usize).min(local_opens.len());
                let kept = local_opens.len() - take;
                if kept > 0 {
                    found_state = Some(local_opens[kept - 1]);
                    return Walk::Stop;
                }
                rem_closes = (rem_closes - u32::try_from(take).unwrap_or(0)) + local_closes;
                Walk::Pass
            }
        });
        found_state
    }

    /// Resolves the closing document offsets of inline frames still open at `from_piece`
    /// across `[from_piece .. tile_end_piece)` in innermost-to-outermost order in `O((1 + r) log B)`.
    pub(crate) fn open_inline_ends_after_mode(
        &self,
        table: &PhaseTable,
        from_piece: usize,
        tile_end_piece: usize,
        from_pos: usize,
        skip_delims: bool,
    ) -> Vec<usize> {
        self.open_inline_ends_after_limited(
            table,
            from_piece,
            tile_end_piece,
            from_pos,
            skip_delims,
            None,
        )
    }

    pub(crate) fn open_inline_ends_after_limited(
        &self,
        table: &PhaseTable,
        from_piece: usize,
        tile_end_piece: usize,
        from_pos: usize,
        skip_delims: bool,
        max_ends: Option<usize>,
    ) -> Vec<usize> {
        if from_piece >= tile_end_piece || max_ends == Some(0) || !self.has_cross_inline_frames() {
            return Vec::new();
        }
        let mut rem_opens: u32 = 0;
        let mut cur_pos = from_pos;
        let mut close_ends: Vec<usize> = Vec::new();
        self.tree.walk(from_piece, &mut |visit| match visit {
            Visit::Tree {
                stats,
                first,
                count,
                ..
            } => {
                if first >= tile_end_piece {
                    return Walk::Stop;
                }
                if first + count > tile_end_piece {
                    return Walk::Open;
                }
                let st = if skip_delims {
                    stats.non_delim_frames
                } else {
                    stats.inline_frames
                };
                if st.closes <= rem_opens {
                    rem_opens = (rem_opens - st.closes) + st.opens;
                    cur_pos += stats.seam.bytes;
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if index >= tile_end_piece {
                    return Walk::Stop;
                }
                let p_start = cur_pos;
                cur_pos += item.piece_bytes();
                if tag.as_spec().is_some() {
                    return Walk::Pass;
                }
                for trec in &item.tape {
                    if trec.tag == RecTag::ENTER {
                        if is_counted_inline_frame(table, RuleId(trec.rule_or_depth), skip_delims) {
                            rem_opens += 1;
                        }
                    } else if trec.tag == RecTag::EXIT
                        && is_counted_inline_frame(table, RuleId(trec.rule_or_depth), skip_delims)
                    {
                        if rem_opens > 0 {
                            rem_opens -= 1;
                        } else {
                            close_ends.push(p_start + (trec.rel_end as usize));
                            if max_ends.is_some_and(|lim| close_ends.len() >= lim) {
                                return Walk::Stop;
                            }
                        }
                    }
                }
                Walk::Pass
            }
        });
        close_ends
    }

    #[must_use]
    pub fn iter_pieces(&self) -> Vec<(usize, Arc<PieceRecord>)> {
        let mut out = Vec::with_capacity(self.tree.count());
        let mut at = 0usize;
        for rec in self.tree.items(0) {
            out.push((at, Arc::clone(rec)));
            at += rec.piece_bytes();
        }
        out
    }

    /// Projects view `V` over `span` in `O(log B)` without allocating.
    #[must_use]
    pub fn sum_as<V: View<TileStats>>(&self, span: Range<usize>) -> V {
        self.tree.sum_range::<V>(span.start, span.end)
    }

    /// Returns the root [`Bares`] summary over the whole document in `O(1)`.
    #[must_use]
    pub fn all_bares(&self) -> Bares {
        self.tree.all::<Bares>()
    }

    /// Collects piece indices in `span` that recorded bare brackets or active link walls in `O(k log B)`.
    #[must_use]
    pub fn bare_pieces(&self, table: &PhaseTable, span: Range<usize>) -> Vec<usize> {
        let count = self.tree.count();
        let lo = span.start.min(count);
        let hi = span.end.min(count);
        if lo >= hi {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut open_kinds: Vec<bool> = Vec::new();
        let mut open_unres = 0usize;
        self.tree.walk(lo, &mut |visit| match visit {
            Visit::Tree { stats, first, .. } => {
                if first >= hi {
                    Walk::Stop
                } else if !stats.bares.marks
                    || (first + stats.seam.pieces <= hi
                        && open_unres == 0
                        && stats.bares.unresolved == 0
                        && !stats.bares.notes)
                {
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if index >= hi {
                    Walk::Stop
                } else {
                    if tag.as_spec().is_none() && item.cached_stats.bares.marks {
                        let need_item = open_unres > 0
                            || !open_kinds.is_empty()
                            || item.cached_stats.bares.unresolved > 0
                            || item.cached_stats.bares.notes;
                        if need_item {
                            out.push(index);
                            let base_cells = if item.hosts.iter().any(|h| h.slot.is_cell) {
                                self.cells_before(index)
                            } else {
                                0
                            };
                            for (h_idx, host) in item.hosts.iter().enumerate() {
                                if !item.host_is_live(table, base_cells, h_idx)
                                    || host.cache.bares.is_empty()
                                {
                                    continue;
                                }
                                for b in &host.cache.bares {
                                    match b.mark {
                                        BareMark::Open { .. } => {
                                            open_kinds.push(true);
                                            open_unres += 1;
                                        }
                                        BareMark::NoteOpen => {
                                            open_kinds.push(false);
                                        }
                                        BareMark::Close => {
                                            if open_kinds.last() == Some(&true) {
                                                open_kinds.pop();
                                                open_unres -= 1;
                                            }
                                        }
                                        BareMark::NoteClose => {
                                            if open_kinds.last() == Some(&false) {
                                                open_kinds.pop();
                                            }
                                        }
                                        BareMark::Link => {}
                                    }
                                }
                            }
                        }
                    }
                    Walk::Pass
                }
            }
        });
        out
    }

    /// Finds the rightmost piece `< before_piece` whose bare-bracket summary up to `before_piece`
    /// supplies at least `needed_opens` unmatched `[`s (or at least `1` if the prefix has fewer)
    /// in `O(log B)`.
    #[must_use]
    pub fn bare_back(&self, before_piece: usize, needed_opens: u32) -> Option<usize> {
        let clamped = before_piece.min(self.tree.count());
        if clamped == 0 || needed_opens == 0 {
            return None;
        }
        let mut right_bal = Balance::default();
        let mut found: Option<usize> = None;
        let mut fallback: Option<usize> = None;
        self.tree.walk_back(clamped, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                let cand = stats.bares.balance.combine(right_bal);
                if cand.opens > right_bal.opens {
                    Walk::Open
                } else {
                    right_bal = cand;
                    Walk::Pass
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                let item_bal = if tag.as_spec().is_some() {
                    Balance::default()
                } else {
                    item.cached_stats.bares.balance
                };
                let cand = item_bal.combine(right_bal);
                if cand.opens > right_bal.opens && fallback.is_none() {
                    fallback = Some(index);
                }
                right_bal = cand;
                if right_bal.opens >= needed_opens {
                    found = Some(index);
                    Walk::Stop
                } else {
                    Walk::Pass
                }
            }
        });
        found.or(fallback)
    }

    /// Finds the leftmost piece `>= from_piece` whose bare-bracket summary from `from_piece`
    /// supplies at least `needed_closes` unmatched `]`s (or at least `1` if the suffix has fewer)
    /// in `O(log B)`.
    #[must_use]
    pub fn bare_ahead(&self, from_piece: usize, needed_closes: u32) -> Option<usize> {
        let count = self.tree.count();
        if from_piece >= count || needed_closes == 0 {
            return None;
        }
        let mut left_bal = Balance::default();
        let mut found: Option<usize> = None;
        let mut fallback: Option<usize> = None;
        self.tree.walk(from_piece, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                let cand = left_bal.combine(stats.bares.balance);
                if cand.closes > left_bal.closes {
                    Walk::Open
                } else {
                    left_bal = cand;
                    Walk::Pass
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                let item_bal = if tag.as_spec().is_some() {
                    Balance::default()
                } else {
                    item.cached_stats.bares.balance
                };
                let cand = left_bal.combine(item_bal);
                if cand.closes > left_bal.closes && fallback.is_none() {
                    fallback = Some(index);
                }
                left_bal = cand;
                if left_bal.closes >= needed_closes {
                    found = Some(index);
                    Walk::Stop
                } else {
                    Walk::Pass
                }
            }
        });
        found.or(fallback)
    }

    /// True when piece `0` opens a document-level [`crate::kernel::probe::ElemRole::Metadata`] block (`O(1)`).
    #[must_use]
    pub fn has_doc_metadata(&self, table: &PhaseTable) -> bool {
        use crate::kernel::probe::ElemRole;
        let Some(first_rec) = self.tree.item(0) else {
            return false;
        };
        first_rec
            .tape
            .iter()
            .find(|r| r.tag == RecTag::ENTER)
            .and_then(|r| table.spec_of(RuleId(r.rule_or_depth)))
            .is_some_and(|s| s.semantic.role == ElemRole::Metadata)
    }

    /// Total count of top-level AST blocks in `O(1)`.
    #[must_use]
    pub fn ast_block_count(&self, table: &PhaseTable) -> usize {
        self.tree
            .all::<Blocks>()
            .nodes
            .saturating_sub(usize::from(self.has_doc_metadata(table)))
    }

    /// Returns `(first_piece_index, first_piece_start_byte, &Arc<PieceRecord>)` of top-level
    /// AST block `block_index` in `O(log B)`.
    #[must_use]
    pub fn block_spot(
        &self,
        table: &PhaseTable,
        block_index: usize,
    ) -> Option<(usize, usize, &Arc<PieceRecord>)> {
        let total = self.ast_block_count(table);
        if block_index >= total {
            return None;
        }
        let ord = block_index + usize::from(self.has_doc_metadata(table));
        let found = self
            .tree
            .seek::<(Blocks, Bytes)>(|(bl, _)| bl.nodes > ord)?;
        Some((found.index, found.before.1 .0, found.item))
    }

    /// Returns absolute UTF-8 [`Bounds`] of top-level AST block `index` in `O(log^2 B)`.
    #[must_use]
    pub fn ast_block_bounds(
        &self,
        table: &PhaseTable,
        doc_span_end: usize,
        index: usize,
    ) -> Option<Bounds> {
        let total = self.ast_block_count(table);
        if index >= total {
            return None;
        }
        let ord = index + usize::from(self.has_doc_metadata(table));
        let found = self
            .tree
            .seek::<(Blocks, Bytes)>(|(bl, _)| bl.nodes > ord)?;
        let before = found.before.0;
        let item_blocks = Blocks::of(&found.item.cached_stats, ());
        let fused_left = before.has_peers()
            && item_blocks.has_peers()
            && before.balance.opens == item_blocks.balance.closes
            && crate::session::scope::peer_fuses(
                before.last,
                item_blocks
                    .first
                    .after(before.has_pieces, before.last_tail_quotes),
            );
        let local_ord = (ord - before.nodes) + usize::from(fused_left);
        self.peer_scope_at_side(table, found.index, 0, doc_span_end, local_ord > 0)
            .map(|w| w.bounds)
    }

    /// Number of closed table cells preceding `piece_index` on its active table row in `O(log B)`.
    #[must_use]
    pub fn cells_before(&self, piece_index: usize) -> usize {
        let Some(place) = self.tree.place::<RowCells>(piece_index) else {
            return 0;
        };
        if !place.item.entry_state().mid_row() || place.item.cached_stats.row.fresh {
            return 0;
        }
        place.before.cells
    }

    /// Finds the piece inside `row_pieces` where cumulative closed cells reach `col_limit` in `O(log B)`.
    #[must_use]
    pub fn cell_cutoff_piece(&self, row_pieces: Range<usize>, col_limit: usize) -> Option<usize> {
        if row_pieces.is_empty() || col_limit == 0 {
            return None;
        }
        self.tree
            .seek_range::<RowCells>(row_pieces.start, row_pieces.end, |rc| rc.cells >= col_limit)
            .map(|f| f.index)
    }

    /// Exact fused token count before `piece_index` inside `tile_pieces` in `O(log B)`.
    #[must_use]
    pub fn tokens_before_in_tile(&self, tile_pieces: Range<usize>, piece_index: usize) -> usize {
        if piece_index <= tile_pieces.start {
            return 0;
        }
        let clamped = piece_index.min(tile_pieces.end);
        let left = self.tree.sum_range::<Tokens>(tile_pieces.start, clamped).0;
        let right = self
            .piece_with_tag(clamped)
            .map_or(TokenRun::default(), |(r, v_tag)| r.effective_tokens(v_tag));
        left.count.saturating_sub(usize::from(left.fuses(right)))
    }

    /// Finds `(piece_index, token_start_ord_in_tile)` holding `token_ord` inside `tile_pieces` in `O(log B)`.
    #[must_use]
    pub fn piece_of_token_in_tile(
        &self,
        tile_pieces: Range<usize>,
        token_ord: usize,
    ) -> Option<(usize, usize)> {
        if tile_pieces.is_empty() {
            return None;
        }
        let total = self
            .tree
            .sum_range::<Tokens>(tile_pieces.start, tile_pieces.end)
            .0
            .count;
        if token_ord >= total {
            return None;
        }
        let found = self
            .tree
            .seek_range::<Tokens>(tile_pieces.start, tile_pieces.end, |t| {
                t.0.count > token_ord
            })?;
        let item_tok = found.item.effective_tokens(found.tag);
        let start_ord = found
            .before
            .0
            .count
            .saturating_sub(usize::from(found.before.0.fuses(item_tok)));
        Some((found.index, start_ord))
    }

    /// Finds the byte offset where `containers` cease continuing from `from_piece` onward in
    /// `O(log B)` via [`HeldDrop`], returning `None` if `from_piece` did not enter under `containers`.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub fn container_run_end(
        &self,
        from_piece: usize,
        containers: &[ElemState],
        doc_len: usize,
    ) -> Option<usize> {
        let depth = containers.len();
        if depth == 0 {
            return Some(doc_len);
        }
        let count = self.tree.count();
        if from_piece >= count {
            return Some(doc_len);
        }
        let (base_byte, first_rec) = self.piece_at(from_piece)?;
        let first_containers = &first_rec.entry_state().containers;
        if first_containers.len() < depth {
            return None;
        }
        for (slot, &want) in containers.iter().enumerate() {
            if first_containers[slot].0 != normalize_state(want) {
                return None;
            }
        }
        let entry_depth = first_containers.len();
        let mut cur_byte = base_byte;
        let mut cur_entry = entry_depth;
        let mut stop_at: Option<usize> = None;

        self.tree.walk(from_piece, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                let drop_limit_ok =
                    cur_entry >= depth && stats.held.drop <= (cur_entry - depth) as u32;
                if drop_limit_ok {
                    cur_byte += stats.seam.bytes;
                    cur_entry = stats.balance.exit_from(cur_entry);
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item { item, .. } => {
                let p_entry = item.entry_state().container_depth();
                if p_entry < depth || item.skeleton.held_depth < depth {
                    stop_at = Some(cur_byte);
                    return Walk::Stop;
                }
                cur_byte += item.piece_bytes();
                cur_entry = item.exit_state().container_depth();
                Walk::Pass
            }
        });

        Some(stop_at.unwrap_or(cur_byte.min(doc_len)))
    }

    /// Collects all piece indices `< before_piece` whose lookahead overhang reaches `>= old_edit_byte`
    /// in `O(k log B)` via [`ReachSpan`].
    #[must_use]
    pub fn reach_pieces_before(
        &self,
        before_piece: usize,
        old_edit_byte: usize,
    ) -> (Vec<usize>, usize) {
        if before_piece == 0 || self.tree.is_vacant() {
            return (Vec::new(), 0);
        }
        let clamped = before_piece.min(self.tree.count());
        let mut out = Vec::new();
        let mut steps = 0usize;
        let mut cur_byte = 0usize;

        self.tree.walk(0, &mut |visit| {
            steps += 1;
            match visit {
                Visit::Tree {
                    stats,
                    first,
                    count,
                    ..
                } => {
                    if first >= clamped {
                        return Walk::Stop;
                    }
                    let end_byte = cur_byte + stats.seam.bytes;
                    if end_byte + stats.reach.max_over >= old_edit_byte {
                        Walk::Open
                    } else if first + count <= clamped {
                        cur_byte = end_byte;
                        Walk::Pass
                    } else {
                        Walk::Open
                    }
                }
                Visit::Item {
                    item, index, tag, ..
                } => {
                    if index >= clamped {
                        return Walk::Stop;
                    }
                    let end_byte = cur_byte + item.piece_bytes();
                    if tag.as_spec().is_none()
                        && item.read_ahead_bytes > 0
                        && end_byte + item.read_ahead_bytes >= old_edit_byte
                    {
                        out.push(index);
                    }
                    cur_byte = end_byte;
                    Walk::Pass
                }
            }
        });
        (out, steps)
    }

    /// Collects both `(reach_hits, block_reach_hits, steps)` in a single `O(k log B)` tree walk.
    #[must_use]
    pub fn combined_reach_before(
        &self,
        before_piece: usize,
        inline_floor: usize,
        block_floor: usize,
    ) -> (Vec<usize>, Vec<usize>, usize) {
        if before_piece == 0 || self.tree.is_vacant() {
            return (Vec::new(), Vec::new(), 0);
        }
        let clamped = before_piece.min(self.tree.count());
        let mut reach_out = Vec::new();
        let mut block_out = Vec::new();
        let mut steps = 0usize;
        let mut cur_offset = 0usize;

        self.tree.walk(0, &mut |visit| {
            steps += 1;
            match visit {
                Visit::Tree {
                    stats,
                    first,
                    count,
                    ..
                } => {
                    if first >= clamped {
                        return Walk::Stop;
                    }
                    let end_offset = cur_offset + stats.seam.bytes;
                    let hit_inline = stats.reach.max_over > 0
                        && end_offset + stats.reach.max_over >= inline_floor;
                    let hit_block = stats.reach.max_block_over > 0
                        && end_offset + stats.reach.max_block_over >= block_floor;
                    if hit_inline || hit_block {
                        Walk::Open
                    } else if first + count <= clamped {
                        cur_offset = end_offset;
                        Walk::Pass
                    } else {
                        Walk::Open
                    }
                }
                Visit::Item {
                    item, index, tag, ..
                } => {
                    if index >= clamped {
                        return Walk::Stop;
                    }
                    let end_offset = cur_offset + item.piece_bytes();
                    if tag.as_spec().is_none()
                        && item.read_ahead_bytes > 0
                        && end_offset + item.read_ahead_bytes >= inline_floor
                    {
                        reach_out.push(index);
                    }
                    let block_over = item.skeleton.block_read_ahead;
                    if block_over > 0 && end_offset + block_over >= block_floor {
                        block_out.push(index);
                    }
                    cur_offset = end_offset;
                    Walk::Pass
                }
            }
        });
        (reach_out, block_out, steps)
    }

    /// Finds the first piece in `span` whose `byte_mask` intersects `mask`, carries `has_veiled_lead`,
    /// or has non-zero inline frame opens/closes, returning `span.end` if none exists (`O(log B)`).
    #[must_use]
    pub fn next_active_inline_piece(&self, span: Range<usize>, mask: ByteMask) -> usize {
        let lo = span.start.min(self.tree.count());
        let hi = span.end.min(self.tree.count());
        if lo >= hi {
            return span.end;
        }
        let mut found: Option<usize> = None;
        self.tree.walk(lo, &mut |visit| match visit {
            Visit::Tree { stats, first, .. } => {
                if first >= hi {
                    Walk::Stop
                } else if !stats.all_plain_prose
                    || stats.seam.byte_mask.first_shared(&mask).is_some()
                    || stats.seam.has_veiled_lead
                    || stats.inline_frames != Balance::default()
                {
                    Walk::Open
                } else {
                    Walk::Pass
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if index >= hi {
                    Walk::Stop
                } else if !item.is_all_plain_prose(tag)
                    || item.seam.byte_mask.first_shared(&mask).is_some()
                    || item.piece_has_veiled_lead(tag)
                    || (tag.as_spec().is_none()
                        && item.cached_stats.inline_frames != Balance::default())
                {
                    found = Some(index);
                    Walk::Stop
                } else {
                    Walk::Pass
                }
            }
        });
        found.unwrap_or(span.end)
    }

    /// Collects all piece indices `< before_piece` with non-empty `eof_closers & mask` in `O(k log B)`.
    #[must_use]
    pub fn collect_eof_closer_pieces(&self, before_piece: usize, mask: CloserMask) -> Vec<usize> {
        if before_piece == 0 || mask.bits() == 0 || self.tree.is_vacant() {
            return Vec::new();
        }
        let clamped = before_piece.min(self.tree.count());
        let mut out = Vec::new();
        self.tree.walk(0, &mut |visit| match visit {
            Visit::Tree { stats, first, .. } => {
                if first >= clamped {
                    Walk::Stop
                } else if stats.eof_closers.intersects(mask) {
                    Walk::Open
                } else {
                    Walk::Pass
                }
            }
            Visit::Item { item, index, .. } => {
                if index >= clamped {
                    Walk::Stop
                } else {
                    if item.skeleton.eof_closers.intersects(mask) {
                        out.push(index);
                    }
                    Walk::Pass
                }
            }
        });
        out
    }

    /// Finds the rightmost piece index in `lo_limit..before_piece` with `exit_state().ends_line()`
    /// in `O(log B)`.
    #[must_use]
    pub fn prev_line_end_piece(&self, lo_limit: usize, before_piece: usize) -> Option<usize> {
        let hi = before_piece.min(self.tree.count());
        if lo_limit >= hi {
            return None;
        }
        let mut found = None;
        self.tree.walk_back(hi, &mut |visit| match visit {
            Visit::Tree {
                stats,
                first,
                count,
                ..
            } => {
                if first + count <= lo_limit {
                    Walk::Stop
                } else if stats.has_line_end {
                    Walk::Open
                } else {
                    Walk::Pass
                }
            }
            Visit::Item { item, index, .. } => {
                if index < lo_limit {
                    Walk::Stop
                } else if item.exit_state().ends_line() {
                    found = Some(index);
                    Walk::Stop
                } else {
                    Walk::Pass
                }
            }
        });
        found
    }

    /// Finds the leftmost piece index in `from_piece..hi_limit` with `exit_state().ends_line()`
    /// in `O(log B)`.
    #[must_use]
    pub fn next_line_end_piece(&self, from_piece: usize, hi_limit: usize) -> Option<usize> {
        let hi = hi_limit.min(self.tree.count());
        if from_piece >= hi {
            return None;
        }
        let mut found = None;
        self.tree.walk(from_piece, &mut |visit| match visit {
            Visit::Tree { stats, first, .. } => {
                if first >= hi {
                    Walk::Stop
                } else if stats.has_line_end {
                    Walk::Open
                } else {
                    Walk::Pass
                }
            }
            Visit::Item { item, index, .. } => {
                if index >= hi {
                    Walk::Stop
                } else if item.exit_state().ends_line() {
                    found = Some(index);
                    Walk::Stop
                } else {
                    Walk::Pass
                }
            }
        });
        found
    }

    /// Compares rolling [`Seal`]s over `span` and `other_span` in `O(log B)`.
    #[must_use]
    pub fn same_seal(
        &self,
        span: Range<usize>,
        other: &Self,
        other_span: Range<usize>,
    ) -> (bool, bool) {
        if span.len() != other_span.len() {
            return (false, false);
        }
        let s1 = self.tree.sum_range::<Seals>(span.start, span.end).0;
        let s2 = other
            .tree
            .sum_range::<Seals>(other_span.start, other_span.end)
            .0;
        s1.same(s2)
    }

    /// Compares two spans for identical seal or identical single-token veiled leaf run in `O(log B)`.
    #[must_use]
    pub fn same_fused_leaf_run(
        &self,
        span: Range<usize>,
        other: &Self,
        other_span: Range<usize>,
    ) -> bool {
        if span.is_empty() || span.len() != other_span.len() {
            return false;
        }
        if self.same_seal(span.clone(), other, other_span.clone()) == (true, true) {
            return true;
        }
        let t1 = self.tree.sum_range::<TextSeals>(span.start, span.end).0;
        let t2 = other
            .tree
            .sum_range::<TextSeals>(other_span.start, other_span.end)
            .0;
        if t1.same(t2) != (true, true) {
            return false;
        }
        if !self.span_all_veiled_mid(span.clone()) || !other.span_all_veiled_mid(other_span.clone())
        {
            return false;
        }
        let tok1 = self.tree.sum_range::<Tokens>(span.start, span.end).0;
        let tok2 = other
            .tree
            .sum_range::<Tokens>(other_span.start, other_span.end)
            .0;
        tok1.count == 1 && tok1.first.is_some() && tok1.first == tok1.last && tok1 == tok2
    }

    /// Wakes table-cell pieces in the row around `probe_piece` inside `tile_pieces` whose
    /// live/pruned cache state disagrees with `table_cols`, in `O((1 + W) log B)`.
    pub fn collect_row_cutoff_wakes(
        &self,
        table: &PhaseTable,
        tile_pieces: Range<usize>,
        probe_piece: usize,
        table_cols: usize,
        out: &mut std::collections::BTreeSet<usize>,
    ) {
        let mut row_start = tile_pieces.start;
        if probe_piece > tile_pieces.start {
            self.tree
                .walk_back(probe_piece + 1, &mut |visit| match visit {
                    Visit::Tree { stats, first, .. } => {
                        if first + stats.seam.pieces <= tile_pieces.start {
                            Walk::Stop
                        } else if !stats.row.fresh {
                            Walk::Pass
                        } else {
                            Walk::Open
                        }
                    }
                    Visit::Item { item, index, .. } => {
                        if index < tile_pieces.start {
                            Walk::Stop
                        } else if item.cached_stats.row.fresh {
                            row_start = index;
                            Walk::Stop
                        } else {
                            Walk::Pass
                        }
                    }
                });
        }
        let mut row_end = tile_pieces.end;
        if probe_piece + 1 < tile_pieces.end {
            self.tree.walk(probe_piece + 1, &mut |visit| match visit {
                Visit::Tree { stats, first, .. } => {
                    if first >= tile_pieces.end {
                        Walk::Stop
                    } else if !stats.row.fresh {
                        Walk::Pass
                    } else {
                        Walk::Open
                    }
                }
                Visit::Item { item, index, .. } => {
                    if index >= tile_pieces.end {
                        Walk::Stop
                    } else if item.cached_stats.row.fresh {
                        row_end = index;
                        Walk::Stop
                    } else {
                        Walk::Pass
                    }
                }
            });
        }
        if row_start >= row_end {
            return;
        }
        let cutoff_opt = self.cell_cutoff_piece(row_start..row_end, table_cols);
        let back_end = cutoff_opt.unwrap_or(row_end);
        if row_start < back_end {
            self.tree.walk(row_start, &mut |visit| match visit {
                Visit::Tree { stats, first, .. } => {
                    if first >= back_end {
                        Walk::Stop
                    } else if !stats.has_pruned_cell {
                        Walk::Pass
                    } else {
                        Walk::Open
                    }
                }
                Visit::Item { item, index, .. } => {
                    if index >= back_end {
                        Walk::Stop
                    } else {
                        if item.cached_stats.has_pruned_cell {
                            out.insert(index);
                        }
                        Walk::Pass
                    }
                }
            });
        }
        if let Some(cp) = cutoff_opt {
            if let Some(c_rec) = self.piece_item(cp) {
                let c_base = self.cells_before(cp);
                let cp_mismatch = c_rec.hosts.iter().enumerate().any(|(si, h)| {
                    h.slot.is_cell && (c_rec.host_is_live(table, c_base, si) == h.cache.was_pruned)
                });
                if cp_mismatch {
                    out.insert(cp);
                }
            }
            let fwd_start = cp + 1;
            if fwd_start < row_end {
                self.tree.walk(fwd_start, &mut |visit| match visit {
                    Visit::Tree { stats, first, .. } => {
                        if first >= row_end {
                            Walk::Stop
                        } else if !stats.has_live_cell {
                            Walk::Pass
                        } else {
                            Walk::Open
                        }
                    }
                    Visit::Item { item, index, .. } => {
                        if index >= row_end {
                            Walk::Stop
                        } else {
                            if item.cached_stats.has_live_cell {
                                out.insert(index);
                            }
                            Walk::Pass
                        }
                    }
                });
            }
        }
    }

    /// Resolves the exact `[start_piece .. end_piece)` and [`ScopeStats`] of an enclosing
    /// container at `aim_depth` (`0..entry_depth`, where `aim_depth` is the number of outer
    /// containers outside the queried container) around `piece_index` in `O(log B)`.
    #[must_use]
    pub fn container_scope_at(
        &self,
        table: &PhaseTable,
        piece_index: usize,
        aim_depth: usize,
        doc_len: usize,
    ) -> Option<ScopeWindowInfo> {
        let count = self.tree.count();
        if piece_index >= count {
            return None;
        }
        let (_, rec) = self.piece_at(piece_index)?;
        let entry_depth = rec.entry_state().container_depth();
        let exit_depth = rec.exit_state().container_depth();
        let inner_depth = aim_depth + 1;
        let open_at_entry = entry_depth >= inner_depth && rec.skeleton.kept_depth >= inner_depth;
        let closed_inherited_inside = entry_depth >= inner_depth
            && rec.skeleton.kept_depth < inner_depth
            && inherited_container_closed_inside(rec, aim_depth);
        let has_inherited_here = open_at_entry || closed_inherited_inside;
        let open_at_exit = exit_depth >= inner_depth;
        let opened_here = !has_inherited_here
            && (open_at_exit || find_container_enter_at_depth(table, rec, aim_depth).is_some());
        if !has_inherited_here && !opened_here {
            return None;
        }

        // Walk backward before `piece_index` while container depth stays `>= inner_depth`.
        let start_piece = if has_inherited_here && piece_index > 0 {
            self.find_frame_opener_piece(piece_index, inner_depth)
        } else {
            piece_index
        };

        // Walk forward from `start_piece` while container depth stays `>= inner_depth`.
        let end_piece = self.find_frame_closer_end_piece(start_piece, inner_depth);
        let (start_byte, opener_rec) = self.piece_at(start_piece)?;
        let peers = self.tree.sum_range::<Peers>(start_piece, end_piece);
        let raw_end = start_byte + peers.bytes;
        let mut end_byte = peers
            .scope
            .end
            .map_or(raw_end, |e| (start_byte + e).min(doc_len))
            .max(start_byte);
        let (mut is_sealed, mut is_anchored) = if end_piece == start_piece + 1 {
            let own_peers = self.slice_peers_at_depth(table, start_piece..end_piece, aim_depth);
            (own_peers.scope.sealed, own_peers.scope.anchored)
        } else {
            (false, false)
        };
        let mut is_loose = peers.scope.loose;

        let mut open_offset = first_piece_lead_ws(&opener_rec.tape, opener_rec.piece_bytes());
        let mut takes_container_anchor = false;
        if let Some((enter_st, enter_rel_start)) =
            find_container_enter_at_depth(table, opener_rec, aim_depth)
        {
            open_offset = enter_rel_start;
            takes_container_anchor = table
                .spec_of(enter_st.rule)
                .and_then(|s| s.block)
                .is_some_and(|b| {
                    matches!(
                        (b.peer_kind)(enter_st),
                        crate::kernel::probe::BlockPeerKind::Plain { takes_anchor: true }
                            | crate::kernel::probe::BlockPeerKind::FencedBox { .. }
                    )
                });
        }
        if opener_rec.skeleton.kept_depth < aim_depth && start_piece + 1 < end_piece {
            let (second_byte, _) = self.piece_at(start_piece + 1)?;
            let tail_peers = self.tree.sum_range::<Peers>(start_piece + 1, end_piece);
            let tail_raw_end = second_byte + tail_peers.bytes;
            let tail_end = tail_peers.scope.end.max(tail_peers.scope.blank_no_eol);
            end_byte = tail_end
                .map_or(tail_raw_end, |e| (second_byte + e).min(doc_len))
                .max(start_byte);
            is_loose |= tail_peers.scope.loose;
        }

        if end_piece > start_piece + 1 {
            if let Some((last_byte, last_rec)) = self.piece_at(end_piece - 1) {
                if last_rec.skeleton.kept_depth < inner_depth {
                    if let Some((exit_rec, has_close_delim)) =
                        inherited_container_exit(last_rec, aim_depth)
                    {
                        if (exit_rec.flag & EXIT_BEFORE_PIECE) == 0 {
                            let close_b =
                                last_byte + (exit_rec.rel_end as usize).min(last_rec.piece_bytes());
                            end_byte = close_b.min(doc_len).max(start_byte);
                            is_sealed = has_close_delim;
                        }
                    }
                    if start_piece + 1 < end_piece - 1 {
                        let mid_peers =
                            self.tree.sum_range::<Peers>(start_piece + 1, end_piece - 1);
                        is_loose |= mid_peers.scope.loose;
                    }
                }
            }
        }

        // Also fuse any trailing `#id#` anchor peer at `aim_depth` right after `end_piece`
        // (including across standalone blank subtrees at `aim_depth`) in `O(log B)`!
        let mut final_end_piece = end_piece;
        if takes_container_anchor && end_piece < count {
            let prev_rec = self.tree.item(end_piece - 1);
            let after_depth = prev_rec.map_or(aim_depth, |r| r.exit_state().container_depth());
            if after_depth == aim_depth {
                let mut saw_blank_before = prev_rec.is_some_and(|r| r.skeleton.ended_with_blank);
                let mut prev_tail_quotes = prev_rec.and_then(|r| r.skeleton.tail_blank_quotes);
                self.tree.walk(end_piece, &mut |visit| match visit {
                    Visit::Tree { stats, .. } => {
                        if stats.balance == Balance::default() && stats.scope.blocks == 0 {
                            saw_blank_before = true;
                            if let Some(tq) = stats.last_tail_quotes {
                                prev_tail_quotes = Some(tq);
                            }
                            Walk::Pass
                        } else {
                            Walk::Open
                        }
                    }
                    Visit::Item {
                        item: cand_rec,
                        index: probe_p,
                        ..
                    } => {
                        if cand_rec.skeleton.kept_depth != aim_depth {
                            return Walk::Stop;
                        }
                        if cand_rec.skeleton.scope.blocks == 0
                            && cand_rec.skeleton.balance.opens == 0
                        {
                            saw_blank_before = true;
                            if let Some(tq) = cand_rec.skeleton.tail_blank_quotes {
                                prev_tail_quotes = Some(tq);
                            }
                            return Walk::Pass;
                        }
                        let resolved_first = cand_rec
                            .skeleton
                            .scope
                            .first
                            .after(saw_blank_before, prev_tail_quotes);
                        if matches!(
                            resolved_first,
                            LeftBorder::Anchor {
                                blank: Some(true),
                                ..
                            }
                        ) {
                            if let Some((anc_byte, _)) = self.piece_at(probe_p) {
                                if let Some(anc_rel_end) = cand_rec.skeleton.first_anchor_end {
                                    final_end_piece = probe_p + 1;
                                    end_byte = (anc_byte + anc_rel_end).min(doc_len).max(end_byte);
                                    is_anchored = true;
                                }
                            }
                        }
                        Walk::Stop
                    }
                });
            }
        }

        if !is_anchored {
            end_byte = self
                .clamp_outer_excluded_tail(table, inner_depth, final_end_piece, end_byte)
                .max(start_byte);
        }

        Some(ScopeWindowInfo {
            start_piece,
            end_piece: final_end_piece,
            bounds: Bounds::new((start_byte + open_offset).min(end_byte), end_byte),
            content_end: end_byte,
            sealed: is_sealed,
            loose: is_loose,
            def_compact: true,
            anchored: is_anchored,
            def_body_slot: 1,
        })
    }

    /// True when the container frame at `inner_depth` (`1`-indexed) has zero non-blank child
    /// blocks at or after `span.end` before that frame closes (`O(log B)`).
    #[must_use]
    pub fn frame_has_no_blocks_after(
        &self,
        table: &PhaseTable,
        inner_depth: usize,
        span: Range<usize>,
        from_start_in: bool,
    ) -> bool {
        if inner_depth == 0 || span.end == 0 || span.start >= span.end {
            return false;
        }
        let Some(last_rec) = self.tree.item(span.end - 1) else {
            return true;
        };
        if from_start_in {
            if span.start + 1 == span.end {
                if last_rec.skeleton.kept_depth < inner_depth {
                    return true;
                }
            } else if let Some(first_rec) = self.tree.item(span.start) {
                let in_d = first_rec.entry_state().container_depth();
                let dipped = self
                    .tree
                    .sum_range::<Depths>(span.start, span.end)
                    .0
                    .low_from(in_d)
                    .is_some_and(|low| low < inner_depth);
                if dipped {
                    return true;
                }
            }
        }
        if last_rec.exit_state().container_depth() < inner_depth {
            return true;
        }
        let count = self.tree.count();
        if span.end >= count {
            return true;
        }
        let close_end = self.find_frame_closer_end_piece(span.end - 1, inner_depth);
        if close_end <= span.end {
            return true;
        }
        let rest = if close_end == span.end + 1
            && self
                .tree
                .item(span.end)
                .is_some_and(|r| r.skeleton.kept_depth < inner_depth)
        {
            self.tree.item(span.end).map_or_else(Peers::default, |r| {
                piece_peers_at_depth(table, r, inner_depth, true)
            })
        } else {
            self.slice_peers_at_depth(table, span.end..close_end, inner_depth)
        };
        rest.scope.blocks == 0 && rest.balance.opens == 0
    }

    fn clamp_outer_excluded_tail(
        &self,
        table: &PhaseTable,
        scope_depth: usize,
        end_piece: usize,
        end_byte: usize,
    ) -> usize {
        if scope_depth == 0 || end_piece == 0 {
            return end_byte;
        }
        let Some((_, last_rec)) = self.piece_at(end_piece - 1) else {
            return end_byte;
        };
        if !last_rec.skeleton.ended_with_blank && !piece_has_tail_blank_leaf(table, last_rec) {
            return end_byte;
        }
        let clamp_d_opt = last_rec
            .entry_state()
            .containers
            .iter()
            .enumerate()
            .take(scope_depth)
            .rev()
            .find_map(|(d, &(cst, _))| {
                (table
                    .spec_of(cst.rule)
                    .and_then(|s| s.block)
                    .is_some_and(|b| b.excludes_tail_blanks)
                    && self.frame_has_no_blocks_after(
                        table,
                        d + 1,
                        (end_piece - 1)..end_piece,
                        true,
                    ))
                .then_some(d + 1)
            });
        if let Some(clamp_d) = clamp_d_opt {
            self.untrimmed_end_before(table, clamp_d, 0, end_piece, end_byte)
        } else {
            end_byte
        }
    }

    fn untrimmed_end_before(
        &self,
        table: &PhaseTable,
        min_cont_depth: usize,
        start_piece: usize,
        end_piece: usize,
        fallback_end: usize,
    ) -> usize {
        if start_piece >= end_piece {
            return fallback_end;
        }
        let Some((last_pos, last_rec)) = self.piece_at(end_piece - 1) else {
            return fallback_end;
        };
        if !last_rec.skeleton.ended_with_blank && !piece_has_tail_blank_leaf(table, last_rec) {
            return fallback_end;
        }
        let mut cur_pos = last_pos + last_rec.piece_bytes();
        let mut found: Option<usize> = None;
        self.tree.walk_back(end_piece, &mut |visit| match visit {
            Visit::Tree {
                stats,
                first,
                count,
                ..
            } => {
                if first + count <= start_piece {
                    return Walk::Stop;
                }
                if first >= start_piece
                    && stats.scope.all_blank
                    && stats.last_tail_quotes == Some(0)
                {
                    cur_pos = cur_pos.saturating_sub(stats.seam.bytes);
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item { item, index, .. } => {
                if index < start_piece {
                    return Walk::Stop;
                }
                let p_start = cur_pos.saturating_sub(item.piece_bytes());
                cur_pos = p_start;
                if let Some(rel_u) = untrimmed_content_rel_end_opt(
                    table,
                    min_cont_depth,
                    &item.entry_state().containers,
                    (&item.tape, &item.aux),
                ) {
                    found = Some(p_start + rel_u.min(item.skeleton.piece_no_eol));
                    return Walk::Stop;
                }
                if !item.skeleton.ended_with_blank && !piece_has_tail_blank_leaf(table, item) {
                    found = Some(p_start + item.skeleton.piece_no_eol);
                    return Walk::Stop;
                }
                Walk::Pass
            }
        });
        found.map_or(fallback_end, |u| fallback_end.min(u))
    }

    fn find_frame_opener_piece(&self, from_piece: usize, inner_depth: usize) -> usize {
        if from_piece == 0 {
            return 0;
        }
        let mut idx = from_piece;
        let mut cur_exit = self
            .tree
            .item(from_piece)
            .map_or(inner_depth, |r| r.entry_state().container_depth());

        self.tree.walk_back(from_piece, &mut |visit| match visit {
            Visit::Tree { stats, first, .. } => {
                let bal = stats.balance;
                if bal.low_to(cur_exit).is_some_and(|low| low >= inner_depth) {
                    cur_exit = cur_exit
                        .saturating_sub(bal.opens as usize)
                        .saturating_add(bal.closes as usize);
                    idx = first;
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item { item, index, .. } => {
                if item.exit_state().container_depth() >= inner_depth {
                    if item.skeleton.kept_depth < inner_depth
                        || item.entry_state().container_depth() < inner_depth
                    {
                        idx = index;
                        return Walk::Stop;
                    }
                    idx = index;
                    cur_exit = item.entry_state().container_depth();
                    Walk::Pass
                } else {
                    Walk::Stop
                }
            }
        });
        idx
    }

    fn find_frame_closer_end_piece(&self, opener_piece: usize, inner_depth: usize) -> usize {
        let count = self.tree.count();
        if opener_piece >= count {
            return count;
        }
        let Some(first) = self.tree.item(opener_piece) else {
            return count;
        };
        if first.exit_state().container_depth() < inner_depth {
            return opener_piece + 1;
        }
        let mut cur_entry = first.exit_state().container_depth();
        let mut end_idx = opener_piece + 1;

        self.tree.walk(opener_piece + 1, &mut |visit| match visit {
            Visit::Tree {
                stats,
                first: sub_first,
                ..
            } => {
                let bal = stats.balance;
                if bal
                    .low_from(cur_entry)
                    .is_some_and(|low| low >= inner_depth)
                {
                    cur_entry = bal.exit_from(cur_entry);
                    end_idx = sub_first + stats.seam.pieces;
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item { item, index, .. } => {
                let p_entry = item.entry_state().container_depth();
                if p_entry < inner_depth {
                    end_idx = index;
                    return Walk::Stop;
                }
                if item.skeleton.kept_depth < inner_depth {
                    if inherited_container_closed_inside(item, inner_depth - 1) {
                        end_idx = index + 1;
                    } else {
                        end_idx = index;
                    }
                    return Walk::Stop;
                }
                if item.exit_state().container_depth() < inner_depth {
                    end_idx = index + 1;
                    return Walk::Stop;
                }
                cur_entry = item.exit_state().container_depth();
                end_idx = index + 1;
                Walk::Pass
            }
        });
        end_idx
    }

    /// Resolves a peer-fused wrapper span (`List`, `DefinitionList`, `Table`, `RawLeaf`, `Prose`,
    /// or `#id#`-anchored block) at scope depth `scope_depth` around `piece_index` in
    /// `O(log |group| * log B)`.
    #[must_use]
    pub fn peer_group_around(
        &self,
        table: &PhaseTable,
        piece_index: usize,
        scope_depth: usize,
        doc_len: usize,
    ) -> Option<ScopeWindowInfo> {
        self.peer_scope_at_side(table, piece_index, scope_depth, doc_len, false)
    }

    /// Resolves the peer-fused wrapper span of the trailing peer block of `piece_index` at
    /// `scope_depth` in `O(log |group| * log B)`.
    #[must_use]
    pub fn tail_peer_group_around(
        &self,
        table: &PhaseTable,
        piece_index: usize,
        scope_depth: usize,
        doc_len: usize,
    ) -> Option<ScopeWindowInfo> {
        self.peer_scope_at_side(table, piece_index, scope_depth, doc_len, true)
    }

    #[allow(clippy::too_many_lines)]
    fn peer_scope_at_side(
        &self,
        table: &PhaseTable,
        piece_index: usize,
        scope_depth: usize,
        doc_len: usize,
        tail_side: bool,
    ) -> Option<ScopeWindowInfo> {
        let count = self.tree.count();
        if piece_index >= count {
            return None;
        }
        let item0 = self.tree.item(piece_index)?;
        if !piece_reaches_scope(table, item0, scope_depth) {
            return None;
        }

        let (cont_lo, cont_hi) = if scope_depth == 0 {
            (0, count)
        } else {
            let outer = self.container_scope_at(table, piece_index, scope_depth - 1, doc_len)?;
            (outer.start_piece, outer.end_piece)
        };

        let mut unit_lo = piece_index;
        let in_inner_frame = item0.skeleton.kept_depth > scope_depth
            || (item0.entry_state().container_depth() > scope_depth
                && inherited_container_closed_inside(item0, scope_depth));
        if in_inner_frame {
            unit_lo = self
                .find_frame_opener_piece(piece_index, scope_depth + 1)
                .max(cont_lo);
        }

        let mut unit_hi = piece_index + 1;
        if self
            .tree
            .item(unit_lo)
            .is_some_and(|r| r.exit_state().container_depth() > scope_depth)
        {
            unit_hi = self
                .find_frame_closer_end_piece(unit_lo, scope_depth + 1)
                .max(piece_index + 1)
                .min(cont_hi);
        } else if item0.exit_state().container_depth() > scope_depth {
            unit_hi = self
                .find_frame_closer_end_piece(piece_index, scope_depth + 1)
                .min(cont_hi);
        }

        let base_peers = if scope_depth == 0 && unit_lo + 1 == unit_hi {
            Peers::of(&item0.cached_stats, ())
        } else {
            self.slice_peers_at_depth(table, unit_lo..unit_hi, scope_depth)
        };
        let base_blocks = base_peers.scope.blocks;
        let mut start_p = unit_lo;
        let mut end_p = unit_hi;
        let mut starts_at_tail_peer = base_blocks > 1 && tail_side;
        let mut ends_at_head_peer = base_blocks > 1 && !tail_side;
        let mut known_peers: Option<(usize, usize, Peers)> = Some((unit_lo, unit_hi, base_peers));

        let mut whole_peers_opt: Option<Peers> = None;
        if base_blocks > 0 {
            let whole_peers = if scope_depth == 0 && cont_lo == 0 && cont_hi == count {
                self.tree.all::<Peers>()
            } else {
                self.slice_peers_at_depth(table, cont_lo..cont_hi, scope_depth)
            };
            let whole_is_one = whole_peers.scope.blocks == base_blocks;
            whole_peers_opt = Some(whole_peers);

            if !starts_at_tail_peer && unit_lo > cont_lo && base_peers.scope.first.can_fuse() {
                let mut core_acc = if scope_depth > 0 && unit_lo + 1 == unit_hi {
                    self.tree
                        .item(unit_lo)
                        .filter(|r| r.skeleton.kept_depth < scope_depth)
                        .map_or(base_peers, |r| {
                            piece_peers_at_depth(table, r, scope_depth, true)
                        })
                } else {
                    base_peers
                };
                let core_lo = if whole_is_one {
                    cont_lo
                } else {
                    let mut found_lo = unit_lo;
                    self.tree.walk_back(unit_lo, &mut |visit| match visit {
                        Visit::Tree { stats, first, .. } => {
                            if first >= cont_lo && (scope_depth == 0 || first > cont_lo) {
                                let cand = Peers::of(&stats, ()).then(&core_acc);
                                if cand.scope.blocks == base_blocks {
                                    core_acc = cand;
                                    found_lo = first;
                                    return Walk::Pass;
                                }
                            }
                            Walk::Open
                        }
                        Visit::Item { item, index, .. } => {
                            if index < cont_lo {
                                return Walk::Stop;
                            }
                            let item_p =
                                if scope_depth == 0 || item.skeleton.kept_depth >= scope_depth {
                                    Peers::of(&item.cached_stats, ())
                                } else {
                                    piece_peers_at_depth(table, item, scope_depth, false)
                                };
                            let cand = item_p.then(&core_acc);
                            if cand.scope.blocks == base_blocks {
                                core_acc = cand;
                                found_lo = index;
                                Walk::Pass
                            } else {
                                Walk::Stop
                            }
                        }
                    });
                    found_lo
                };

                let mut fused_prev_multi = false;
                if core_lo > cont_lo {
                    let prev_p = core_lo - 1;
                    let prev_in_inner = self.tree.item(prev_p).is_some_and(|r| {
                        r.entry_state().container_depth() > scope_depth
                            && r.skeleton.kept_depth > scope_depth
                    });
                    if !prev_in_inner {
                        let prev_peers =
                            self.slice_peers_at_depth(table, prev_p..core_lo, scope_depth);
                        if prev_peers.scope.blocks >= 2 {
                            let with_prev = if !whole_is_one && scope_depth == 0 {
                                prev_peers.then(&core_acc)
                            } else {
                                self.slice_peers_at_depth(table, prev_p..unit_hi, scope_depth)
                            };
                            if with_prev.scope.blocks == prev_peers.scope.blocks + base_blocks - 1 {
                                start_p = prev_p;
                                starts_at_tail_peer = true;
                                fused_prev_multi = true;
                            }
                        }
                    }
                }

                if !fused_prev_multi {
                    let mut raw_lo = core_lo;
                    if raw_lo < unit_lo
                        && self.tree.item(raw_lo).is_some_and(|r| {
                            r.entry_state().container_depth() > scope_depth
                                && r.skeleton.kept_depth > scope_depth
                        })
                    {
                        raw_lo = self
                            .find_frame_closer_end_piece(raw_lo, scope_depth + 1)
                            .min(unit_lo);
                    }
                    let mut b_lo = raw_lo;
                    if raw_lo < unit_lo {
                        let mut lead_acc = Peers::default();
                        self.tree.walk(raw_lo, &mut |visit| match visit {
                            Visit::Tree {
                                stats,
                                first,
                                count,
                                ..
                            } => {
                                if first + count <= unit_lo
                                    && (scope_depth == 0
                                        || (first > cont_lo && first + count < cont_hi))
                                {
                                    let cand = lead_acc.then(&Peers::of(&stats, ()));
                                    if cand.scope.blocks == 0 && cand.balance.opens == 0 {
                                        lead_acc = cand;
                                        b_lo = first + count;
                                        return Walk::Pass;
                                    }
                                }
                                Walk::Open
                            }
                            Visit::Item { item, index, .. } => {
                                if index >= unit_lo {
                                    return Walk::Stop;
                                }
                                let item_p = if scope_depth == 0
                                    || item.skeleton.kept_depth >= scope_depth
                                {
                                    Peers::of(&item.cached_stats, ())
                                } else {
                                    let take_lead = index > raw_lo
                                        || find_container_enter_at_depth(
                                            table,
                                            item,
                                            scope_depth - 1,
                                        )
                                        .is_none();
                                    piece_peers_at_depth(table, item, scope_depth, take_lead)
                                };
                                let cand = lead_acc.then(&item_p);
                                if cand.scope.blocks == 0 && cand.balance.opens == 0 {
                                    lead_acc = cand;
                                    b_lo = index + 1;
                                    Walk::Pass
                                } else {
                                    Walk::Stop
                                }
                            }
                        });
                    }
                    start_p = b_lo;
                    if !whole_is_one && start_p == core_lo {
                        known_peers = Some((start_p, unit_hi, core_acc));
                    }
                }
            }

            let left_peers = known_peers
                .filter(|&(s, e, _)| s == start_p && e == unit_hi)
                .map_or_else(
                    || self.slice_peers_at_depth(table, start_p..unit_hi, scope_depth),
                    |(_, _, p)| p,
                );
            known_peers = Some((start_p, unit_hi, left_peers));
            let cur_blocks = left_peers.scope.blocks;
            if !ends_at_head_peer && unit_hi < cont_hi && left_peers.scope.last.can_fuse() {
                let mut hi_acc = if scope_depth > 0 && start_p + 1 == unit_hi {
                    self.tree
                        .item(start_p)
                        .filter(|r| r.skeleton.kept_depth < scope_depth)
                        .map_or(left_peers, |r| {
                            piece_peers_at_depth(table, r, scope_depth, false)
                        })
                } else {
                    left_peers
                };
                let mut hi_known = false;
                let core_hi = if whole_is_one && start_p == cont_lo && cur_blocks == base_blocks {
                    cont_hi
                } else {
                    hi_known = true;
                    let mut found_hi = unit_hi;
                    self.tree.walk(unit_hi, &mut |visit| match visit {
                        Visit::Tree {
                            stats,
                            first,
                            count,
                            ..
                        } => {
                            if first + count <= cont_hi
                                && (scope_depth == 0 || first + count < cont_hi)
                            {
                                let cand = hi_acc.then(&Peers::of(&stats, ()));
                                if cand.scope.blocks == cur_blocks {
                                    hi_acc = cand;
                                    found_hi = first + count;
                                    return Walk::Pass;
                                }
                            }
                            Walk::Open
                        }
                        Visit::Item { item, index, .. } => {
                            if index >= cont_hi {
                                return Walk::Stop;
                            }
                            let item_p =
                                if scope_depth == 0 || item.skeleton.kept_depth >= scope_depth {
                                    Peers::of(&item.cached_stats, ())
                                } else {
                                    piece_peers_at_depth(table, item, scope_depth, true)
                                };
                            let cand = hi_acc.then(&item_p);
                            if cand.scope.blocks == cur_blocks {
                                hi_acc = cand;
                                found_hi = index + 1;
                                Walk::Pass
                            } else {
                                Walk::Stop
                            }
                        }
                    });
                    found_hi
                };

                let mut fused_next_multi = false;
                if core_hi < cont_hi {
                    let next_p = core_hi;
                    let next_peers =
                        self.slice_peers_at_depth(table, next_p..(next_p + 1), scope_depth);
                    if next_peers.scope.blocks >= 2 {
                        let with_next = if hi_known && scope_depth == 0 {
                            hi_acc.then(&next_peers)
                        } else {
                            self.slice_peers_at_depth(table, start_p..(next_p + 1), scope_depth)
                        };
                        if with_next.scope.blocks == cur_blocks + next_peers.scope.blocks - 1 {
                            end_p = next_p + 1;
                            ends_at_head_peer = true;
                            fused_next_multi = true;
                        }
                    }
                }

                if !fused_next_multi {
                    let mut t_lo = core_hi;
                    if unit_hi < core_hi {
                        let mut tail_acc = Peers::default();
                        self.tree.walk_back(core_hi, &mut |visit| match visit {
                            Visit::Tree {
                                stats,
                                first,
                                count,
                                ..
                            } => {
                                if first >= unit_hi
                                    && (scope_depth == 0
                                        || (first > cont_lo && first + count < cont_hi))
                                {
                                    let cand = Peers::of(&stats, ()).then(&tail_acc);
                                    if cand.scope.blocks == 0 && cand.balance.closes == 0 {
                                        tail_acc = cand;
                                        t_lo = first;
                                        return Walk::Pass;
                                    }
                                }
                                Walk::Open
                            }
                            Visit::Item { item, index, .. } => {
                                if index < unit_hi {
                                    return Walk::Stop;
                                }
                                let cand = if scope_depth == 0
                                    || item.skeleton.kept_depth >= scope_depth
                                {
                                    Peers::of(&item.cached_stats, ()).then(&tail_acc)
                                } else {
                                    self.slice_peers_at_depth(table, index..core_hi, scope_depth)
                                };
                                if cand.scope.blocks == 0 && cand.balance.closes == 0 {
                                    tail_acc = cand;
                                    t_lo = index;
                                    Walk::Pass
                                } else {
                                    Walk::Stop
                                }
                            }
                        });
                    }
                    end_p = t_lo;
                    if hi_known && end_p == core_hi {
                        known_peers = Some((start_p, end_p, hi_acc));
                    }
                }
            }
        }

        let cur_peers =
            if let Some((_, _, p)) = known_peers.filter(|&(s, e, _)| s == start_p && e == end_p) {
                p
            } else if start_p == cont_lo && end_p == cont_hi {
                if let Some(wp) = whole_peers_opt {
                    wp
                } else if start_p == 0 && end_p == count && scope_depth == 0 {
                    self.tree.all::<Peers>()
                } else {
                    self.slice_peers_at_depth(table, start_p..end_p, scope_depth)
                }
            } else if start_p == 0 && end_p == count && scope_depth == 0 {
                self.tree.all::<Peers>()
            } else {
                self.slice_peers_at_depth(table, start_p..end_p, scope_depth)
            };
        let (start_byte, first_rec) = self.piece_at(start_p)?;
        let raw_end = start_byte + cur_peers.bytes;
        let (mut end_byte, anchored) = if ends_at_head_peer {
            let last_p = end_p - 1;
            let (last_byte, _) = self.piece_at(last_p)?;
            let last_unit = self.slice_peers_at_depth(table, last_p..end_p, scope_depth);
            let head_attached_anchor = start_p < last_p && {
                let prev = self.slice_peers_at_depth(table, start_p..last_p, scope_depth);
                matches!(
                    last_unit
                        .scope
                        .first
                        .after(prev.has_pieces, prev.last_tail_quotes),
                    LeftBorder::Anchor { .. }
                )
            };
            let head_end_rel = if head_attached_anchor {
                last_unit.first_anchor_end.or(last_unit.scope.first_end)
            } else {
                last_unit.scope.first_end
            };
            let eb = head_end_rel
                .map_or(last_byte + last_unit.bytes, |e| {
                    (last_byte + e).min(doc_len)
                })
                .max(start_byte);
            (eb, head_attached_anchor)
        } else {
            let eb = cur_peers
                .scope
                .end
                .map_or(raw_end, |e| (start_byte + e).min(doc_len))
                .max(start_byte);
            let is_anchored = if starts_at_tail_peer {
                end_p > start_p + 1 && {
                    let head_u =
                        self.slice_peers_at_depth(table, start_p..(start_p + 1), scope_depth);
                    let rest_u =
                        self.slice_peers_at_depth(table, (start_p + 1)..end_p, scope_depth);
                    let rest_first = rest_u
                        .scope
                        .first
                        .after(head_u.has_pieces, head_u.last_tail_quotes);
                    rest_u.scope.anchored
                        || (crate::session::scope::peer_fuses(head_u.scope.last, rest_first)
                            && matches!(rest_first, LeftBorder::Anchor { .. }))
                }
            } else {
                cur_peers.scope.anchored
            };
            (eb, is_anchored)
        };
        if !anchored && cur_peers.scope.defs.bodies > 0 && end_p > start_p {
            end_byte = self
                .untrimmed_end_before(table, scope_depth, start_p, end_p, end_byte)
                .max(start_byte);
        }
        if scope_depth > 0 && !anchored {
            end_byte = self
                .clamp_outer_excluded_tail(table, scope_depth, end_p, end_byte)
                .max(start_byte);
        }
        let lead_ws = if starts_at_tail_peer {
            last_piece_open_offset_at_depth(table, first_rec, scope_depth)
        } else {
            first_piece_open_offset_at_depth(table, first_rec, scope_depth)
        };

        let def_body_slot = if cur_peers.scope.defs.bodies == 0 {
            1
        } else {
            let before_in_group = self.slice_peers_at_depth(table, start_p..unit_lo, scope_depth);
            1 + before_in_group.scope.defs.bodies
        };

        let raw_content_end = if ends_at_head_peer {
            end_byte
        } else {
            cur_peers
                .scope
                .content_end
                .map_or(end_byte, |ce| (start_byte + ce).min(end_byte))
                .max((start_byte + lead_ws).min(end_byte))
        };

        Some(ScopeWindowInfo {
            start_piece: start_p,
            end_piece: end_p,
            bounds: Bounds::new((start_byte + lead_ws).min(end_byte), end_byte),
            content_end: raw_content_end,
            sealed: cur_peers.scope.sealed,
            loose: cur_peers.scope.loose,
            def_compact: true,
            anchored,
            def_body_slot,
        })
    }

    pub(crate) fn collect_open_prose_prefix(
        &self,
        store: &TextStore,
        prefix_end: usize,
        start_end: usize,
        open_prose_s: &mut usize,
        prose_holes: &mut Vec<Bounds>,
    ) {
        const PLAIN_PAD: usize = 2048;
        let flush_plain_run = |run_opt: &mut Option<Bounds>, holes_out: &mut Vec<Bounds>| {
            let Some(run_b) = run_opt.take() else {
                return;
            };
            let lo = run_b.start;
            let hi = run_b.end;
            if hi.saturating_sub(lo) <= PLAIN_PAD * 2 + 64 {
                return;
            }
            let mut h_lo = lo + PLAIN_PAD;
            while h_lo < hi && store.byte_at(h_lo).is_some_and(|b| (b & 0xC0) == 0x80) {
                h_lo += 1;
            }
            let mut h_hi = hi - PLAIN_PAD;
            while h_hi > h_lo && store.byte_at(h_hi).is_some_and(|b| (b & 0xC0) == 0x80) {
                h_hi -= 1;
            }
            if h_lo >= h_hi {
                return;
            }
            let line_lo = store.line_start_from(h_lo);
            let line_hi = store.line_start_from(h_hi);
            if line_lo < line_hi {
                h_lo = store.next_line_end(h_lo).min(store.len_bytes());
                h_hi = line_hi;
            }
            if h_lo + 64 < h_hi {
                holes_out.push(Bounds::new(h_lo, h_hi));
            }
        };

        let mut cur_end = start_end;
        let mut plain_run: Option<Bounds> = None;
        self.tree.walk_back(prefix_end, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if stats.all_plain_prose && stats.seam.bytes <= cur_end {
                    let p_start = cur_end - stats.seam.bytes;
                    *open_prose_s = (*open_prose_s).min(p_start);
                    plain_run = Some(match plain_run {
                        Some(prev) => Bounds::new(p_start, prev.end),
                        None => Bounds::new(p_start, cur_end),
                    });
                    cur_end = p_start;
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item { item, tag, .. } => {
                let sk = &item.skeleton;
                let p_start = cur_end.saturating_sub(sk.piece_bytes);
                cur_end = p_start;
                let continues_into_next =
                    sk.exit_state.in_prose_body || sk.exit_state.inline_slice_state().is_some();
                if !continues_into_next {
                    flush_plain_run(&mut plain_run, prose_holes);
                    return Walk::Stop;
                }
                if item.is_all_plain_prose(tag) {
                    *open_prose_s = (*open_prose_s).min(p_start);
                    plain_run = Some(match plain_run {
                        Some(prev) => Bounds::new(p_start, prev.end),
                        None => Bounds::new(p_start, p_start + sk.piece_bytes),
                    });
                } else {
                    flush_plain_run(&mut plain_run, prose_holes);
                    if let Some(slot) = sk.host_slots.last() {
                        *open_prose_s = (*open_prose_s).min(p_start + slot.rel_bounds.start);
                        for h in &slot.rel_holes {
                            prose_holes.push(Bounds::new(p_start + h.start, p_start + h.end));
                        }
                    }
                }
                if !sk.entry_state.in_prose_body && sk.entry_state.inline_slice_state().is_none() {
                    flush_plain_run(&mut plain_run, prose_holes);
                    Walk::Stop
                } else {
                    Walk::Pass
                }
            }
        });
        flush_plain_run(&mut plain_run, prose_holes);
    }

    /// Resolves the individual `Kind::Definition` (`DefTerm` + its `DefBody` peers) around
    /// `piece_index` at `scope_depth` in `O(log^2 B)` using [`DefRun`] summaries.
    #[must_use]
    pub fn def_group_around(
        &self,
        table: &PhaseTable,
        piece_index: usize,
        scope_depth: usize,
        doc_len: usize,
    ) -> Option<ScopeWindowInfo> {
        let dl_group = self.peer_group_around(table, piece_index, scope_depth, doc_len)?;
        let mut lo = dl_group.start_piece;
        let mut hi = piece_index.min(dl_group.end_piece.saturating_sub(1));
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            let sub = self.slice_peers_at_depth(table, mid..(piece_index + 1), scope_depth);
            if sub.scope.defs.terms > 0 {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        let term_p = lo;

        let mut e_lo = (piece_index + 1).min(dl_group.end_piece);
        let mut e_hi = dl_group.end_piece;
        while e_lo < e_hi {
            let mid = usize::midpoint(e_lo, e_hi);
            let sub = self.slice_peers_at_depth(table, (piece_index + 1)..(mid + 1), scope_depth);
            if sub.scope.defs.terms > 0 {
                e_hi = mid;
            } else {
                e_lo = mid + 1;
            }
        }
        let end_p = e_lo;

        let (s_byte, first_rec) = self.piece_at(term_p)?;
        let def_compact = first_rec
            .aux
            .states
            .iter()
            .find(|st| {
                table
                    .spec_of(st.rule)
                    .and_then(|s| s.block)
                    .is_some_and(|b| {
                        matches!(
                            (b.peer_kind)(**st),
                            crate::kernel::probe::BlockPeerKind::DefTerm
                        )
                    })
            })
            .is_none_or(|st| st.flag == 0);
        let peers = self.slice_peers_at_depth(table, term_p..end_p, scope_depth);
        let raw_end = s_byte + peers.bytes;
        let mut e_byte = peers
            .scope
            .end
            .map_or(raw_end, |e| (s_byte + e).min(doc_len))
            .max(s_byte);
        if end_p > term_p {
            e_byte = self
                .untrimmed_end_before(table, scope_depth, term_p, end_p, e_byte)
                .max(s_byte);
        }
        let body_opener_p = if self.tree.item(piece_index).is_some_and(|r| {
            r.skeleton.kept_depth > scope_depth
                || (r.entry_state().container_depth() > scope_depth
                    && inherited_container_closed_inside(r, scope_depth))
        }) {
            self.find_frame_opener_piece(piece_index, scope_depth + 1)
                .max(term_p)
        } else {
            piece_index
        };
        let before_peers = self.slice_peers_at_depth(table, term_p..body_opener_p, scope_depth);
        let lead_ws = first_piece_open_offset_at_depth(table, first_rec, scope_depth);
        Some(ScopeWindowInfo {
            start_piece: term_p,
            end_piece: end_p,
            bounds: Bounds::new((s_byte + lead_ws).min(e_byte), e_byte),
            content_end: e_byte,
            sealed: true,
            loose: peers.scope.loose,
            def_compact,
            anchored: peers.scope.anchored,
            def_body_slot: 1 + before_peers.scope.defs.bodies,
        })
    }

    fn slice_peers_at_depth(
        &self,
        table: &PhaseTable,
        range: Range<usize>,
        scope_depth: usize,
    ) -> Peers {
        if range.start >= range.end {
            return Peers::default();
        }
        if scope_depth == 0 {
            return self.tree.sum_range::<Peers>(range.start, range.end);
        }
        if range.start + 1 == range.end {
            let Some(rec) = self.tree.item(range.start) else {
                return Peers::default();
            };
            if rec.skeleton.kept_depth >= scope_depth {
                return Peers::of(&rec.cached_stats, ());
            }
            let take_lead = find_container_enter_at_depth(table, rec, scope_depth - 1).is_none();
            return piece_peers_at_depth(table, rec, scope_depth, take_lead);
        }

        let mut mid_lo = range.start;
        let mut mid_hi = range.end;
        let left_opt = self.tree.item(range.start).and_then(|r| {
            (r.skeleton.kept_depth < scope_depth).then(|| {
                mid_lo += 1;
                piece_peers_at_depth(table, r, scope_depth, false)
            })
        });
        let right_opt = (mid_lo < mid_hi)
            .then(|| self.tree.item(range.end - 1))
            .flatten()
            .and_then(|r| {
                (r.skeleton.kept_depth < scope_depth).then(|| {
                    mid_hi -= 1;
                    piece_peers_at_depth(table, r, scope_depth, true)
                })
            });
        let mut acc = left_opt.unwrap_or_default();
        if mid_lo < mid_hi {
            let mid = self.tree.sum_range::<Peers>(mid_lo, mid_hi);
            acc = acc.then(&mid);
        }
        if let Some(rp) = right_opt {
            acc = acc.then(&rp);
        }
        acc
    }

    #[must_use]
    pub fn splice(&self, span: Range<usize>, new_pieces: &[Arc<PieceRecord>]) -> Self {
        Self {
            tree: self.tree.splice(span.start, span.end, new_pieces),
            wide_ticks: WideTickIndex::default(),
        }
    }

    #[must_use]
    pub fn has_veiled_tag(&self) -> bool {
        self.tree.stats().is_some_and(|s| s.has_veiled_tag)
    }

    #[must_use]
    pub fn set_veil_range(&self, span: Range<usize>, spec: VeilSpec) -> Self {
        if span.start >= span.end {
            return self.clone();
        }
        Self {
            tree: self
                .tree
                .tag_range(span.start, span.end, VeilTag::Set(spec)),
            wide_ticks: WideTickIndex::default(),
        }
    }

    #[must_use]
    pub fn clear_veil_range(&self, span: Range<usize>) -> Self {
        if span.start >= span.end {
            return self.clone();
        }
        Self {
            tree: self.tree.tag_range(span.start, span.end, VeilTag::Clear),
            wide_ticks: WideTickIndex::default(),
        }
    }

    /// Expands `piece_idx` (when lazily veiled) to its maximal contiguous lazy-veiled run
    /// `(lo..hi, spec)` sharing the same [`VeilSpec`] in `O(log B)`.
    #[must_use]
    pub fn veiled_run_at(&self, piece_idx: usize) -> Option<(Range<usize>, VeilSpec)> {
        let (_, first_tag) = self.piece_with_tag(piece_idx)?;
        let spec = first_tag.as_spec()?;
        let mut lo = piece_idx;
        if piece_idx > 0 {
            self.tree.walk_back(piece_idx, &mut |visit| match visit {
                Visit::Tree {
                    stats,
                    first,
                    count,
                    tag,
                    ..
                } => {
                    if first + count != lo || !stats.has_veiled_tag {
                        Walk::Stop
                    } else if tag == VeilTag::Set(spec) {
                        lo = first;
                        Walk::Pass
                    } else {
                        Walk::Open
                    }
                }
                Visit::Item { index, tag, .. } => {
                    if index + 1 == lo && tag == VeilTag::Set(spec) {
                        lo = index;
                        Walk::Pass
                    } else {
                        Walk::Stop
                    }
                }
            });
        }
        let mut hi = piece_idx + 1;
        if hi < self.tree.count() {
            self.tree.walk(piece_idx + 1, &mut |visit| match visit {
                Visit::Tree {
                    stats,
                    first,
                    count,
                    tag,
                    ..
                } => {
                    if first != hi || !stats.has_veiled_tag {
                        Walk::Stop
                    } else if tag == VeilTag::Set(spec) {
                        hi = first + count;
                        Walk::Pass
                    } else {
                        Walk::Open
                    }
                }
                Visit::Item { index, tag, .. } => {
                    if index == hi && tag == VeilTag::Set(spec) {
                        hi = index + 1;
                        Walk::Pass
                    } else {
                        Walk::Stop
                    }
                }
            });
        }
        Some((lo..hi, spec))
    }

    #[must_use]
    pub fn clear_veil_run_at(&self, piece_idx: usize) -> Option<(Self, Range<usize>, VeilSpec)> {
        let (run_span, spec) = self.veiled_run_at(piece_idx)?;
        let next = self.clear_veil_range(run_span.clone());
        Some((next, run_span, spec))
    }

    /// Collects maximal contiguous lazy-veiled runs `(run_lo..run_hi, spec)` intersecting `span`
    /// in `O((1 + R) log B)`.
    pub fn collect_veiled_runs_in(
        &self,
        span: Range<usize>,
        out: &mut Vec<(Range<usize>, VeilSpec)>,
    ) {
        let lo = span.start.min(self.tree.count());
        let hi = span.end.min(self.tree.count());
        let mut cur = lo;
        while cur < hi {
            let mut hit: Option<usize> = None;
            self.tree.walk(cur, &mut |visit| match visit {
                Visit::Tree { stats, first, .. } => {
                    if first >= hi {
                        Walk::Stop
                    } else if !stats.has_veiled_tag {
                        Walk::Pass
                    } else {
                        Walk::Open
                    }
                }
                Visit::Item { index, tag, .. } => {
                    if index >= hi {
                        Walk::Stop
                    } else if tag.as_spec().is_some() {
                        hit = Some(index);
                        Walk::Stop
                    } else {
                        Walk::Pass
                    }
                }
            });
            let Some(hit_idx) = hit else {
                break;
            };
            let Some((run_span, spec)) = self.veiled_run_at(hit_idx) else {
                cur = hit_idx + 1;
                continue;
            };
            cur = run_span.end;
            out.push((run_span, spec));
        }
    }

    #[must_use]
    pub fn slice_pieces(&self, span: Range<usize>) -> SumTree<PieceRecord> {
        self.tree.slice_range(span.start, span.end)
    }

    pub fn collect_unfoldable_items(&self, span: Range<usize>, out: &mut Vec<usize>) {
        let lo = span.start.min(self.tree.count());
        let hi = span.end.min(self.tree.count());
        if lo >= hi {
            return;
        }
        self.tree.walk(lo, &mut |visit| match visit {
            Visit::Tree { stats, first, .. } => {
                let tree_end = first + stats.seam.pieces;
                if first >= hi {
                    Walk::Stop
                } else if first >= lo && tree_end <= hi && stats.all_veil_foldable {
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if index >= hi {
                    Walk::Stop
                } else {
                    if index >= lo && !item.is_all_veil_foldable(tag) {
                        out.push(index);
                    }
                    Walk::Pass
                }
            }
        });
    }

    pub fn collect_foldable_veil_spans(
        &self,
        span: Range<usize>,
        base: usize,
        folds: &mut Vec<Range<usize>>,
        stamps: &mut Vec<usize>,
    ) {
        let lo = span.start.min(self.tree.count());
        let hi = span.end.min(self.tree.count());
        if lo >= hi {
            return;
        }
        let mut run_start: Option<usize> = None;
        let flush_run =
            |run_s: &mut Option<usize>, end_abs: usize, out_folds: &mut Vec<Range<usize>>| {
                if let Some(s_abs) = run_s.take() {
                    if end_abs > s_abs {
                        out_folds.push((s_abs - base)..(end_abs - base));
                    }
                }
            };
        self.tree.walk(lo, &mut |visit| match visit {
            Visit::Tree { stats, first, .. } => {
                let tree_end = first + stats.seam.pieces;
                if first >= hi {
                    Walk::Stop
                } else if first >= lo && tree_end <= hi && stats.all_veil_foldable {
                    if run_start.is_none() {
                        run_start = Some(first);
                    }
                    Walk::Pass
                } else if !stats.all_veil_foldable
                    && run_start.is_none()
                    && first >= lo
                    && tree_end <= hi
                    && stats.seam.pieces == 1
                {
                    stamps.push(first - base);
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if index >= hi {
                    return Walk::Stop;
                }
                if item.is_all_veil_foldable(tag) {
                    if run_start.is_none() {
                        run_start = Some(index);
                    }
                } else {
                    flush_run(&mut run_start, index, folds);
                    stamps.push(index - base);
                }
                Walk::Pass
            }
        });
        flush_run(&mut run_start, hi, folds);
    }

    #[must_use]
    pub fn span_has_aux_states(&self, span: Range<usize>) -> bool {
        if span.start >= span.end {
            return false;
        }
        let mut found = false;
        self.tree.walk(span.start, &mut |visit| match visit {
            Visit::Tree { stats, first, .. } => {
                if first >= span.end {
                    Walk::Stop
                } else if !stats.has_aux_states {
                    Walk::Pass
                } else if first + stats.seam.pieces <= span.end {
                    found = true;
                    Walk::Stop
                } else {
                    Walk::Open
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if index >= span.end {
                    Walk::Stop
                } else if item.has_aux_states_with_tag(tag) {
                    found = true;
                    Walk::Stop
                } else {
                    Walk::Pass
                }
            }
        });
        found
    }

    pub fn collect_aux_state_pieces(&self, span: Range<usize>, out: &mut Vec<usize>) {
        if span.start >= span.end {
            return;
        }
        self.tree.walk(span.start, &mut |visit| match visit {
            Visit::Tree { stats, first, .. } => {
                if first >= span.end {
                    Walk::Stop
                } else if stats.has_aux_states {
                    Walk::Open
                } else {
                    Walk::Pass
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if index >= span.end {
                    Walk::Stop
                } else {
                    if item.has_aux_states_with_tag(tag) {
                        out.push(index);
                    }
                    Walk::Pass
                }
            }
        });
    }

    /// Walks backward from `from_incl` skipping contiguous `all_soft_raw_blank` pieces in `O(log B)`.
    #[must_use]
    pub fn skip_soft_raw_blanks_back(&self, from_incl: usize) -> usize {
        if from_incl == 0 || from_incl >= self.piece_count() {
            return from_incl;
        }
        let mut cur = from_incl;
        self.tree
            .walk_back(from_incl + 1, &mut |visit| match visit {
                Visit::Tree {
                    stats,
                    first,
                    count,
                    ..
                } => {
                    if first == 0 {
                        Walk::Open
                    } else if stats.all_soft_raw_blank && first + count == cur + 1 {
                        cur = first - 1;
                        Walk::Pass
                    } else {
                        Walk::Open
                    }
                }
                Visit::Item { item, index, .. } => {
                    if index == 0 {
                        return Walk::Stop;
                    }
                    if index == cur && item.cached_stats.all_soft_raw_blank {
                        cur = index - 1;
                        Walk::Pass
                    } else {
                        Walk::Stop
                    }
                }
            });
        cur
    }

    /// Collects candidate tail-sidecar piece indices in `(floor_excl ..= line_tail]` in reverse
    /// order, exiting in `O(log B)` when no piece in the span has `aux.states` and skipping
    /// pure-space subtrees via `TileStats::all_space_tape`.
    pub fn collect_line_tail_sidecar_pieces(
        &self,
        table: &PhaseTable,
        floor_excl: usize,
        line_tail: usize,
        stop_on_line_end: bool,
        out: &mut Vec<usize>,
    ) {
        if line_tail <= floor_excl || line_tail >= self.piece_count() {
            return;
        }
        let lo = floor_excl + 1;
        let hi = line_tail + 1;
        if !self.span_has_aux_states(lo..hi) {
            return;
        }
        self.tree.walk_back(hi, &mut |visit| match visit {
            Visit::Tree { stats, first, .. } => {
                if first + stats.seam.pieces <= lo {
                    Walk::Stop
                } else if first >= lo
                    && stats.all_space_tape
                    && (!stop_on_line_end || !stats.has_line_end)
                {
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if index < lo {
                    return Walk::Stop;
                }
                if stop_on_line_end && index < line_tail && item.exit_state().ends_line() {
                    return Walk::Stop;
                }
                if tag.as_spec().is_none() && piece_has_tail_block_sidecar(table, item) {
                    out.push(index);
                    Walk::Pass
                } else if tag.as_spec().is_none() && item.cached_stats.all_space_tape {
                    Walk::Pass
                } else {
                    Walk::Stop
                }
            }
        });
    }

    #[must_use]
    pub fn replace_piece(&self, index: usize, piece: Arc<PieceRecord>) -> Self {
        self.splice(index..index + 1, &[piece])
    }

    /// Bender-Cole-Demaine-Farach-Colton local tag-range re-spacing around `[lo_idx .. hi_idx)`
    /// whenever [`OrderKey::checked_between`] signals gap exhaustion, updating `relations`
    /// exclusively for the locally re-spaced pieces (`O(window * log B)` amortized `O(log^2 B)`).
    #[must_use]
    pub fn allocate_orders_with_re_space(
        &self,
        splice_span: Range<usize>,
        needed: usize,
        relations: &mut RelationIndex,
    ) -> (Self, Vec<OrderKey>) {
        let left_key = splice_span
            .start
            .checked_sub(1)
            .and_then(|i| self.tree.item(i).map(|r| r.order_key));
        let right_key = self.tree.item(splice_span.end).map(|r| r.order_key);
        if let Some(bound) = OrderKey::checked_between(left_key, right_key, needed) {
            return (self.clone(), bound);
        }

        let count = self.tree.count();
        let mut lo_idx = splice_span.start;
        let mut hi_idx = splice_span.end;
        let mut step = 1usize;
        loop {
            lo_idx = lo_idx.saturating_sub(step);
            hi_idx = (hi_idx + step).min(count);
            let kept_left = lo_idx..splice_span.start;
            let kept_right = splice_span.end..hi_idx;
            let total_items = kept_left.len() + needed + kept_right.len();
            let bound_lo = lo_idx
                .checked_sub(1)
                .and_then(|i| self.tree.item(i))
                .map_or(0u128, |r| r.order_key.to_u128());
            let bound_hi = self
                .tree
                .item(hi_idx)
                .map_or(u128::MAX, |r| r.order_key.to_u128());

            if OrderKey::window_has_room(bound_lo, bound_hi, total_items)
                || (lo_idx == 0 && hi_idx == count)
            {
                let all_orders = OrderKey::even_in_bounds(bound_lo, bound_hi, total_items)
                    .expect("128-bit tag universe fits document pieces");
                let mut cursor = 0usize;
                let mut rebuilt_left = Vec::with_capacity(kept_left.len());
                let mut veil_restore: Vec<(Range<usize>, VeilSpec)> = Vec::new();
                for (off, (rec, v_tag)) in self
                    .records_with_tag(kept_left.start)
                    .take(kept_left.len())
                    .enumerate()
                {
                    let abs_i = kept_left.start + off;
                    if let Some(spec) = v_tag.as_spec() {
                        if let Some((last_r, last_s)) = veil_restore.last_mut() {
                            if last_r.end == abs_i && *last_s == spec {
                                last_r.end = abs_i + 1;
                            } else {
                                veil_restore.push((abs_i..abs_i + 1, spec));
                            }
                        } else {
                            veil_restore.push((abs_i..abs_i + 1, spec));
                        }
                    }
                    rebuilt_left.push(rebind_piece_orders(
                        rec,
                        &all_orders,
                        &mut cursor,
                        relations,
                    ));
                }
                let bound: Vec<OrderKey> = all_orders[cursor..cursor + needed].to_vec();
                cursor += needed;
                let mut rebuilt_right = Vec::with_capacity(kept_right.len());
                for (off, (rec, v_tag)) in self
                    .records_with_tag(kept_right.start)
                    .take(kept_right.len())
                    .enumerate()
                {
                    let abs_i = kept_right.start + off;
                    if let Some(spec) = v_tag.as_spec() {
                        if let Some((last_r, last_s)) = veil_restore.last_mut() {
                            if last_r.end == abs_i && *last_s == spec {
                                last_r.end = abs_i + 1;
                            } else {
                                veil_restore.push((abs_i..abs_i + 1, spec));
                            }
                        } else {
                            veil_restore.push((abs_i..abs_i + 1, spec));
                        }
                    }
                    rebuilt_right.push(rebind_piece_orders(
                        rec,
                        &all_orders,
                        &mut cursor,
                        relations,
                    ));
                }

                let tree_after_right = self.splice(splice_span.end..hi_idx, &rebuilt_right);
                let mut tree_after_both =
                    tree_after_right.splice(lo_idx..splice_span.start, &rebuilt_left);
                for (r_span, spec) in veil_restore {
                    tree_after_both = tree_after_both.set_veil_range(r_span, spec);
                }
                return (tree_after_both, bound);
            }
            step = step.saturating_mul(2);
        }
    }
}

fn rebind_piece_orders(
    rec: &PieceRecord,
    all_orders: &[OrderKey],
    cursor: &mut usize,
    relations: &mut RelationIndex,
) -> Arc<PieceRecord> {
    let new_ord = all_orders[*cursor];
    *cursor += 1;
    rebind_piece_order_in_index(rec, new_ord, relations);
    Arc::new(rec.with_order_key(new_ord))
}

fn rebind_piece_order_in_index(
    rec: &PieceRecord,
    new_order: OrderKey,
    relations: &mut RelationIndex,
) {
    relations.put_owner_order(rec.owner_id, new_order);
    if !rec.skeleton.defs.is_empty() {
        relations.refresh_owner_defs(rec.owner_id, new_order);
    }
    for h in &rec.hosts {
        relations.update_host_order(h.host_id, &new_order);
    }
}

pub(crate) fn inherited_container_exit(
    rec: &PieceRecord,
    aim_depth: usize,
) -> Option<(TapeRec, bool)> {
    let entry = rec.entry_state();
    let mut cur_cont_d = entry.container_depth();
    if cur_cont_d <= aim_depth {
        return None;
    }
    let aim_rule = entry.containers[aim_depth].0.rule;
    let mut inherited_leaves = entry.inherited_tape_leaves();
    let mut local_opens = 0usize;
    let mut close_delim_at_depth: Option<(usize, u16)> = None;
    for &trec in &rec.skeleton.block_tape {
        if trec.tag == RecTag::ENTER {
            local_opens += 1;
        } else if trec.tag == RecTag::EXIT {
            if local_opens > 0 {
                local_opens -= 1;
            } else if inherited_leaves > 0
                && ((trec.flag & EXIT_FOLDED) != 0
                    || trec.rule_or_depth != entry.containers[cur_cont_d - 1].0.rule.0
                    || entry
                        .tape_leaf()
                        .is_some_and(|(ls, _)| ls.rule.0 == trec.rule_or_depth))
            {
                inherited_leaves -= 1;
            } else {
                cur_cont_d = cur_cont_d.saturating_sub(1);
                let matched_delim = close_delim_at_depth == Some((cur_cont_d, trec.rule_or_depth));
                if matched_delim {
                    close_delim_at_depth = None;
                }
                if cur_cont_d == aim_depth && trec.rule_or_depth == aim_rule.0 {
                    let has_close_delim = (trec.flag & EXIT_BEFORE_PIECE) == 0 && matched_delim;
                    return Some((trec, has_close_delim));
                }
            }
        } else if local_opens == 0
            && inherited_leaves == 0
            && trec.tag == RecTag::delimiter(MarkRole::Close, MarkState::Paired)
        {
            close_delim_at_depth = Some((cur_cont_d.saturating_sub(1), trec.rule_or_depth));
        }
    }
    None
}

fn inherited_container_closed_inside(rec: &PieceRecord, aim_depth: usize) -> bool {
    inherited_container_exit(rec, aim_depth).is_some_and(|(exit_rec, has_close_delim)| {
        has_close_delim || ((exit_rec.flag & EXIT_BEFORE_PIECE) == 0 && exit_rec.rel_end > 0)
    })
}

fn find_container_enter_at_depth(
    table: &PhaseTable,
    rec: &PieceRecord,
    aim_depth: usize,
) -> Option<(ElemState, usize)> {
    let mut cur_d = rec.entry_state().container_depth();
    let mut inherited_leaves = rec.entry_state().inherited_tape_leaves();
    let mut local_non_cont = 0usize;
    let b_tape = &rec.skeleton.block_tape;
    let b_aux = &rec.skeleton.block_aux;
    for (i, trec) in b_tape.iter().enumerate() {
        if trec.tag == RecTag::ENTER {
            let st = b_aux
                .states
                .get(trec.link as usize)
                .copied()
                .unwrap_or(ElemState {
                    rule: RuleId(trec.rule_or_depth),
                    ..ElemState::default()
                });
            let is_cont = table
                .spec_of(st.rule)
                .is_some_and(|s| s.phase == Phase::Container);
            let at_d = cur_d;
            if is_cont {
                cur_d += 1;
                if at_d == aim_depth {
                    return Some((
                        st,
                        skip_inline_space_after(
                            b_tape,
                            i,
                            trec.rel_start as usize,
                            rec.piece_bytes(),
                        ),
                    ));
                }
            } else {
                local_non_cont += 1;
            }
        } else if trec.tag == RecTag::EXIT {
            let r = RuleId(trec.rule_or_depth);
            let is_cont = table
                .spec_of(r)
                .is_some_and(|s| s.phase == Phase::Container);
            if local_non_cont > 0 && !is_cont {
                local_non_cont -= 1;
            } else if inherited_leaves > 0 && !is_cont {
                inherited_leaves -= 1;
            } else if is_cont {
                cur_d = cur_d.saturating_sub(1);
            }
        }
    }
    None
}

fn piece_reaches_scope(table: &PhaseTable, rec: &PieceRecord, scope_depth: usize) -> bool {
    if scope_depth == 0 || rec.skeleton.kept_depth >= scope_depth {
        return true;
    }
    if rec.exit_state().container_depth() >= scope_depth {
        return true;
    }
    if rec.entry_state().container_depth() >= scope_depth
        && inherited_container_closed_inside(rec, scope_depth - 1)
    {
        return true;
    }
    find_container_enter_at_depth(table, rec, scope_depth - 1).is_some()
}

fn inherited_leaf_exited_before(rec: &PieceRecord) -> bool {
    rec.entry_state().tape_leaf().is_some_and(|(st, _)| {
        rec.skeleton
            .block_tape
            .iter()
            .take_while(|r| r.tag != RecTag::ENTER && r.tag != RecTag::HOST)
            .any(|r| {
                r.tag == RecTag::EXIT
                    && (r.flag & EXIT_BEFORE_PIECE) != 0
                    && (r.rule_or_depth == st.rule.0 || (r.flag & EXIT_FOLDED) != 0)
            })
    })
}

fn skip_inline_space_after(
    tape: &[TapeRec],
    enter_idx: usize,
    rel_start: usize,
    piece_bytes: usize,
) -> usize {
    let mut pos = rel_start.min(piece_bytes);
    for next_rec in tape.iter().skip(enter_idx + 1) {
        if next_rec.tag == RecTag::HOST {
            break;
        }
        if next_rec.tag == RecTag::SPACE
            && (next_rec.flag & 1) == 0
            && (next_rec.rel_start as usize) == pos
        {
            pos = (next_rec.rel_end as usize).min(piece_bytes);
        } else {
            break;
        }
    }
    pos
}

fn first_piece_open_offset_at_depth(
    table: &PhaseTable,
    rec: &PieceRecord,
    scope_depth: usize,
) -> usize {
    let entry = rec.entry_state();
    let mut cur_d = entry.container_depth();
    let leaf_exited = inherited_leaf_exited_before(rec);
    let base_inh = if leaf_exited {
        0
    } else {
        entry.inherited_tape_leaves()
    };
    if cur_d == scope_depth && rec.skeleton.kept_depth >= scope_depth && base_inh > 0 {
        for trec in &rec.tape {
            if trec.tag != RecTag::SPACE && trec.tag != RecTag::PREFIX {
                return (trec.rel_start as usize).min(rec.piece_bytes());
            }
        }
        return 0;
    }
    let mut inherited_leaves = base_inh;
    let mut local_non_cont = 0usize;
    let b_tape = &rec.tape;
    let b_aux = &rec.aux;
    for (t_idx, trec) in b_tape.iter().enumerate() {
        if trec.tag == RecTag::ENTER {
            let st = b_aux
                .states
                .get(trec.link as usize)
                .copied()
                .unwrap_or(ElemState {
                    rule: RuleId(trec.rule_or_depth),
                    ..ElemState::default()
                });
            let spec_opt = table.spec_of(st.rule);
            if spec_opt.is_some_and(|s| {
                matches!(
                    s.phase,
                    Phase::InlineLexical | Phase::Bracket | Phase::Delimiter | Phase::PostText
                )
            }) {
                continue;
            }
            let is_cont = spec_opt.is_some_and(|s| s.phase == Phase::Container);
            let pk = spec_opt.and_then(|s| s.block).map(|b| (b.peer_kind)(st));
            let at_d = cur_d;
            if is_cont {
                cur_d += 1;
            } else {
                local_non_cont += 1;
            }
            if at_d == scope_depth
                && inherited_leaves == 0
                && (is_cont || local_non_cont == 1)
                && !matches!(
                    pk,
                    Some(
                        crate::kernel::probe::BlockPeerKind::Vacant
                            | crate::kernel::probe::BlockPeerKind::Header
                    )
                )
            {
                return skip_inline_space_after(
                    b_tape,
                    t_idx,
                    trec.rel_start as usize,
                    rec.piece_bytes(),
                );
            }
        } else if trec.tag == RecTag::EXIT {
            let r = RuleId(trec.rule_or_depth);
            let spec_opt = table.spec_of(r);
            if spec_opt.is_some_and(|s| {
                matches!(
                    s.phase,
                    Phase::InlineLexical | Phase::Bracket | Phase::Delimiter | Phase::PostText
                )
            }) {
                continue;
            }
            let is_cont = spec_opt.is_some_and(|s| s.phase == Phase::Container);
            if local_non_cont > 0 && !is_cont {
                local_non_cont -= 1;
            } else if inherited_leaves > 0 && !is_cont {
                inherited_leaves -= 1;
            } else if is_cont {
                cur_d = cur_d.saturating_sub(1);
            }
        }
    }
    first_piece_lead_ws(&rec.tape, rec.piece_bytes())
}

fn last_piece_open_offset_at_depth(
    table: &PhaseTable,
    rec: &PieceRecord,
    scope_depth: usize,
) -> usize {
    use crate::kernel::probe::BlockPeerKind;
    let entry = rec.entry_state();
    let exit = rec.exit_state();
    let mut cur_d = entry.container_depth();
    let leaf_exited = inherited_leaf_exited_before(rec);
    let base_inh = if leaf_exited {
        0
    } else {
        entry.inherited_tape_leaves()
    };
    let mut last_block_start: Option<usize> = None;
    let mut last_rb = RightBorder::Vacant;
    let mut saw_blank = false;
    let mut own_quotes = 0u16;
    for &(c_st, _) in entry.containers.iter().take(scope_depth) {
        let is_quote = table
            .spec_of(c_st.rule)
            .and_then(|s| s.block)
            .is_some_and(|b| {
                b.retains_tail_blanks
                    && !matches!((b.peer_kind)(c_st), BlockPeerKind::FencedBox { .. })
            });
        if is_quote {
            own_quotes += 1;
        }
    }

    if cur_d == scope_depth && base_inh > 0 {
        let mut s = 0usize;
        for trec in &rec.tape {
            if trec.tag != RecTag::SPACE && trec.tag != RecTag::PREFIX {
                s = (trec.rel_start as usize).min(rec.piece_bytes());
                break;
            }
        }
        last_block_start = Some(s);
        last_rb = RightBorder::Leaf;
    }

    let mut inherited_leaves = base_inh;
    let mut local_non_cont = 0usize;
    let b_tape = &rec.tape;
    let b_aux = &rec.aux;
    for (t_idx, trec) in b_tape.iter().enumerate() {
        if trec.tag == RecTag::ENTER {
            let st = b_aux
                .states
                .get(trec.link as usize)
                .copied()
                .unwrap_or(ElemState {
                    rule: RuleId(trec.rule_or_depth),
                    ..ElemState::default()
                });
            let spec_opt = table.spec_of(st.rule);
            if spec_opt.is_some_and(|s| {
                matches!(
                    s.phase,
                    Phase::InlineLexical | Phase::Bracket | Phase::Delimiter | Phase::PostText
                )
            }) {
                continue;
            }
            let is_cont = spec_opt.is_some_and(|s| s.phase == Phase::Container);
            let pk = spec_opt.and_then(|s| s.block).map_or(
                BlockPeerKind::Plain {
                    takes_anchor: false,
                },
                |b| (b.peer_kind)(st),
            );
            let folded = (trec.flag & EXIT_FOLDED) != 0;
            let at_d = cur_d;
            let at_root = inherited_leaves == 0 && local_non_cont == 0;
            if is_cont {
                cur_d += 1;
            } else {
                local_non_cont += 1;
            }
            if at_d == scope_depth && at_root {
                match pk {
                    BlockPeerKind::Vacant => {
                        saw_blank = true;
                    }
                    BlockPeerKind::Header => {}
                    _ => {
                        let kept_open = if is_cont {
                            exit.container_depth() > scope_depth
                        } else {
                            (exit.container_depth() == scope_depth
                                && exit.tape_leaf().is_some_and(|(es, _)| es.rule == st.rule))
                                || !exit.ends_line()
                        };
                        let (lb, rb) =
                            borders_of_peer(pk, folded, kept_open, (own_quotes, saw_blank));
                        saw_blank = false;
                        if last_block_start.is_none()
                            || !crate::session::scope::peer_fuses(last_rb, lb)
                        {
                            last_block_start = Some(skip_inline_space_after(
                                b_tape,
                                t_idx,
                                trec.rel_start as usize,
                                rec.piece_bytes(),
                            ));
                        }
                        last_rb = rb;
                    }
                }
            }
        } else if trec.tag == RecTag::EXIT {
            let r = RuleId(trec.rule_or_depth);
            let spec_opt = table.spec_of(r);
            if spec_opt.is_some_and(|s| {
                matches!(
                    s.phase,
                    Phase::InlineLexical | Phase::Bracket | Phase::Delimiter | Phase::PostText
                )
            }) {
                continue;
            }
            let is_cont = spec_opt.is_some_and(|s| s.phase == Phase::Container);
            if local_non_cont > 0 && !is_cont {
                local_non_cont -= 1;
            } else if inherited_leaves > 0 && !is_cont {
                inherited_leaves -= 1;
                if inherited_leaves == 0 && cur_d == scope_depth {
                    let is_folded = (trec.flag & EXIT_FOLDED) != 0;
                    if is_folded {
                        if let Some(fst) = b_aux.states.get(trec.link as usize).copied() {
                            let pk = table.spec_of(fst.rule).and_then(|s| s.block).map_or(
                                BlockPeerKind::Plain {
                                    takes_anchor: false,
                                },
                                |b| (b.peer_kind)(fst),
                            );
                            let (_, rb) = borders_of_peer(pk, true, false, (own_quotes, false));
                            last_rb = rb;
                        }
                    } else if let Some((ist, _)) = entry.tape_leaf() {
                        let pk = table.spec_of(ist.rule).and_then(|s| s.block).map_or(
                            BlockPeerKind::Plain {
                                takes_anchor: false,
                            },
                            |b| (b.peer_kind)(ist),
                        );
                        last_rb = match pk {
                            BlockPeerKind::ProseLines { closed } => RightBorder::Plain {
                                accepts_anchor: closed,
                            },
                            BlockPeerKind::Table { .. } | BlockPeerKind::TableRow { .. } => {
                                RightBorder::Table
                            }
                            _ => RightBorder::Plain {
                                accepts_anchor: false,
                            },
                        };
                    }
                }
            } else if is_cont {
                cur_d = cur_d.saturating_sub(1);
            }
        }
    }
    last_block_start.unwrap_or_else(|| first_piece_open_offset_at_depth(table, rec, scope_depth))
}

fn piece_peers_at_depth(
    table: &PhaseTable,
    rec: &PieceRecord,
    scope_depth: usize,
    take_lead: bool,
) -> Peers {
    let raw_entry = rec.entry_state();
    let raw_exit = rec.exit_state();
    let mut outer_containers: Vec<(ElemState, FlowKind)> = raw_entry
        .containers
        .iter()
        .take(scope_depth)
        .copied()
        .collect();
    let mut cur_d = raw_entry.container_depth();
    let mut inherited_leaves = raw_entry.inherited_tape_leaves();
    let mut local_non_cont = 0usize;
    let mut dipped_and_reentered = false;
    let mut stopped_at_close = false;
    let b_tape = &rec.skeleton.block_tape;
    let b_aux = &rec.skeleton.block_aux;
    let mut sub_tape: Vec<TapeRec> = Vec::with_capacity(b_tape.len());

    for &trec in b_tape {
        if trec.tag == RecTag::ENTER {
            let st = b_aux
                .states
                .get(trec.link as usize)
                .copied()
                .unwrap_or(ElemState {
                    rule: RuleId(trec.rule_or_depth),
                    ..ElemState::default()
                });
            let is_cont = table
                .spec_of(st.rule)
                .is_some_and(|s| s.phase == Phase::Container);
            let at_d = cur_d;
            if is_cont {
                cur_d += 1;
                if at_d < scope_depth {
                    if outer_containers.len() == at_d {
                        outer_containers.push((st, FlowKind::Container { indent_cols: 0 }));
                    } else if at_d < outer_containers.len() {
                        outer_containers[at_d] = (st, FlowKind::Container { indent_cols: 0 });
                    }
                    if !take_lead && cur_d == scope_depth {
                        sub_tape.clear();
                        inherited_leaves = 0;
                        local_non_cont = 0;
                        dipped_and_reentered = true;
                    }
                    continue;
                }
            } else {
                local_non_cont += 1;
            }
            if cur_d >= scope_depth {
                sub_tape.push(trec);
            }
        } else if trec.tag == RecTag::EXIT {
            let r = RuleId(trec.rule_or_depth);
            let is_cont = table
                .spec_of(r)
                .is_some_and(|s| s.phase == Phase::Container);
            if local_non_cont > 0 && !is_cont {
                local_non_cont -= 1;
                if cur_d >= scope_depth {
                    sub_tape.push(trec);
                }
            } else if inherited_leaves > 0 && !is_cont {
                inherited_leaves -= 1;
                if cur_d >= scope_depth {
                    sub_tape.push(trec);
                }
            } else if is_cont {
                cur_d = cur_d.saturating_sub(1);
                if cur_d < scope_depth {
                    if take_lead || dipped_and_reentered {
                        stopped_at_close = true;
                        break;
                    }
                    continue;
                }
                sub_tape.push(trec);
            } else if cur_d >= scope_depth {
                sub_tape.push(trec);
            }
        } else if cur_d >= scope_depth {
            sub_tape.push(trec);
        }
    }

    while outer_containers.len() < scope_depth {
        if let Some(&pair) = raw_exit.containers.get(outer_containers.len()) {
            outer_containers.push(pair);
        } else {
            outer_containers.push((ElemState::default(), FlowKind::Container { indent_cols: 0 }));
        }
    }

    let clamped_entry = if raw_entry.container_depth() >= scope_depth && !dipped_and_reentered {
        raw_entry.clone()
    } else {
        let mut p_entry = raw_entry.clone();
        p_entry.containers = Arc::from(&outer_containers[..scope_depth]);
        p_entry.leaf = None;
        p_entry.slice = SliceResume::LINE_START;
        p_entry
    };
    let clamped_exit = if raw_exit.container_depth() >= scope_depth && !stopped_at_close {
        raw_exit.clone()
    } else {
        let mut p_exit = raw_exit.clone();
        p_exit.containers = Arc::from(&outer_containers[..scope_depth]);
        p_exit.leaf = None;
        p_exit
    };

    let (balance, scope, first_anchor_end) = compute_scope_and_balance(
        table,
        (rec.piece_bytes(), rec.skeleton.piece_no_eol),
        &clamped_entry,
        &clamped_exit,
        scope_depth,
        (
            rec.skeleton.ended_with_blank,
            rec.skeleton.tail_blank_quotes,
        ),
        (&sub_tape, b_aux),
    );
    Peers {
        live: true,
        has_pieces: rec.piece_bytes() > 0,
        bytes: rec.piece_bytes(),
        balance,
        last_tail_quotes: rec.skeleton.tail_blank_quotes,
        first_anchor_end,
        scope,
    }
}

fn first_piece_lead_ws(tape: &[TapeRec], piece_bytes: usize) -> usize {
    for rec in tape {
        if rec.tag == RecTag::ENTER {
            return (rec.rel_start as usize).min(piece_bytes);
        }
        if rec.tag != RecTag::SPACE {
            return (rec.rel_start as usize).min(piece_bytes);
        }
    }
    0
}

fn is_tail_blank_leaf_rule(table: &PhaseTable, rule: RuleId) -> bool {
    table.spec_of(rule).is_some_and(|s| {
        s.phase != Phase::Container && s.block.is_some_and(|b| b.absorbs_tail_blank)
    })
}

fn piece_has_tail_blank_leaf(table: &PhaseTable, rec: &PieceRecord) -> bool {
    rec.entry_state()
        .leaf
        .is_some_and(|(st, _)| is_tail_blank_leaf_rule(table, st.rule))
        || rec
            .exit_state()
            .leaf
            .is_some_and(|(st, _)| is_tail_blank_leaf_rule(table, st.rule))
        || rec.tape.iter().any(|tr| {
            matches!(tr.tag, RecTag::ENTER | RecTag::EXIT)
                && is_tail_blank_leaf_rule(table, RuleId(tr.rule_or_depth))
        })
}

fn untrimmed_content_rel_end_opt(
    table: &PhaseTable,
    min_cont_depth: usize,
    init_containers: &[(ElemState, FlowKind)],
    (tape, aux): (&[TapeRec], &TapeAux),
) -> Option<usize> {
    use crate::kernel::probe::ElemRole;
    let cont_retains_blanks = |cr: RuleId| {
        table
            .spec_of(cr)
            .and_then(|s| s.block)
            .is_some_and(|b| b.retains_tail_blanks)
    };
    let mut blank_depth = 0usize;
    let mut cont_stack: Vec<RuleId> = init_containers.iter().map(|&(st, _)| st.rule).collect();
    let mut fresh_cont_depth: Option<usize> = None;
    let mut max_end: Option<usize> = None;
    for rec in tape {
        if rec.tag == RecTag::ENTER {
            let r = RuleId(rec.rule_or_depth);
            let spec_opt = table.spec_of(r);
            if spec_opt.is_some_and(|s| s.semantic.role == ElemRole::BlankLine) {
                if blank_depth == 0
                    && cont_stack
                        .iter()
                        .skip(min_cont_depth)
                        .any(|&cr| cont_retains_blanks(cr))
                {
                    let word_a = aux
                        .states
                        .get(rec.link as usize)
                        .map_or(0, |st| st.word_a as usize);
                    let blank_end = (rec.rel_start as usize) + word_a;
                    max_end = Some(max_end.map_or(blank_end, |m| m.max(blank_end)));
                }
                blank_depth += 1;
                fresh_cont_depth = None;
            } else if spec_opt.is_some_and(|s| s.phase == Phase::Container) {
                let d = cont_stack.len();
                cont_stack.push(r);
                fresh_cont_depth = Some(d);
                if blank_depth == 0 && d >= min_cont_depth {
                    if let Some(&st) = aux.states.get(rec.link as usize) {
                        if st.aux != NONE_LINK
                            && spec_opt.and_then(|s| s.block).is_some_and(|b| {
                                matches!((b.peer_kind)(st), BlockPeerKind::ListItem { .. })
                            })
                        {
                            if let Some(rel_vt) = aux
                                .texts
                                .get(st.aux as usize)
                                .and_then(|t| t.parse::<usize>().ok())
                            {
                                let vt_end = (rec.rel_start as usize) + rel_vt;
                                max_end = Some(max_end.map_or(vt_end, |m| m.max(vt_end)));
                            }
                        }
                    }
                }
            } else {
                fresh_cont_depth = None;
            }
        } else if rec.tag == RecTag::EXIT {
            fresh_cont_depth = None;
            let r = RuleId(rec.rule_or_depth);
            let spec_opt = table.spec_of(r);
            if spec_opt.is_some_and(|s| s.semantic.role == ElemRole::BlankLine) {
                blank_depth = blank_depth.saturating_sub(1);
            } else if spec_opt.is_some_and(|s| s.phase == Phase::Container) {
                cont_stack.pop();
            } else if blank_depth == 0
                && (rec.flag & EXIT_BEFORE_PIECE) == 0
                && !is_tail_blank_leaf_rule(table, r)
            {
                let re = rec.rel_end as usize;
                max_end = Some(max_end.map_or(re, |m| m.max(re)));
            }
        } else if blank_depth == 0 {
            if rec.tag == RecTag::SPACE && (rec.flag == 1 || rec.flag == 3) {
                fresh_cont_depth = None;
            }
            let include = if is_hole_rec(*rec) {
                let d = rec.rule_or_depth as usize;
                d >= min_cont_depth
                    && ((fresh_cont_depth == Some(d) && rec.tag == RecTag::PREFIX)
                        || cont_stack.get(d).is_some_and(|&cr| cont_retains_blanks(cr)))
            } else {
                (rec.tag == RecTag::CONTENT && rec.flag != 2)
                    || rec.tag == RecTag::LITERAL
                    || rec.tag.as_delimiter().is_some()
                    || (rec.tag == RecTag::SPACE
                        && (rec.flag == 0 || rec.flag == 2)
                        && rec.rule_or_depth != 0)
            };
            if include {
                let re = rec.rel_end as usize;
                max_end = Some(max_end.map_or(re, |m| m.max(re)));
            }
        }
    }
    max_end
}

fn untrimmed_content_rel_end(
    table: &PhaseTable,
    min_cont_depth: usize,
    init_containers: &[(ElemState, FlowKind)],
    (tape, aux): (&[TapeRec], &TapeAux),
    fallback_no_eol: usize,
) -> usize {
    untrimmed_content_rel_end_opt(table, min_cont_depth, init_containers, (tape, aux))
        .unwrap_or(fallback_no_eol)
        .min(fallback_no_eol)
}

type ScopePeerItem = (
    LeftBorder,
    RightBorder,
    Option<usize>,
    bool,
    crate::kernel::probe::BlockPeerKind,
    Option<usize>,
);

/// Pure `PhaseTable`-driven [`ScopeStats`] and [`Balance`] builder for one piece (`L4`).
#[allow(clippy::too_many_lines, clippy::cast_possible_truncation)]
#[must_use]
pub fn compute_scope_and_balance(
    table: &PhaseTable,
    (piece_bytes, piece_no_eol): (usize, usize),
    entry: &CheckpointState,
    exit: &CheckpointState,
    kept_depth: usize,
    (ended_with_blank, tail_blank_quotes): (bool, Option<u16>),
    (block_tape, block_aux): (&[TapeRec], &TapeAux),
) -> (Balance, ScopeStats, Option<usize>) {
    use crate::kernel::probe::BlockPeerKind;

    let entry_d = entry.container_depth();
    let exit_d = exit.container_depth();
    let least_d = kept_depth.min(entry_d).min(exit_d);
    let balance = Balance {
        closes: (entry_d - least_d) as u32,
        opens: (exit_d - least_d) as u32,
    };
    let open_end_pos = if exit.ends_line() {
        piece_no_eol.min(piece_bytes)
    } else {
        piece_bytes
    };

    // Walk `block_tape` tracking explicit container depth to inspect direct peers at `least_d`.
    let mut cur_d = entry_d;
    let mut peers: Vec<ScopePeerItem> = Vec::new();
    let mut open_least_end: Option<usize> = None;
    let mut first_anchor_end: Option<usize> = None;
    let mut sealed = false;
    let mut defs = DefRun::default();
    let mut lead_blank = false;
    let mut saw_any_at_least = false;
    let mut body_at_least = BodyRun::default();
    let mut lead_body = BodyRun::default();
    let mut tail_body = BodyRun::default();

    // Seed active multi-piece leaf continuing across `entry` at `entry_d == least_d`!
    let inherited_mid_inline = entry.inline_slice_state();
    let inherited_leaf_st = entry.tape_leaf().map(|(st, _)| st).or(inherited_mid_inline);
    let leaf_exited_before = inherited_leaf_st.is_some_and(|st| {
        block_tape
            .iter()
            .take_while(|r| r.tag != RecTag::ENTER && r.tag != RecTag::HOST)
            .any(|r| {
                r.tag == RecTag::EXIT
                    && (r.flag & EXIT_BEFORE_PIECE) != 0
                    && (r.rule_or_depth == st.rule.0 || (r.flag & EXIT_FOLDED) != 0)
            })
    });
    let mut inherited_leaf_open = false;
    let mut inherited_leaf_depth = least_d;
    let mut inherited_leaf_rule: Option<RuleId> = None;
    let mut lead_inh_lb: Option<LeftBorder> = None;
    let mut is_blank_soft_raw = false;
    if (entry_d == least_d || (entry_d == least_d + 1 && balance.closes > 0)) && !leaf_exited_before
    {
        if let Some(st) = inherited_leaf_st {
            if let Some(pk) = table
                .spec_of(st.rule)
                .and_then(|s| s.block)
                .map(|b| (b.peer_kind)(st))
            {
                is_blank_soft_raw = matches!(
                    pk,
                    BlockPeerKind::RawLines {
                        fenced: false,
                        closer_mask: 0,
                        ..
                    }
                ) && !block_tape
                    .iter()
                    .any(|r| (r.tag == RecTag::CONTENT && r.flag != 2) || r.tag == RecTag::LITERAL);
                let still_open = exit_d == entry_d
                    && (exit.tape_leaf().is_some_and(|(es, _)| es.rule == st.rule)
                        || !exit.ends_line());
                let (lb, rb) = match pk {
                    BlockPeerKind::Table { .. } | BlockPeerKind::TableRow { .. } => {
                        (LeftBorder::TableRow, RightBorder::Table)
                    }
                    BlockPeerKind::DefTerm => (
                        LeftBorder::LeafLines,
                        if still_open {
                            RightBorder::Leaf
                        } else {
                            RightBorder::Defs
                        },
                    ),
                    BlockPeerKind::ProseLines { closed } => (
                        LeftBorder::LeafLines,
                        if still_open && !closed {
                            RightBorder::Leaf
                        } else {
                            RightBorder::Plain {
                                accepts_anchor: closed,
                            }
                        },
                    ),
                    BlockPeerKind::Plain { takes_anchor } => (
                        LeftBorder::LeafLines,
                        if still_open {
                            RightBorder::Leaf
                        } else {
                            RightBorder::Plain {
                                accepts_anchor: takes_anchor,
                            }
                        },
                    ),
                    _ => (
                        LeftBorder::LeafLines,
                        if still_open {
                            RightBorder::Leaf
                        } else {
                            RightBorder::Plain {
                                accepts_anchor: false,
                            }
                        },
                    ),
                };
                inherited_leaf_open = true;
                inherited_leaf_depth = entry_d;
                inherited_leaf_rule = Some(st.rule);
                if entry_d == least_d {
                    let inh_end = Some(if is_blank_soft_raw {
                        piece_no_eol.min(piece_bytes)
                    } else if still_open {
                        open_end_pos
                    } else {
                        piece_bytes
                    });
                    peers.push((lb, rb, inh_end, still_open, pk, None));
                    saw_any_at_least = true;
                    body_at_least = body_at_least.then(BodyRun::block(lb, rb));
                } else {
                    lead_inh_lb = Some(lb);
                    lead_body = lead_body.then(BodyRun::block(lb, rb));
                }
            }
        } else if entry.mid_row() {
            inherited_leaf_open = true;
            inherited_leaf_depth = entry_d;
            if entry_d == least_d {
                peers.push((
                    LeftBorder::TableRow,
                    RightBorder::Table,
                    Some(open_end_pos),
                    !exit.ends_line(),
                    BlockPeerKind::TableRow {
                        is_head: false,
                        cols: 0,
                    },
                    None,
                ));
                saw_any_at_least = true;
                body_at_least =
                    body_at_least.then(BodyRun::block(LeftBorder::TableRow, RightBorder::Table));
            } else {
                lead_inh_lb = Some(LeftBorder::TableRow);
                lead_body =
                    lead_body.then(BodyRun::block(LeftBorder::TableRow, RightBorder::Table));
            }
        }
    }

    let mut own_quotes = 0u16;
    for &(c_st, _) in entry.containers.iter().take(least_d) {
        let is_quote = table
            .spec_of(c_st.rule)
            .and_then(|s| s.block)
            .is_some_and(|b| {
                b.retains_tail_blanks
                    && !matches!((b.peer_kind)(c_st), BlockPeerKind::FencedBox { .. })
            });
        if is_quote {
            own_quotes += 1;
        }
    }

    let mut saw_blank_in_piece = false;
    let mut last_peer_absorbs_blank = false;
    let mut non_cont_depth = 0usize;
    let mut in_inherited_above_least = entry_d > least_d;
    let mut frame_stack: Vec<(RuleId, ElemState, bool, usize, bool, bool)> = Vec::new();
    let mut close_delim_at_depth: Option<(usize, u16)> = None;
    for (tape_i, rec) in block_tape.iter().enumerate() {
        if rec.tag == RecTag::ENTER {
            let st = block_aux
                .states
                .get(rec.link as usize)
                .copied()
                .unwrap_or(ElemState {
                    rule: RuleId(rec.rule_or_depth),
                    ..ElemState::default()
                });
            let b_hooks = table.spec_of(st.rule).and_then(|s| s.block);
            let pk = b_hooks.map_or(
                BlockPeerKind::Plain {
                    takes_anchor: false,
                },
                |b| (b.peer_kind)(st),
            );
            let is_cont = table
                .spec_of(st.rule)
                .is_some_and(|s| s.phase == Phase::Container);
            let folded = (rec.flag & EXIT_FOLDED) != 0;
            let at_d = cur_d;
            let at_scope_root =
                !(inherited_leaf_open && at_d == inherited_leaf_depth) && non_cont_depth == 0;
            if let Some(parent_slot) = frame_stack.last_mut() {
                if matches!(pk, BlockPeerKind::Vacant) {
                    parent_slot.5 = true;
                } else if !matches!(pk, BlockPeerKind::Header) {
                    parent_slot.5 = false;
                }
            }
            if is_cont {
                cur_d += 1;
            } else {
                non_cont_depth += 1;
            }
            frame_stack.push((st.rule, st, is_cont, at_d, at_scope_root, false));

            if at_d == least_d && at_scope_root {
                match pk {
                    BlockPeerKind::Vacant => {
                        if !saw_any_at_least {
                            lead_blank = true;
                        }
                        if last_peer_absorbs_blank {
                            if let Some(last_p) = peers.last_mut() {
                                let blank_end = ((rec.rel_start as usize) + (st.word_a as usize))
                                    .min(piece_bytes);
                                last_p.2 = Some(last_p.2.map_or(blank_end, |e| e.max(blank_end)));
                            }
                        }
                        saw_blank_in_piece = true;
                        body_at_least = body_at_least.then(BodyRun::blank());
                    }
                    BlockPeerKind::Header => {}
                    _ => {
                        saw_any_at_least = true;
                        let kept_open = if is_cont {
                            exit_d > least_d
                        } else {
                            (exit_d == least_d
                                && exit.tape_leaf().is_some_and(|(es, _)| es.rule == st.rule))
                                || !exit.ends_line()
                        };
                        let trims_own_blanks = exit.ends_line()
                            && (ended_with_blank
                                || exit.leaf.is_some_and(|(ls, _)| {
                                    is_tail_blank_leaf_rule(table, ls.rule)
                                }))
                            && (matches!(pk, BlockPeerKind::DefBody)
                                || (matches!(pk, BlockPeerKind::ListItem { .. })
                                    && (st.flag & 1) != 0));
                        let end_pos = if kept_open {
                            if trims_own_blanks {
                                untrimmed_content_rel_end(
                                    table,
                                    least_d,
                                    &entry.containers,
                                    (block_tape, block_aux),
                                    open_end_pos,
                                )
                            } else {
                                open_end_pos
                            }
                        } else {
                            (rec.rel_end as usize).min(piece_bytes)
                        };
                        let (lb, rb) = borders_of_peer(
                            pk,
                            folded,
                            !is_cont && kept_open,
                            (own_quotes, saw_blank_in_piece),
                        );
                        saw_blank_in_piece = false;
                        last_peer_absorbs_blank = b_hooks.is_some_and(|b| b.absorbs_tail_blank);
                        if matches!(pk, BlockPeerKind::DefTerm) {
                            defs.terms += 1;
                        } else if matches!(pk, BlockPeerKind::DefBody) {
                            defs.bodies += 1;
                        } else {
                            defs.others += 1;
                        }
                        let mut anc_end: Option<usize> = None;
                        if matches!(pk, BlockPeerKind::AnchorLine { alone: true, .. }) {
                            let mut frame_d = 1usize;
                            for sub in &block_tape[(tape_i + 1)..] {
                                if sub.tag == RecTag::ENTER {
                                    frame_d += 1;
                                } else if sub.tag == RecTag::EXIT {
                                    frame_d -= 1;
                                    if frame_d == 0 {
                                        break;
                                    }
                                } else if !matches!(
                                    sub.tag,
                                    RecTag::HOST | RecTag::SPACE | RecTag::PREFIX
                                ) {
                                    anc_end = Some((sub.rel_end as usize).min(piece_bytes));
                                }
                            }
                        }
                        if is_cont && kept_open {
                            open_least_end = Some(end_pos.max(rec.rel_start as usize));
                        }
                        peers.push((lb, rb, Some(end_pos), kept_open, pk, anc_end));
                        body_at_least = body_at_least.then(BodyRun::block(lb, rb));
                    }
                }
            } else if at_d == least_d + 1
                && at_scope_root
                && in_inherited_above_least
                && balance.closes > 0
                && peers.is_empty()
            {
                if matches!(pk, BlockPeerKind::Vacant) {
                    saw_blank_in_piece = true;
                    lead_inh_lb = None;
                    lead_body = lead_body.then(BodyRun::blank());
                } else if !matches!(pk, BlockPeerKind::Header) {
                    let (lb, rb) = borders_of_peer(pk, folded, false, (own_quotes, false));
                    lead_inh_lb = None;
                    lead_body = lead_body.then(BodyRun::block(lb, rb));
                }
            }
            if at_d == least_d + 1 && at_scope_root && balance.opens > 0 && !peers.is_empty() {
                if matches!(pk, BlockPeerKind::Vacant) {
                    saw_blank_in_piece = true;
                    tail_body = tail_body.then(BodyRun::blank());
                } else if !matches!(pk, BlockPeerKind::Header) {
                    let kept_open_at_d = !is_cont
                        && ((exit_d == at_d
                            && exit.tape_leaf().is_some_and(|(es, _)| es.rule == st.rule))
                            || !exit.ends_line());
                    let (lb, rb) = borders_of_peer(pk, folded, kept_open_at_d, (own_quotes, false));
                    tail_body = tail_body.then(BodyRun::block(lb, rb));
                }
            }
        } else if rec.tag == RecTag::EXIT {
            let is_folded = (rec.flag & EXIT_FOLDED) != 0;
            let before_p = (rec.flag & EXIT_BEFORE_PIECE) != 0;
            let rel_e = if before_p {
                0
            } else {
                (rec.rel_end as usize).min(piece_bytes)
            };
            if let Some((_, open_st, is_cont, at_d, at_scope_root, child_tail_blank)) =
                frame_stack.pop()
            {
                if is_cont {
                    cur_d = cur_d.saturating_sub(1);
                } else {
                    non_cont_depth = non_cont_depth.saturating_sub(1);
                }
                let final_st = if is_folded {
                    block_aux
                        .states
                        .get(rec.link as usize)
                        .copied()
                        .unwrap_or(open_st)
                } else {
                    open_st
                };
                let b_hooks = table.spec_of(final_st.rule).and_then(|s| s.block);
                let passes_tail_blank = is_cont
                    && child_tail_blank
                    && b_hooks.is_some_and(|b| b.absorbs_tail_blank || b.excludes_tail_blanks);
                if passes_tail_blank {
                    if let Some(parent_slot) = frame_stack.last_mut() {
                        parent_slot.5 = true;
                    }
                }
                if at_d == least_d && at_scope_root {
                    let pk = b_hooks.map_or(
                        BlockPeerKind::Plain {
                            takes_anchor: false,
                        },
                        |b| (b.peer_kind)(final_st),
                    );
                    if !matches!(pk, BlockPeerKind::Vacant | BlockPeerKind::Header) {
                        if matches!(
                            pk,
                            BlockPeerKind::FencedBox { closed: true }
                                | BlockPeerKind::RawLines { closed: true, .. }
                        ) {
                            sealed = true;
                        }
                        if let Some(last_p) = peers.last_mut() {
                            last_p.2 = Some(last_p.2.map_or(rel_e, |e| e.max(rel_e)));
                            if is_folded {
                                let (_, rb) = borders_of_peer(pk, true, false, (own_quotes, false));
                                last_p.1 = rb;
                            }
                        }
                    }
                    if passes_tail_blank {
                        saw_blank_in_piece = true;
                        body_at_least = body_at_least.then(BodyRun::blank());
                    }
                } else if passes_tail_blank {
                    if at_d == least_d + 1
                        && at_scope_root
                        && in_inherited_above_least
                        && balance.closes > 0
                        && peers.is_empty()
                    {
                        saw_blank_in_piece = true;
                        lead_inh_lb = None;
                        lead_body = lead_body.then(BodyRun::blank());
                    }
                    if at_d == least_d + 1
                        && at_scope_root
                        && balance.opens > 0
                        && !peers.is_empty()
                    {
                        saw_blank_in_piece = true;
                        tail_body = tail_body.then(BodyRun::blank());
                    }
                }
            } else {
                // Closing a container or multi-piece leaf inherited from before this piece!
                let exit_rule = RuleId(rec.rule_or_depth);
                let folded_st = if is_folded {
                    block_aux.states.get(rec.link as usize).copied()
                } else {
                    None
                };
                let is_cont = table
                    .spec_of(exit_rule)
                    .is_some_and(|s| s.phase == Phase::Container);
                if is_cont {
                    cur_d = cur_d.saturating_sub(1);
                    if cur_d <= least_d {
                        in_inherited_above_least = false;
                    }
                }
                let closed_at_d = cur_d;
                let exit_pk = table.spec_of(exit_rule).and_then(|s| s.block).map(|b| {
                    (b.peer_kind)(ElemState {
                        rule: exit_rule,
                        ..ElemState::default()
                    })
                });
                let closes_inh_leaf = !is_cont
                    && closed_at_d == inherited_leaf_depth
                    && inherited_leaf_open
                    && (is_folded
                        || inherited_leaf_rule
                            .map_or(!matches!(exit_pk, Some(BlockPeerKind::TableCell)), |ir| {
                                ir == exit_rule
                            }));
                if closes_inh_leaf {
                    inherited_leaf_open = false;
                }
                let matched_delim = close_delim_at_depth == Some((closed_at_d, exit_rule.0));
                if matched_delim {
                    close_delim_at_depth = None;
                }
                let has_close_delim = !before_p && matched_delim;
                if closed_at_d == least_d && (is_cont || closes_inh_leaf) && has_close_delim {
                    sealed = true;
                }
                if let Some(fst) = folded_st {
                    let pk = table.spec_of(fst.rule).and_then(|s| s.block).map_or(
                        BlockPeerKind::Plain {
                            takes_anchor: false,
                        },
                        |b| (b.peer_kind)(fst),
                    );
                    if closed_at_d == least_d
                        && matches!(
                            pk,
                            BlockPeerKind::FencedBox { closed: true }
                                | BlockPeerKind::RawLines { closed: true, .. }
                        )
                    {
                        sealed = true;
                    }
                    if closes_inh_leaf && closed_at_d == least_d {
                        let (lb, rb) = borders_of_peer(pk, true, false, (own_quotes, false));
                        let closed_end = Some(if is_blank_soft_raw {
                            piece_no_eol.min(piece_bytes)
                        } else {
                            rel_e
                        });
                        if let Some(first_p) = peers.first_mut() {
                            first_p.1 = rb;
                            first_p.2 = closed_end;
                        } else {
                            peers.push((lb, rb, closed_end, false, pk, None));
                        }
                    } else if closes_inh_leaf {
                        if let Some(inh_lb) = lead_inh_lb.take() {
                            let (_, rb) = borders_of_peer(pk, true, false, (own_quotes, false));
                            lead_body = BodyRun::block(inh_lb, rb);
                        }
                    }
                } else if closes_inh_leaf && closed_at_d == least_d && !before_p {
                    if let Some(first_p) = peers.first_mut() {
                        first_p.2 = Some(if is_blank_soft_raw {
                            piece_no_eol.min(piece_bytes)
                        } else {
                            rel_e
                        });
                    }
                }
            }
        } else if non_cont_depth == 0
            && !inherited_leaf_open
            && rec.tag == RecTag::delimiter(MarkRole::Close, MarkState::Paired)
        {
            close_delim_at_depth = Some((cur_d.saturating_sub(1), rec.rule_or_depth));
        }
    }

    let _ = tail_blank_quotes;
    // Combine local peers at `least_d` via `peer_fuses`.
    let mut blocks = 0usize;
    let mut first = LeftBorder::Vacant;
    let mut last = RightBorder::Vacant;
    let mut first_end: Option<usize> = None;
    let mut lead_close_end: Option<usize> = None;
    let mut end: Option<usize> = None;
    let mut content_end: Option<usize> = None;
    let mut end_leads = balance.closes > 0;
    let mut anchored = false;
    let mut loose = false;

    for (idx, &(lb, rb, p_end_opt, _kept_open, pk, p_anc_end)) in peers.iter().enumerate() {
        if idx == 0 {
            blocks = 1;
            first = lb;
            last = rb;
            first_end = p_end_opt;
            end = p_end_opt;
            content_end = if is_blank_soft_raw { None } else { p_end_opt };
            end_leads = false;
            if matches!(pk, BlockPeerKind::AnchorLine { alone: true, .. }) {
                first_anchor_end = p_anc_end.or(p_end_opt);
            } else if matches!(pk, BlockPeerKind::AnchorLine { alone: false, .. }) {
                anchored = true;
            }
        } else {
            let fused = peer_fuses(last, lb);
            let is_anc_fuse = fused && matches!(lb, LeftBorder::Anchor { .. });
            let eff_end = if is_anc_fuse {
                p_anc_end.or(p_end_opt)
            } else {
                p_end_opt
            };
            if fused {
                if is_anc_fuse {
                    anchored = true;
                }
                if blocks == 1 {
                    if let Some(p_end) = eff_end {
                        first_end = Some(p_end);
                    }
                }
            } else {
                blocks += 1;
            }
            last = rb;
            if let Some(p_end) = eff_end {
                end = Some(p_end);
                content_end = Some(p_end);
            } else if !fused {
                content_end = None;
            }
        }
    }

    let mut saw_barrier_above_least = false;
    let mut saw_barrier_at_least = false;
    if balance.closes > 0 {
        let mut d_walk = entry_d;
        let mut saw_close_at_least = false;
        for rec in block_tape {
            if rec.tag == RecTag::ENTER {
                if table
                    .spec_of(RuleId(rec.rule_or_depth))
                    .is_some_and(|s| s.phase == Phase::Container)
                {
                    d_walk += 1;
                }
            } else if rec.tag == RecTag::EXIT
                && table
                    .spec_of(RuleId(rec.rule_or_depth))
                    .is_some_and(|s| s.phase == Phase::Container)
            {
                d_walk = d_walk.saturating_sub(1);
                let ex_rule = RuleId(rec.rule_or_depth);
                let quote_barrier = table
                    .spec_of(ex_rule)
                    .and_then(|s| s.block)
                    .is_some_and(|b| {
                        b.retains_tail_blanks
                            && !matches!(
                                (b.peer_kind)(ElemState {
                                    rule: ex_rule,
                                    ..ElemState::default()
                                }),
                                BlockPeerKind::FencedBox { .. }
                            )
                    });
                let is_barrier = (rec.flag & EXIT_BEFORE_PIECE) == 0 || quote_barrier;
                if d_walk > least_d && is_barrier {
                    saw_barrier_above_least = true;
                }
                if d_walk == least_d {
                    saw_close_at_least = true;
                    if is_barrier {
                        saw_barrier_at_least = true;
                    }
                    if (rec.flag & EXIT_BEFORE_PIECE) == 0 {
                        let lim = if sealed { piece_bytes } else { open_end_pos };
                        lead_close_end = Some((rec.rel_end as usize).min(lim));
                    }
                    break;
                }
            }
        }
        if peers.is_empty() {
            if sealed && lead_close_end.is_none() {
                for rec in block_tape {
                    if rec.tag == RecTag::EXIT && (rec.flag & EXIT_BEFORE_PIECE) == 0 {
                        lead_close_end = Some((rec.rel_end as usize).min(piece_bytes));
                    }
                }
            } else if !saw_close_at_least {
                lead_close_end = Some(open_end_pos);
            }
            end = lead_close_end;
            content_end = end;
            first_end = end;
            end_leads = true;
        }
    }

    if ended_with_blank {
        if balance.opens == 0 {
            body_at_least.mark_tail_blank();
        }
        if balance.opens == 1 && !peers.is_empty() {
            tail_body.mark_tail_blank();
        }
    }

    if tail_body.is_loose() || lead_body.is_loose() {
        loose = true;
    }

    let clear_to_inner = !saw_barrier_above_least;
    let clear_to_least =
        lead_close_end.is_none() && !saw_barrier_above_least && !saw_barrier_at_least;
    let all_blank = ended_with_blank && peers.is_empty() && balance.opens == 0 && clear_to_least;

    let scope = ScopeStats {
        blocks,
        first,
        last,
        first_end,
        lead_close_end,
        end,
        content_end,
        end_leads,
        open_least_end,
        blank_no_eol: ended_with_blank.then_some(open_end_pos),
        anchored,
        loose,
        tail_blank: ended_with_blank,
        lead_blank,
        clear_to_least,
        clear_to_inner,
        all_blank,
        lead_body,
        tail_body,
        outer_body: body_at_least,
        sealed,
        defs,
    };

    (balance, scope, first_anchor_end)
}

#[inline]
fn is_counted_inline_frame(table: &PhaseTable, rule: RuleId, skip_delims: bool) -> bool {
    table.spec_of(rule).is_some_and(|s| {
        if skip_delims {
            matches!(
                s.phase,
                Phase::InlineLexical | Phase::Bracket | Phase::PostText
            )
        } else {
            matches!(
                s.phase,
                Phase::InlineLexical | Phase::Bracket | Phase::Delimiter | Phase::PostText
            )
        }
    })
}

fn borders_of_peer(
    pk: crate::kernel::probe::BlockPeerKind,
    folded: bool,
    kept_open: bool,
    (own_quotes, saw_blank_in_piece): (u16, bool),
) -> (LeftBorder, RightBorder) {
    use crate::kernel::probe::BlockPeerKind;
    match pk {
        BlockPeerKind::Vacant | BlockPeerKind::Header => (LeftBorder::Vacant, RightBorder::Vacant),
        BlockPeerKind::Plain { takes_anchor } => (
            LeftBorder::Plain,
            if kept_open {
                RightBorder::Leaf
            } else {
                RightBorder::Plain {
                    accepts_anchor: takes_anchor,
                }
            },
        ),
        BlockPeerKind::ListItem { marker } => {
            (LeftBorder::List { marker }, RightBorder::List { marker })
        }
        BlockPeerKind::DefTerm => (
            LeftBorder::DefTerm,
            if kept_open {
                RightBorder::Leaf
            } else {
                RightBorder::Defs
            },
        ),
        BlockPeerKind::DefBody => (LeftBorder::DefBody, RightBorder::Defs),
        BlockPeerKind::Table { .. } => (
            if folded {
                LeftBorder::TableRow
            } else {
                LeftBorder::Plain
            },
            RightBorder::Table,
        ),
        BlockPeerKind::TableRow { .. } => (LeftBorder::TableRow, RightBorder::Table),
        BlockPeerKind::TableCell => (
            LeftBorder::Plain,
            RightBorder::Plain {
                accepts_anchor: false,
            },
        ),
        BlockPeerKind::FencedBox { .. } => (
            LeftBorder::Plain,
            RightBorder::Plain {
                accepts_anchor: true,
            },
        ),
        BlockPeerKind::RawLines { .. } => (
            if folded {
                LeftBorder::LeafLines
            } else {
                LeftBorder::Plain
            },
            if kept_open {
                RightBorder::Leaf
            } else {
                RightBorder::Plain {
                    accepts_anchor: false,
                }
            },
        ),
        BlockPeerKind::ProseLines { closed } => (
            if folded {
                LeftBorder::LeafLines
            } else {
                LeftBorder::Plain
            },
            if kept_open && !closed {
                RightBorder::Leaf
            } else {
                RightBorder::Plain {
                    accepts_anchor: closed,
                }
            },
        ),
        BlockPeerKind::AnchorLine {
            alone,
            blank_before,
        } => {
            if alone {
                (
                    LeftBorder::Anchor {
                        quotes: own_quotes,
                        blank: (blank_before || saw_blank_in_piece).then_some(true),
                    },
                    RightBorder::Plain {
                        accepts_anchor: false,
                    },
                )
            } else {
                (
                    LeftBorder::LeafLines,
                    RightBorder::Plain {
                        accepts_anchor: false,
                    },
                )
            }
        }
    }
}

impl TileTree {
    pub(crate) fn last_attr_anchor_span(
        &self,
        store: &TextStore,
        after_open: usize,
        close_end: usize,
    ) -> Option<Bounds> {
        let ctx = SeamTreeCtx {
            store,
            holes: HoleSlice::NONE,
            base: 0,
            tree: &self.tree,
            wide_ticks: &self.wide_ticks,
        };
        ctx.last_attr_anchor_span(after_open, close_end)
    }
}

/// `O(log B)` [`SpanOps`] implementation backed directly by [`TileTree`] + [`RelationIndex`].
pub struct TileAhead<'a> {
    pub store: &'a TextStore,
    pub tree: &'a TileTree,
    pub relations: &'a RelationIndex,
}

impl<'a> TileAhead<'a> {
    #[inline]
    fn ctx(&self) -> SeamTreeCtx<'a, PieceRecord> {
        SeamTreeCtx {
            store: self.store,
            holes: HoleSlice::NONE,
            base: 0,
            tree: &self.tree.tree,
            wide_ticks: &self.tree.wide_ticks,
        }
    }
}

impl SpanOps for TileAhead<'_> {
    fn find_tick_run(&self, from: usize, open_ticks: usize, host_end: usize) -> Option<Bounds> {
        self.ctx().find_tick_run(from, open_ticks, host_end)
    }

    fn find_raw_close(&self, from: usize, kind: u8, host_end: usize) -> Option<Bounds> {
        self.ctx().find_raw_close(from, kind, host_end)
    }

    fn find_autolink_stop(&self, from: usize, host_end: usize) -> Option<(usize, u8)> {
        self.ctx().find_autolink_stop(from, host_end)
    }

    fn find_esc_close(
        &self,
        from: usize,
        mode: u8,
        entry_escaped: bool,
        host_end: usize,
    ) -> Option<Bounds> {
        self.ctx()
            .find_esc_close(from, mode, entry_escaped, host_end)
    }

    fn find_raw_dest_stop(
        &self,
        from: usize,
        entry_escaped: bool,
        host_end: usize,
    ) -> Result<usize, Miss> {
        self.ctx().find_raw_dest_stop(from, entry_escaped, host_end)
    }

    fn find_url_extent(&self, from: usize, stop_on_ket: bool, host_end: usize) -> UrlExtent {
        self.ctx().find_url_extent(from, stop_on_ket, host_end)
    }

    fn scan_colon_email(&self, after_colon: usize, limit: usize) -> (bool, usize) {
        let line_lim = self.store.next_line_end(after_colon).min(limit);
        let mut hl = HoleList::new();
        if let Some(win_holes) = self
            .ctx()
            .holes_in_window(Bounds::new(after_colon, line_lim))
        {
            hl = win_holes;
        }
        crate::kernel::inline::scan_colon_email_in_store(
            self.store,
            hl.as_slice(),
            after_colon,
            line_lim,
        )
    }

    fn bra_open_bounds(&self, piece_owner: OwnerId, local_ord: u32) -> Option<Bounds> {
        let order = *self.relations.owner_order(piece_owner)?;
        let (_, piece_start, rec) = self.tree.piece_at_order_key(order)?;
        if rec.owner_id != piece_owner {
            return None;
        }
        let host = rec
            .hosts
            .iter()
            .find(|h| h.slot.linked_prev || h.slot.linked_next)
            .or_else(|| rec.hosts.first())?;
        let rel = host.cache.bra_open_rel(local_ord)?;
        let host_start = piece_start + host.slot.rel_bounds.start;
        Some(Bounds::new(host_start + rel.start, host_start + rel.end))
    }

    fn load_bra_state(&self, host: Bounds) -> (usize, BraState) {
        self.ctx().load_bra_state(host)
    }

    fn step_kept_bra_subtree(
        &self,
        at: usize,
        host_end: usize,
        state: &mut BraState,
    ) -> Option<usize> {
        self.ctx().step_kept_bra_subtree(at, host_end, state)
    }

    fn load_delim_state(&self, host: Bounds, from: usize) -> DelimState {
        self.ctx().load_delim_state(host, from)
    }

    fn step_kept_delim_subtree(
        &self,
        at: usize,
        host_end: usize,
        state: &mut DelimState,
    ) -> Option<usize> {
        self.ctx().step_kept_delim_subtree(at, host_end, state)
    }

    fn find_attr_close(
        &self,
        from: usize,
        host_end: usize,
    ) -> Option<Result<(usize, bool, bool), Miss>> {
        self.ctx().find_attr_close(from, host_end)
    }

    fn collect_str_delims(
        &self,
        bounds: Bounds,
        allow_esc: bool,
        allow_ref: bool,
    ) -> Option<Vec<StrMark>> {
        self.ctx().collect_str_delims(bounds, allow_esc, allow_ref)
    }

    fn has_esc_or_amp(&self, bounds: Bounds) -> Option<bool> {
        self.ctx().has_esc_or_amp(bounds)
    }
}

/// Pre-transaction piece-tree splice coordinate map for `O(log B)` exact prior stack queries.
#[derive(Clone)]
pub struct PriorTreeSplice<'a> {
    pub prior_tree: &'a TileTree,
    pub old_splices: &'a [Range<usize>],
    pub new_splices: &'a [Range<usize>],
    pub cleared_spans: &'a [Range<usize>],
    pub updated_set: &'a std::collections::BTreeSet<usize>,
}

pub(crate) fn cache_is_veil_foldable(
    h: &PieceHostSlot,
    piece_bytes: usize,
    inline_frames: Balance,
) -> bool {
    if h.slot.rel_bounds != Bounds::new(0, piece_bytes)
        || !h.slot.rel_holes.is_empty()
        || inline_frames != Balance::default()
        || h.cache.was_pruned
        || h.cache.in_cross_email
        || h.cache.fused_next
        || !h.cache.cross_bra_opens.is_empty()
        || !h.cache.cross_bra_unres.is_empty()
        || !h.cache.cross_bra_unclosed.is_empty()
        || !h.cache.cross_delim_closes.is_empty()
        || !h.cache.cross_peers.is_empty()
        || h.cache
            .delim_uses
            .iter()
            .any(|u| u.far_peer.is_some() || u.cause_owner.is_some())
    {
        return false;
    }
    let lx = &h.cache.lex;
    if lx.piece_len != piece_bytes
        || lx.is_veiled_middle
        || lx.has_non_content_veil
        || !lx.lead_veiled_events.is_empty()
        || !lx.tail_veiled_events.is_empty()
        || lx.veiled_owner.is_some()
        || lx.veil_source_owner.is_some()
        || lx.veiled_end_owner.is_some()
        || !lx.veiled_peers.is_empty()
        || !lx.forced_mark_source_owners.is_empty()
        || !lx.cross_forced_mark_owners.is_empty()
        || lx.veiled_to_rel > piece_bytes
        || lx.rel_max_read_to > piece_bytes + 16
        || lx.exhausted_to_end
        || !lx.cross_closes.is_empty()
        || !lx.cross_unres_aims.is_empty()
        || !lx.cross_unclosed_aims.is_empty()
        || lx.unsettled_bras.is_some()
        || lx.entry_fusable_atom != 0
        || lx.entry_attr_base.is_some()
        || lx.ends_with_fusable_atom != 0
        || lx.ends_with_attr_base.is_some()
        || matches!(
            lx.items.first(),
            Some(crate::kernel::inline::RelLexItem::DelimRun { token, .. })
                if (token.flag & crate::kernel::pair::DELIM_CONT_RUN) != 0
        )
        || matches!(
            lx.items.last(),
            Some(crate::kernel::inline::RelLexItem::DelimRun { token, .. })
                if (token.flag & crate::kernel::pair::DELIM_SPLIT_TAIL) != 0
        )
    {
        return false;
    }
    let bs = crate::kernel::pair::bra_stats(&lx.bra_transfer.pushed);
    if !lx.bra_transfer.is_non_vacant || lx.bra_transfer.flow.popped_bras != 0 || bs.bra_count != 0
    {
        return false;
    }
    let dt = &h.cache.delim_transfer;
    let ds = crate::kernel::pair::delim_stats(&dt.pushed);
    dt.is_non_vacant
        && !dt.mutates_floor_meta
        && dt.popped_floors == 0
        && dt.flow.popped_delims == 0
        && !ds.has_floor
        && ds.top_delim_count == 0
}

pub(crate) fn cache_is_plain_content(h: &PieceHostSlot, piece_bytes: usize) -> bool {
    if h.slot.rel_bounds != Bounds::new(0, piece_bytes)
        || !h.slot.rel_holes.is_empty()
        || h.cache.was_pruned
        || h.cache.in_cross_email
        || h.cache.email_stats.has_at
    {
        return false;
    }
    let lx = &h.cache.lex;
    if lx.piece_len != piece_bytes
        || lx.is_veiled_middle
        || lx.has_non_content_veil
        || !lx.lead_veiled_events.is_empty()
        || !lx.tail_veiled_events.is_empty()
        || lx.veiled_to_rel > lx.piece_len
        || lx.exhausted_to_end
        || lx.ends_with_fusable_atom != 0
        || lx.ends_with_attr_base.is_some()
        || !lx.cross_closes.is_empty()
        || !lx.cross_unres_aims.is_empty()
        || !lx.cross_unclosed_aims.is_empty()
        || !lx.cross_forced_mark_owners.is_empty()
        || !lx.forced_mark_source_owners.is_empty()
        || !h.cache.bares.is_empty()
        || !h.cache.lex.probed_defs.is_empty()
        || !h.cache.lex.unresolved_defs.is_empty()
        || !h.cache.cross_bra_opens.is_empty()
        || !h.cache.cross_bra_unres.is_empty()
        || !h.cache.cross_bra_unclosed.is_empty()
        || !h.cache.cross_peers.is_empty()
    {
        return false;
    }
    let plain_ev_ok = if piece_bytes == 0 {
        h.cache.rel_events.is_empty()
    } else {
        h.cache.rel_events.len() == 1
            && matches!(
                h.cache.rel_events[0],
                DraftEvent::Leaf {
                    bounds,
                    tag: RecTag::CONTENT,
                    flag: 0,
                    rule_or_depth: 0,
                    text_slot: NONE_LINK,
                } if bounds == Bounds::new(0, piece_bytes)
            )
    };
    if !plain_ev_ok {
        return false;
    }
    let bf = lx.bra_transfer.flow;
    let bs = crate::kernel::pair::bra_stats(&lx.bra_transfer.pushed);
    let bra_ok = lx.bra_transfer.is_non_vacant
        && bf.text_entry_and_exit
        && !bf.has_unmatched_ket_past_popped
        && !bf.depends_on_bra_ctx
        && bf.popped_bras == 0
        && bs.bra_count == 0
        && !bs.span.has_link_barrier
        && !bs.span.cite.has_semi
        && !bs.span.cite.first_has_key
        && !bs.span.cite.last_has_key;
    if !bra_ok {
        return false;
    }
    let dt = &h.cache.delim_transfer;
    let ds = crate::kernel::pair::delim_stats(&dt.pushed);
    dt.is_non_vacant
        && !dt.mutates_floor_meta
        && dt.popped_floors == 0
        && dt.flow == crate::kernel::probe::DelimFlow::default()
        && !ds.has_floor
        && ds.top_delim_count == 0
}

/// `O(log B)` [`HostPieceAccess`] adapter over a contiguous host chain `host_pieces` in [`TileTree`]
/// (or a single intra-piece host slot when `slot_ord` is `Some(ord)`).
pub struct TreeHostAccess<'a> {
    pub store: &'a TextStore,
    pub table: &'a PhaseTable,
    pub tree: &'a TileTree,
    pub relations: &'a RelationIndex,
    pub host_pieces: Range<usize>,
    pub host_end: usize,
    pub slot_ord: Option<usize>,
    pub stale: &'a [Range<usize>],
    pub prior_splice: Option<PriorTreeSplice<'a>>,
}

impl<'a> TreeHostAccess<'a> {
    #[inline]
    fn ctx(&self) -> SeamTreeCtx<'a, PieceRecord> {
        SeamTreeCtx {
            store: self.store,
            holes: HoleSlice::NONE,
            base: 0,
            tree: &self.tree.tree,
            wide_ticks: &self.tree.wide_ticks,
        }
    }

    fn map_prior_chain_piece(&self, rel_idx: usize) -> Option<(&TileTree, usize, usize)> {
        if self.slot_ord.is_some() {
            return None;
        }
        let ps = self.prior_splice.as_ref()?;
        let abs_idx = self.host_pieces.start + rel_idx;
        if ps.updated_set.contains(&abs_idx)
            || ps.cleared_spans.iter().any(|r| r.contains(&abs_idx))
        {
            return None;
        }
        let mut prev_old_end = 0usize;
        let mut prev_new_end = 0usize;
        let mut found_old: Option<usize> = None;
        for (old_sp, new_sp) in ps.old_splices.iter().zip(ps.new_splices.iter()) {
            if abs_idx < new_sp.start {
                found_old = Some(prev_old_end + (abs_idx - prev_new_end));
                break;
            }
            if abs_idx < new_sp.end {
                return None;
            }
            prev_old_end = old_sp.end;
            prev_new_end = new_sp.end;
        }
        let old_idx = found_old.unwrap_or_else(|| prev_old_end + (abs_idx - prev_new_end));
        let old_rec = ps.prior_tree.piece_item(old_idx)?;
        let slot_count = old_rec.skeleton.host_slots.len();
        if slot_count == 0 {
            return None;
        }
        let old_slot_idx = if rel_idx == 0 { slot_count - 1 } else { 0 };
        let old_chain = ps.prior_tree.chain_span_of(old_idx, old_slot_idx)?;
        Some((ps.prior_tree, old_chain.start, old_idx))
    }

    fn prior_prefix_matches(&self, rel_idx: usize) -> Option<usize> {
        if rel_idx == 0 || self.slot_ord.is_some() {
            return None;
        }
        let ps = self.prior_splice.as_ref()?;
        let abs_idx = self.host_pieces.start + rel_idx;
        if ps.new_splices.first().is_some_and(|sp| sp.start < abs_idx)
            || ps.old_splices.first().is_some_and(|sp| sp.start < abs_idx)
        {
            return None;
        }
        if ps
            .updated_set
            .range(self.host_pieces.start..abs_idx)
            .next()
            .is_some()
        {
            return None;
        }
        if ps
            .cleared_spans
            .iter()
            .any(|r| r.start < abs_idx && r.end > self.host_pieces.start)
        {
            return None;
        }
        let old_rec0 = ps.prior_tree.piece_item(self.host_pieces.start)?;
        let slot_cnt = old_rec0.skeleton.host_slots.len();
        if slot_cnt == 0 {
            return None;
        }
        if ps
            .prior_tree
            .chain_span_of(self.host_pieces.start, slot_cnt - 1)
            .map(|r| r.start)
            != Some(self.host_pieces.start)
        {
            return None;
        }
        if old_rec0
            .hosts
            .last()
            .is_some_and(|h| h.cache.lex.veiled_to_rel > h.cache.lex.piece_len)
        {
            return None;
        }
        if self
            .tree
            .has_veiled_tail_in(self.host_pieces.start..abs_idx)
            || ps
                .prior_tree
                .has_veiled_tail_in(self.host_pieces.start..abs_idx)
        {
            return None;
        }
        Some(abs_idx)
    }
}

impl HostPieceAccess for TreeHostAccess<'_> {
    fn piece_count(&self) -> usize {
        self.host_pieces.len()
    }

    fn collect_prior_cross_delim_openers(&self, rel_idx: usize, out: &mut Vec<OwnerId>) {
        if self.slot_ord.is_some() {
            return;
        }
        let Some(ref ps) = self.prior_splice else {
            return;
        };
        let abs_idx = self.host_pieces.start + rel_idx;
        let Some(rec) = self.tree.piece_item(abs_idx) else {
            return;
        };
        let slot_opt = if rel_idx == 0 {
            rec.hosts.last()
        } else {
            rec.hosts.first()
        };
        let Some(cur_h) = slot_opt else {
            return;
        };
        for (old_sp, new_sp) in ps.old_splices.iter().zip(ps.new_splices.iter()) {
            if new_sp.contains(&abs_idx) {
                for old_rec in ps.prior_tree.records(old_sp.start).take(old_sp.len()) {
                    if old_rec.owner_id == rec.owner_id {
                        for old_h in &old_rec.hosts {
                            if old_h.host_id == cur_h.host_id {
                                for &(_, _, oo, _) in &old_h.cache.cross_delim_closes {
                                    if out.last() != Some(&oo) {
                                        out.push(oo);
                                    }
                                }
                            }
                        }
                    }
                }
                break;
            }
        }
    }

    fn collect_retired_bra_spans(&self, out: &mut Vec<crate::kernel::inline::RetiredBraSpan>) {
        if self.slot_ord.is_some() {
            return;
        }
        let Some(ref ps) = self.prior_splice else {
            return;
        };
        let host_len = self.host_pieces.len();
        if host_len == 0 {
            return;
        }
        let chain_lo = self.host_pieces.start;
        let chain_hi = self.host_pieces.end;
        let first_win = ps.new_splices.partition_point(|sp| sp.end < chain_lo);
        for (old_sp, new_sp) in ps
            .old_splices
            .iter()
            .zip(ps.new_splices.iter())
            .skip(first_win)
        {
            if new_sp.start > chain_hi {
                break;
            }
            for old_rec in ps.prior_tree.records(old_sp.start).take(old_sp.len()) {
                for old_h in &old_rec.hosts {
                    for co in &old_h.cache.cross_bra_opens {
                        if crate::kernel::inline::state_post_text_mode(self.table, co.state)
                            != crate::kernel::probe::PostTextMode::DecodedInline
                        {
                            let open_rel = self
                                .piece_index_of_owner(old_rec.owner_id)
                                .map_or_else(|| new_sp.start.saturating_sub(chain_lo), |oi| oi + 1);
                            let end_ow = co.end_owner.unwrap_or(co.close_owner);
                            let close_rel = self
                                .piece_index_of_owner(end_ow)
                                .map_or(host_len, |ei| (ei + 1).min(host_len));
                            if open_rel < close_rel {
                                out.push(crate::kernel::inline::RetiredBraSpan {
                                    open_owner: old_rec.owner_id,
                                    open_ord: co.local_ord,
                                    close_owner: co.close_owner,
                                    end_owner: co.end_owner,
                                    state: co.state,
                                    fallback_span: open_rel..close_rel,
                                });
                            }
                        }
                    }
                    for cb in &old_h.cache.lex.cross_closes {
                        if crate::kernel::inline::state_post_text_mode(self.table, cb.state)
                            != crate::kernel::probe::PostTextMode::DecodedInline
                        {
                            let open_rel = self
                                .piece_index_of_owner(cb.open_owner)
                                .map_or(0, |oi| oi + 1);
                            let close_rel =
                                self.piece_index_of_owner(old_rec.owner_id).map_or_else(
                                    || new_sp.end.saturating_sub(chain_lo).min(host_len),
                                    |ci| (ci + 1).min(host_len),
                                );
                            if open_rel < close_rel {
                                out.push(crate::kernel::inline::RetiredBraSpan {
                                    open_owner: cb.open_owner,
                                    open_ord: cb.open_ord,
                                    close_owner: old_rec.owner_id,
                                    end_owner: None,
                                    state: cb.state,
                                    fallback_span: open_rel..close_rel,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    fn piece_at(&self, rel_idx: usize) -> HostPieceRef {
        const SPACE_TAB_MASK: ByteMask = ByteMask::of(b" \t");
        let abs_idx = self.host_pieces.start + rel_idx;
        let (p_start, rec, v_tag) = self
            .tree
            .piece_at_with_tag(abs_idx)
            .expect("valid host piece");
        let p_bytes = rec.piece_bytes();
        let slot_opt = if let Some(ord) = self.slot_ord {
            rec.hosts
                .get(ord)
                .map(|h| (&h.slot, None))
                .or_else(|| rec.skeleton.host_slots.get(ord).map(|s| (s, None)))
        } else if rel_idx == 0 {
            rec.hosts
                .last()
                .map(|h| (&h.slot, (!h.cache.was_pruned).then(|| Arc::clone(&h.cache))))
                .or_else(|| rec.skeleton.host_slots.last().map(|s| (s, None)))
        } else {
            rec.hosts
                .first()
                .map(|h| (&h.slot, (!h.cache.was_pruned).then(|| Arc::clone(&h.cache))))
                .or_else(|| rec.skeleton.host_slots.first().map(|s| (s, None)))
        };

        let (mut rel_bounds, rel_holes, trim_outer_ws, slot_linked_prev, mut raw_prior) =
            match slot_opt {
                Some((slot, cache_opt)) => (
                    slot.rel_bounds,
                    slot.rel_holes.to_vec(),
                    slot.trim_outer_ws,
                    slot.linked_prev,
                    cache_opt,
                ),
                None => (
                    Bounds::new(0, p_bytes),
                    rec.skeleton.rel_holes.to_vec(),
                    true,
                    true,
                    None,
                ),
            };
        if rel_idx + 1 == self.host_pieces.len() {
            let max_rel_end = self
                .host_end
                .saturating_sub(p_start)
                .clamp(rel_bounds.start, rel_bounds.end);
            rel_bounds.end = max_rel_end;
        }
        let expected_len = rel_bounds.end.saturating_sub(rel_bounds.start);
        let has_veiled_tag = self.slot_ord.is_none() && v_tag.as_spec().is_some();
        if self.slot_ord.is_none() {
            if let Some(spec) = v_tag.as_spec() {
                raw_prior = Some(Arc::new(build_veiled_mid_piece_cache(
                    expected_len,
                    rec.skeleton.raw_seam.email,
                    spec.veiled_owner,
                    spec.source_owner,
                    (spec.tag, spec.flag, spec.rule_or_depth),
                    spec.veil_opaque,
                )));
            }
        }
        let prior =
            raw_prior.filter(|c| c.delim_transfer.is_non_vacant && c.lex.piece_len == expected_len);

        let abs_bounds = Bounds::new(p_start + rel_bounds.start, p_start + rel_bounds.end);
        let is_full_piece = rel_bounds.start == 0 && rel_bounds.end == p_bytes;
        let clipped_holes: Vec<Bounds> = rel_holes
            .into_iter()
            .filter_map(|h| {
                let s = h.start.max(rel_bounds.start);
                let e = h.end.min(rel_bounds.end);
                (s < e).then(|| Bounds::new(s - rel_bounds.start, e - rel_bounds.start))
            })
            .collect();
        let matches_raw_seam = is_full_piece
            || (rec.skeleton.host_slots.len() == 1
                && rel_bounds == rec.skeleton.host_slots[0].rel_bounds);
        let (has_word_space, raw_email) = if matches_raw_seam {
            (
                rec.skeleton.raw_seam.has_word_space,
                rec.skeleton.raw_seam.email,
            )
        } else {
            PieceSeam::slot_space_and_email_with_mask(
                self.store,
                abs_bounds,
                &clipped_holes,
                rec.seam.byte_mask,
            )
        };
        let has_non_space = !rec.seam.byte_mask.is_subset_of(SPACE_TAB_MASK);
        let mut eff_mask = rec.seam.byte_mask;
        if self.slot_ord.is_none()
            && !has_veiled_tag
            && rel_idx + 1 < self.host_pieces.len()
            && eff_mask
                .first_shared(&self.table.filtered_starter_mask())
                .is_some()
        {
            let look_lo = self.host_pieces.start + rel_idx + 1;
            let look_hi = self.host_pieces.end;
            let mut look_chars = 0usize;
            self.tree.tree.walk(look_lo, &mut |visit| match visit {
                Visit::Tree { .. } => Walk::Open,
                Visit::Item { item, index, .. } => {
                    if index >= look_hi || look_chars >= 8 {
                        Walk::Stop
                    } else {
                        eff_mask = eff_mask.union(item.seam.byte_mask);
                        look_chars += item.piece_bytes();
                        if look_chars >= 8 {
                            Walk::Stop
                        } else {
                            Walk::Pass
                        }
                    }
                }
            });
        }
        let is_pure_plain = self.slot_ord.is_none()
            && is_full_piece
            && trim_outer_ws
            && abs_bounds.start < abs_bounds.end
            && clipped_holes.is_empty()
            && has_non_space
            && !self.table.piece_has_inline_stops(eff_mask)
            && (!matches!(self.store.byte_at(abs_bounds.end - 1), Some(b' ' | b'\t'))
                || (abs_bounds.end < self.host_end
                    && !matches!(
                        self.store.byte_at(abs_bounds.end),
                        Some(b' ' | b'\t' | b'\r' | b'\n')
                    )));
        let at_line_start = if self.slot_ord.is_some() {
            !slot_linked_prev || rec.entry_state().ends_line()
        } else {
            rec.entry_state().ends_line()
        };

        HostPieceRef {
            owner: rec.owner_id,
            bounds: abs_bounds,
            piece_mask: eff_mask,
            at_line_start,
            trim_outer_ws,
            is_pure_plain,
            has_word_space,
            has_veiled_tag,
            raw_email,
            rel_holes: clipped_holes,
            prior,
        }
    }

    fn piece_index_of_offset(&self, offset: usize) -> usize {
        if self.host_pieces.len() <= 1 {
            return 0;
        }
        let Some((abs_idx, _, _)) = self.tree.piece_at_byte(offset) else {
            return self.host_pieces.len().saturating_sub(1);
        };
        let clamped = abs_idx.clamp(
            self.host_pieces.start,
            self.host_pieces.end.saturating_sub(1),
        );
        clamped - self.host_pieces.start
    }

    fn piece_index_of_owner(&self, owner: OwnerId) -> Option<usize> {
        let order = *self.relations.owner_order(owner)?;
        let (abs_idx, _, rec) = self.tree.piece_at_order_key(order)?;
        (rec.owner_id == owner && self.host_pieces.contains(&abs_idx))
            .then(|| abs_idx - self.host_pieces.start)
    }

    fn stale_spans(&self) -> &[Range<usize>] {
        self.stale
    }

    fn seam_word_has_at(&self, rel_idx: usize) -> bool {
        rel_idx + 1 < self.host_pieces.len()
            && self
                .ctx()
                .seam_word_has_at(self.host_pieces.start + rel_idx)
    }

    fn is_initial_open(&self) -> bool {
        self.slot_ord.is_none() && self.prior_splice.is_none()
    }

    fn all_veiled_in(&self, span: Range<usize>) -> bool {
        let lo = (self.host_pieces.start + span.start).min(self.host_pieces.end);
        let hi = (self.host_pieces.start + span.end).min(self.host_pieces.end);
        if lo >= hi {
            return true;
        }
        let mut all_v = true;
        self.tree.tree.walk(lo, &mut |visit| match visit {
            Visit::Tree { stats, first, .. } => {
                let tree_end = first + stats.seam.pieces;
                if first >= hi {
                    Walk::Stop
                } else if first >= lo && tree_end <= hi {
                    if stats.all_veiled_mid {
                        Walk::Pass
                    } else {
                        all_v = false;
                        Walk::Stop
                    }
                } else {
                    Walk::Open
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if index >= hi {
                    Walk::Stop
                } else if item.is_all_veiled_mid(tag) {
                    Walk::Pass
                } else {
                    all_v = false;
                    Walk::Stop
                }
            }
        });
        all_v
    }

    fn collect_foldable_veil_spans(
        &self,
        span: Range<usize>,
        folds: &mut Vec<Range<usize>>,
        stamps: &mut Vec<usize>,
    ) {
        if self.slot_ord.is_some() {
            stamps.extend(span);
            return;
        }
        let lo = (self.host_pieces.start + span.start).min(self.host_pieces.end);
        let hi = (self.host_pieces.start + span.end).min(self.host_pieces.end);
        self.tree
            .collect_foldable_veil_spans(lo..hi, self.host_pieces.start, folds, stamps);
    }

    fn collect_piece_holes(
        &self,
        span: Range<usize>,
        prev_end: &mut usize,
        out: &mut crate::text::HoleList,
    ) {
        let lo = (self.host_pieces.start + span.start).min(self.host_pieces.end);
        let hi = (self.host_pieces.start + span.end).min(self.host_pieces.end);
        if lo >= hi {
            return;
        }
        let Some((mut cur_pos, _)) = self.tree.piece_at(lo) else {
            return;
        };
        self.tree.tree.walk(lo, &mut |visit| match visit {
            Visit::Tree { stats, first, .. } => {
                let tree_end = first + stats.seam.pieces;
                if first >= hi {
                    Walk::Stop
                } else if self.slot_ord.is_none()
                    && first >= lo
                    && tree_end <= hi
                    && first > self.host_pieces.start
                    && tree_end < self.host_pieces.end
                    && stats.all_mid_chain
                    && !stats.seam.has_holes
                {
                    if *prev_end < cur_pos {
                        out.push_merged(Bounds::new(*prev_end, cur_pos));
                    }
                    cur_pos += stats.seam.bytes;
                    *prev_end = cur_pos.max(*prev_end);
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item { item, index, .. } => {
                if index >= hi {
                    Walk::Stop
                } else {
                    let p_len = item.piece_bytes();
                    if index >= lo {
                        let rel_idx = index - self.host_pieces.start;
                        let slot_opt = if let Some(ord) = self.slot_ord {
                            item.hosts
                                .get(ord)
                                .map(|h| &h.slot)
                                .or_else(|| item.skeleton.host_slots.get(ord))
                        } else if rel_idx == 0 {
                            item.hosts
                                .last()
                                .map(|h| &h.slot)
                                .or_else(|| item.skeleton.host_slots.last())
                        } else {
                            item.hosts
                                .first()
                                .map(|h| &h.slot)
                                .or_else(|| item.skeleton.host_slots.first())
                        };
                        let (mut rel_b, raw_holes): (Bounds, &[Bounds]) = match slot_opt {
                            Some(s) => (s.rel_bounds, &s.rel_holes),
                            None => (Bounds::new(0, p_len), &item.skeleton.rel_holes),
                        };
                        if rel_idx + 1 == self.host_pieces.len() {
                            rel_b.end = self
                                .host_end
                                .saturating_sub(cur_pos)
                                .clamp(rel_b.start, rel_b.end);
                        }
                        let abs_s = cur_pos + rel_b.start;
                        let abs_e = cur_pos + rel_b.end;
                        if self.slot_ord.is_none() && *prev_end < abs_s {
                            out.push_merged(Bounds::new(*prev_end, abs_s));
                        }
                        for rh in raw_holes {
                            let hs = rh.start.max(rel_b.start);
                            let he = rh.end.min(rel_b.end);
                            if hs < he {
                                out.push_merged(Bounds::new(cur_pos + hs, cur_pos + he));
                            }
                        }
                        *prev_end = abs_e.max(*prev_end);
                    }
                    cur_pos += p_len;
                    Walk::Pass
                }
            }
        });
    }

    fn collect_token_pieces(&self, span: Range<usize>, mask: ByteMask, out: &mut Vec<usize>) {
        if self.slot_ord.is_some() {
            if !span.is_empty() {
                out.push(0);
            }
            return;
        }
        let base = self.host_pieces.start;
        let lo = (base + span.start).min(self.host_pieces.end);
        let hi = (base + span.end).min(self.host_pieces.end);
        if lo >= hi {
            return;
        }
        self.tree.tree.walk(lo, &mut |visit| match visit {
            Visit::Tree { stats, first, .. } => {
                if first >= hi {
                    Walk::Stop
                } else if stats.all_veiled_mid || stats.seam.byte_mask.first_shared(&mask).is_none()
                {
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if index >= hi {
                    Walk::Stop
                } else {
                    if !item.is_all_veiled_mid(tag)
                        && item.seam.byte_mask.first_shared(&mask).is_some()
                    {
                        out.push(index - base);
                    }
                    Walk::Pass
                }
            }
        });
    }

    fn collect_veiled_pieces(&self, span: Range<usize>, out: &mut Vec<usize>) {
        if self.slot_ord.is_some() {
            return;
        }
        let base = self.host_pieces.start;
        let lo = (base + span.start).min(self.host_pieces.end);
        let hi = (base + span.end).min(self.host_pieces.end);
        if lo >= hi {
            return;
        }
        let mut active_spec: Option<VeilSpec> = None;
        self.tree.tree.walk(lo, &mut |visit| match visit {
            Visit::Tree {
                stats,
                first,
                count,
                tag,
                ..
            } => {
                if first >= hi {
                    Walk::Stop
                } else if !stats.seam.has_veiled_lead {
                    active_spec = None;
                    Walk::Pass
                } else if first >= lo && first + count <= hi && stats.all_veiled_tag {
                    if let Some(sp) = tag.as_spec() {
                        if active_spec != Some(sp) {
                            out.push(first - base);
                            active_spec = Some(sp);
                        }
                        Walk::Pass
                    } else {
                        Walk::Open
                    }
                } else {
                    Walk::Open
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if index >= hi {
                    Walk::Stop
                } else {
                    if let Some(sp) = tag.as_spec() {
                        if active_spec != Some(sp) {
                            out.push(index - base);
                            active_spec = Some(sp);
                        }
                    } else {
                        active_spec = None;
                        if item.seam.has_veiled_lead {
                            out.push(index - base);
                        }
                    }
                    Walk::Pass
                }
            }
        });
    }

    fn collect_exhausted_pieces(&self, span: Range<usize>, out: &mut Vec<usize>) {
        if self.slot_ord.is_some() {
            return;
        }
        let lo = (self.host_pieces.start + span.start).min(self.host_pieces.end);
        let hi = (self.host_pieces.start + span.end).min(self.host_pieces.end);
        if lo >= hi {
            return;
        }
        let prev_len = out.len();
        self.ctx().collect_exhausted_inline_pieces(lo..hi, out);
        for item in &mut out[prev_len..] {
            *item -= self.host_pieces.start;
        }
    }

    fn load_prior_bra_state(&self, _host: Bounds, rel_idx: usize) -> BraState {
        let mut st = BraState::default();
        self.compose_bra_range(0..rel_idx, &mut st);
        st
    }

    fn collect_cross_bra_open_pieces(&self, end_rel: usize, out: &mut Vec<usize>) {
        if self.slot_ord.is_some() {
            return;
        }
        let clamped = end_rel.min(self.host_pieces.len());
        if clamped == 0 {
            return;
        }
        let lo = self.host_pieces.start;
        let hi = lo + clamped;
        self.tree.tree.walk(lo, &mut |visit| match visit {
            Visit::Tree { stats, first, .. } => {
                if first >= hi {
                    Walk::Stop
                } else if stats.has_cross_bra_opens {
                    Walk::Open
                } else {
                    Walk::Pass
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if index >= hi {
                    Walk::Stop
                } else {
                    if item.has_cross_bra_opens_with_tag(tag) {
                        out.push(index - lo);
                    }
                    Walk::Pass
                }
            }
        });
    }

    fn prior_entry_bra_state(&self, _host: Bounds, rel_idx: usize) -> Option<BraState> {
        if self.slot_ord.is_some() {
            return None;
        }
        if let Some((pt, old_chain_start, old_idx)) = self.map_prior_chain_piece(rel_idx) {
            return Some(pt.compose_bra_in_chain(old_chain_start, old_idx));
        }
        let ps = self.prior_splice.as_ref()?;
        let abs_idx = self.host_pieces.start + rel_idx;
        if ps.updated_set.contains(&abs_idx)
            || !ps.cleared_spans.iter().any(|r| r.contains(&abs_idx))
        {
            return None;
        }
        self.piece_at(rel_idx)
            .prior
            .filter(|c| c.has_delim_checkpoint && !c.lex.is_veiled_middle)
            .map(|c| c.lex.entry_bras.clone())
    }

    fn prior_entry_bra_state_with(
        &self,
        host: Bounds,
        rel_idx: usize,
        cur: &mut Option<(usize, BraState)>,
    ) -> Option<BraState> {
        if let Some((pt, old_chain_start, old_idx)) = self.map_prior_chain_piece(rel_idx) {
            if let Some((prev_old_idx, ref prev_st)) = *cur {
                if old_idx == prev_old_idx {
                    return Some(prev_st.clone());
                }
                if old_idx == prev_old_idx + 1 && prev_old_idx > old_chain_start {
                    if let Some((prev_item, prev_tag)) = pt.piece_with_tag(prev_old_idx) {
                        let mut next_st = prev_st.clone();
                        next_st.entries = prev_item
                            .piece_bra(prev_tag)
                            .compose_on(&next_st.entries)
                            .unwrap_or_default();
                        next_st.lex_mode = if prev_tag.as_spec().is_some() {
                            0
                        } else {
                            prev_item
                                .hosts
                                .first()
                                .map_or(0, |h| h.cache.lex.exit_bras.lex_mode)
                        };
                        *cur = Some((old_idx, next_st.clone()));
                        return Some(next_st);
                    }
                }
            }
            let st = pt.compose_bra_in_chain(old_chain_start, old_idx);
            *cur = Some((old_idx, st.clone()));
            return Some(st);
        }
        *cur = None;
        self.prior_entry_bra_state(host, rel_idx)
    }

    fn seed_prior_bra_cursor(
        &self,
        rel_idx: usize,
        state: &BraState,
        cur: &mut Option<(usize, BraState)>,
    ) {
        if let Some(old_idx) = self.prior_prefix_matches(rel_idx) {
            *cur = Some((old_idx, state.clone()));
        }
    }

    fn compose_bra_range(&self, mut span: Range<usize>, state: &mut BraState) {
        if self.slot_ord.is_some() {
            return;
        }
        span.end = span.end.min(self.host_pieces.len());
        if span.start >= span.end {
            return;
        }
        if span.start == 0 {
            let one_cached = self.piece_at(0).prior.is_some()
                && self
                    .tree
                    .piece_with_tag(self.host_pieces.start)
                    .is_some_and(|(rec0, first_tag)| {
                        first_tag.as_spec().is_none()
                            && rec0.hosts.len() == 1
                            && rec0.hosts[0].slot.linked_next
                    });
            if !one_cached {
                if let Some(p0) = self.piece_at(0).prior {
                    state.entries = p0
                        .lex
                        .bra_transfer
                        .compose_on(&state.entries)
                        .unwrap_or_default();
                    state.lex_mode = p0.lex.exit_bras.lex_mode;
                }
                span.start = 1;
            }
        }
        if span.start < span.end {
            let lo = self.host_pieces.start + span.start;
            let hi = self.host_pieces.start + span.end;
            compose_bra_tree_span(&self.tree.tree, lo, hi, &mut state.entries);
            state.lex_mode = self
                .piece_at(span.end - 1)
                .prior
                .as_ref()
                .map_or(0, |c| c.lex.exit_bras.lex_mode);
        }
    }

    fn step_unpopped_bra(
        &self,
        from_rel: usize,
        limit_rel: usize,
        state: &mut BraState,
        common_bras: &mut u32,
    ) -> Option<usize> {
        if self.slot_ord.is_some() {
            return None;
        }
        let mut clamped_hi = limit_rel.min(self.host_pieces.len());
        if clamped_hi > from_rel
            && clamped_hi == self.host_pieces.len()
            && self.piece_at(clamped_hi - 1).prior.is_none()
        {
            clamped_hi -= 1;
        }
        if from_rel == 0 || from_rel >= clamped_hi {
            return None;
        }
        let abs_lo = self.host_pieces.start + from_rel;
        let abs_hi = self.host_pieces.start + clamped_hi;
        self.ctx()
            .step_unpopped_bra_subtree(abs_lo, abs_hi, state, common_bras)
            .map(|abs_next| abs_next - self.host_pieces.start)
    }

    fn load_prior_delim_state(&self, _host: Bounds, rel_idx: usize) -> DelimState {
        let mut st = DelimState::default();
        self.compose_delim_range(0..rel_idx, &mut st);
        st
    }

    fn prior_entry_delim_state(&self, _host: Bounds, rel_idx: usize) -> Option<DelimState> {
        if self.slot_ord.is_some() {
            return None;
        }
        if let Some((pt, old_chain_start, old_idx)) = self.map_prior_chain_piece(rel_idx) {
            return Some(pt.compose_delim_in_chain(old_chain_start, old_idx));
        }
        let ps = self.prior_splice.as_ref()?;
        let abs_idx = self.host_pieces.start + rel_idx;
        if ps.updated_set.contains(&abs_idx)
            || !ps.cleared_spans.iter().any(|r| r.contains(&abs_idx))
        {
            return None;
        }
        self.piece_at(rel_idx)
            .prior
            .filter(|c| c.has_delim_checkpoint && !c.lex.is_veiled_middle)
            .map(|c| c.entry_delims.clone())
    }

    fn prior_entry_delim_state_with(
        &self,
        host: Bounds,
        rel_idx: usize,
        cur: &mut Option<(usize, DelimState)>,
    ) -> Option<DelimState> {
        if let Some((pt, old_chain_start, old_idx)) = self.map_prior_chain_piece(rel_idx) {
            if let Some((prev_old_idx, ref prev_st)) = *cur {
                if old_idx == prev_old_idx {
                    return Some(prev_st.clone());
                }
                if old_idx == prev_old_idx + 1 && prev_old_idx > old_chain_start {
                    if let Some((prev_item, prev_tag)) = pt.piece_with_tag(prev_old_idx) {
                        let is_mid_veiled = prev_item.is_all_veiled_mid(prev_tag)
                            || prev_item.hosts.iter().any(|h| {
                                let lx = &h.cache.lex;
                                lx.is_veiled_middle
                                    || (!lx.lead_veiled_events.is_empty()
                                        && lx.tail_veiled_events.is_empty()
                                        && lx.veiled_to_rel >= lx.piece_len)
                            });
                        if !prev_item.piece_delim(prev_tag).mutates_floor_meta
                            && !prev_item.piece_has_veiled_tail(prev_tag)
                            && !is_mid_veiled
                        {
                            let mut next_st = prev_st.clone();
                            next_st.entries = prev_item
                                .piece_delim(prev_tag)
                                .compose_on(&next_st.entries)
                                .unwrap_or_default();
                            *cur = Some((old_idx, next_st.clone()));
                            return Some(next_st);
                        }
                    }
                } else if old_idx > prev_old_idx + 1 && prev_old_idx > old_chain_start {
                    let mut can_step_span = true;
                    pt.tree.walk(prev_old_idx, &mut |visit| match visit {
                        Visit::Tree { stats, first, .. } => {
                            if first >= old_idx {
                                Walk::Stop
                            } else if stats.seam.delim.mutates_floor_meta
                                || stats.seam.has_veiled_lead
                                || stats.all_veiled_mid
                            {
                                Walk::Open
                            } else {
                                Walk::Pass
                            }
                        }
                        Visit::Item {
                            item, index, tag, ..
                        } => {
                            if index >= old_idx {
                                Walk::Stop
                            } else if item.piece_delim(tag).mutates_floor_meta
                                || item.piece_has_veiled_lead(tag)
                                || item.is_all_veiled_mid(tag)
                            {
                                can_step_span = false;
                                Walk::Stop
                            } else {
                                Walk::Pass
                            }
                        }
                    });
                    if can_step_span {
                        let mut next_st = prev_st.clone();
                        pt.compose_delim_veiled_span(prev_old_idx, old_idx, &mut next_st.entries);
                        *cur = Some((old_idx, next_st.clone()));
                        return Some(next_st);
                    }
                }
            }
            let st = pt.compose_delim_in_chain(old_chain_start, old_idx);
            *cur = Some((old_idx, st.clone()));
            return Some(st);
        }
        *cur = None;
        self.prior_entry_delim_state(host, rel_idx)
    }

    fn seed_prior_delim_cursor(
        &self,
        rel_idx: usize,
        state: &DelimState,
        cur: &mut Option<(usize, DelimState)>,
    ) {
        if let Some(old_idx) = self.prior_prefix_matches(rel_idx) {
            *cur = Some((old_idx, state.clone()));
        }
    }

    fn compose_delim_range(&self, mut span: Range<usize>, state: &mut DelimState) {
        if self.slot_ord.is_some() {
            return;
        }
        span.end = span.end.min(self.host_pieces.len());
        if span.start >= span.end {
            return;
        }
        if span.start == 0 {
            let one_unveiled = self.piece_at(0).prior.is_some()
                && self
                    .tree
                    .piece_with_tag(self.host_pieces.start)
                    .is_some_and(|(rec0, first_tag)| {
                        first_tag.as_spec().is_none()
                            && rec0.hosts.len() == 1
                            && rec0.hosts[0].slot.linked_next
                            && !rec0.seam.has_veiled_tail
                            && rec0.hosts[0].cache.lex.veiled_to_rel
                                <= rec0.hosts[0].cache.lex.piece_len
                    });
            if !one_unveiled {
                let mut next_rel = 1usize;
                if let Some(p0) = self.piece_at(0).prior {
                    state.entries = p0
                        .delim_transfer
                        .compose_on(&state.entries)
                        .unwrap_or_default();
                    if p0.lex.veiled_skips_mid && p0.lex.veiled_to_rel > p0.lex.piece_len {
                        if let Some(end_idx) = p0
                            .lex
                            .veiled_end_owner
                            .and_then(|eo| self.piece_index_of_owner(eo))
                            .filter(|&ei| ei > 0)
                        {
                            next_rel = end_idx.min(span.end);
                        }
                    }
                }
                span.start = next_rel;
            }
        }
        if span.start < span.end {
            let lo = self.host_pieces.start + span.start;
            let hi = self.host_pieces.start + span.end;
            self.tree
                .compose_delim_veiled_span(lo, hi, &mut state.entries);
        }
    }

    fn step_unpopped_delim(
        &self,
        from_rel: usize,
        limit_rel: usize,
        state: &mut DelimState,
        (common_floors, common_delims): (&mut u32, &mut u32),
    ) -> Option<usize> {
        if self.slot_ord.is_some() {
            return None;
        }
        let mut clamped_hi = limit_rel.min(self.host_pieces.len());
        if clamped_hi > from_rel
            && clamped_hi == self.host_pieces.len()
            && self.piece_at(clamped_hi - 1).prior.is_none()
        {
            clamped_hi -= 1;
        }
        if from_rel == 0 || from_rel >= clamped_hi {
            return None;
        }
        let abs_lo = self.host_pieces.start + from_rel;
        let abs_hi = self.host_pieces.start + clamped_hi;
        self.ctx()
            .step_unpopped_delim_subtree(abs_lo, abs_hi, state, (common_floors, common_delims))
            .map(|abs_next| abs_next - self.host_pieces.start)
    }

    fn last_floor_mutator_before(&self, rel_end: usize) -> Option<usize> {
        if self.slot_ord.is_some() {
            return None;
        }
        let clamped = rel_end.min(self.host_pieces.len());
        if clamped == 0 {
            return None;
        }
        let lo = self.host_pieces.start;
        let hi = lo + clamped;
        let mut found: Option<usize> = None;
        self.tree.tree.walk_back(hi, &mut |visit| match visit {
            Visit::Tree {
                stats,
                first,
                count,
                ..
            } => {
                if first + count <= lo {
                    Walk::Stop
                } else if first >= lo && !stats.seam.delim.mutates_floor_meta {
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if index < lo {
                    return Walk::Stop;
                }
                let rel_idx = index - lo;
                let mutates = if rel_idx == 0 {
                    self.piece_at(0)
                        .prior
                        .as_ref()
                        .is_some_and(|p| p.delim_transfer.mutates_floor_meta)
                } else {
                    item.piece_delim(tag).mutates_floor_meta
                };
                if mutates {
                    found = Some(rel_idx);
                    Walk::Stop
                } else {
                    Walk::Pass
                }
            }
        });
        found
    }
}

fn piece_has_tail_block_sidecar(table: &PhaseTable, rec: &PieceRecord) -> bool {
    if !rec.cached_stats.has_aux_states {
        return false;
    }
    let states = if rec.cached_stats.has_host_sidecar {
        &rec.aux.states
    } else {
        &rec.skeleton.block_aux.states
    };
    states.iter().any(|st| {
        let Some(spec) = table.spec_of(st.rule) else {
            return false;
        };
        if spec.semantic.role == ElemRole::InlineSidecar && st.flag != 0 {
            return true;
        }
        spec.block
            .is_some_and(|b| matches!((b.peer_kind)(*st), BlockPeerKind::AnchorLine { .. }))
    })
}
