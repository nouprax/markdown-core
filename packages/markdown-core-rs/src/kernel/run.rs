//! Sole `L2` line/block scheduler ([`Kernel::step_line`]) and piece tape assembler.

use super::inline::{run_inline_host_with_cuts, InlineHostOut};
use super::probe::{
    BarrenCache, BlockProbe, ClaimSink, ContOutcome, DefLookup, DraftEvent, ElemState, FlowKind,
    HostSpan, Miss, OpenTapeHandle, ProbeOutcome, SpanAhead, TapeBuilder, SPLIT_CONT_LEAF,
};
use super::table::PhaseTable;
use crate::ast::{Attributes, Bounds};
use crate::contract::{
    DefKey, DefRecord, MarkRole, MarkState, OwnerId, Phase, RecTag, RuleId, TapeAux, TapeRec,
    NONE_LINK,
};
use crate::text::{HoleList, HoleSlice, RopeCursor, TextStore};
use crate::util::constant::TAB_SIZE;

#[derive(Clone, Debug)]
struct ActiveLeaf {
    state: ElemState,
    flow: FlowKind,
    handle: Option<OpenTapeHandle>,
    start: usize,
    from_prior_piece: bool,
}

#[derive(Clone, Copy, Debug)]
struct PeerSlot {
    state: ElemState,
    handle: Option<OpenTapeHandle>,
}

enum FlowPick {
    Claim {
        rule: RuleId,
        next_pos: usize,
        state: ElemState,
        flow: FlowKind,
    },
    FoldPrior {
        next_pos: usize,
        updated_prior: ElemState,
        close_prior: bool,
        prose_end: Option<usize>,
    },
    None,
}

/// Partitioned tape operation from a logical line crossing an intra-line piece cut.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MidTapeOp {
    Enter {
        start: usize,
        state: ElemState,
        aux_text: Option<Box<str>>,
        aux_attrs: Option<Attributes>,
        folded: bool,
    },
    Exit {
        open_at: usize,
        end: usize,
        rule: RuleId,
        folded_state: Option<ElemState>,
        folded_text: Option<Box<str>>,
        folded_attrs: Option<Attributes>,
    },
    Leaf {
        bounds: Bounds,
        tag: RecTag,
        flag: u8,
        rule_or_depth: u16,
        text: Option<Box<str>>,
    },
    Host {
        id: u64,
        bounds: Bounds,
    },
}

/// Inline host scheduled on a logical line crossing an intra-line piece cut.
#[derive(Clone, Debug)]
pub struct MidHost {
    pub id: u64,
    pub span: HostSpan,
    pub holes: HoleList,
}

/// Open `FlowKind::Prose` lines and container prefix holes carried across a piece seam.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HeldProse {
    pub state: ElemState,
    pub start: usize,
    pub lines: Vec<Bounds>,
    pub holes: HoleList,
}

/// Settled cross-piece prose or `ContentDef` construct whose opening offset preceded `piece_bounds.start`.
#[derive(Clone, Debug)]
pub struct SettledProse {
    pub local_slot: u32,
    pub enter_at: usize,
    pub exit_at: usize,
    pub raw_state: ElemState,
    pub prev_aux: Option<u32>,
    pub claimed: ClaimSink,
    pub claimed_holes: HoleList,
    pub host_opt: Option<(Bounds, HoleList)>,
    pub tail_holes: HoleList,
    pub fold_prefixes: Vec<(u16, Bounds)>,
}

/// Complete output of running [`Kernel`] over a piece or document range.
#[derive(Clone, Debug)]
pub struct KernelPieceOut {
    pub tape: Box<[TapeRec]>,
    pub aux: TapeAux,
    pub defs: Vec<DefRecord>,
    pub unresolved_defs: Vec<(DefKey, Bounds)>,
    pub exit_containers: Vec<(ElemState, FlowKind)>,
    pub exit_leaf: Option<(ElemState, FlowKind)>,
    pub folded_cross_prior: Option<ElemState>,
    pub max_read_to: usize,
}

/// Snapshot of a piece's exit block state after [`Kernel::finish_blocks`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BlockExitState {
    pub containers: Vec<(ElemState, FlowKind)>,
    pub leaf: Option<(ElemState, FlowKind)>,
    pub top_peer: Option<ElemState>,
    pub peers_at_depth: Vec<Option<ElemState>>,
    pub blanks_at_depth: Vec<bool>,
    pub headed_at_depth: Vec<bool>,
    pub held_prose: Option<HeldProse>,
    pub resume_pos: usize,
    pub cross_prose_end: usize,
    pub mid_ops: Vec<MidTapeOp>,
}

/// Sole `L2` block and inline scheduler.
pub struct Kernel<'a> {
    text: &'a TextStore,
    table: &'a PhaseTable,
    piece_owner: OwnerId,
    piece_bounds: Bounds,
    defs: DefLookup<'a>,
    stack: Vec<ElemState>,
    stack_flows: Vec<FlowKind>,
    stack_handles: Vec<Option<OpenTapeHandle>>,
    active_leaf: Option<ActiveLeaf>,
    prose_lines: Vec<Bounds>,
    prose_holes: HoleList,
    peer_at_depth: Vec<Option<PeerSlot>>,
    blank_at_depth: Vec<bool>,
    headed_at_depth: Vec<bool>,
    barren: BarrenCache,
    tape: TapeBuilder,
    emitted_defs: Vec<DefRecord>,
    unresolved_defs: Vec<(DefKey, Bounds)>,
    folded_cross_prior: Option<ElemState>,
    sink: ClaimSink,
    queued_hosts: Vec<(u32, HostSpan, HoleList)>,
    settled_cross_prose: Vec<SettledProse>,
    settled_mid_hosts: Vec<MidHost>,
    mid_host_slots: Vec<(u64, u32)>,
    out_mid_ops: Vec<MidTapeOp>,
    resume_pos: usize,
    cross_prose_end: usize,
    front_prose_slot: Option<u32>,
    next_def_ord: u32,
    next_mid_seq: u32,
}

impl<'a> Kernel<'a> {
    pub fn new(
        text: &'a TextStore,
        table: &'a PhaseTable,
        piece_owner: OwnerId,
        piece_bounds: Bounds,
        defs: DefLookup<'a>,
    ) -> Self {
        let mut tape = TapeBuilder::new(piece_bounds);
        tape.set_doc_len(text.len_bytes());
        Self {
            text,
            table,
            piece_owner,
            piece_bounds,
            defs,
            stack: Vec::new(),
            stack_flows: Vec::new(),
            stack_handles: Vec::new(),
            active_leaf: None,
            prose_lines: Vec::new(),
            prose_holes: HoleList::new(),
            peer_at_depth: vec![None],
            blank_at_depth: vec![false],
            headed_at_depth: vec![false],
            barren: BarrenCache::new(),
            tape,
            emitted_defs: Vec::new(),
            unresolved_defs: Vec::new(),
            folded_cross_prior: None,
            sink: ClaimSink::default(),
            queued_hosts: Vec::new(),
            settled_cross_prose: Vec::new(),
            settled_mid_hosts: Vec::new(),
            mid_host_slots: Vec::new(),
            out_mid_ops: Vec::new(),
            resume_pos: piece_bounds.start,
            cross_prose_end: 0,
            front_prose_slot: None,
            next_def_ord: 0,
            next_mid_seq: 0,
        }
    }

    /// Seeds open container frames, per-depth peer/blank/header flags, active leaf,
    /// and any intra-line continuation operations inherited from the preceding piece.
    pub fn resume_from_exit(&mut self, exit: &BlockExitState) {
        self.resume_from(&exit.containers, exit.leaf, exit.top_peer);
        if !exit.peers_at_depth.is_empty() {
            self.peer_at_depth.clear();
            for &peer_opt in &exit.peers_at_depth {
                self.peer_at_depth.push(peer_opt.map(|state| PeerSlot {
                    state,
                    handle: None,
                }));
            }
            if self.peer_at_depth.len() <= self.stack.len() {
                self.peer_at_depth.resize(self.stack.len() + 1, None);
            }
        }
        if !exit.blanks_at_depth.is_empty() {
            self.blank_at_depth.clone_from(&exit.blanks_at_depth);
            if self.blank_at_depth.len() <= self.stack.len() {
                self.blank_at_depth.resize(self.stack.len() + 1, false);
            }
        }
        if !exit.headed_at_depth.is_empty() {
            self.headed_at_depth.clone_from(&exit.headed_at_depth);
            if self.headed_at_depth.len() <= self.stack.len() {
                self.headed_at_depth.resize(self.stack.len() + 1, false);
            }
        }
        if let Some(ref held) = exit.held_prose {
            self.prose_lines.clone_from(&held.lines);
            self.prose_holes.clone_from(&held.holes);
            self.active_leaf = Some(ActiveLeaf {
                state: held.state,
                flow: FlowKind::Prose,
                handle: None,
                start: held.start,
                from_prior_piece: true,
            });
        }
        self.resume_pos = exit.resume_pos.max(self.piece_bounds.start);
        self.cross_prose_end = exit.cross_prose_end;
        if exit.cross_prose_end > self.piece_bounds.start {
            self.front_prose_slot = Some(self.tape.reserve_host());
        }
        if !exit.mid_ops.is_empty() {
            self.emit_mid_ops(&exit.mid_ops);
        }
    }

    /// Seeds open container frames and an optional active leaf inherited from the preceding piece.
    pub fn resume_from(
        &mut self,
        containers: &[(ElemState, FlowKind)],
        leaf: Option<(ElemState, FlowKind)>,
        prior_peer: Option<ElemState>,
    ) {
        self.stack.clear();
        self.stack_flows.clear();
        self.stack_handles.clear();
        for &(state, flow) in containers {
            self.stack.push(state);
            self.stack_flows.push(flow);
            self.stack_handles.push(None);
        }
        self.peer_at_depth.resize(self.stack.len() + 1, None);
        self.blank_at_depth.resize(self.stack.len() + 1, false);
        self.headed_at_depth.resize(self.stack.len() + 1, false);
        if let Some(peer) = prior_peer {
            self.peer_at_depth[self.stack.len()] = Some(PeerSlot {
                state: peer,
                handle: None,
            });
        }
        if let Some((state, flow)) = leaf {
            self.active_leaf = Some(ActiveLeaf {
                state,
                flow,
                handle: None,
                start: self.piece_bounds.start,
                from_prior_piece: true,
            });
        }
    }

    fn emit_mid_ops(&mut self, ops: &[MidTapeOp]) {
        let b_lo = self.piece_bounds.start;
        let b_hi = self.piece_bounds.end;
        let doc_len = self.text.len_bytes();
        let mut local_enters: Vec<(usize, RuleId, Option<OpenTapeHandle>)> = Vec::new();

        for op in ops {
            match op {
                MidTapeOp::Enter {
                    start,
                    state,
                    aux_text,
                    aux_attrs,
                    folded,
                } => {
                    let owns_enter =
                        *start >= b_lo && (*start < b_hi || (*start == b_hi && b_hi == doc_len));
                    if owns_enter {
                        let old_aux = state.aux;
                        let mut local_state = *state;
                        if let Some(ref txt) = aux_text {
                            local_state.aux = self.tape.push_text(txt.clone());
                        } else if let Some(ref at) = aux_attrs {
                            local_state.aux = (1u32 << 31) | self.tape.push_attrs(at.clone());
                        }
                        if old_aux != NONE_LINK && local_state.aux != old_aux {
                            self.rebind_inherited_aux(local_state.rule, old_aux, local_state.aux);
                        }
                        let h = if *folded {
                            self.tape.enter_folded(*start, local_state)
                        } else {
                            self.tape.enter(*start, local_state)
                        };
                        local_enters.push((*start, local_state.rule, Some(h)));
                    } else if *start >= b_hi {
                        self.out_mid_ops.push(op.clone());
                    }
                }
                MidTapeOp::Exit {
                    open_at,
                    end,
                    rule,
                    folded_state,
                    folded_text,
                    folded_attrs,
                } => {
                    let in_this_piece = (*end > *open_at && *end > b_lo && *end <= b_hi)
                        || (*end == *open_at
                            && *end >= b_lo
                            && (*end < b_hi || (*end == b_hi && b_hi == doc_len)));
                    if in_this_piece {
                        let mut matched_handle = None;
                        if let Some(pos) = local_enters
                            .iter()
                            .rposition(|(s, r, _)| *s == *open_at && *r == *rule)
                        {
                            matched_handle = local_enters.remove(pos).2;
                        }
                        if let Some(mut fst) = *folded_state {
                            if let Some(ref txt) = folded_text {
                                fst.aux = self.tape.push_text(txt.clone());
                            } else if let Some(ref at) = folded_attrs {
                                fst.aux = (1u32 << 31) | self.tape.push_attrs(at.clone());
                            }
                            self.tape.exit_folded(*end, fst);
                        } else {
                            self.tape.exit(matched_handle, *end, *rule);
                        }
                    } else if *end > b_hi || (*end == *open_at && *end >= b_hi) {
                        self.out_mid_ops.push(op.clone());
                    }
                }
                MidTapeOp::Leaf {
                    bounds,
                    tag,
                    flag,
                    rule_or_depth,
                    text,
                } => {
                    let is_zero_dec =
                        text.is_some() && *tag == RecTag::CONTENT && bounds.start == bounds.end;
                    if is_zero_dec {
                        let owns_zero = bounds.start >= b_lo
                            && (bounds.start < b_hi || (bounds.start == b_hi && b_hi == doc_len));
                        if owns_zero {
                            let slot = text
                                .as_ref()
                                .map_or(NONE_LINK, |t| self.tape.push_text(t.clone()));
                            self.tape
                                .push_leaf(*bounds, *tag, *flag, *rule_or_depth, slot);
                        } else if bounds.start >= b_hi {
                            self.out_mid_ops.push(op.clone());
                        }
                    } else {
                        let s = bounds.start.max(b_lo);
                        let e = bounds.end.min(b_hi);
                        if s < e {
                            let clamped = Bounds::new(s, e);
                            if text.is_some() && bounds.start < b_lo {
                                self.tape.push_leaf(clamped, RecTag::SPACE, 2, 0, NONE_LINK);
                            } else {
                                let slot = text
                                    .as_ref()
                                    .map_or(NONE_LINK, |t| self.tape.push_text(t.clone()));
                                let mut f = *flag;
                                if bounds.start < b_lo
                                    && (tag.as_delimiter().is_some() || *tag == RecTag::SPACE)
                                {
                                    f |= SPLIT_CONT_LEAF;
                                }
                                self.tape.push_leaf(clamped, *tag, f, *rule_or_depth, slot);
                            }
                        }
                        if bounds.end > b_hi {
                            self.out_mid_ops.push(op.clone());
                        }
                    }
                }
                MidTapeOp::Host { id, bounds } => {
                    let s = bounds.start.max(b_lo);
                    let e = bounds.end.min(b_hi);
                    let owns_zero_host = bounds.start == bounds.end
                        && bounds.start >= b_lo
                        && (bounds.start < b_hi || (bounds.start == b_hi && b_hi == doc_len));
                    if s < e || owns_zero_host {
                        let slot = self.tape.reserve_host();
                        self.mid_host_slots.push((*id, slot));
                    }
                    if bounds.end > b_hi {
                        self.out_mid_ops.push(op.clone());
                    }
                }
            }
        }
    }

