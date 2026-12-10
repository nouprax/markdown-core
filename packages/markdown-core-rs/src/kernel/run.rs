//! Sole `L2` line/block scheduler ([`Kernel::step_line`]) and piece tape assembler.

use super::inline::{run_inline_host_with_cuts, InlineHostOut};
use super::probe::{
    BarrenCache, BlockProbe, ClaimSink, ContOutcome, DefLookup, DraftEvent, ElemState, FlowKind,
    HostSpan, Miss, OpenTapeHandle, ProbeOutcome, SpanAhead, TapeBuilder,
};
use super::table::PhaseTable;
use crate::ast::{Attributes, Bounds};
use crate::contract::{
    DefKey, DefRecord, MarkRole, MarkState, OwnerId, Phase, RecTag, RuleId, TapeAux, TapeRec,
    NONE_LINK,
};
use crate::text::{RopeCursor, TextStore};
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
    },
    None,
}

/// Open `FlowKind::Prose` lines and container prefix holes carried across a block-piece seam.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HeldProse {
    pub state: ElemState,
    pub start: usize,
    pub lines: Vec<Bounds>,
    pub holes: Vec<Bounds>,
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
    pub claimed_holes: Vec<Bounds>,
    pub host_opt: Option<(Bounds, Vec<Bounds>)>,
    pub tail_holes: Vec<Bounds>,
    pub fold_prefixes: Vec<(u16, Bounds)>,
    pub parsed_attrs: Option<(Bounds, crate::util::parts::ParsedAttrs)>,
    pub block_id: Option<(Bounds, String, bool)>,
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
    pub held_prose: Option<HeldProse>,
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
    prose_holes: Vec<Bounds>,
    peer_at_depth: Vec<Option<PeerSlot>>,
    blank_at_depth: Vec<bool>,
    barren: BarrenCache,
    tape: TapeBuilder,
    emitted_defs: Vec<DefRecord>,
    unresolved_defs: Vec<(DefKey, Bounds)>,
    folded_cross_prior: Option<ElemState>,
    sink: ClaimSink,
    queued_hosts: Vec<(u32, HostSpan, Vec<Bounds>)>,
    settled_cross_prose: Vec<SettledProse>,
    next_def_ord: u32,
}