    fn rebind_inherited_aux(&mut self, rule: RuleId, old_aux: u32, new_aux: u32) {
        for st in &mut self.stack {
            if st.rule == rule && st.aux == old_aux {
                st.aux = new_aux;
            }
        }
        if let Some(ref mut leaf) = self.active_leaf {
            if leaf.state.rule == rule && leaf.state.aux == old_aux {
                leaf.state.aux = new_aux;
            }
        }
        for slot in self.peer_at_depth.iter_mut().flatten() {
            if slot.state.rule == rule && slot.state.aux == old_aux {
                slot.state.aux = new_aux;
            }
        }
    }

    fn side_meta_of(&self, state: ElemState) -> (Option<Box<str>>, Option<Attributes>) {
        if state.aux == NONE_LINK {
            return (None, None);
        }
        if (state.aux & (1u32 << 31)) != 0 {
            let idx = state.aux & 0x7FFF_FFFF;
            (None, self.tape.attr_at(idx).cloned())
        } else {
            (self.tape.text_at(state.aux).map(Into::into), None)
        }
    }

    fn tape_enter(
        &mut self,
        start: usize,
        state: ElemState,
        folded: bool,
    ) -> Option<OpenTapeHandle> {
        let b_hi = self.piece_bounds.end;
        let doc_len = self.text.len_bytes();
        if start < b_hi || (start == b_hi && b_hi == doc_len) {
            Some(if folded {
                self.tape.enter_folded(start, state)
            } else {
                self.tape.enter(start, state)
            })
        } else {
            let (aux_text, aux_attrs) = self.side_meta_of(state);
            self.out_mid_ops.push(MidTapeOp::Enter {
                start,
                state,
                aux_text,
                aux_attrs,
                folded,
            });
            None
        }
    }

    fn tape_exit(
        &mut self,
        handle: Option<OpenTapeHandle>,
        open_at_hint: usize,
        end: usize,
        rule: RuleId,
        folded_state: Option<ElemState>,
    ) {
        let open_at = handle.map_or(open_at_hint, |h| self.tape.enter_start(h));
        let b_hi = self.piece_bounds.end;
        let doc_len = self.text.len_bytes();
        let in_this_piece = end < b_hi || (end == b_hi && (end > open_at || b_hi == doc_len));
        if in_this_piece {
            if let Some(fst) = folded_state {
                self.tape.exit_folded(end, fst);
            } else {
                self.tape.exit(handle, end, rule);
            }
        } else {
            let (folded_text, folded_attrs) =
                folded_state.map_or((None, None), |st| self.side_meta_of(st));
            self.out_mid_ops.push(MidTapeOp::Exit {
                open_at,
                end,
                rule,
                folded_state,
                folded_text,
                folded_attrs,
            });
        }
    }

    fn tape_push_leaf(
        &mut self,
        bounds: Bounds,
        tag: RecTag,
        flag: u8,
        rule_or_depth: u16,
        text_slot: u32,
    ) -> Option<u32> {
        let b_lo = self.piece_bounds.start;
        let b_hi = self.piece_bounds.end;
        let doc_len = self.text.len_bytes();
        let is_zero_dec =
            text_slot != NONE_LINK && tag == RecTag::CONTENT && bounds.start == bounds.end;

        if is_zero_dec {
            if bounds.start >= b_lo
                && (bounds.start < b_hi || (bounds.start == b_hi && b_hi == doc_len))
            {
                return self
                    .tape
                    .push_leaf(bounds, tag, flag, rule_or_depth, text_slot);
            }
            if bounds.start >= b_hi {
                let text = self.tape.text_at(text_slot).map(Into::into);
                self.out_mid_ops.push(MidTapeOp::Leaf {
                    bounds,
                    tag,
                    flag,
                    rule_or_depth,
                    text,
                });
            }
            return None;
        }

        let mut local_idx = None;
        if bounds.start < b_hi && bounds.end > b_lo {
            let clamped = Bounds::new(bounds.start.max(b_lo), bounds.end.min(b_hi));
            if text_slot != NONE_LINK && bounds.start < b_lo {
                let _ = self.tape.push_leaf(clamped, RecTag::SPACE, 2, 0, NONE_LINK);
            } else {
                let mut f = flag;
                if bounds.start < b_lo && (tag.as_delimiter().is_some() || tag == RecTag::SPACE) {
                    f |= SPLIT_CONT_LEAF;
                }
                local_idx = self
                    .tape
                    .push_leaf(clamped, tag, f, rule_or_depth, text_slot);
            }
        }
        if bounds.end > b_hi {
            let text = (text_slot != NONE_LINK)
                .then(|| self.tape.text_at(text_slot).map(Into::into))
                .flatten();
            self.out_mid_ops.push(MidTapeOp::Leaf {
                bounds,
                tag,
                flag,
                rule_or_depth,
                text,
            });
        }
        local_idx
    }

    fn schedule_host(&mut self, span: HostSpan, holes: HoleList) {
        let b_lo = self.piece_bounds.start;
        let b_hi = self.piece_bounds.end;
        if span.bounds.start >= b_lo && span.bounds.end <= b_hi {
            let host_id = self.tape.reserve_host();
            self.queued_hosts.push((host_id, span, holes));
            return;
        }
        let id = (self.piece_owner.0 << 32) | u64::from(self.next_mid_seq);
        self.next_mid_seq += 1;
        if span.bounds.start < b_hi && span.bounds.end > b_lo {
            let slot = self.tape.reserve_host();
            self.mid_host_slots.push((id, slot));
        }
        if span.bounds.end > b_hi {
            self.out_mid_ops.push(MidTapeOp::Host {
                id,
                bounds: span.bounds,
            });
        }
        self.settled_mid_hosts.push(MidHost { id, span, holes });
    }

    #[inline]
    fn active_flow(&self) -> Option<FlowKind> {
        self.active_leaf.as_ref().map(|leaf| leaf.flow)
    }

    #[inline]
    fn prior_peer_at(&self, depth: usize) -> Option<ElemState> {
        self.peer_at_depth
            .get(depth)
            .and_then(|slot| slot.map(|p| p.state))
    }

    #[inline]
    fn blank_before_at(&self, depth: usize) -> bool {
        self.blank_at_depth.get(depth).copied().unwrap_or(false)
    }

    #[inline]
    fn headed_before_at(&self, depth: usize) -> bool {
        self.headed_at_depth.get(depth).copied().unwrap_or(false)
    }

    fn ensure_depth_slots(&mut self, depth: usize) {
        if self.peer_at_depth.len() <= depth {
            self.peer_at_depth.resize(depth + 1, None);
        }
        if self.blank_at_depth.len() <= depth {
            self.blank_at_depth.resize(depth + 1, false);
        }
        if self.headed_at_depth.len() <= depth {
            self.headed_at_depth.resize(depth + 1, false);
        }
    }

    /// Runs [`Self::step_line`] across full logical lines starting inside `self.piece_bounds`,
    /// recording partitioned continuation operations when the final line crosses `self.piece_bounds.end`.
    pub fn step_piece_lines(&mut self) {
        let mut pos = self.resume_pos.max(self.piece_bounds.start);
        if pos >= self.piece_bounds.end {
            return;
        }
        let doc_len = self.text.len_bytes();
        while pos < self.piece_bounds.end {
            let next = self.text.next_line_end(pos).min(doc_len).max(pos);
            if next == pos {
                break;
            }
            self.step_line(Bounds::new(pos, next));
            pos = next;
        }
        self.resume_pos = pos;
    }