impl<'a> Kernel<'a> {
    pub fn new(
        text: &'a TextStore,
        table: &'a PhaseTable,
        piece_owner: OwnerId,
        piece_bounds: Bounds,
        defs: DefLookup<'a>,
    ) -> Self {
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
            prose_holes: Vec::new(),
            peer_at_depth: vec![None],
            blank_at_depth: vec![false],
            barren: BarrenCache::new(),
            tape: TapeBuilder::new(piece_bounds),
            emitted_defs: Vec::new(),
            unresolved_defs: Vec::new(),
            folded_cross_prior: None,
            sink: ClaimSink::default(),
            queued_hosts: Vec::new(),
            settled_cross_prose: Vec::new(),
            next_def_ord: 0,
        }
    }

    /// Seeds open container frames, per-depth peer/blank flags, and an optional active leaf
    /// (including open `FlowKind::Prose` lines) inherited from the preceding piece.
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

    fn ensure_depth_slots(&mut self, depth: usize) {
        if self.peer_at_depth.len() <= depth {
            self.peer_at_depth.resize(depth + 1, None);
        }
        if self.blank_at_depth.len() <= depth {
            self.blank_at_depth.resize(depth + 1, false);
        }
    }

    /// Runs [`Self::step_line`] across every line inside `self.piece_bounds`.
    pub fn step_piece_lines(&mut self) {
        let mut pos = self.piece_bounds.start;
        if pos == self.piece_bounds.end {
            return;
        }
        while pos < self.piece_bounds.end {
            let next = self
                .text
                .next_line_end(pos)
                .min(self.piece_bounds.end)
                .max(pos);
            if next == pos {
                break;
            }
            self.step_line(Bounds::new(pos, next));
            pos = next;
        }
    }

    /// Exact 6-step line scheduler protocol (`§2.2.3`).
    #[allow(clippy::cast_possible_truncation)]
    pub fn step_line(&mut self, line: Bounds) {
        let mut cur = self.text.cursor_in(line);
        let mut col = 1usize;
        let mut virt_spaces = 0u8;

        // 0. Document-start envelope phase (`Frontmatter` at byte 0).
        if line.start == 0
            && self.stack.is_empty()
            && self.active_leaf.is_none()
            && self.probe_envelope(&mut cur, line)
        {
            return;
        }

        let prev_end = strip_line_break_end(self.text, Bounds::new(0, line.start));
        let mut matched_depth = 0usize;
        let mut line_holes: Vec<Bounds> = Vec::new();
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
                matched_depth,
                frame,
                &mut next_virt,
            ) {
                ContOutcome::Continue { next_pos, state } => {
                    col = advance_col_with_virt(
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
                        push_merged_hole(&mut line_holes, p_bounds);
                    }
                    self.commit_sink_side();
                    cur.advance_to(next_pos);
                    self.stack[matched_depth] = state;
                    if let Some(Some(handle)) = self.stack_handles.get(matched_depth).copied() {
                        self.tape.update_local_state(handle.state_slot, state);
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
                    flush_prefixes(&mut self.tape, &mut held_prefixes);
                    if !claimed.events.is_empty() {
                        self.commit_claimed_events(claimed, &[]);
                    } else if close_at < next_pos {
                        self.tape.push_leaf(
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
                        self.tape.update_local_state(handle.state_slot, state);
                    }
                    self.close_containers_from(close_depth, next_pos);
                    self.peer_at_depth.truncate(close_depth + 1);
                    self.blank_at_depth.truncate(close_depth + 1);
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
                    matched_depth == self.stack.len() && prose_open && !pierced,
                    pierced,
                )
            {
                if !pierced {
                    self.close_active_leaf(prev_end);
                    self.close_containers_from(matched_depth, prev_end);
                    flush_prefixes(&mut self.tape, &mut held_prefixes);
                    pierced = true;
                }
                col = advance_col_with_virt(
                    self.text,
                    open_start,
                    next_pos,
                    col,
                    virt_spaces,
                    next_virt,
                );
                virt_spaces = next_virt;
                self.open_container(matched_depth, (open_start, next_pos), state, flow, claimed);
                cur.advance_to(next_pos);
                matched_depth += 1;
            }
        }

        // 3. Unmatched container teardown: neither non-prose leaves nor blank lines can
        //    continue lazily across missing container prefixes (`matched_depth < stack.len()`),
        //    except immediately after a `CALLOUT_HEADER` (`headed_open`).
        let full_depth = self.stack.len();
        let headed_open = self.active_flow().is_none()
            && !self.blank_before_at(full_depth)
            && self
                .prior_peer_at(full_depth)
                .is_some_and(|p| p.rule == RuleId::CALLOUT_HEADER);
        let can_continue_prose = matches!(self.active_flow(), Some(FlowKind::Prose)) || headed_open;
        let blank_rest = is_blank_rest(cur);
        let mut is_lazy = !pierced && matched_depth < full_depth;
        if is_lazy && (blank_rest || !can_continue_prose) {
            self.close_active_leaf(prev_end);
            self.close_containers_from(matched_depth, prev_end);
            flush_prefixes(&mut self.tape, &mut held_prefixes);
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
            flush_prefixes(&mut self.tape, &mut held_prefixes);
            if pierced {
                if cur.pos() < line.end {
                    self.tape.push_leaf(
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
        let mut force_prose_after_defs = false;
        if !is_lazy
            && !pierced
            && matches!(self.active_flow(), Some(FlowKind::Prose))
            && self.table.has_rule(RuleId::HEADING_SETEXT)
            && is_setext_underline_line(cur, col + usize::from(virt_spaces))
        {
            self.settle_front_content_defs(matched_depth);
            if self.active_leaf.is_none() && self.table.has_rule(RuleId::PARAGRAPH) {
                force_prose_after_defs = true;
            }
        }
        let prose_open = matches!(self.active_flow(), Some(FlowKind::Prose));
        let prose_interrupt = prose_open || (is_lazy && headed_open);
        let prior_peer = (!is_lazy && !pierced)
            .then(|| self.prior_peer_at(matched_depth))
            .flatten();

        let flow_start = cur.pos();
        if force_prose_after_defs {
            flush_prefixes(&mut self.tape, &mut held_prefixes);
            self.commit_flow_claim(
                matched_depth,
                (flow_start, line.end, line.end),
                ElemState {
                    rule: RuleId::PARAGRAPH,
                    ..ElemState::default()
                },
                FlowKind::Prose,
                ClaimSink::default(),
                &line_holes,
            );
            return;
        }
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
                self.append_prose_line(flow_start, line.end, &line_holes);
            }
            FlowPick::Claim {
                rule,
                next_pos,
                state,
                flow,
            } if is_lazy && headed_open && self.table.is_prose_fallback(rule) => {
                let claimed = core::mem::take(&mut self.sink);
                flush_prefixes(&mut self.tape, &mut held_prefixes);
                self.commit_flow_claim(
                    self.stack.len(),
                    (flow_start, next_pos, line.end),
                    state,
                    flow,
                    claimed,
                    &[],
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
                flush_prefixes(&mut self.tape, &mut held_prefixes);
                self.commit_flow_claim(
                    claim_depth,
                    (flow_start, next_pos, line.end),
                    state,
                    flow,
                    claimed,
                    &line_holes,
                );
            }
            FlowPick::FoldPrior {
                next_pos,
                updated_prior,
                close_prior,
            } => {
                debug_assert!(!is_lazy && !pierced && prior_peer.is_some());
                let claimed = core::mem::take(&mut self.sink);
                self.commit_fold_prior(
                    matched_depth,
                    (flow_start, next_pos, line.end),
                    updated_prior,
                    close_prior,
                    claimed,
                    &mut held_prefixes,
                );
            }
            FlowPick::None => {
                self.close_active_leaf(prev_end);
                if is_lazy {
                    self.close_containers_from(matched_depth, prev_end);
                }
                flush_prefixes(&mut self.tape, &mut held_prefixes);
                self.tape.push_leaf(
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

    /// Exit container stack, active leaf, per-depth peers/blanks, and carried open prose after [`Self::finish_blocks`].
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
        for d in 0..=max_depth {
            peers_at_depth.push(self.prior_peer_at(d));
            blanks_at_depth.push(self.blank_before_at(d));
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
            held_prose,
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
                (host_span.bounds, host_span.in_cell, &holes),
                defs,
                (ahead_opt, cuts_opt),
                &mut self.barren,
            );
            self.tape.note_read(inline_out.max_read_to);
            self.unresolved_defs.append(&mut inline_out.unresolved_defs);
            self.tape.set_active_host(Some(host_id));
            self.commit_inline_out(inline_out, &holes);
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
                    holes: &[],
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
                    self.commit_flow_claim(0, (0, next_pos, line.end), state, flow, claimed, &[]);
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
        depth: usize,
        frame: ElemState,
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
        let (raw_indent, _) = scan_indent(*cur, col + usize::from(virt_spaces));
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
            holes: &[],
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
        prose_open: bool,
        pierced: bool,
    ) -> Option<(usize, usize, u8, ElemState, FlowKind, ClaimSink)> {
        let byte = if virt_spaces > 0 { b' ' } else { cur.peek()? };
        let pos = cur.pos();
        let (raw_indent, _) = scan_indent(*cur, col + usize::from(virt_spaces));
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
                if let Some(cached) = self.barren.lookup(spec.id, pos) {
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
                    holes: &[],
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
                        self.barren.insert(spec.id, pos, miss);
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
        if matches!(active.flow, FlowKind::Prose | FlowKind::OneLine) {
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
                holes: &[],
                sink: &mut self.sink,
            };
            cont_fn(&mut probe, active.state)
        };

        match outcome {
            ContOutcome::Continue {
                next_pos,
                mut state,
            } => {
                flush_prefixes(&mut self.tape, held_prefixes);
                let mut claimed = core::mem::take(&mut self.sink);
                state = self.remap_state_side(state, Some(active.state.aux), &mut claimed);
                self.commit_claimed_events(claimed, &[]);
                if cur.pos() < next_pos && next_pos <= line.end {
                    cur.advance_to(next_pos);
                }
                if let Some(leaf) = self.active_leaf.as_mut() {
                    leaf.state = state;
                    if let Some(handle) = leaf.handle {
                        self.tape.update_local_state(handle.state_slot, state);
                    }
                }
                self.ensure_depth_slots(depth);
                self.peer_at_depth[depth] = Some(PeerSlot {
                    state,
                    handle: active.handle,
                });
                self.blank_at_depth[depth] = false;
                true
            }
            ContOutcome::Close {
                next_pos,
                mut state,
            } => {
                flush_prefixes(&mut self.tape, held_prefixes);
                let mut claimed = core::mem::take(&mut self.sink);
                state = self.remap_state_side(state, Some(active.state.aux), &mut claimed);
                self.commit_claimed_events(claimed, &[]);
                if let Some(leaf) = self.active_leaf.as_mut() {
                    leaf.state = state;
                    if let Some(handle) = leaf.handle {
                        self.tape.update_local_state(handle.state_slot, state);
                    }
                }
                cur.advance_to(next_pos);
                self.close_active_leaf(next_pos);
                self.ensure_depth_slots(depth);
                self.blank_at_depth[depth] = false;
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
                if let Some(cached) = self.barren.lookup(spec.id, pos) {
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
                    holes: &[],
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
                        rule: spec.id,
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
                } => {
                    if prior_peer.is_some() {
                        self.tape.note_read(read_to);
                        return FlowPick::FoldPrior {
                            next_pos,
                            updated_prior,
                            close_prior,
                        };
                    }
                }
                ProbeOutcome::Miss(miss) => {
                    if let Miss::Exhausted { read_to } = miss {
                        self.tape.note_read(read_to);
                    }
                    if virt_spaces == 0 && !pierced && prior_peer.is_none() && !prose_open {
                        self.barren.insert(spec.id, pos, miss);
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
        let handle = self.tape.enter(open_start, state);
        if claimed.events.is_empty() {
            if open_start < next_pos {
                self.tape.push_leaf(
                    Bounds::new(open_start, next_pos),
                    RecTag::PREFIX,
                    0,
                    depth as u16,
                    NONE_LINK,
                );
            }
            self.commit_claimed_defs(claimed);
        } else {
            self.commit_claimed_events(claimed, &[]);
        }
        self.stack.push(state);
        self.stack_flows.push(flow);
        self.stack_handles.push(Some(handle));
        self.ensure_depth_slots(depth + 1);
        self.peer_at_depth[depth + 1] = None;
        self.blank_at_depth[depth + 1] = false;
        self.blank_at_depth[depth] = false;
    }

    fn close_containers_from(&mut self, from_depth: usize, end_pos: usize) {
        while self.stack.len() > from_depth {
            let depth = self.stack.len() - 1;
            let state = self.stack.pop().expect("non-vacant stack");
            let _ = self.stack_flows.pop();
            let handle = self.stack_handles.pop().flatten();
            if handle.is_some() {
                self.tape.exit(handle, end_pos, state.rule);
            } else {
                self.tape.exit_folded(end_pos, state);
            }
            self.ensure_depth_slots(depth);
            self.peer_at_depth[depth] = Some(PeerSlot { state, handle });
        }
        self.peer_at_depth.truncate(from_depth + 1);
        self.blank_at_depth.truncate(from_depth + 1);
    }

    fn commit_flow_claim(
        &mut self,
        depth: usize,
        (flow_start, next_pos, line_end): (usize, usize, usize),
        mut state: ElemState,
        flow: FlowKind,
        mut claimed: ClaimSink,
        line_holes: &[Bounds],
    ) {
        self.ensure_depth_slots(depth);
        self.blank_at_depth[depth] = false;

        if flow == FlowKind::Prose {
            state = self.remap_state_side(state, None, &mut claimed);
            self.commit_claimed_defs(claimed);
            self.prose_lines.clear();
            self.prose_holes.clear();
            self.prose_lines.push(Bounds::new(flow_start, line_end));
            for &h in line_holes {
                push_merged_hole(&mut self.prose_holes, h);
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
        let handle = self.tape.enter(flow_start, state);
        self.commit_claimed_events(claimed, line_holes);

        match flow {
            FlowKind::OneLine => {
                let close_at = next_pos.max(flow_start).min(line_end);
                self.tape.exit(Some(handle), close_at, state.rule);
                self.peer_at_depth[depth] = Some(PeerSlot {
                    state,
                    handle: Some(handle),
                });
            }
            FlowKind::RawLeaf { .. } | FlowKind::TableRows | FlowKind::Container { .. } => {
                self.active_leaf = Some(ActiveLeaf {
                    state,
                    flow,
                    handle: Some(handle),
                    start: flow_start,
                    from_prior_piece: false,
                });
                self.peer_at_depth[depth] = Some(PeerSlot {
                    state,
                    handle: Some(handle),
                });
            }
            FlowKind::Prose => unreachable!("handled above"),
        }
    }

    fn commit_fold_prior(
        &mut self,
        depth: usize,
        (flow_start, next_pos, line_end): (usize, usize, usize),
        mut updated_prior: ElemState,
        close_prior: bool,
        mut claimed: ClaimSink,
        held_prefixes: &mut Vec<(u16, Bounds)>,
    ) {
        self.ensure_depth_slots(depth);
        let prev_aux = self.prior_peer_at(depth).map(|p| p.aux);

        if matches!(self.active_flow(), Some(FlowKind::Prose)) {
            self.settle_front_content_defs(depth);
            if let Some(mut leaf) = self.active_leaf.take() {
                let end_at = next_pos.max(flow_start).min(line_end);
                let peeled_attrs = (updated_prior.rule == RuleId::HEADING_SETEXT
                    && self.table.has_feature(crate::contract::Feature::Attributes)
                    && !self.prose_lines.is_empty())
                .then(|| {
                    peel_setext_tail_attrs(
                        self.text,
                        self.table,
                        &self.prose_lines,
                        &self.prose_holes,
                    )
                })
                .flatten();

                let prose_start = self
                    .prose_lines
                    .first()
                    .map_or(leaf.start, |first| first.start);
                let default_end = self
                    .prose_lines
                    .last()
                    .map_or(flow_start, |last| strip_line_break_end(self.text, *last));
                let prose_end = peeled_attrs
                    .as_ref()
                    .map_or(default_end, |(trimmed_end, _, _)| *trimmed_end);
                let all_holes = core::mem::take(&mut self.prose_holes);
                let (host_holes, tail_holes) = split_holes_at(&all_holes, prose_end);
                self.prose_lines.clear();

                if prose_start < self.piece_bounds.start {
                    self.drain_defs_into_emitted(&mut claimed.defs);
                    let local_slot = self.tape.reserve_host();
                    let fold_prefixes = core::mem::take(held_prefixes);
                    self.settled_cross_prose.push(SettledProse {
                        local_slot,
                        enter_at: prose_start,
                        exit_at: end_at,
                        raw_state: updated_prior,
                        prev_aux,
                        claimed,
                        claimed_holes: Vec::new(),
                        host_opt: (prose_start < prose_end)
                            .then(|| (Bounds::new(prose_start, prose_end), host_holes)),
                        tail_holes,
                        fold_prefixes,
                        parsed_attrs: peeled_attrs.map(|(_, b, p)| (b, p)),
                        block_id: None,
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
                let handle = self.tape.enter(prose_start, updated_prior);
                if prose_start < prose_end {
                    let host_id = self.tape.reserve_host();
                    self.queued_hosts.push((
                        host_id,
                        HostSpan {
                            bounds: Bounds::new(prose_start, prose_end),
                            slot: 0,
                            in_cell: false,
                        },
                        host_holes,
                    ));
                }
                emit_hole_bounds(&mut self.tape, &tail_holes);
                if let Some((_, attr_bounds, parsed)) = peeled_attrs {
                    self.emit_parsed_attrs_child(attr_bounds, parsed);
                }
                flush_prefixes(&mut self.tape, held_prefixes);
                self.commit_claimed_events(claimed, &[]);
                if close_prior {
                    self.tape.exit(Some(handle), end_at, updated_prior.rule);
                    self.peer_at_depth[depth] = Some(PeerSlot {
                        state: updated_prior,
                        handle: Some(handle),
                    });
                } else {
                    leaf.handle = Some(handle);
                    self.active_leaf = Some(leaf);
                    self.peer_at_depth[depth] = Some(PeerSlot {
                        state: updated_prior,
                        handle: Some(handle),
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
            flush_prefixes(&mut self.tape, held_prefixes);
            self.commit_claimed_events(claimed, &[]);
            if close_prior {
                self.tape.exit(Some(handle), end_at, updated_prior.rule);
            }
            self.peer_at_depth[depth] = Some(PeerSlot {
                state: updated_prior,
                handle: Some(handle),
            });
        } else {
            flush_prefixes(&mut self.tape, held_prefixes);
            if depth < self.peer_at_depth.len() && self.peer_at_depth[depth].is_some() {
                let _ = self.tape.enter_folded(flow_start, updated_prior);
                self.commit_claimed_events(claimed, &[]);
                if let Some(peer) = self.peer_at_depth[depth].as_mut() {
                    peer.state = updated_prior;
                }
                self.folded_cross_prior = Some(updated_prior);
                self.tape.exit_folded(end_at, updated_prior);
            } else {
                self.commit_claimed_events(claimed, &[]);
            }
        }
        if close_prior && self.active_leaf.is_some() {
            self.close_active_leaf(end_at);
        }
        self.blank_at_depth[depth] = false;
    }

    fn append_prose_line(&mut self, start: usize, end: usize, line_holes: &[Bounds]) {
        self.prose_lines.push(Bounds::new(start, end));
        for &h in line_holes {
            push_merged_hole(&mut self.prose_holes, h);
        }
    }

    fn settle_front_content_defs(&mut self, depth: usize) {
        let def_specs = self.table.rules_in(Phase::ContentDef);
        if def_specs.is_empty() || self.prose_lines.is_empty() {
            return;
        }
        while let Some(first_line) = self.prose_lines.first().copied() {
            let prose_end = self
                .prose_lines
                .last()
                .map_or(first_line.end, |last| last.end);
            let span = Bounds::new(first_line.start, prose_end);
            let cur = self.text.cursor_in(span);
            let Some(byte) = cur.peek() else {
                break;
            };
            let (indent_cols, _) = scan_indent(cur, 1);
            let mut matched_end: Option<(usize, ElemState, ClaimSink)> = None;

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
                        holes: &self.prose_holes,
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
            let close_pos = strip_line_break_end(self.text, Bounds::new(first_line.start, def_end));
            let (def_holes, rest_holes) = split_holes_at(&self.prose_holes, close_pos);
            self.prose_holes = rest_holes;

            while let Some(front) = self.prose_lines.first() {
                if front.end <= def_end {
                    self.prose_lines.remove(0);
                } else if front.start < def_end {
                    self.prose_lines[0].start = def_end;
                    break;
                } else {
                    break;
                }
            }
            let rem_tail_holes = if let Some(next_front) = self.prose_lines.first() {
                let (before_next, after_next) = split_holes_at(&self.prose_holes, next_front.start);
                self.prose_holes = after_next;
                before_next
            } else {
                core::mem::take(&mut self.prose_holes)
            };

            if first_line.start < self.piece_bounds.start {
                self.drain_defs_into_emitted(&mut claimed.defs);
                let local_slot = self.tape.reserve_host();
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
                    parsed_attrs: None,
                    block_id: None,
                });
                self.ensure_depth_slots(depth);
                self.peer_at_depth[depth] = Some(PeerSlot {
                    state: def_state,
                    handle: None,
                });
            } else {
                def_state = self.remap_state_side(def_state, None, &mut claimed);
                let handle = self.tape.enter(first_line.start, def_state);
                self.commit_claimed_events(claimed, &def_holes);
                self.tape.exit(Some(handle), close_pos, def_state.rule);
                emit_hole_bounds(&mut self.tape, &rem_tail_holes);
                self.ensure_depth_slots(depth);
                self.peer_at_depth[depth] = Some(PeerSlot {
                    state: def_state,
                    handle: Some(handle),
                });
            }
        }

        if self.prose_lines.is_empty() {
            self.prose_holes.clear();
            self.active_leaf = None;
        } else if let Some(leaf) = self.active_leaf.as_mut() {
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
                    self.tape.exit(None, end_pos, leaf.state.rule);
                    self.ensure_depth_slots(depth);
                    self.peer_at_depth[depth] = Some(PeerSlot {
                        state: leaf.state,
                        handle: None,
                    });
                }
                return;
            }
            let start = self.prose_lines[0].start;
            let last_line = self.prose_lines[self.prose_lines.len() - 1];
            let clean_end = strip_line_break_end(self.text, last_line).min(end_pos);
            let peeled_id = (leaf.state.rule == RuleId::PARAGRAPH
                && self
                    .table
                    .has_feature(crate::contract::Feature::BlockIdentifiers)
                && self.table.has_rule(RuleId::BLOCK_IDENTIFIER))
            .then(|| {
                peel_paragraph_tail_id(self.text, &self.prose_lines, &self.prose_holes, clean_end)
            })
            .flatten();
            let host_end = peeled_id
                .as_ref()
                .map_or(clean_end, |(trimmed_end, _, _, _)| *trimmed_end);

            let all_holes = core::mem::take(&mut self.prose_holes);
            let (host_holes, tail_holes) = split_holes_at(&all_holes, host_end);
            self.prose_lines.clear();

            if start < self.piece_bounds.start {
                let local_slot = self.tape.reserve_host();
                self.settled_cross_prose.push(SettledProse {
                    local_slot,
                    enter_at: start,
                    exit_at: clean_end,
                    raw_state: leaf.state,
                    prev_aux: None,
                    claimed: ClaimSink::default(),
                    claimed_holes: Vec::new(),
                    host_opt: (start < host_end)
                        .then(|| (Bounds::new(start, host_end), host_holes)),
                    tail_holes,
                    fold_prefixes: Vec::new(),
                    parsed_attrs: None,
                    block_id: peeled_id.map(|(_, b, v, a)| (b, v, a)),
                });
                self.ensure_depth_slots(depth);
                self.peer_at_depth[depth] = Some(PeerSlot {
                    state: leaf.state,
                    handle: None,
                });
                return;
            }

            let handle = self.tape.enter(start, leaf.state);
            if start < host_end {
                let host_id = self.tape.reserve_host();
                self.queued_hosts.push((
                    host_id,
                    HostSpan {
                        bounds: Bounds::new(start, host_end),
                        slot: 0,
                        in_cell: false,
                    },
                    host_holes,
                ));
            }
            emit_hole_bounds(&mut self.tape, &tail_holes);
            if let Some((_, id_bounds, id_val, alone)) = peeled_id {
                self.emit_block_id_child(id_bounds, &id_val, alone);
            }
            self.tape.exit(Some(handle), clean_end, leaf.state.rule);
            self.ensure_depth_slots(depth);
            self.peer_at_depth[depth] = Some(PeerSlot {
                state: leaf.state,
                handle: Some(handle),
            });
            return;
        }

        if leaf.handle.is_some() {
            self.tape.exit(leaf.handle, end_pos, leaf.state.rule);
        } else {
            self.tape.exit_folded(end_pos, leaf.state);
        }
        self.ensure_depth_slots(depth);
        self.peer_at_depth[depth] = Some(PeerSlot {
            state: leaf.state,
            handle: leaf.handle,
        });
    }

    fn note_blank_line_at(&mut self, depth: usize, from: usize, line_end: usize) {
        self.ensure_depth_slots(depth);
        self.blank_at_depth[depth] = true;
        let handle = self.tape.enter(
            from,
            ElemState {
                rule: RuleId::BLANK_LINE,
                ..ElemState::default()
            },
        );
        if from < line_end {
            self.tape.push_leaf(
                Bounds::new(from, line_end),
                RecTag::SPACE,
                1,
                RuleId::BLANK_LINE.0,
                NONE_LINK,
            );
        }
        self.tape.exit(Some(handle), line_end, RuleId::BLANK_LINE);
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
        for ev in &mut sink.events {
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

    /// Emits the slice of a settled cross-piece prose construct `sp` overlapping `self.piece_bounds`.
    pub fn emit_settled_prose_slice(
        &mut self,
        sp: &SettledProse,
        inline_out_opt: Option<&InlineHostOut>,
        is_end_piece: bool,
    ) {
        let b_lo = self.piece_bounds.start;
        let b_hi = self.piece_bounds.end;
        let overlaps = (sp.enter_at >= b_lo && sp.enter_at < b_hi)
            || (sp.exit_at > b_lo && sp.exit_at <= b_hi)
            || (sp.enter_at < b_lo && sp.exit_at > b_hi);
        if !overlaps {
            return;
        }

        if is_end_piece {
            self.tape.set_active_host(Some(sp.local_slot));
        } else {
            self.tape.set_active_host(None);
        }

        let mut local_claimed = sp.claimed.clone();
        let local_state = self.remap_state_side(sp.raw_state, sp.prev_aux, &mut local_claimed);

        let outer_handle = (sp.enter_at >= b_lo && sp.enter_at < b_hi)
            .then(|| self.tape.enter(sp.enter_at, local_state));

        if let (Some((_hb, ref h_holes)), Some(inline_out)) = (&sp.host_opt, inline_out_opt) {
            self.tape.note_read(inline_out.max_read_to);
            if is_end_piece {
                self.unresolved_defs
                    .extend(inline_out.unresolved_defs.iter().cloned());
            }
            self.commit_partitioned_inline_out(inline_out, h_holes);
        }

        emit_hole_bounds(&mut self.tape, &sp.tail_holes);
        if let Some((attr_bounds, ref parsed)) = sp.parsed_attrs {
            if attr_bounds.start >= b_lo && attr_bounds.end <= b_hi {
                self.emit_parsed_attrs_child(attr_bounds, parsed.clone());
            }
        }
        if let Some((id_bounds, ref id_val, alone)) = sp.block_id {
            if id_bounds.start >= b_lo && id_bounds.end <= b_hi {
                self.emit_block_id_child(id_bounds, id_val, alone);
            }
        }
        for &(depth, p_bounds) in &sp.fold_prefixes {
            self.tape
                .push_leaf(p_bounds, RecTag::PREFIX, 0, depth, NONE_LINK);
        }
        self.commit_partitioned_events(local_claimed, &sp.claimed_holes);

        let emit_outer_exit = (sp.exit_at > sp.enter_at && sp.exit_at > b_lo && sp.exit_at <= b_hi)
            || (sp.exit_at == sp.enter_at && sp.exit_at >= b_lo && sp.exit_at < b_hi);
        if emit_outer_exit {
            self.tape.exit(outer_handle, sp.exit_at, local_state.rule);
        }

        self.tape.set_active_host(None);
    }

    fn commit_partitioned_events(&mut self, mut sink: ClaimSink, holes: &[Bounds]) {
        if !sink.texts.is_empty() || !sink.attrs.is_empty() {
            let _ = self.remap_state_side(ElemState::default(), None, &mut sink);
        }
        let b_lo = self.piece_bounds.start;
        let b_hi = self.piece_bounds.end;
        let piece_holes: Vec<Bounds> = holes
            .iter()
            .filter_map(|h| {
                let s = h.start.max(b_lo);
                let e = h.end.min(b_hi);
                (s < e).then(|| Bounds::new(s, e))
            })
            .collect();
        let mut local_stack: Vec<(usize, Option<OpenTapeHandle>)> = Vec::new();
        let mut hole_cursor = 0usize;

        for ev in sink.events {
            match ev {
                DraftEvent::Enter { start, state } => {
                    if start >= b_lo && start < b_hi {
                        emit_holes_before(&mut self.tape, &piece_holes, &mut hole_cursor, start);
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
                        emit_holes_before(&mut self.tape, &piece_holes, &mut hole_cursor, end);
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
                    let s = bounds.start.max(b_lo);
                    let e = bounds.end.min(b_hi);
                    if s < e {
                        let clamped = Bounds::new(s, e);
                        if text_slot != NONE_LINK && bounds.start < b_lo {
                            let _ = push_leaf_around_holes(
                                &mut self.tape,
                                &piece_holes,
                                &mut hole_cursor,
                                clamped,
                                (RecTag::SPACE, 2, 0, NONE_LINK),
                            );
                        } else {
                            let _ = push_leaf_around_holes(
                                &mut self.tape,
                                &piece_holes,
                                &mut hole_cursor,
                                clamped,
                                (tag, flag, rule_or_depth, text_slot),
                            );
                        }
                    }
                }
                DraftEvent::Host(_) => {}
            }
        }
        emit_hole_bounds(&mut self.tape, &piece_holes[hole_cursor..]);
    }

    fn commit_partitioned_inline_out(&mut self, inline_out: &InlineHostOut, holes: &[Bounds]) {
        let mut cloned_texts = inline_out.texts.clone();
        let mut cloned_attrs = inline_out.attrs.clone();
        let text_base = self.push_sink_texts(&mut cloned_texts);
        let attr_base = self.push_sink_attrs(&mut cloned_attrs);
        let b_lo = self.piece_bounds.start;
        let b_hi = self.piece_bounds.end;
        let piece_holes: Vec<Bounds> = holes
            .iter()
            .filter_map(|h| {
                let s = h.start.max(b_lo);
                let e = h.end.min(b_hi);
                (s < e).then(|| Bounds::new(s, e))
            })
            .collect();
        let mut open_stack: Vec<(usize, Option<OpenTapeHandle>)> = Vec::new();
        let mut open_delim_stack: Vec<Option<u32>> = Vec::new();
        let mut hole_cursor = 0usize;

        for ev in &inline_out.events {
            match *ev {
                DraftEvent::Enter { start, mut state } => {
                    if start >= b_lo && start < b_hi {
                        emit_holes_before(&mut self.tape, &piece_holes, &mut hole_cursor, start);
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
                        emit_holes_before(&mut self.tape, &piece_holes, &mut hole_cursor, end);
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
                    let s = bounds.start.max(b_lo);
                    let e = bounds.end.min(b_hi);
                    let leaf_idx = if s < e {
                        let clamped = Bounds::new(s, e);
                        if text_slot != NONE_LINK && bounds.start < b_lo {
                            let _ = push_leaf_around_holes(
                                &mut self.tape,
                                &piece_holes,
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
                            push_leaf_around_holes(
                                &mut self.tape,
                                &piece_holes,
                                &mut hole_cursor,
                                clamped,
                                (tag, flag, rule_or_depth, mapped_slot),
                            )
                        }
                    } else {
                        None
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
        emit_hole_bounds(&mut self.tape, &piece_holes[hole_cursor..]);
    }

    fn commit_claimed_events(&mut self, mut sink: ClaimSink, line_holes: &[Bounds]) {
        if !sink.texts.is_empty() || !sink.attrs.is_empty() {
            let _ = self.remap_state_side(ElemState::default(), None, &mut sink);
        }
        let mut local_stack: Vec<OpenTapeHandle> = Vec::new();
        let mut hole_cursor = 0usize;
        for ev in sink.events {
            match ev {
                DraftEvent::Enter { start, state } => {
                    emit_holes_before(&mut self.tape, line_holes, &mut hole_cursor, start);
                    let h = self.tape.enter(start, state);
                    local_stack.push(h);
                }
                DraftEvent::Exit { end, rule } => {
                    emit_holes_before(&mut self.tape, line_holes, &mut hole_cursor, end);
                    let h = local_stack.pop();
                    self.tape.exit(h, end, rule);
                }
                DraftEvent::Leaf {
                    bounds,
                    tag,
                    flag,
                    rule_or_depth,
                    text_slot,
                } => {
                    let _ = push_leaf_around_holes(
                        &mut self.tape,
                        line_holes,
                        &mut hole_cursor,
                        bounds,
                        (tag, flag, rule_or_depth, text_slot),
                    );
                }
                DraftEvent::Host(host) => {
                    emit_holes_before(
                        &mut self.tape,
                        line_holes,
                        &mut hole_cursor,
                        host.bounds.start,
                    );
                    let mut host_holes = Vec::new();
                    while hole_cursor < line_holes.len()
                        && line_holes[hole_cursor].start < host.bounds.end
                    {
                        let h = line_holes[hole_cursor];
                        let clamped =
                            Bounds::new(h.start.max(host.bounds.start), h.end.min(host.bounds.end));
                        if clamped.start < clamped.end {
                            host_holes.push(clamped);
                        }
                        if h.end <= host.bounds.end {
                            hole_cursor += 1;
                        } else {
                            break;
                        }
                    }
                    let host_id = self.tape.reserve_host();
                    self.queued_hosts.push((host_id, host, host_holes));
                }
            }
        }
        emit_hole_bounds(&mut self.tape, &line_holes[hole_cursor..]);
        self.drain_defs_into_emitted(&mut sink.defs);
    }

    fn commit_inline_out(&mut self, mut inline_out: InlineHostOut, holes: &[Bounds]) {
        let text_base = self.push_sink_texts(&mut inline_out.texts);
        let attr_base = self.push_sink_attrs(&mut inline_out.attrs);
        let mut open_stack: Vec<OpenTapeHandle> = Vec::new();
        let mut open_delim_stack: Vec<u32> = Vec::new();
        let mut hole_cursor = 0usize;

        for ev in inline_out.events {
            match ev {
                DraftEvent::Enter { start, mut state } => {
                    emit_holes_before(&mut self.tape, holes, &mut hole_cursor, start);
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
                    emit_holes_before(&mut self.tape, holes, &mut hole_cursor, end);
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
                    let leaf_idx = push_leaf_around_holes(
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
        emit_hole_bounds(&mut self.tape, &holes[hole_cursor..]);
    }

    fn emit_parsed_attrs_child(
        &mut self,
        attr_bounds: Bounds,
        parsed: crate::util::parts::ParsedAttrs,
    ) {
        let attr_slot = self.tape.push_attrs(parsed.attrs);
        let anchor_slot = parsed
            .anchor
            .map_or(NONE_LINK, |anc| self.tape.push_text(anc));
        let handle = self.tape.enter(
            attr_bounds.start,
            ElemState {
                rule: RuleId::ATTRIBUTES_INLINE,
                flag: 0,
                word_a: 0,
                word_b: 0,
                aux: (1u32 << 31) | attr_slot,
            },
        );
        if attr_bounds.start < attr_bounds.end {
            let open_end = (attr_bounds.start + 1).min(attr_bounds.end);
            let close_start = attr_bounds.end.saturating_sub(1).max(open_end);
            let open_idx = self.tape.push_leaf(
                Bounds::new(attr_bounds.start, open_end),
                RecTag::delimiter(MarkRole::Open, MarkState::Paired),
                u8::from(anchor_slot != NONE_LINK && open_end >= close_start),
                RuleId::ATTRIBUTES_INLINE.0,
                if open_end >= close_start {
                    anchor_slot
                } else {
                    NONE_LINK
                },
            );
            if open_end < close_start {
                self.tape.push_leaf(
                    Bounds::new(open_end, close_start),
                    RecTag::CONTENT,
                    u8::from(anchor_slot != NONE_LINK),
                    RuleId::ATTRIBUTES_INLINE.0,
                    anchor_slot,
                );
            }
            let close_idx = (close_start < attr_bounds.end)
                .then(|| {
                    self.tape.push_leaf(
                        Bounds::new(close_start, attr_bounds.end),
                        RecTag::delimiter(MarkRole::Close, MarkState::Paired),
                        0,
                        RuleId::ATTRIBUTES_INLINE.0,
                        NONE_LINK,
                    )
                })
                .flatten();
            if let (Some(o), Some(c)) = (open_idx, close_idx) {
                self.tape.link_delimiters(o, c);
            }
        }
        self.tape
            .exit(Some(handle), attr_bounds.end, RuleId::ATTRIBUTES_INLINE);
    }

    fn emit_block_id_child(&mut self, id_bounds: Bounds, id_val: &str, alone: bool) {
        let text_slot = self.tape.push_text(id_val);
        let handle = self.tape.enter(
            id_bounds.start,
            ElemState {
                rule: RuleId::BLOCK_IDENTIFIER,
                flag: u16::from(alone),
                word_a: 0,
                word_b: 0,
                aux: text_slot,
            },
        );
        if id_bounds.start + 2 <= id_bounds.end {
            let open_idx = self.tape.push_leaf(
                Bounds::new(id_bounds.start, id_bounds.start + 1),
                RecTag::delimiter(MarkRole::Open, MarkState::Paired),
                0,
                RuleId::BLOCK_IDENTIFIER.0,
                NONE_LINK,
            );
            if id_bounds.start + 1 < id_bounds.end - 1 {
                self.tape.push_leaf(
                    Bounds::new(id_bounds.start + 1, id_bounds.end - 1),
                    RecTag::CONTENT,
                    0,
                    RuleId::BLOCK_IDENTIFIER.0,
                    NONE_LINK,
                );
            }
            let close_idx = self.tape.push_leaf(
                Bounds::new(id_bounds.end - 1, id_bounds.end),
                RecTag::delimiter(MarkRole::Close, MarkState::Paired),
                0,
                RuleId::BLOCK_IDENTIFIER.0,
                NONE_LINK,
            );
            if let (Some(o), Some(c)) = (open_idx, close_idx) {
                self.tape.link_delimiters(o, c);
            }
        }
        self.tape
            .exit(Some(handle), id_bounds.end, RuleId::BLOCK_IDENTIFIER);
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
        (*host_bounds, false, host_holes),
        defs,
        (ahead_opt, cuts_opt),
        &mut barren,
    ))
}

fn skip_line_holes(mut pos: usize, limit: usize, holes: &[Bounds]) -> usize {
    let idx = holes.partition_point(|h| h.end <= pos);
    for h in &holes[idx..] {
        if h.start <= pos && pos < h.end {
            pos = h.end.min(limit);
        } else {
            break;
        }
    }
    pos
}

fn peel_setext_tail_attrs(
    store: &TextStore,
    table: &PhaseTable,
    prose_lines: &[Bounds],
    holes: &[Bounds],
) -> Option<(usize, Bounds, crate::util::parts::ParsedAttrs)> {
    use crate::util::parts::{peel_line_tail_attributes, skip_spaces_tabs, trim_end_spaces_tabs};
    let last_idx = prose_lines.len().checked_sub(1)?;
    let last_line = prose_lines[last_idx];
    let last_no_eol = strip_line_break_end(store, last_line);
    let last_start = skip_line_holes(last_line.start, last_no_eol, holes);
    let (text_end, brace_pos, parsed) = peel_line_tail_attributes(store, last_start, last_no_eol)?;
    if super::inline::inline_crosses_cut(
        store,
        table,
        Bounds::new(prose_lines[0].start, parsed.end_pos),
        holes,
        brace_pos,
    ) {
        return None;
    }
    let attr_bounds = Bounds::new(brace_pos, parsed.end_pos);
    let first_ink = skip_spaces_tabs(store, last_start, brace_pos);
    if text_end > first_ink {
        return Some((text_end, attr_bounds, parsed));
    }
    if last_idx >= 1 {
        let prev_line = prose_lines[last_idx - 1];
        let prev_no_eol = strip_line_break_end(store, prev_line);
        let prev_start = skip_line_holes(prev_line.start, prev_no_eol, holes);
        let mut slashes = 0usize;
        let mut pos = prev_no_eol;
        while pos > prev_start && store.byte_at(pos - 1) == Some(b'\\') {
            slashes += 1;
            pos -= 1;
        }
        if slashes % 2 == 1 {
            return None;
        }
        let trimmed_end = trim_end_spaces_tabs(store, prev_start, prev_no_eol);
        return Some((trimmed_end, attr_bounds, parsed));
    }
    Some((prose_lines[0].start, attr_bounds, parsed))
}

fn peel_paragraph_tail_id(
    store: &TextStore,
    prose_lines: &[Bounds],
    holes: &[Bounds],
    clean_end: usize,
) -> Option<(usize, Bounds, String, bool)> {
    use crate::util::parts::{is_block_id_char, trim_end_spaces_tabs};
    let last_idx = prose_lines.len().checked_sub(1)?;
    let last_line = prose_lines[last_idx];
    let last_end = strip_line_break_end(store, last_line).min(clean_end);
    let last_start = skip_line_holes(last_line.start, last_end, holes);
    let id_end = trim_end_spaces_tabs(store, last_start, last_end);
    if id_end < last_start + 3 || store.byte_at(id_end - 1) != Some(b'#') {
        return None;
    }
    let mut val_start = id_end - 1;
    while val_start > last_start && store.byte_at(val_start - 1).is_some_and(is_block_id_char) {
        val_start -= 1;
    }
    if val_start == last_start
        || val_start == id_end - 1
        || store.byte_at(val_start - 1) != Some(b'#')
    {
        return None;
    }
    let id_start = val_start - 1;
    let before_ws = trim_end_spaces_tabs(store, last_start, id_start);
    let alone = before_ws == last_start;
    if !alone && before_ws == id_start {
        return None;
    }
    let trimmed_end = if alone {
        let line_zero = store
            .line_at(last_start)
            .and_then(|line| store.line_start(line))
            .unwrap_or(0);
        let col_at_start = advance_col_with_virt(store, line_zero, last_start, 1, 0, 0);
        let (indent_cols, _) = scan_indent(
            store.cursor_in(Bounds::new(last_start, id_start)),
            col_at_start,
        );
        if indent_cols >= TAB_SIZE {
            return None;
        }
        if last_idx >= 1 {
            let prev_line = prose_lines[last_idx - 1];
            let prev_no_eol = strip_line_break_end(store, prev_line);
            let prev_start = skip_line_holes(prev_line.start, prev_no_eol, holes);
            trim_end_spaces_tabs(store, prev_start, prev_no_eol)
        } else {
            prose_lines[0].start
        }
    } else {
        before_ws
    };
    let id_val = store.slice_str(Bounds::new(val_start, id_end - 1));
    Some((trimmed_end, Bounds::new(id_start, id_end), id_val, alone))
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

/// Checks whether `cur` (starting at 1-based column `start_col`) is a shaped Setext
/// underline (`< 4` indent cols, `1+` `'-'` or `'='`, optional `' ' | '\t'` to EOL/EOF).
fn is_setext_underline_line(mut cur: RopeCursor<'_>, start_col: usize) -> bool {
    let (indent_cols, non_blank) = scan_indent(cur, start_col);
    if indent_cols >= TAB_SIZE {
        return false;
    }
    cur.advance_to(non_blank);
    let Some(marker @ (b'-' | b'=')) = cur.peek() else {
        return false;
    };
    while cur.peek() == Some(marker) {
        cur.step(1);
    }
    is_blank_rest(cur)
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

fn advance_col_with_virt(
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

fn push_merged_hole(holes: &mut Vec<Bounds>, next: Bounds) {
    if next.start >= next.end {
        return;
    }
    if let Some(last) = holes.last_mut() {
        if next.start <= last.end {
            last.end = last.end.max(next.end);
            return;
        }
    }
    holes.push(next);
}

fn flush_prefixes(tape: &mut TapeBuilder, held: &mut Vec<(u16, Bounds)>) {
    for (depth, bounds) in held.drain(..) {
        tape.push_leaf(bounds, RecTag::PREFIX, 0, depth, NONE_LINK);
    }
}

fn split_holes_at(holes: &[Bounds], cut_at: usize) -> (Vec<Bounds>, Vec<Bounds>) {
    let mut before = Vec::new();
    let mut after = Vec::new();
    for &h in holes {
        if h.end <= cut_at {
            before.push(h);
        } else if h.start >= cut_at {
            after.push(h);
        } else {
            before.push(Bounds::new(h.start, cut_at));
            after.push(Bounds::new(cut_at, h.end));
        }
    }
    (before, after)
}

fn emit_hole_bounds(tape: &mut TapeBuilder, holes: &[Bounds]) {
    for &h in holes {
        tape.push_leaf(h, RecTag::PREFIX, 0, 0, NONE_LINK);
    }
}

fn emit_holes_before(
    tape: &mut TapeBuilder,
    holes: &[Bounds],
    hole_cursor: &mut usize,
    limit: usize,
) {
    while *hole_cursor < holes.len() && holes[*hole_cursor].end <= limit {
        tape.push_leaf(holes[*hole_cursor], RecTag::PREFIX, 0, 0, NONE_LINK);
        *hole_cursor += 1;
    }
}

fn push_leaf_around_holes(
    tape: &mut TapeBuilder,
    holes: &[Bounds],
    hole_cursor: &mut usize,
    mut bounds: Bounds,
    (kind_rec, rec_bits, rule_or_depth, mut text_slot): (RecTag, u8, u16, u32),
) -> Option<u32> {
    emit_holes_before(tape, holes, hole_cursor, bounds.start);
    let mut first_idx = None;
    while *hole_cursor < holes.len() && holes[*hole_cursor].start < bounds.end {
        let h = holes[*hole_cursor];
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
    if bounds.start < bounds.end {
        let sub = tape.push_leaf(bounds, kind_rec, rec_bits, rule_or_depth, text_slot);
        if first_idx.is_none() {
            first_idx = sub;
        }
    }
    first_idx
}