    /// Exact 6-step line scheduler protocol (`§2.2.3`) with zero construct-specific exceptions.
    #[allow(clippy::cast_possible_truncation)]
    pub fn step_line(&mut self, line: Bounds) {
        let mut cur = self.text.cursor_in(line);
        let mut col = 1usize;
        let mut virt_spaces = 0u8;

        // 0. Document-start envelope phase (`Phase::Envelope` at byte 0).
        if line.start == 0
            && self.stack.is_empty()
            && self.active_leaf.is_none()
            && self.probe_envelope(&mut cur, line)
        {
            return;
        }

        let prev_end = strip_line_break_end(self.text, Bounds::new(0, line.start));
        let mut matched_depth = 0usize;
        let mut ws_cache: Option<(usize, usize)> = None;
        let mut line_holes = HoleList::new();
        let mut held_prefixes: Vec<(u16, Bounds)> = Vec::new();
        let mut deferred_close: Option<(usize, usize, usize, ElemState, ClaimSink)> = None;

        // 1. Existing container prefix continuation & intermediate fence closers (`0..stack.len()`).
        while matched_depth < self.stack.len() {
            let frame = self.stack[matched_depth];
            let prefix_start = cur.pos();
            let mut next_virt = 0u8;
            match self.call_cont(
                &mut cur,
                line,
                (col, virt_spaces),
                (matched_depth, frame),
                &mut ws_cache,
                &mut next_virt,
            ) {
                ContOutcome::Continue { next_pos, state } => {
                    col = advance_col_in(
                        self.text,
                        prefix_start,
                        next_pos,
                        col,
                        virt_spaces,
                        next_virt,
                    );
                    virt_spaces = next_virt;
                    if prefix_start < next_pos {
                        let p_bounds = Bounds::new(prefix_start, next_pos);
                        held_prefixes.push((matched_depth as u16, p_bounds));
                        line_holes.push_merged(p_bounds);
                    }
                    self.commit_sink_side();
                    cur.advance_to(next_pos);
                    self.stack[matched_depth] = state;
                    if let Some(Some(handle)) = self.stack_handles.get(matched_depth).copied() {
                        self.tape.update_local_state(handle, state);
                    }
                    matched_depth += 1;
                }
                ContOutcome::Close { next_pos, state } => {
                    let close_at = cur.pos();
                    let claimed = core::mem::take(&mut self.sink);
                    deferred_close = Some((matched_depth, close_at, next_pos, state, claimed));
                    matched_depth += 1;
                }
                ContOutcome::End { read_to } => {
                    self.sink.clear();
                    self.tape.note_read(read_to);
                    break;
                }
            }
        }

        // 2. New container piercing (`Phase::Container`) & deepest-continued closer settlement,
        //    unless all existing prefixes matched and a concrete `RawLeaf` owns the interior lines.
        let concrete_raw = matched_depth == self.stack.len()
            && matches!(
                self.active_flow(),
                Some(FlowKind::RawLeaf { concrete: true, .. })
            );
        if !concrete_raw {
            if let Some((close_depth, close_at, next_pos, state, claimed)) = deferred_close {
                if close_depth + 1 == matched_depth {
                    self.close_active_leaf(prev_end);
                    self.close_containers_from(close_depth + 1, prev_end);
                    self.flush_prefixes(&mut held_prefixes);
                    if !claimed.events.is_empty() {
                        self.commit_claimed_events(claimed, HoleSlice::NONE);
                    } else if close_at < next_pos {
                        let _ = self.tape_push_leaf(
                            Bounds::new(close_at, next_pos),
                            RecTag::delimiter(MarkRole::Close, MarkState::Paired),
                            0,
                            state.rule.0,
                            NONE_LINK,
                        );
                    }
                    cur.advance_to(next_pos);
                    self.stack[close_depth] = state;
                    if let Some(Some(handle)) = self.stack_handles.get(close_depth).copied() {
                        self.tape.update_local_state(handle, state);
                    }
                    self.close_containers_from(close_depth, next_pos);
                    self.peer_at_depth.truncate(close_depth + 1);
                    self.blank_at_depth.truncate(close_depth + 1);
                    self.headed_at_depth.truncate(close_depth + 1);
                    return;
                }
            }
        }

        let mut pierced = false;
        if !concrete_raw {
            let prose_open = matches!(self.active_flow(), Some(FlowKind::Prose));
            while let Some((open_start, next_pos, next_virt, state, flow, claimed)) = self
                .probe_open_container(
                    &mut cur,
                    line,
                    (col, virt_spaces),
                    matched_depth,
                    (
                        matched_depth == self.stack.len() && prose_open && !pierced,
                        pierced,
                    ),
                    &mut ws_cache,
                )
            {
                if !pierced {
                    self.close_active_leaf(prev_end);
                    self.close_containers_from(matched_depth, prev_end);
                    self.flush_prefixes(&mut held_prefixes);
                    pierced = true;
                }
                col = advance_col_in(self.text, open_start, next_pos, col, virt_spaces, next_virt);
                virt_spaces = next_virt;
                self.open_container(matched_depth, (open_start, next_pos), state, flow, claimed);
                cur.advance_to(next_pos);
                matched_depth += 1;
            }
        }

        // 3. Unmatched container teardown: neither non-prose leaves nor blank lines can
        //    continue lazily across missing container prefixes (`matched_depth < stack.len()`),
        //    except immediately after a `FlowKind::ContainerHeader` (`headed_open`).
        let full_depth = self.stack.len();
        let headed_open = self.active_flow().is_none()
            && !self.blank_before_at(full_depth)
            && self.headed_before_at(full_depth);
        let can_continue_prose = matches!(self.active_flow(), Some(FlowKind::Prose)) || headed_open;
        let blank_rest = is_blank_rest(cur);
        let mut is_lazy = !pierced && matched_depth < full_depth;
        if is_lazy && (blank_rest || !can_continue_prose) {
            self.close_active_leaf(prev_end);
            self.close_containers_from(matched_depth, prev_end);
            self.flush_prefixes(&mut held_prefixes);
            is_lazy = false;
        }

        // 4. Active non-prose multi-line leaf continuation (`RawLeaf` / `TableRows`) at full depth
        //    runs BEFORE generic blank-line closure.
        if !is_lazy
            && !pierced
            && self.step_active_non_prose_leaf(
                &mut cur,
                line,
                prev_end,
                (col, virt_spaces),
                matched_depth,
                &mut held_prefixes,
            )
        {
            return;
        }

        // 5. Generic BlankLine closure (including prefix-only lines reaching `line.end`).
        if is_blank_rest(cur) {
            if !pierced {
                self.close_active_leaf(prev_end);
            }
            self.flush_prefixes(&mut held_prefixes);
            if pierced {
                if cur.pos() < line.end {
                    let _ = self.tape_push_leaf(
                        Bounds::new(cur.pos(), line.end),
                        RecTag::SPACE,
                        1,
                        0,
                        NONE_LINK,
                    );
                }
            } else {
                self.note_blank_line_at(matched_depth, cur.pos(), line.end);
            }
            return;
        }

        // 6. FlowLeaf dispatch (`prior_peer` is `Some` iff `!is_lazy && !pierced`).
        let prose_open = matches!(self.active_flow(), Some(FlowKind::Prose));
        let prose_interrupt = prose_open || (is_lazy && headed_open);
        let prior_peer = (!is_lazy && !pierced)
            .then(|| self.prior_peer_at(matched_depth))
            .flatten();
        let flow_start = cur.pos();

        match self.dispatch_flow_leaf(
            &mut cur,
            line,
            (col, virt_spaces),
            matched_depth,
            (prose_interrupt, pierced, is_lazy),
            prior_peer,
        ) {
            FlowPick::Claim { rule, .. } if prose_open && self.table.is_prose_fallback(rule) => {
                self.sink.clear();
                self.append_prose_line(flow_start, line.end, line_holes.as_slice());
            }
            FlowPick::Claim {
                rule,
                next_pos,
                state,
                flow,
            } if is_lazy && headed_open && self.table.is_prose_fallback(rule) => {
                let claimed = core::mem::take(&mut self.sink);
                self.flush_prefixes(&mut held_prefixes);
                self.commit_flow_claim(
                    self.stack.len(),
                    (flow_start, next_pos, line.end),
                    state,
                    flow,
                    claimed,
                    HoleSlice::NONE,
                );
            }
            FlowPick::Claim {
                next_pos,
                state,
                flow,
                ..
            } => {
                let claimed = core::mem::take(&mut self.sink);
                self.close_active_leaf(prev_end);
                let claim_depth = if is_lazy && flow == FlowKind::TableRows {
                    self.stack.len()
                } else {
                    if is_lazy {
                        self.close_containers_from(matched_depth, prev_end);
                    }
                    matched_depth
                };
                self.flush_prefixes(&mut held_prefixes);
                self.commit_flow_claim(
                    claim_depth,
                    (flow_start, next_pos, line.end),
                    state,
                    flow,
                    claimed,
                    line_holes.as_slice(),
                );
            }
            FlowPick::FoldPrior {
                next_pos,
                updated_prior,
                close_prior,
                prose_end,
            } => {
                debug_assert!(!is_lazy && !pierced && prior_peer.is_some());
                let claimed = core::mem::take(&mut self.sink);
                self.commit_fold_prior(
                    matched_depth,
                    (flow_start, next_pos, line.end),
                    updated_prior,
                    (close_prior, prose_end),
                    claimed,
                    &mut held_prefixes,
                );
            }
            FlowPick::None => {
                self.close_active_leaf(prev_end);
                if is_lazy {
                    self.close_containers_from(matched_depth, prev_end);
                }
                self.flush_prefixes(&mut held_prefixes);
                let _ = self.tape_push_leaf(
                    Bounds::new(flow_start, line.end),
                    RecTag::CONTENT,
                    0,
                    0,
                    NONE_LINK,
                );
            }
        }
    }

    /// Closes blocks at EOF (if `at_doc_end`), finalizing all block-level [`DefRecord`]s
    /// and exit block states before inline host execution.
    pub fn finish_blocks(&mut self, at_doc_end: bool) {
        if at_doc_end {
            let end = self.piece_bounds.end;
            self.close_active_leaf(end);
            self.close_containers_from(0, end);
        }
    }

    /// Block-contributed definitions emitted during [`Self::step_piece_lines`] and [`Self::finish_blocks`].
    pub fn emitted_defs(&self) -> &[DefRecord] {
        &self.emitted_defs
    }

    /// Drains any cross-piece prose constructs that settled inside this piece.
    pub fn take_settled_cross_prose(&mut self) -> Vec<SettledProse> {
        core::mem::take(&mut self.settled_cross_prose)
    }

    /// Drains any inline hosts scheduled on straddling lines crossing `self.piece_bounds.end`.
    pub fn take_settled_mid_hosts(&mut self) -> Vec<MidHost> {
        core::mem::take(&mut self.settled_mid_hosts)
    }

    /// Returns the reserved local host slot for `mid_host_id`, if this piece overlaps that host.
    pub fn mid_host_slot(&self, mid_host_id: u64) -> Option<u32> {
        self.mid_host_slots
            .iter()
            .find_map(|&(id, slot)| (id == mid_host_id).then_some(slot))
    }

    /// Commits this piece's partitioned slice of a straddling-line [`MidHost`].
    pub fn emit_mid_host_slice(
        &mut self,
        host: &MidHost,
        inline_out: &InlineHostOut,
        slot: u32,
        record_unresolved: bool,
    ) {
        self.tape.note_read(inline_out.max_read_to);
        if record_unresolved {
            self.unresolved_defs
                .extend(inline_out.unresolved_defs.iter().cloned());
        }
        self.tape.set_active_host(Some(slot));
        self.commit_partitioned_inline_out(inline_out, host.holes.as_slice());
        self.tape.set_active_host(None);
    }

    /// Exit container stack, active leaf, per-depth peers/blanks/headers, carried open prose,
    /// and straddling-line continuation ops after [`Self::finish_blocks`].
    pub fn block_exit_state(&self) -> BlockExitState {
        let containers: Vec<(ElemState, FlowKind)> = self
            .stack
            .iter()
            .copied()
            .zip(self.stack_flows.iter().copied())
            .collect();
        let leaf = self
            .active_leaf
            .as_ref()
            .map(|active| (active.state, active.flow));
        let top_peer = self.prior_peer_at(self.stack.len());
        let max_depth = self.stack.len();
        let mut peers_at_depth = Vec::with_capacity(max_depth + 1);
        let mut blanks_at_depth = Vec::with_capacity(max_depth + 1);
        let mut headed_at_depth = Vec::with_capacity(max_depth + 1);
        for d in 0..=max_depth {
            peers_at_depth.push(self.prior_peer_at(d));
            blanks_at_depth.push(self.blank_before_at(d));
            headed_at_depth.push(self.headed_before_at(d));
        }
        let held_prose = self
            .active_leaf
            .as_ref()
            .filter(|active| active.flow == FlowKind::Prose && !self.prose_lines.is_empty())
            .map(|active| HeldProse {
                state: active.state,
                start: self.prose_lines[0].start,
                lines: self.prose_lines.clone(),
                holes: self.prose_holes.clone(),
            });
        BlockExitState {
            containers,
            leaf,
            top_peer,
            peers_at_depth,
            blanks_at_depth,
            headed_at_depth,
            held_prose,
            resume_pos: self.resume_pos,
            cross_prose_end: self.cross_prose_end,
            mid_ops: self.out_mid_ops.clone(),
        }
    }

    /// Runs all queued inline hosts using `defs` and seals the partitioned `(Box<[TapeRec]>, TapeAux)`.
    pub fn finish_inlines(
        self,
        defs: DefLookup<'_>,
        ahead_opt: Option<SpanAhead<'_>>,
    ) -> KernelPieceOut {
        self.finish_inlines_with_cuts(defs, ahead_opt, None)
    }

    /// Runs all queued inline hosts across optional forced UTF-8 `cuts_opt` via [`SliceAhead`]
    /// and seals the partitioned `(Box<[TapeRec]>, TapeAux)`.
    pub fn finish_inlines_with_cuts(
        mut self,
        defs: DefLookup<'_>,
        ahead_opt: Option<SpanAhead<'_>>,
        cuts_opt: Option<&[usize]>,
    ) -> KernelPieceOut {
        let hosts = core::mem::take(&mut self.queued_hosts);
        for (host_id, host_span, holes) in hosts {
            self.barren.clear();
            let mut inline_out: InlineHostOut = run_inline_host_with_cuts(
                self.text,
                self.table,
                self.piece_owner,
                (host_span.bounds, host_span.host_delim, holes.as_slice()),
                defs,
                (ahead_opt, cuts_opt),
                &mut self.barren,
            );
            self.tape.note_read(inline_out.max_read_to);
            self.unresolved_defs.append(&mut inline_out.unresolved_defs);
            self.tape.set_active_host(Some(host_id));
            self.commit_inline_out(inline_out, holes.as_slice());
            self.tape.set_active_host(None);
        }

        let exit_containers: Vec<(ElemState, FlowKind)> = self
            .stack
            .iter()
            .copied()
            .zip(self.stack_flows.iter().copied())
            .collect();
        let exit_leaf = self.active_leaf.map(|leaf| (leaf.state, leaf.flow));
        let (tape, aux, max_read_to) = self.tape.seal_partitioned(self.text);

        KernelPieceOut {
            tape,
            aux,
            defs: self.emitted_defs,
            unresolved_defs: self.unresolved_defs,
            exit_containers,
            exit_leaf,
            folded_cross_prior: self.folded_cross_prior,
            max_read_to,
        }
    }

    /// Finishes the piece (closing blocks/containers at EOF if `at_doc_end`), runs all
    /// scheduled inline hosts, and seals the partitioned `(Box<[TapeRec]>, TapeAux)`.
    pub fn finish_piece(
        mut self,
        at_doc_end: bool,
        ahead_opt: Option<SpanAhead<'_>>,
    ) -> KernelPieceOut {
        self.finish_blocks(at_doc_end);
        let defs = self.defs;
        self.finish_inlines(defs, ahead_opt)
    }

    fn probe_envelope(&mut self, cur: &mut RopeCursor<'a>, line: Bounds) -> bool {
        let Some(byte) = cur.peek() else {
            return false;
        };
        let (indent_cols, _) = scan_indent(*cur, 1);
        let (specs, cand_indices) = self.table.candidates_at(Phase::Envelope, byte);
        for &spec_idx in cand_indices {
            let spec = &specs[spec_idx as usize];
            let Some(hooks) = spec.block else {
                continue;
            };
            self.sink.clear();
            let outcome = {
                let mut probe = BlockProbe {
                    features: self.table.features_mask(),
                    table_opt: Some(self.table),
                    store: self.text,
                    cursor: *cur,
                    line_bounds: line,
                    indent_cols,
                    start_col: 1,
                    virt_spaces: 0,
                    out_virt_spaces: 0,
                    at_doc_start: true,
                    blank_before: false,
                    prose_open: false,
                    pierced: false,
                    active_flow: None,
                    prior_peer: None,
                    uncontinued_container: None,
                    containers: &[],
                    lazy_containers: &[],
                    holes: HoleSlice::NONE,
                    prose_lines: &[],
                    prose_holes: HoleSlice::NONE,
                    barren: &mut self.barren,
                    sink: &mut self.sink,
                };
                (hooks.open)(&mut probe)
            };
            match outcome {
                ProbeOutcome::Claim {
                    next_pos,
                    read_to,
                    state,
                    flow,
                } => {
                    self.tape.note_read(read_to);
                    let claimed = core::mem::take(&mut self.sink);
                    self.commit_flow_claim(
                        0,
                        (0, next_pos, line.end),
                        state,
                        flow,
                        claimed,
                        HoleSlice::NONE,
                    );
                    return true;
                }
                ProbeOutcome::FoldPrior { .. } => {}
                ProbeOutcome::Miss(miss) => {
                    if let Miss::Exhausted { read_to } = miss {
                        self.tape.note_read(read_to);
                    }
                }
            }
        }
        false
    }

    fn call_cont(
        &mut self,
        cur: &mut RopeCursor<'a>,
        line: Bounds,
        (col, virt_spaces): (usize, u8),
        (depth, frame): (usize, ElemState),
        ws_cache: &mut Option<(usize, usize)>,
        out_virt: &mut u8,
    ) -> ContOutcome {
        let Some(spec) = self.table.spec_of(frame.rule) else {
            return ContOutcome::End { read_to: cur.pos() };
        };
        let Some(hooks) = spec.block else {
            return ContOutcome::End { read_to: cur.pos() };
        };
        let Some(cont_fn) = hooks.cont else {
            return ContOutcome::End { read_to: cur.pos() };
        };
        let raw_indent = line_indent_at(*cur, col + usize::from(virt_spaces), ws_cache);
        let indent_cols = usize::from(virt_spaces) + raw_indent;
        let blank_before = self.blank_before_at(depth);
        let prose_open = matches!(self.active_flow(), Some(FlowKind::Prose));
        let active_flow = self.active_flow();
        self.sink.clear();
        let mut probe = BlockProbe {
            features: self.table.features_mask(),
            table_opt: Some(self.table),
            store: self.text,
            cursor: *cur,
            line_bounds: line,
            indent_cols,
            start_col: col,
            virt_spaces,
            out_virt_spaces: 0,
            at_doc_start: line.start == 0 && depth == 0,
            blank_before,
            prose_open,
            pierced: false,
            active_flow,
            prior_peer: None,
            uncontinued_container: None,
            containers: &self.stack[..depth],
            lazy_containers: &self.stack[..depth],
            holes: HoleSlice::NONE,
            prose_lines: &[],
            prose_holes: HoleSlice::NONE,
            barren: &mut self.barren,
            sink: &mut self.sink,
        };
        let res = cont_fn(&mut probe, frame);
        *out_virt = probe.out_virt_spaces;
        res
    }

    fn probe_open_container(
        &mut self,
        cur: &mut RopeCursor<'a>,
        line: Bounds,
        (col, virt_spaces): (usize, u8),
        depth: usize,
        (prose_open, pierced): (bool, bool),
        ws_cache: &mut Option<(usize, usize)>,
    ) -> Option<(usize, usize, u8, ElemState, FlowKind, ClaimSink)> {
        let byte = if virt_spaces > 0 { b' ' } else { cur.peek()? };
        let pos = cur.pos();
        let raw_indent = line_indent_at(*cur, col + usize::from(virt_spaces), ws_cache);
        let indent_cols = usize::from(virt_spaces) + raw_indent;
        let prior_peer = self.prior_peer_at(depth);
        let uncontinued_container = (!pierced).then(|| self.stack.get(depth).copied()).flatten();
        let blank_before = self.blank_before_at(depth);
        let active_flow = self.active_flow();

        let (specs, cand_indices) = self.table.candidates_at(Phase::Container, byte);
        for &spec_idx in cand_indices {
            let spec = &specs[spec_idx as usize];
            let Some(hooks) = spec.block else {
                continue;
            };
            if virt_spaces == 0 && uncontinued_container.is_none() && prior_peer.is_none() {
                if let Some((cached, _)) = self.barren.lookup(spec.id, pos) {
                    if let Miss::Exhausted { read_to } = cached {
                        self.tape.note_read(read_to);
                    }
                    continue;
                }
            }
            self.sink.clear();
            let next_virt;
            let outcome = {
                let mut probe = BlockProbe {
                    features: self.table.features_mask(),
                    table_opt: Some(self.table),
                    store: self.text,
                    cursor: *cur,
                    line_bounds: line,
                    indent_cols,
                    start_col: col,
                    virt_spaces,
                    out_virt_spaces: 0,
                    at_doc_start: line.start == 0 && depth == 0,
                    blank_before,
                    prose_open,
                    pierced,
                    active_flow,
                    prior_peer,
                    uncontinued_container,
                    containers: &self.stack[..depth],
                    lazy_containers: &self.stack[..depth],
                    holes: HoleSlice::NONE,
                    prose_lines: &[],
                    prose_holes: HoleSlice::NONE,
                    barren: &mut self.barren,
                    sink: &mut self.sink,
                };
                let out = (hooks.open)(&mut probe);
                next_virt = probe.out_virt_spaces;
                out
            };
            match outcome {
                ProbeOutcome::Claim {
                    next_pos,
                    read_to,
                    state,
                    flow,
                } => {
                    self.tape.note_read(read_to);
                    let claimed = core::mem::take(&mut self.sink);
                    return Some((pos, next_pos, next_virt, state, flow, claimed));
                }
                ProbeOutcome::FoldPrior { .. } => {}
                ProbeOutcome::Miss(miss) => {
                    if let Miss::Exhausted { read_to } = miss {
                        self.tape.note_read(read_to);
                    }
                    if virt_spaces == 0 && uncontinued_container.is_none() && prior_peer.is_none() {
                        self.barren.insert(spec.id, pos, miss, None);
                    }
                }
            }
        }
        None
    }

    fn step_active_non_prose_leaf(
        &mut self,
        cur: &mut RopeCursor<'a>,
        line: Bounds,
        prev_end: usize,
        (col, virt_spaces): (usize, u8),
        depth: usize,
        held_prefixes: &mut Vec<(u16, Bounds)>,
    ) -> bool {
        let Some(active) = self.active_leaf.clone() else {
            return false;
        };
        if matches!(
            active.flow,
            FlowKind::Prose | FlowKind::OneLine | FlowKind::ContainerHeader
        ) {
            return false;
        }
        let Some(spec) = self.table.spec_of(active.state.rule) else {
            return false;
        };
        let Some(hooks) = spec.block else {
            return false;
        };
        let Some(cont_fn) = hooks.cont else {
            self.close_active_leaf(prev_end);
            return false;
        };

        let (raw_indent, _) = scan_indent(*cur, col + usize::from(virt_spaces));
        let indent_cols = usize::from(virt_spaces) + raw_indent;
        let blank_before = self.blank_before_at(depth);
        self.sink.clear();
        let outcome = {
            let mut probe = BlockProbe {
                features: self.table.features_mask(),
                table_opt: Some(self.table),
                store: self.text,
                cursor: *cur,
                line_bounds: line,
                indent_cols,
                start_col: col,
                virt_spaces,
                out_virt_spaces: 0,
                at_doc_start: false,
                blank_before,
                prose_open: false,
                pierced: false,
                active_flow: Some(active.flow),
                prior_peer: None,
                uncontinued_container: None,
                containers: &self.stack[..depth],
                lazy_containers: &self.stack[..depth],
                holes: HoleSlice::NONE,
                prose_lines: &[],
                prose_holes: HoleSlice::NONE,
                barren: &mut self.barren,
                sink: &mut self.sink,
            };
            cont_fn(&mut probe, active.state)
        };

        match outcome {
            ContOutcome::Continue {
                next_pos,
                mut state,
            } => {
                self.flush_prefixes(held_prefixes);
                let mut claimed = core::mem::take(&mut self.sink);
                state = self.remap_state_side(state, Some(active.state.aux), &mut claimed);
                self.commit_claimed_events(claimed, HoleSlice::NONE);
                if cur.pos() < next_pos && next_pos <= line.end {
                    cur.advance_to(next_pos);
                }
                if let Some(leaf) = self.active_leaf.as_mut() {
                    leaf.state = state;
                    if let Some(handle) = leaf.handle {
                        self.tape.update_local_state(handle, state);
                    }
                }
                self.ensure_depth_slots(depth);
                self.peer_at_depth[depth] = Some(PeerSlot {
                    state,
                    handle: active.handle,
                });
                self.blank_at_depth[depth] = false;
                self.headed_at_depth[depth] = false;
                true
            }
            ContOutcome::Close {
                next_pos,
                mut state,
            } => {
                self.flush_prefixes(held_prefixes);
                let mut claimed = core::mem::take(&mut self.sink);
                state = self.remap_state_side(state, Some(active.state.aux), &mut claimed);
                self.commit_claimed_events(claimed, HoleSlice::NONE);
                if let Some(leaf) = self.active_leaf.as_mut() {
                    leaf.state = state;
                    if let Some(handle) = leaf.handle {
                        self.tape.update_local_state(handle, state);
                    }
                }
                cur.advance_to(next_pos);
                self.close_active_leaf(next_pos);
                self.ensure_depth_slots(depth);
                self.blank_at_depth[depth] = false;
                self.headed_at_depth[depth] = false;
                true
            }
            ContOutcome::End { read_to } => {
                self.sink.clear();
                self.tape.note_read(read_to);
                self.close_active_leaf(prev_end);
                false
            }
        }
    }

    fn dispatch_flow_leaf(
        &mut self,
        cur: &mut RopeCursor<'a>,
        line: Bounds,
        (col, virt_spaces): (usize, u8),
        depth: usize,
        (prose_open, pierced, is_lazy): (bool, bool, bool),
        prior_peer: Option<ElemState>,
    ) -> FlowPick {
        let byte = if virt_spaces > 0 {
            b' '
        } else {
            let Some(b) = cur.peek() else {
                return FlowPick::None;
            };
            b
        };
        let pos = cur.pos();
        let (raw_indent, _) = scan_indent(*cur, col + usize::from(virt_spaces));
        let indent_cols = usize::from(virt_spaces) + raw_indent;
        let blank_before = self.blank_before_at(depth);
        let active_flow = self.active_flow();
        let probe_containers = if is_lazy && prose_open {
            &self.stack[..]
        } else {
            &self.stack[..depth]
        };

        let (specs, cand_indices) = self.table.candidates_at(Phase::FlowLeaf, byte);
        for &spec_idx in cand_indices {
            let spec = &specs[spec_idx as usize];
            let Some(hooks) = spec.block else {
                continue;
            };
            if virt_spaces == 0 && !pierced && prior_peer.is_none() && !prose_open {
                if let Some((cached, _)) = self.barren.lookup(spec.id, pos) {
                    if let Miss::Exhausted { read_to } = cached {
                        self.tape.note_read(read_to);
                    }
                    continue;
                }
            }
            self.sink.clear();
            let outcome = {
                let mut probe = BlockProbe {
                    features: self.table.features_mask(),
                    table_opt: Some(self.table),
                    store: self.text,
                    cursor: *cur,
                    line_bounds: line,
                    indent_cols,
                    start_col: col,
                    virt_spaces,
                    out_virt_spaces: 0,
                    at_doc_start: line.start == 0 && depth == 0,
                    blank_before,
                    prose_open,
                    pierced,
                    active_flow,
                    prior_peer,
                    uncontinued_container: None,
                    containers: &self.stack[..depth],
                    lazy_containers: probe_containers,
                    holes: HoleSlice::NONE,
                    prose_lines: &self.prose_lines,
                    prose_holes: self.prose_holes.as_slice(),
                    barren: &mut self.barren,
                    sink: &mut self.sink,
                };
                (hooks.open)(&mut probe)
            };
            match outcome {
                ProbeOutcome::Claim {
                    next_pos,
                    read_to,
                    state,
                    flow,
                } => {
                    self.tape.note_read(read_to);
                    return FlowPick::Claim {
                        rule: state.rule,
                        next_pos,
                        state,
                        flow,
                    };
                }
                ProbeOutcome::FoldPrior {
                    next_pos,
                    read_to,
                    updated_prior,
                    close_prior,
                    prose_end,
                } => {
                    if prior_peer.is_some() {
                        self.tape.note_read(read_to);
                        return FlowPick::FoldPrior {
                            next_pos,
                            updated_prior,
                            close_prior,
                            prose_end,
                        };
                    }
                }
                ProbeOutcome::Miss(miss) => {
                    if let Miss::Exhausted { read_to } = miss {
                        self.tape.note_read(read_to);
                    }
                    if virt_spaces == 0 && !pierced && prior_peer.is_none() && !prose_open {
                        self.barren.insert(spec.id, pos, miss, None);
                    }
                }
            }
        }
        FlowPick::None
    }

    #[allow(clippy::cast_possible_truncation)]
    fn open_container(
        &mut self,
        depth: usize,
        (open_start, next_pos): (usize, usize),
        mut state: ElemState,
        flow: FlowKind,
        mut claimed: ClaimSink,
    ) {
        state = self.remap_state_side(state, None, &mut claimed);
        let handle = self.tape_enter(open_start, state, false);
        if claimed.events.is_empty() {
            if open_start < next_pos {
                let _ = self.tape_push_leaf(
                    Bounds::new(open_start, next_pos),
                    RecTag::PREFIX,
                    0,
                    depth as u16,
                    NONE_LINK,
                );
            }
            self.commit_claimed_defs(claimed);
        } else {
            self.commit_claimed_events(claimed, HoleSlice::NONE);
        }
        self.stack.push(state);
        self.stack_flows.push(flow);
        self.stack_handles.push(handle);
        self.ensure_depth_slots(depth + 1);
        self.peer_at_depth[depth + 1] = None;
        self.blank_at_depth[depth + 1] = false;
        self.headed_at_depth[depth + 1] = false;
        self.blank_at_depth[depth] = false;
        self.headed_at_depth[depth] = false;
    }

    fn close_containers_from(&mut self, from_depth: usize, end_pos: usize) {
        while self.stack.len() > from_depth {
            let depth = self.stack.len() - 1;
            let state = self.stack.pop().expect("non-vacant stack");
            let _ = self.stack_flows.pop();
            let handle = self.stack_handles.pop().flatten();
            if handle.is_some() {
                self.tape_exit(handle, self.piece_bounds.start, end_pos, state.rule, None);
            } else {
                self.tape_exit(None, 0, end_pos, state.rule, Some(state));
            }
            self.ensure_depth_slots(depth);
            self.peer_at_depth[depth] = Some(PeerSlot { state, handle });
            self.headed_at_depth[depth] = false;
        }
        self.peer_at_depth.truncate(from_depth + 1);
        self.blank_at_depth.truncate(from_depth + 1);
        self.headed_at_depth.truncate(from_depth + 1);
    }

    fn commit_flow_claim(
        &mut self,
        depth: usize,
        (flow_start, next_pos, line_end): (usize, usize, usize),
        mut state: ElemState,
        flow: FlowKind,
        mut claimed: ClaimSink,
        line_holes: HoleSlice<'_>,
    ) {
        self.ensure_depth_slots(depth);
        self.blank_at_depth[depth] = false;
        self.headed_at_depth[depth] = flow == FlowKind::ContainerHeader;

        if flow == FlowKind::Prose {
            state = self.remap_state_side(state, None, &mut claimed);
            self.commit_claimed_defs(claimed);
            self.prose_lines.clear();
            self.prose_holes.clear();
            self.prose_lines.push(Bounds::new(flow_start, line_end));
            let first = line_holes.partition_end_le(flow_start);
            for slot in &line_holes.spans()[first..] {
                let h = slot.bounds;
                self.prose_holes
                    .push_merged(Bounds::new(h.start.max(flow_start), h.end));
            }
            self.active_leaf = Some(ActiveLeaf {
                state,
                flow,
                handle: None,
                start: flow_start,
                from_prior_piece: false,
            });
            self.peer_at_depth[depth] = Some(PeerSlot {
                state,
                handle: None,
            });
            return;
        }

        state = self.remap_state_side(state, None, &mut claimed);
        let handle = self.tape_enter(flow_start, state, false);
        let mut post_holes = HoleList::new();
        let first = line_holes.partition_end_le(flow_start);
        for slot in &line_holes.spans()[first..] {
            let h = slot.bounds;
            post_holes.push_merged(Bounds::new(h.start.max(flow_start), h.end));
        }
        self.commit_claimed_events(claimed, post_holes.as_slice());

        match flow {
            FlowKind::OneLine | FlowKind::ContainerHeader => {
                let close_at = next_pos.max(flow_start).min(line_end);
                self.tape_exit(handle, flow_start, close_at, state.rule, None);
                self.peer_at_depth[depth] = Some(PeerSlot { state, handle });
            }
            FlowKind::RawLeaf { .. } | FlowKind::TableRows | FlowKind::Container { .. } => {
                self.active_leaf = Some(ActiveLeaf {
                    state,
                    flow,
                    handle,
                    start: flow_start,
                    from_prior_piece: false,
                });
                self.peer_at_depth[depth] = Some(PeerSlot { state, handle });
            }
            FlowKind::Prose => unreachable!("handled above"),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn commit_fold_prior(
        &mut self,
        depth: usize,
        (flow_start, next_pos, line_end): (usize, usize, usize),
        mut updated_prior: ElemState,
        (close_prior, folded_prose_end): (bool, Option<usize>),
        mut claimed: ClaimSink,
        held_prefixes: &mut Vec<(u16, Bounds)>,
    ) {
        self.ensure_depth_slots(depth);
        self.headed_at_depth[depth] = false;
        let prev_aux = self.prior_peer_at(depth).map(|p| p.aux);

        if matches!(self.active_flow(), Some(FlowKind::Prose)) {
            self.settle_front_content_defs(depth);
            if let Some(mut leaf) = self.active_leaf.take() {
                let end_at = next_pos.max(flow_start).min(line_end);
                let prose_start = self
                    .prose_lines
                    .first()
                    .map_or(leaf.start, |first| first.start);
                let default_end = self
                    .prose_lines
                    .last()
                    .map_or(flow_start, |last| strip_line_break_end(self.text, *last));
                let prose_end = folded_prose_end
                    .unwrap_or(default_end)
                    .max(prose_start)
                    .min(default_end);
                let all_holes = core::mem::take(&mut self.prose_holes);
                let (host_holes, tail_holes) = all_holes.split_at(prose_end);
                self.prose_lines.clear();

                if prose_start < self.piece_bounds.start {
                    self.drain_defs_into_emitted(&mut claimed.defs);
                    let local_slot = self.tape.reserve_host();
                    let fold_prefixes = core::mem::take(held_prefixes);
                    self.cross_prose_end = self.cross_prose_end.max(end_at);
                    self.settled_cross_prose.push(SettledProse {
                        local_slot,
                        enter_at: prose_start,
                        exit_at: end_at,
                        raw_state: updated_prior,
                        prev_aux,
                        claimed,
                        claimed_holes: HoleList::new(),
                        host_opt: (prose_start < prose_end)
                            .then(|| (Bounds::new(prose_start, prose_end), host_holes)),
                        tail_holes,
                        fold_prefixes,
                    });
                    leaf.state = updated_prior;
                    self.folded_cross_prior = Some(updated_prior);
                    if !close_prior {
                        self.active_leaf = Some(leaf);
                    }
                    self.peer_at_depth[depth] = Some(PeerSlot {
                        state: updated_prior,
                        handle: None,
                    });
                    self.blank_at_depth[depth] = false;
                    return;
                }

                updated_prior = self.remap_state_side(updated_prior, prev_aux, &mut claimed);
                leaf.state = updated_prior;
                let handle = self.tape_enter(prose_start, updated_prior, false);
                if prose_start < prose_end {
                    self.schedule_host(
                        HostSpan {
                            bounds: Bounds::new(prose_start, prose_end),
                            slot: 0,
                            host_delim: None,
                        },
                        host_holes,
                    );
                }
                self.emit_hole_bounds(tail_holes.as_slice());
                if !claimed.pre_events.is_empty() {
                    let pre_sink = ClaimSink {
                        pre_events: Vec::new(),
                        events: core::mem::take(&mut claimed.pre_events),
                        defs: Vec::new(),
                        texts: Vec::new(),
                        attrs: Vec::new(),
                    };
                    self.commit_claimed_events(pre_sink, HoleSlice::NONE);
                }
                self.flush_prefixes(held_prefixes);
                self.commit_claimed_events(claimed, HoleSlice::NONE);
                if close_prior {
                    self.tape_exit(handle, prose_start, end_at, updated_prior.rule, None);
                    self.peer_at_depth[depth] = Some(PeerSlot {
                        state: updated_prior,
                        handle,
                    });
                } else {
                    leaf.handle = handle;
                    self.active_leaf = Some(leaf);
                    self.peer_at_depth[depth] = Some(PeerSlot {
                        state: updated_prior,
                        handle,
                    });
                }
                self.blank_at_depth[depth] = false;
                return;
            }
        }

        updated_prior = self.remap_state_side(updated_prior, prev_aux, &mut claimed);
        let end_at = next_pos.max(flow_start).min(line_end);
        let reopened_handle = self
            .peer_at_depth
            .get(depth)
            .and_then(|slot| slot.and_then(|p| p.handle));
        if let Some(mut handle) = reopened_handle {
            handle.rule = updated_prior.rule;
            self.tape.reopen_for_fold(handle, updated_prior);
            self.flush_prefixes(held_prefixes);
            self.commit_claimed_events(claimed, HoleSlice::NONE);
            if close_prior {
                let open_at = self.tape.enter_start(handle);
                self.tape_exit(Some(handle), open_at, end_at, updated_prior.rule, None);
            }
            let keep_handle = (end_at <= self.piece_bounds.end).then_some(handle);
            self.peer_at_depth[depth] = Some(PeerSlot {
                state: updated_prior,
                handle: keep_handle,
            });
        } else {
            self.flush_prefixes(held_prefixes);
            if depth < self.peer_at_depth.len() && self.peer_at_depth[depth].is_some() {
                let _ = self.tape_enter(flow_start, updated_prior, true);
                self.commit_claimed_events(claimed, HoleSlice::NONE);
                if let Some(peer) = self.peer_at_depth[depth].as_mut() {
                    peer.state = updated_prior;
                }
                self.folded_cross_prior = Some(updated_prior);
                self.tape_exit(
                    None,
                    flow_start,
                    end_at,
                    updated_prior.rule,
                    Some(updated_prior),
                );
            } else {
                self.commit_claimed_events(claimed, HoleSlice::NONE);
            }
        }
        if close_prior && self.active_leaf.is_some() {
            self.close_active_leaf(end_at);
        }
        self.blank_at_depth[depth] = false;
    }

    fn append_prose_line(&mut self, start: usize, end: usize, line_holes: HoleSlice<'_>) {
        self.prose_lines.push(Bounds::new(start, end));
        self.prose_holes.extend_from_slice(line_holes);
    }

    fn settle_front_content_defs(&mut self, depth: usize) {
        let def_specs = self.table.rules_in(Phase::ContentDef);
        if def_specs.is_empty() || self.prose_lines.is_empty() {
            return;
        }
        let prose_end = self.prose_lines[self.prose_lines.len() - 1].end;
        let held_holes = core::mem::take(&mut self.prose_holes);
        let all_holes = held_holes.as_slice();
        let mut line_idx = 0usize;
        let mut hole_idx = 0usize;
        let mut hole_floor = 0usize;
        let mut settled_count = 0usize;

        while let Some(first_line) = self.prose_lines.get(line_idx).copied() {
            let span = Bounds::new(first_line.start, prose_end);
            let cur = self.text.cursor_in(span);
            let Some(byte) = cur.peek() else {
                break;
            };
            let (indent_cols, _) = scan_indent(cur, 1);
            let mut matched_end: Option<(usize, ElemState, ClaimSink)> = None;
            let active_holes = all_holes.subslice(hole_idx);

            for spec in def_specs {
                if !spec.starts.has(byte) {
                    continue;
                }
                let Some(hooks) = spec.block else {
                    continue;
                };
                self.sink.clear();
                let outcome = {
                    let mut probe = BlockProbe {
                        features: self.table.features_mask(),
                        table_opt: Some(self.table),
                        store: self.text,
                        cursor: cur,
                        line_bounds: span,
                        indent_cols,
                        start_col: 1,
                        virt_spaces: 0,
                        out_virt_spaces: 0,
                        at_doc_start: first_line.start == 0 && depth == 0,
                        blank_before: false,
                        prose_open: false,
                        pierced: false,
                        active_flow: None,
                        prior_peer: None,
                        uncontinued_container: None,
                        containers: &self.stack[..depth.min(self.stack.len())],
                        lazy_containers: &self.stack[..depth.min(self.stack.len())],
                        holes: active_holes,
                        prose_lines: &[],
                        prose_holes: HoleSlice::NONE,
                        barren: &mut self.barren,
                        sink: &mut self.sink,
                    };
                    (hooks.open)(&mut probe)
                };
                if let ProbeOutcome::Claim {
                    next_pos,
                    read_to,
                    state,
                    ..
                } = outcome
                {
                    self.tape.note_read(read_to);
                    matched_end = Some((next_pos, state, core::mem::take(&mut self.sink)));
                    break;
                }
            }

            let Some((def_end, mut def_state, mut claimed)) = matched_end else {
                break;
            };
            settled_count += 1;
            let close_pos = strip_line_break_end(self.text, Bounds::new(first_line.start, def_end));
            let def_holes = take_holes_before(all_holes, &mut hole_idx, &mut hole_floor, close_pos);

            while let Some(&front) = self.prose_lines.get(line_idx) {
                if front.end <= def_end {
                    line_idx += 1;
                } else if front.start < def_end {
                    self.prose_lines[line_idx].start = def_end;
                    break;
                } else {
                    break;
                }
            }
            let rem_tail_holes = if let Some(&next_front) = self.prose_lines.get(line_idx) {
                take_holes_before(all_holes, &mut hole_idx, &mut hole_floor, next_front.start)
            } else {
                take_holes_before(all_holes, &mut hole_idx, &mut hole_floor, usize::MAX)
            };

            if first_line.start < self.piece_bounds.start {
                self.drain_defs_into_emitted(&mut claimed.defs);
                let local_slot = self.tape.reserve_host();
                self.cross_prose_end = self.cross_prose_end.max(close_pos);
                self.settled_cross_prose.push(SettledProse {
                    local_slot,
                    enter_at: first_line.start,
                    exit_at: close_pos,
                    raw_state: def_state,
                    prev_aux: None,
                    claimed,
                    claimed_holes: def_holes,
                    host_opt: None,
                    tail_holes: rem_tail_holes,
                    fold_prefixes: Vec::new(),
                });
                self.ensure_depth_slots(depth);
                self.peer_at_depth[depth] = Some(PeerSlot {
                    state: def_state,
                    handle: None,
                });
                self.headed_at_depth[depth] = false;
            } else {
                def_state = self.remap_state_side(def_state, None, &mut claimed);
                let handle = self.tape_enter(first_line.start, def_state, false);
                self.commit_claimed_events(claimed, def_holes.as_slice());
                self.tape_exit(handle, first_line.start, close_pos, def_state.rule, None);
                self.emit_hole_bounds(rem_tail_holes.as_slice());
                self.ensure_depth_slots(depth);
                self.peer_at_depth[depth] = Some(PeerSlot {
                    state: def_state,
                    handle,
                });
                self.headed_at_depth[depth] = false;
            }
        }

        if settled_count == 0 {
            self.prose_holes = held_holes;
            return;
        }
        if line_idx > 0 {
            self.prose_lines.drain(..line_idx);
        }
        if self.prose_lines.is_empty() {
            self.prose_holes.clear();
            self.active_leaf = None;
        } else {
            self.prose_holes =
                take_holes_before(all_holes, &mut hole_idx, &mut hole_floor, usize::MAX);
            if let Some(leaf) = self.active_leaf.as_mut() {
                leaf.start = self.prose_lines[0].start;
                leaf.from_prior_piece = leaf.start < self.piece_bounds.start;
                let leaf_state = leaf.state;
                self.ensure_depth_slots(depth);
                self.peer_at_depth[depth] = Some(PeerSlot {
                    state: leaf_state,
                    handle: None,
                });
            }
        }
    }

    fn close_active_leaf(&mut self, end_pos: usize) {
        let depth = self.stack.len();
        if matches!(self.active_flow(), Some(FlowKind::Prose)) {
            self.settle_front_content_defs(depth);
        }
        let Some(leaf) = self.active_leaf.take() else {
            return;
        };
        if leaf.flow == FlowKind::Prose {
            if self.prose_lines.is_empty() {
                if leaf.from_prior_piece {
                    self.tape_exit(None, 0, end_pos, leaf.state.rule, None);
                    self.ensure_depth_slots(depth);
                    self.peer_at_depth[depth] = Some(PeerSlot {
                        state: leaf.state,
                        handle: None,
                    });
                    self.headed_at_depth[depth] = false;
                }
                return;
            }
            let start = self.prose_lines[0].start;
            let last_line = self.prose_lines[self.prose_lines.len() - 1];
            let clean_end = strip_line_break_end(self.text, last_line).min(end_pos);
            let mut tail_sink = ClaimSink::default();
            let mut host_end = clean_end;
            if self.table.is_prose_fallback(leaf.state.rule) {
                for spec in self.table.rules_in(Phase::FlowLeaf) {
                    let Some(peel_fn) = spec.block.and_then(|b| b.peel_prose_tail) else {
                        continue;
                    };
                    tail_sink.clear();
                    if let Some(trimmed_end) = peel_fn(
                        self.text,
                        &self.prose_lines,
                        self.prose_holes.as_slice(),
                        clean_end,
                        &mut tail_sink,
                    ) {
                        host_end = trimmed_end.max(start).min(clean_end);
                        break;
                    }
                    tail_sink.clear();
                }
            }

            let all_holes = core::mem::take(&mut self.prose_holes);
            let (host_holes, tail_holes) = all_holes.split_at(host_end);
            self.prose_lines.clear();

            if start < self.piece_bounds.start {
                self.drain_defs_into_emitted(&mut tail_sink.defs);
                let local_slot = self.tape.reserve_host();
                self.cross_prose_end = self.cross_prose_end.max(clean_end);
                self.settled_cross_prose.push(SettledProse {
                    local_slot,
                    enter_at: start,
                    exit_at: clean_end,
                    raw_state: leaf.state,
                    prev_aux: None,
                    claimed: tail_sink,
                    claimed_holes: HoleList::new(),
                    host_opt: (start < host_end)
                        .then(|| (Bounds::new(start, host_end), host_holes)),
                    tail_holes,
                    fold_prefixes: Vec::new(),
                });
                self.ensure_depth_slots(depth);
                self.peer_at_depth[depth] = Some(PeerSlot {
                    state: leaf.state,
                    handle: None,
                });
                self.headed_at_depth[depth] = false;
                return;
            }

            let handle = self.tape_enter(start, leaf.state, false);
            if start < host_end {
                self.schedule_host(
                    HostSpan {
                        bounds: Bounds::new(start, host_end),
                        slot: 0,
                        host_delim: None,
                    },
                    host_holes,
                );
            }
            self.emit_hole_bounds(tail_holes.as_slice());
            if !tail_sink.events.is_empty() || !tail_sink.pre_events.is_empty() {
                self.commit_claimed_events(tail_sink, HoleSlice::NONE);
            }
            self.tape_exit(handle, start, clean_end, leaf.state.rule, None);
            self.ensure_depth_slots(depth);
            self.peer_at_depth[depth] = Some(PeerSlot {
                state: leaf.state,
                handle,
            });
            self.headed_at_depth[depth] = false;
            return;
        }

        if leaf.handle.is_some() {
            self.tape_exit(leaf.handle, leaf.start, end_pos, leaf.state.rule, None);
        } else {
            self.tape_exit(None, 0, end_pos, leaf.state.rule, Some(leaf.state));
        }
        self.ensure_depth_slots(depth);
        self.peer_at_depth[depth] = Some(PeerSlot {
            state: leaf.state,
            handle: leaf.handle,
        });
        self.headed_at_depth[depth] = false;
    }

    fn note_blank_line_at(&mut self, depth: usize, from: usize, line_end: usize) {
        self.ensure_depth_slots(depth);
        self.blank_at_depth[depth] = true;
        self.headed_at_depth[depth] = false;
        let Some(blank_rule) = self.table.blank_line_rule() else {
            if from < line_end {
                let _ = self.tape_push_leaf(
                    Bounds::new(from, line_end),
                    RecTag::SPACE,
                    1,
                    0,
                    NONE_LINK,
                );
            }
            return;
        };
        let handle = self.tape_enter(
            from,
            ElemState {
                rule: blank_rule,
                ..ElemState::default()
            },
            false,
        );
        if from < line_end {
            let _ = self.tape_push_leaf(
                Bounds::new(from, line_end),
                RecTag::SPACE,
                1,
                blank_rule.0,
                NONE_LINK,
            );
        }
        self.tape_exit(handle, from, line_end, blank_rule, None);
    }

    #[allow(clippy::cast_possible_truncation)]
    fn remap_state_side(
        &mut self,
        mut state: ElemState,
        prev_aux: Option<u32>,
        sink: &mut ClaimSink,
    ) -> ElemState {
        let text_base = self.push_sink_texts(&mut sink.texts);
        let attr_base = self.push_sink_attrs(&mut sink.attrs);
        if state.aux != NONE_LINK && Some(state.aux) != prev_aux {
            if (state.aux & (1u32 << 31)) != 0 {
                let raw = state.aux & !(1u32 << 31);
                state.aux = (1u32 << 31) | (attr_base + raw);
            } else {
                state.aux += text_base;
            }
        }
        for ev in sink.pre_events.iter_mut().chain(sink.events.iter_mut()) {
            match ev {
                DraftEvent::Enter { state: st, .. } => {
                    if st.aux != NONE_LINK {
                        if (st.aux & (1u32 << 31)) != 0 {
                            let raw = st.aux & !(1u32 << 31);
                            st.aux = (1u32 << 31) | (attr_base + raw);
                        } else {
                            st.aux += text_base;
                        }
                    }
                }
                DraftEvent::Leaf { text_slot, .. } if *text_slot != NONE_LINK => {
                    *text_slot += text_base;
                }
                _ => {}
            }
        }
        state
    }

    fn push_sink_texts(&mut self, texts: &mut Vec<Box<str>>) -> u32 {
        let mut base = NONE_LINK;
        for item in texts.drain(..) {
            let slot = self.tape.push_text(item);
            if base == NONE_LINK {
                base = slot;
            }
        }
        if base == NONE_LINK {
            0
        } else {
            base
        }
    }

    fn push_sink_attrs(&mut self, attrs: &mut Vec<Attributes>) -> u32 {
        let mut base = NONE_LINK;
        for item in attrs.drain(..) {
            let slot = self.tape.push_attrs(item);
            if base == NONE_LINK {
                base = slot;
            }
        }
        if base == NONE_LINK {
            0
        } else {
            base
        }
    }

    fn commit_sink_side(&mut self) {
        let mut sink = core::mem::take(&mut self.sink);
        let _ = self.remap_state_side(ElemState::default(), None, &mut sink);
        self.commit_claimed_defs(sink);
    }

    fn commit_claimed_defs(&mut self, mut sink: ClaimSink) {
        self.drain_defs_into_emitted(&mut sink.defs);
    }

    fn drain_defs_into_emitted(&mut self, defs: &mut Vec<DefRecord>) {
        for mut def in defs.drain(..) {
            def.local_ord = self.next_def_ord;
            self.next_def_ord += 1;
            self.emitted_defs.push(def);
        }
    }

    fn flush_prefixes(&mut self, held: &mut Vec<(u16, Bounds)>) {
        for (depth, bounds) in held.drain(..) {
            let _ = self.tape_push_leaf(bounds, RecTag::PREFIX, 0, depth, NONE_LINK);
        }
    }

    fn emit_hole_bounds(&mut self, holes: HoleSlice<'_>) {
        for h in holes.iter_bounds() {
            let _ = self.tape_push_leaf(h, RecTag::PREFIX, 0, 0, NONE_LINK);
        }
    }

    /// Emits the slice of a settled cross-piece prose construct `sp` overlapping `self.piece_bounds`.
    ///
    /// `piece_rel` is `Ordering::Less` for pieces preceding the piece where `sp` settled,
    /// `Ordering::Equal` for the piece where `sp` settled, and `Ordering::Greater` for subsequent
    /// pieces covered by a straddling settlement line.
    pub fn emit_settled_prose_slice(
        &mut self,
        sp: &SettledProse,
        inline_out_opt: Option<&InlineHostOut>,
        piece_rel: core::cmp::Ordering,
    ) {
        if let Some(inline_out) = inline_out_opt {
            if piece_rel == core::cmp::Ordering::Equal {
                self.tape.note_read(inline_out.max_read_to);
                self.unresolved_defs
                    .extend(inline_out.unresolved_defs.iter().cloned());
            }
        }

        let b_lo = self.piece_bounds.start;
        let b_hi = self.piece_bounds.end;
        let overlaps = (sp.enter_at >= b_lo && sp.enter_at < b_hi)
            || (sp.exit_at > b_lo && sp.exit_at <= b_hi)
            || (sp.enter_at < b_lo && sp.exit_at > b_hi);
        if !overlaps {
            return;
        }

        match piece_rel {
            core::cmp::Ordering::Less => self.tape.set_active_host(None),
            core::cmp::Ordering::Equal => self.tape.set_active_host(Some(sp.local_slot)),
            core::cmp::Ordering::Greater => self.tape.set_active_host(self.front_prose_slot),
        }

        let mut local_claimed = sp.claimed.clone();
        let local_state = self.remap_state_side(sp.raw_state, sp.prev_aux, &mut local_claimed);

        let outer_handle = (sp.enter_at >= b_lo && sp.enter_at < b_hi)
            .then(|| self.tape.enter(sp.enter_at, local_state));

        if let (Some((_hb, ref h_holes)), Some(inline_out)) = (&sp.host_opt, inline_out_opt) {
            self.tape.note_read(inline_out.max_read_to);
            self.commit_partitioned_inline_out(inline_out, h_holes.as_slice());
        }

        let tail_slice = sp.tail_holes.as_slice();
        let t_lo = tail_slice.partition_end_le(b_lo);
        let t_hi = tail_slice.partition_start_lt(b_hi);
        for slot in &tail_slice.spans()[t_lo..t_hi] {
            let h = slot.bounds;
            if h.end <= sp.exit_at {
                self.tape.push_leaf(h, RecTag::PREFIX, 0, 0, NONE_LINK);
            }
        }
        if !local_claimed.pre_events.is_empty() {
            let pre_sink = ClaimSink {
                pre_events: Vec::new(),
                events: core::mem::take(&mut local_claimed.pre_events),
                defs: Vec::new(),
                texts: Vec::new(),
                attrs: Vec::new(),
            };
            self.commit_partitioned_events(pre_sink, HoleSlice::NONE);
        }
        for &(depth, p_bounds) in &sp.fold_prefixes {
            self.tape
                .push_leaf(p_bounds, RecTag::PREFIX, 0, depth, NONE_LINK);
        }
        self.commit_partitioned_events(local_claimed, sp.claimed_holes.as_slice());

        let emit_outer_exit = (sp.exit_at > sp.enter_at && sp.exit_at > b_lo && sp.exit_at <= b_hi)
            || (sp.exit_at == sp.enter_at && sp.exit_at >= b_lo && sp.exit_at < b_hi);
        if emit_outer_exit {
            self.tape.exit(outer_handle, sp.exit_at, local_state.rule);
        }
        for slot in &tail_slice.spans()[t_lo..t_hi] {
            let h = slot.bounds;
            if h.end > sp.exit_at {
                let s = h.start.max(sp.exit_at);
                if s < h.end {
                    self.tape
                        .push_leaf(Bounds::new(s, h.end), RecTag::PREFIX, 0, 0, NONE_LINK);
                }
            }
        }

        self.tape.set_active_host(None);
    }

    fn commit_partitioned_events(&mut self, mut sink: ClaimSink, holes: HoleSlice<'_>) {
        if !sink.texts.is_empty() || !sink.attrs.is_empty() {
            let _ = self.remap_state_side(ElemState::default(), None, &mut sink);
        }
        let b_lo = self.piece_bounds.start;
        let b_hi = self.piece_bounds.end;
        let doc_len = self.text.len_bytes();
        let piece_holes = holes_in_piece(holes, b_lo, b_hi);
        let piece_slice = piece_holes.as_slice();
        let mut local_stack: Vec<(usize, Option<OpenTapeHandle>)> = Vec::new();
        let mut hole_cursor = 0usize;

        for ev in sink.pre_events.into_iter().chain(sink.events) {
            match ev {
                DraftEvent::Enter { start, state } => {
                    if start >= b_lo && start < b_hi {
                        emit_local_holes_before(
                            &mut self.tape,
                            piece_slice,
                            &mut hole_cursor,
                            start,
                        );
                        let h = self.tape.enter(start, state);
                        local_stack.push((start, Some(h)));
                    } else {
                        local_stack.push((start, None));
                    }
                }
                DraftEvent::Exit { end, rule } => {
                    let (open_at, h_opt) = local_stack.pop().unwrap_or((end, None));
                    let emit_exit = (end > open_at && end > b_lo && end <= b_hi)
                        || (end == open_at && end >= b_lo && end < b_hi);
                    if emit_exit {
                        emit_local_holes_before(&mut self.tape, piece_slice, &mut hole_cursor, end);
                        self.tape.exit(h_opt, end, rule);
                    }
                }
                DraftEvent::Leaf {
                    bounds,
                    tag,
                    flag,
                    rule_or_depth,
                    text_slot,
                } => {
                    let is_zero_dec = text_slot != NONE_LINK
                        && tag == RecTag::CONTENT
                        && bounds.start == bounds.end;
                    if is_zero_dec {
                        if bounds.start >= b_lo
                            && (bounds.start < b_hi || (bounds.start == b_hi && b_hi == doc_len))
                        {
                            let _ = push_local_leaf_around_holes(
                                &mut self.tape,
                                piece_slice,
                                &mut hole_cursor,
                                bounds,
                                (tag, flag, rule_or_depth, text_slot),
                            );
                        }
                        continue;
                    }
                    let s = bounds.start.max(b_lo);
                    let e = bounds.end.min(b_hi);
                    if s < e {
                        let clamped = Bounds::new(s, e);
                        if text_slot != NONE_LINK && bounds.start < b_lo {
                            let _ = push_local_leaf_around_holes(
                                &mut self.tape,
                                piece_slice,
                                &mut hole_cursor,
                                clamped,
                                (RecTag::SPACE, 2, 0, NONE_LINK),
                            );
                        } else {
                            let mut f = flag;
                            if bounds.start < b_lo
                                && (tag.as_delimiter().is_some() || tag == RecTag::SPACE)
                            {
                                f |= SPLIT_CONT_LEAF;
                            }
                            let _ = push_local_leaf_around_holes(
                                &mut self.tape,
                                piece_slice,
                                &mut hole_cursor,
                                clamped,
                                (tag, f, rule_or_depth, text_slot),
                            );
                        }
                    }
                }
                DraftEvent::Host(_) => {}
            }
        }
        for slot in &piece_slice.spans()[hole_cursor..] {
            self.tape
                .push_leaf(slot.bounds, RecTag::PREFIX, 0, 0, NONE_LINK);
        }
    }

    fn commit_partitioned_inline_out(&mut self, inline_out: &InlineHostOut, holes: HoleSlice<'_>) {
        let mut cloned_texts = inline_out.texts.clone();
        let mut cloned_attrs = inline_out.attrs.clone();
        let text_base = self.push_sink_texts(&mut cloned_texts);
        let attr_base = self.push_sink_attrs(&mut cloned_attrs);
        let b_lo = self.piece_bounds.start;
        let b_hi = self.piece_bounds.end;
        let doc_len = self.text.len_bytes();
        let piece_holes = holes_in_piece(holes, b_lo, b_hi);
        let piece_slice = piece_holes.as_slice();
        let mut open_stack: Vec<(usize, Option<OpenTapeHandle>)> = Vec::new();
        let mut open_delim_stack: Vec<Option<u32>> = Vec::new();
        let mut hole_cursor = 0usize;

        for ev in &inline_out.events {
            match *ev {
                DraftEvent::Enter { start, mut state } => {
                    if start >= b_lo && start < b_hi {
                        emit_local_holes_before(
                            &mut self.tape,
                            piece_slice,
                            &mut hole_cursor,
                            start,
                        );
                        if state.aux != NONE_LINK {
                            if (state.aux & (1u32 << 31)) != 0 {
                                let raw = state.aux & !(1u32 << 31);
                                state.aux = (1u32 << 31) | (attr_base + raw);
                            } else {
                                state.aux += text_base;
                            }
                        }
                        let h = self.tape.enter(start, state);
                        open_stack.push((start, Some(h)));
                    } else {
                        open_stack.push((start, None));
                    }
                }
                DraftEvent::Exit { end, rule } => {
                    let (open_at, h_opt) = open_stack.pop().unwrap_or((end, None));
                    let emit_exit = (end > open_at && end > b_lo && end <= b_hi)
                        || (end == open_at && end >= b_lo && end < b_hi);
                    if emit_exit {
                        emit_local_holes_before(&mut self.tape, piece_slice, &mut hole_cursor, end);
                        self.tape.exit(h_opt, end, rule);
                    }
                }
                DraftEvent::Leaf {
                    bounds,
                    tag,
                    flag,
                    rule_or_depth,
                    text_slot,
                } => {
                    let is_zero_dec = text_slot != NONE_LINK
                        && tag == RecTag::CONTENT
                        && bounds.start == bounds.end;
                    let leaf_idx = if is_zero_dec {
                        if bounds.start >= b_lo
                            && (bounds.start < b_hi || (bounds.start == b_hi && b_hi == doc_len))
                        {
                            push_local_leaf_around_holes(
                                &mut self.tape,
                                piece_slice,
                                &mut hole_cursor,
                                bounds,
                                (tag, flag, rule_or_depth, text_base + text_slot),
                            )
                        } else {
                            None
                        }
                    } else {
                        let s = bounds.start.max(b_lo);
                        let e = bounds.end.min(b_hi);
                        if s < e {
                            let clamped = Bounds::new(s, e);
                            if text_slot != NONE_LINK && bounds.start < b_lo {
                                let _ = push_local_leaf_around_holes(
                                    &mut self.tape,
                                    piece_slice,
                                    &mut hole_cursor,
                                    clamped,
                                    (RecTag::SPACE, 2, 0, NONE_LINK),
                                );
                                None
                            } else {
                                let mapped_slot = if text_slot == NONE_LINK {
                                    NONE_LINK
                                } else {
                                    text_base + text_slot
                                };
                                let mut f = flag;
                                if bounds.start < b_lo
                                    && (tag.as_delimiter().is_some() || tag == RecTag::SPACE)
                                {
                                    f |= SPLIT_CONT_LEAF;
                                }
                                push_local_leaf_around_holes(
                                    &mut self.tape,
                                    piece_slice,
                                    &mut hole_cursor,
                                    clamped,
                                    (tag, f, rule_or_depth, mapped_slot),
                                )
                            }
                        } else {
                            None
                        }
                    };
                    if let Some((role, MarkState::Paired)) = tag.as_delimiter() {
                        match role {
                            MarkRole::Open => open_delim_stack.push(leaf_idx),
                            MarkRole::Close | MarkRole::Inner => {
                                if let (Some(open_idx), Some(idx)) =
                                    (open_delim_stack.pop().flatten(), leaf_idx)
                                {
                                    self.tape.link_delimiters(open_idx, idx);
                                }
                            }
                        }
                    }
                }
                DraftEvent::Host(_) => {}
            }
        }
        for slot in &piece_slice.spans()[hole_cursor..] {
            self.tape
                .push_leaf(slot.bounds, RecTag::PREFIX, 0, 0, NONE_LINK);
        }
    }

    fn commit_claimed_events(&mut self, mut sink: ClaimSink, line_holes: HoleSlice<'_>) {
        if !sink.texts.is_empty() || !sink.attrs.is_empty() {
            let _ = self.remap_state_side(ElemState::default(), None, &mut sink);
        }
        let spans = line_holes.spans();
        let mut local_stack: Vec<(usize, Option<OpenTapeHandle>)> = Vec::new();
        let mut hole_cursor = 0usize;
        for ev in sink.pre_events.into_iter().chain(sink.events) {
            match ev {
                DraftEvent::Enter { start, state } => {
                    self.emit_holes_before_via_tape(line_holes, &mut hole_cursor, start);
                    let h = self.tape_enter(start, state, false);
                    local_stack.push((start, h));
                }
                DraftEvent::Exit { end, rule } => {
                    self.emit_holes_before_via_tape(line_holes, &mut hole_cursor, end);
                    let (open_at, h) = local_stack.pop().unwrap_or((end, None));
                    self.tape_exit(h, open_at, end, rule, None);
                }
                DraftEvent::Leaf {
                    bounds,
                    tag,
                    flag,
                    rule_or_depth,
                    text_slot,
                } => {
                    self.push_leaf_around_holes_via_tape(
                        line_holes,
                        &mut hole_cursor,
                        bounds,
                        (tag, flag, rule_or_depth, text_slot),
                    );
                }
                DraftEvent::Host(host) => {
                    self.emit_holes_before_via_tape(
                        line_holes,
                        &mut hole_cursor,
                        host.bounds.start,
                    );
                    let mut host_holes = HoleList::new();
                    while hole_cursor < spans.len()
                        && spans[hole_cursor].bounds.start < host.bounds.end
                    {
                        let h = spans[hole_cursor].bounds;
                        let clamped =
                            Bounds::new(h.start.max(host.bounds.start), h.end.min(host.bounds.end));
                        if clamped.start < clamped.end {
                            host_holes.push_merged(clamped);
                        }
                        if h.end <= host.bounds.end {
                            hole_cursor += 1;
                        } else {
                            break;
                        }
                    }
                    self.schedule_host(host, host_holes);
                }
            }
        }
        for slot in &spans[hole_cursor..] {
            let _ = self.tape_push_leaf(slot.bounds, RecTag::PREFIX, 0, 0, NONE_LINK);
        }
        self.drain_defs_into_emitted(&mut sink.defs);
    }

    fn emit_holes_before_via_tape(
        &mut self,
        holes: HoleSlice<'_>,
        hole_cursor: &mut usize,
        limit: usize,
    ) {
        let spans = holes.spans();
        while *hole_cursor < spans.len() && spans[*hole_cursor].bounds.end <= limit {
            let _ =
                self.tape_push_leaf(spans[*hole_cursor].bounds, RecTag::PREFIX, 0, 0, NONE_LINK);
            *hole_cursor += 1;
        }
    }

    fn push_leaf_around_holes_via_tape(
        &mut self,
        holes: HoleSlice<'_>,
        hole_cursor: &mut usize,
        mut bounds: Bounds,
        (kind_rec, rec_bits, rule_or_depth, mut text_slot): (RecTag, u8, u16, u32),
    ) {
        self.emit_holes_before_via_tape(holes, hole_cursor, bounds.start);
        let spans = holes.spans();
        while *hole_cursor < spans.len() && spans[*hole_cursor].bounds.start < bounds.end {
            let h = spans[*hole_cursor].bounds;
            if bounds.start < h.start {
                let _ = self.tape_push_leaf(
                    Bounds::new(bounds.start, h.start),
                    kind_rec,
                    rec_bits,
                    rule_or_depth,
                    text_slot,
                );
                text_slot = NONE_LINK;
            }
            let _ = self.tape_push_leaf(h, RecTag::PREFIX, 0, 0, NONE_LINK);
            bounds.start = h.end.max(bounds.start);
            *hole_cursor += 1;
        }
        let is_zero_dec =
            text_slot != NONE_LINK && kind_rec == RecTag::CONTENT && bounds.start == bounds.end;
        if bounds.start < bounds.end || is_zero_dec {
            let _ = self.tape_push_leaf(bounds, kind_rec, rec_bits, rule_or_depth, text_slot);
        }
    }

    fn commit_inline_out(&mut self, mut inline_out: InlineHostOut, holes: HoleSlice<'_>) {
        let text_base = self.push_sink_texts(&mut inline_out.texts);
        let attr_base = self.push_sink_attrs(&mut inline_out.attrs);
        let mut open_stack: Vec<OpenTapeHandle> = Vec::new();
        let mut open_delim_stack: Vec<u32> = Vec::new();
        let mut hole_cursor = 0usize;

        for ev in inline_out.events {
            match ev {
                DraftEvent::Enter { start, mut state } => {
                    emit_local_holes_before(&mut self.tape, holes, &mut hole_cursor, start);
                    if state.aux != NONE_LINK {
                        if (state.aux & (1u32 << 31)) != 0 {
                            let raw = state.aux & !(1u32 << 31);
                            state.aux = (1u32 << 31) | (attr_base + raw);
                        } else {
                            state.aux += text_base;
                        }
                    }
                    let h = self.tape.enter(start, state);
                    open_stack.push(h);
                }
                DraftEvent::Exit { end, rule } => {
                    emit_local_holes_before(&mut self.tape, holes, &mut hole_cursor, end);
                    let h = open_stack.pop();
                    self.tape.exit(h, end, rule);
                }
                DraftEvent::Leaf {
                    bounds,
                    tag,
                    flag,
                    rule_or_depth,
                    mut text_slot,
                } => {
                    if text_slot != NONE_LINK {
                        text_slot += text_base;
                    }
                    let leaf_idx = push_local_leaf_around_holes(
                        &mut self.tape,
                        holes,
                        &mut hole_cursor,
                        bounds,
                        (tag, flag, rule_or_depth, text_slot),
                    );
                    if let (Some(idx), Some((role, MarkState::Paired))) =
                        (leaf_idx, tag.as_delimiter())
                    {
                        match role {
                            MarkRole::Open => open_delim_stack.push(idx),
                            MarkRole::Close | MarkRole::Inner => {
                                if let Some(open_idx) = open_delim_stack.pop() {
                                    self.tape.link_delimiters(open_idx, idx);
                                }
                            }
                        }
                    }
                }
                DraftEvent::Host(_) => {}
            }
        }
        for slot in &holes.spans()[hole_cursor..] {
            self.tape
                .push_leaf(slot.bounds, RecTag::PREFIX, 0, 0, NONE_LINK);
        }
    }
}

/// Runs the inline host of a [`SettledProse`] construct once across optional forced UTF-8 `cuts_opt`.
pub fn run_settled_prose_host(
    (text, table, owner): (&TextStore, &PhaseTable, OwnerId),
    sp: &SettledProse,
    defs: DefLookup<'_>,
    (ahead_opt, cuts_opt): (Option<SpanAhead<'_>>, Option<&[usize]>),
) -> Option<InlineHostOut> {
    let (host_bounds, ref host_holes) = sp.host_opt.as_ref()?;
    let mut barren = BarrenCache::new();
    Some(run_inline_host_with_cuts(
        text,
        table,
        owner,
        (*host_bounds, None, host_holes.as_slice()),
        defs,
        (ahead_opt, cuts_opt),
        &mut barren,
    ))
}

/// Runs a straddling-line [`MidHost`] once across optional forced UTF-8 `cuts_opt`.
pub fn run_mid_host(
    (text, table, owner): (&TextStore, &PhaseTable, OwnerId),
    host: &MidHost,
    defs: DefLookup<'_>,
    (ahead_opt, cuts_opt): (Option<SpanAhead<'_>>, Option<&[usize]>),
) -> InlineHostOut {
    let mut barren = BarrenCache::new();
    run_inline_host_with_cuts(
        text,
        table,
        owner,
        (
            host.span.bounds,
            host.span.host_delim,
            host.holes.as_slice(),
        ),
        defs,
        (ahead_opt, cuts_opt),
        &mut barren,
    )
}

/// Computes `(indent_cols, first_non_blank_pos)` from `cur.pos()` up to `cur.limit()`
/// respecting 4-column tab stops starting at 1-based column `start_col`.
pub fn scan_indent(mut cur: RopeCursor<'_>, start_col: usize) -> (usize, usize) {
    let mut col = start_col;
    while let Some(byte) = cur.peek() {
        if byte == b' ' {
            col += 1;
            cur.step(1);
        } else if byte == b'\t' {
            let step = TAB_SIZE - ((col - 1) % TAB_SIZE);
            col += step;
            cur.step(1);
        } else {
            break;
        }
    }
    (col - start_col, cur.pos())
}

/// Computes `raw_indent` from `(cur.pos(), col_after_virt)` using a per-line `(nb_pos, nb_col)`
/// lookahead cache so leading whitespace is scanned at most once across all nested containers.
#[inline]
pub fn line_indent_at(
    cur: RopeCursor<'_>,
    col_after_virt: usize,
    ws_cache: &mut Option<(usize, usize)>,
) -> usize {
    let pos = cur.pos();
    if let Some((nb_pos, nb_col)) = *ws_cache {
        if pos <= nb_pos {
            return nb_col.saturating_sub(col_after_virt);
        }
    }
    let (raw_indent, nb_pos) = scan_indent(cur, col_after_virt);
    *ws_cache = Some((nb_pos, col_after_virt + raw_indent));
    raw_indent
}

/// Checks whether the rest of `cur` on the current line contains zero non-whitespace bytes.
pub fn is_blank_rest(mut cur: RopeCursor<'_>) -> bool {
    while let Some(byte) = cur.peek() {
        if !matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
            return false;
        }
        cur.step(1);
    }
    true
}

/// Advances 1-based column `col` across `[from..to)` in `store`, accounting for incoming and
/// outgoing virtual spaces after partial tab consumption.
pub(crate) fn advance_col_in(
    store: &TextStore,
    from: usize,
    to: usize,
    mut col: usize,
    in_virt: u8,
    out_virt: u8,
) -> usize {
    if from >= to {
        return (col + usize::from(in_virt)).saturating_sub(usize::from(out_virt));
    }
    col += usize::from(in_virt);
    let mut cur = store.cursor_in(Bounds::new(from, to));
    while let Some(byte) = cur.peek() {
        if byte == b'\t' {
            col += TAB_SIZE - ((col - 1) % TAB_SIZE);
        } else if byte == b'\n' || byte == b'\r' {
            col = 1;
        } else {
            col += 1;
        }
        cur.step(1);
    }
    col.saturating_sub(usize::from(out_virt))
}

fn strip_line_break_end(store: &TextStore, bounds: Bounds) -> usize {
    let mut end = bounds.end;
    if end > bounds.start && store.byte_at(end - 1) == Some(b'\n') {
        end -= 1;
        if end > bounds.start && store.byte_at(end - 1) == Some(b'\r') {
            end -= 1;
        }
    } else if end > bounds.start && store.byte_at(end - 1) == Some(b'\r') {
        end -= 1;
    }
    end
}

fn take_holes_before(
    all_holes: HoleSlice<'_>,
    hole_idx: &mut usize,
    hole_floor: &mut usize,
    cut_at: usize,
) -> HoleList {
    let spans = all_holes.spans();
    let mut taken = HoleList::new();
    while *hole_idx < spans.len() {
        let raw = spans[*hole_idx].bounds;
        let s = raw.start.max(*hole_floor);
        if s >= raw.end {
            *hole_idx += 1;
            continue;
        }
        if raw.end <= cut_at {
            taken.push_merged(Bounds::new(s, raw.end));
            *hole_idx += 1;
        } else {
            if s < cut_at {
                taken.push_merged(Bounds::new(s, cut_at));
                *hole_floor = cut_at;
            }
            break;
        }
    }
    taken
}

fn holes_in_piece(holes: HoleSlice<'_>, b_lo: usize, b_hi: usize) -> HoleList {
    let lo_idx = holes.partition_end_le(b_lo);
    let hi_idx = holes.partition_start_lt(b_hi);
    let mut out = HoleList::new();
    if lo_idx >= hi_idx {
        return out;
    }
    for slot in &holes.spans()[lo_idx..hi_idx] {
        let s = slot.bounds.start.max(b_lo);
        let e = slot.bounds.end.min(b_hi);
        if s < e {
            out.push_merged(Bounds::new(s, e));
        }
    }
    out
}

fn emit_local_holes_before(
    tape: &mut TapeBuilder,
    holes: HoleSlice<'_>,
    hole_cursor: &mut usize,
    limit: usize,
) {
    let spans = holes.spans();
    while *hole_cursor < spans.len() && spans[*hole_cursor].bounds.end <= limit {
        tape.push_leaf(spans[*hole_cursor].bounds, RecTag::PREFIX, 0, 0, NONE_LINK);
        *hole_cursor += 1;
    }
}

fn push_local_leaf_around_holes(
    tape: &mut TapeBuilder,
    holes: HoleSlice<'_>,
    hole_cursor: &mut usize,
    mut bounds: Bounds,
    (kind_rec, rec_bits, rule_or_depth, mut text_slot): (RecTag, u8, u16, u32),
) -> Option<u32> {
    emit_local_holes_before(tape, holes, hole_cursor, bounds.start);
    let spans = holes.spans();
    let mut first_idx = None;
    while *hole_cursor < spans.len() && spans[*hole_cursor].bounds.start < bounds.end {
        let h = spans[*hole_cursor].bounds;
        if bounds.start < h.start {
            let sub = tape.push_leaf(
                Bounds::new(bounds.start, h.start),
                kind_rec,
                rec_bits,
                rule_or_depth,
                text_slot,
            );
            if first_idx.is_none() {
                first_idx = sub;
            }
            text_slot = NONE_LINK;
        }
        tape.push_leaf(h, RecTag::PREFIX, 0, 0, NONE_LINK);
        bounds.start = h.end.max(bounds.start);
        *hole_cursor += 1;
    }
    let is_zero_dec =
        text_slot != NONE_LINK && kind_rec == RecTag::CONTENT && bounds.start == bounds.end;
    if bounds.start < bounds.end || is_zero_dec {
        let sub = tape.push_leaf(bounds, kind_rec, rec_bits, rule_or_depth, text_slot);
        if first_idx.is_none() {
            first_idx = sub;
        }
    }
    first_idx
}
