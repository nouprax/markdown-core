//! Sole `L2` line/block scheduler ([`Kernel::step_line`]) and piece tape assembler.

use super::inline::{run_inline_host_with_cuts, InlineHostOut};
use super::probe::{
    BarrenCache, BlockProbe, ByteMask, ClaimSink, ContOutcome, ContainerRunEndFn, DefLookup,
    DraftEvent, ElemState, FlowKind, HostSpan, Miss, OpenTapeHandle, PrefixLeaf, PriorCutFn,
    ProbeOutcome, SliceLimits, SliceResume, SpanAhead, TapeBuilder, SPLIT_CONT_LEAF,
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
    seeded_at_entry: bool,
    tape_pre_entered: bool,
}

type FlowSliceClaim = (
    ElemState,
    FlowKind,
    SliceResume,
    Option<(ElemState, FlowKind)>,
    Option<(usize, ElemState)>,
);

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
    ClaimSlice {
        rule: RuleId,
        cut_at: usize,
        state: ElemState,
        flow: FlowKind,
        resume: SliceResume,
        leaf_kept: Option<(ElemState, FlowKind)>,
        enter_folded: Option<(usize, ElemState)>,
        closed_cells: usize,
        row_fresh: bool,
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
    pub prefix_leaves: Vec<PrefixLeaf>,
}

/// Open `FlowKind::Prose` lines and container prefix holes carried across a piece seam.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HeldProse {
    pub state: ElemState,
    pub start: usize,
    pub lines: Vec<Bounds>,
    pub holes: HoleList,
    pub prefix_leaves: Vec<PrefixLeaf>,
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
    pub fold_prefixes: Vec<PrefixLeaf>,
    pub prefix_leaves: Vec<PrefixLeaf>,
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

/// Piece-relative inline host slot scheduled by [`Kernel::finish_piece_skeleton`].
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SkeletonHost {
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

/// Block-only piece skeleton emitted by [`Kernel::finish_piece_skeleton`] (`0` inline work).
#[derive(Clone, Debug)]
pub struct KernelSkeletonOut {
    pub tape: Box<[TapeRec]>,
    pub aux: TapeAux,
    pub hosts: Vec<SkeletonHost>,
    pub defs: Vec<DefRecord>,
    pub exit_containers: Vec<(ElemState, FlowKind)>,
    pub exit_leaf: Option<(ElemState, FlowKind)>,
    pub in_prose_body: bool,
    pub peers_at_depth: Vec<Option<ElemState>>,
    pub blanks_at_depth: Vec<bool>,
    pub headed_at_depth: Vec<bool>,
    pub min_held_depth: usize,
    pub max_read_to: usize,
    pub eof_closers: u16,
}

/// Borrowed entry checkpoint slice passed from `L4` into [`Kernel::scan_piece_skeleton`] (`L2`).
#[derive(Clone, Copy)]
pub struct PieceEntryRef<'a> {
    pub slice: SliceResume,
    pub containers: &'a [(ElemState, FlowKind)],
    pub leaf: Option<(ElemState, FlowKind)>,
    pub in_prose_body: bool,
    pub peers_at_depth: &'a [Option<ElemState>],
    pub blanks_at_depth: &'a [bool],
    pub headed_at_depth: &'a [bool],
}

/// Callback loading preceding `(prose_lines, prose_holes)` up to `pos` for multi-piece prose checks.
pub type PriorProseCtxFn<'a> = &'a dyn Fn(usize) -> (Vec<Bounds>, Vec<Bounds>);

/// Optional incremental lookup callbacks passed into [`Kernel::scan_piece_skeleton`] (`L2`).
#[derive(Clone, Copy, Default)]
pub struct PieceScanHooks<'a> {
    pub container_run_end: Option<ContainerRunEndFn<'a>>,
    pub prior_cut: Option<PriorCutFn<'a>>,
    pub prior_prose_ctx: Option<PriorProseCtxFn<'a>>,
}

/// Complete block-piece skeleton output returned by [`Kernel::scan_piece_skeleton`] (`L2`).
pub struct PieceScanOut {
    pub skeleton: KernelSkeletonOut,
    pub piece_end: usize,
    pub exit_slice: SliceResume,
    pub kept_depth: usize,
    pub held_depth: usize,
    pub ended_with_blank: bool,
    pub tail_blank_quotes: Option<u16>,
    pub row_cells: usize,
    pub row_fresh: bool,
    pub block_read_ahead: usize,
    pub lines_scanned: usize,
}

#[derive(Default)]
struct SkeletonBufs {
    tape_out: Vec<TapeRec>,
    remap: Vec<u32>,
    host_pos: Vec<u32>,
    host_spans: Vec<Bounds>,
    hosts: Vec<SkeletonHost>,
    defs: Vec<DefRecord>,
    exit_containers: Vec<(ElemState, FlowKind)>,
    peers: Vec<Option<ElemState>>,
    blanks: Vec<bool>,
    headed: Vec<bool>,
}

/// Borrowed block-piece skeleton output returned by [`PieceScanner::scan_piece`] (`L2`).
pub struct PieceScanRef<'s> {
    pub tape: Box<[TapeRec]>,
    pub aux: TapeAux,
    pub hosts: &'s mut [SkeletonHost],
    pub defs: &'s mut Vec<DefRecord>,
    pub exit_containers: &'s [(ElemState, FlowKind)],
    pub exit_leaf: Option<(ElemState, FlowKind)>,
    pub in_prose_body: bool,
    pub peers_at_depth: &'s [Option<ElemState>],
    pub blanks_at_depth: &'s [bool],
    pub headed_at_depth: &'s [bool],
    pub min_held_depth: usize,
    pub max_read_to: usize,
    pub eof_closers: u16,
    pub piece_end: usize,
    pub exit_slice: SliceResume,
    pub kept_depth: usize,
    pub held_depth: usize,
    pub ended_with_blank: bool,
    pub tail_blank_quotes: Option<u16>,
    pub row_cells: usize,
    pub row_fresh: bool,
    pub block_read_ahead: usize,
    pub lines_scanned: usize,
}

struct KernelMem {
    stack: Vec<ElemState>,
    stack_flows: Vec<FlowKind>,
    stack_handles: Vec<Option<OpenTapeHandle>>,
    prose_lines: Vec<Bounds>,
    prose_holes: HoleList,
    prior_prose_lines: Vec<Bounds>,
    prior_prose_holes: HoleList,
    prefix_leaves: Vec<PrefixLeaf>,
    peer_at_depth: Vec<Option<PeerSlot>>,
    blank_at_depth: Vec<bool>,
    headed_at_depth: Vec<bool>,
    barren: BarrenCache,
    tape: TapeBuilder,
    emitted_defs: Vec<DefRecord>,
    unresolved_defs: Vec<(DefKey, Bounds)>,
    sink: ClaimSink,
    claimed_buf: ClaimSink,
    claim_stack_buf: Vec<(usize, RuleId, Option<OpenTapeHandle>)>,
    queued_hosts: Vec<(u32, HostSpan, HoleList, (bool, bool))>,
    settled_cross_prose: Vec<SettledProse>,
    settled_mid_hosts: Vec<MidHost>,
    mid_host_slots: Vec<(u64, u32)>,
    out_mid_ops: Vec<MidTapeOp>,
}

impl Default for KernelMem {
    fn default() -> Self {
        Self {
            stack: Vec::new(),
            stack_flows: Vec::new(),
            stack_handles: Vec::new(),
            prose_lines: Vec::new(),
            prose_holes: HoleList::new(),
            prior_prose_lines: Vec::new(),
            prior_prose_holes: HoleList::new(),
            prefix_leaves: Vec::new(),
            peer_at_depth: Vec::new(),
            blank_at_depth: Vec::new(),
            headed_at_depth: Vec::new(),
            barren: BarrenCache::new(),
            tape: TapeBuilder::new(Bounds::new(0, 0)),
            emitted_defs: Vec::new(),
            unresolved_defs: Vec::new(),
            sink: ClaimSink::default(),
            claimed_buf: ClaimSink::default(),
            claim_stack_buf: Vec::new(),
            queued_hosts: Vec::new(),
            settled_cross_prose: Vec::new(),
            settled_mid_hosts: Vec::new(),
            mid_host_slots: Vec::new(),
            out_mid_ops: Vec::new(),
        }
    }
}

/// Reusable `L2` block-piece skeleton scanner retaining scratch buffers across pieces.
#[derive(Default)]
pub struct PieceScanner {
    main_mem: KernelMem,
    probe_mem: KernelMem,
    bufs: SkeletonBufs,
    probe_bufs: SkeletonBufs,
    exit_buf: BlockExitState,
    probe_exit_buf: BlockExitState,
    base_containers_buf: Vec<(ElemState, FlowKind)>,
    combined_lines_buf: Vec<Bounds>,
    combined_holes_buf: Vec<Bounds>,
    probe_sink_buf: ClaimSink,
    blank_bufs: BlankMatchBufs,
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
    prior_prose_lines: Vec<Bounds>,
    prior_prose_holes: HoleList,
    prefix_leaves: Vec<PrefixLeaf>,
    peer_at_depth: Vec<Option<PeerSlot>>,
    blank_at_depth: Vec<bool>,
    headed_at_depth: Vec<bool>,
    barren: BarrenCache,
    tape: TapeBuilder,
    emitted_defs: Vec<DefRecord>,
    unresolved_defs: Vec<(DefKey, Bounds)>,
    folded_cross_prior: Option<ElemState>,
    sink: ClaimSink,
    claimed_buf: ClaimSink,
    claim_stack_buf: Vec<(usize, RuleId, Option<OpenTapeHandle>)>,
    queued_hosts: Vec<(u32, HostSpan, HoleList, (bool, bool))>,
    settled_cross_prose: Vec<SettledProse>,
    settled_mid_hosts: Vec<MidHost>,
    mid_host_slots: Vec<(u64, u32)>,
    out_mid_ops: Vec<MidTapeOp>,
    resume_pos: usize,
    cross_prose_end: usize,
    front_prose_slot: Option<u32>,
    next_def_ord: u32,
    next_mid_seq: u32,
    min_held_depth: usize,
    eof_closers: u16,
    slice_limits: Option<SliceLimits<'a>>,
    exit_slice: SliceResume,
    slice_cut_end: Option<usize>,
    slice_closed_cells: usize,
    slice_row_fresh: bool,
    has_slice_metrics: bool,
    first_settled_def_end: Option<usize>,
    container_run_end: Option<ContainerRunEndFn<'a>>,
}

type FinishedSkeleton = (
    Box<[TapeRec]>,
    TapeAux,
    Option<(ElemState, FlowKind)>,
    bool,
    usize,
    usize,
    u16,
);

impl<'a> Kernel<'a> {
    pub fn new(
        text: &'a TextStore,
        table: &'a PhaseTable,
        piece_owner: OwnerId,
        piece_bounds: Bounds,
        defs: DefLookup<'a>,
    ) -> Self {
        Self::from_mem(
            text,
            table,
            piece_owner,
            piece_bounds,
            defs,
            KernelMem::default(),
        )
    }

    fn from_mem(
        text: &'a TextStore,
        table: &'a PhaseTable,
        piece_owner: OwnerId,
        piece_bounds: Bounds,
        defs: DefLookup<'a>,
        mut mem: KernelMem,
    ) -> Self {
        mem.stack.clear();
        mem.stack_flows.clear();
        mem.stack_handles.clear();
        mem.prose_lines.clear();
        mem.prose_holes.clear();
        mem.prior_prose_lines.clear();
        mem.prior_prose_holes.clear();
        mem.prefix_leaves.clear();
        mem.peer_at_depth.clear();
        mem.peer_at_depth.push(None);
        mem.blank_at_depth.clear();
        mem.blank_at_depth.push(false);
        mem.headed_at_depth.clear();
        mem.headed_at_depth.push(false);
        mem.barren.clear();
        mem.tape.reset(piece_bounds, text.len_bytes());
        mem.emitted_defs.clear();
        mem.unresolved_defs.clear();
        mem.sink.clear();
        mem.queued_hosts.clear();
        mem.settled_cross_prose.clear();
        mem.settled_mid_hosts.clear();
        mem.mid_host_slots.clear();
        mem.out_mid_ops.clear();
        Self {
            text,
            table,
            piece_owner,
            piece_bounds,
            defs,
            stack: mem.stack,
            stack_flows: mem.stack_flows,
            stack_handles: mem.stack_handles,
            active_leaf: None,
            prose_lines: mem.prose_lines,
            prose_holes: mem.prose_holes,
            prior_prose_lines: mem.prior_prose_lines,
            prior_prose_holes: mem.prior_prose_holes,
            prefix_leaves: mem.prefix_leaves,
            peer_at_depth: mem.peer_at_depth,
            blank_at_depth: mem.blank_at_depth,
            headed_at_depth: mem.headed_at_depth,
            barren: mem.barren,
            tape: mem.tape,
            emitted_defs: mem.emitted_defs,
            unresolved_defs: mem.unresolved_defs,
            folded_cross_prior: None,
            sink: mem.sink,
            claimed_buf: mem.claimed_buf,
            claim_stack_buf: mem.claim_stack_buf,
            queued_hosts: mem.queued_hosts,
            settled_cross_prose: mem.settled_cross_prose,
            settled_mid_hosts: mem.settled_mid_hosts,
            mid_host_slots: mem.mid_host_slots,
            out_mid_ops: mem.out_mid_ops,
            resume_pos: piece_bounds.start,
            cross_prose_end: 0,
            front_prose_slot: None,
            next_def_ord: 0,
            next_mid_seq: 0,
            min_held_depth: usize::MAX,
            eof_closers: 0,
            slice_limits: None,
            exit_slice: SliceResume::LINE_START,
            slice_cut_end: None,
            slice_closed_cells: 0,
            slice_row_fresh: false,
            has_slice_metrics: false,
            first_settled_def_end: None,
            container_run_end: None,
        }
    }

    fn into_mem(self) -> KernelMem {
        KernelMem {
            stack: self.stack,
            stack_flows: self.stack_flows,
            stack_handles: self.stack_handles,
            prose_lines: self.prose_lines,
            prose_holes: self.prose_holes,
            prior_prose_lines: self.prior_prose_lines,
            prior_prose_holes: self.prior_prose_holes,
            prefix_leaves: self.prefix_leaves,
            peer_at_depth: self.peer_at_depth,
            blank_at_depth: self.blank_at_depth,
            headed_at_depth: self.headed_at_depth,
            barren: self.barren,
            tape: self.tape,
            emitted_defs: self.emitted_defs,
            unresolved_defs: self.unresolved_defs,
            sink: self.sink,
            claimed_buf: self.claimed_buf,
            claim_stack_buf: self.claim_stack_buf,
            queued_hosts: self.queued_hosts,
            settled_cross_prose: self.settled_cross_prose,
            settled_mid_hosts: self.settled_mid_hosts,
            mid_host_slots: self.mid_host_slots,
            out_mid_ops: self.out_mid_ops,
        }
    }

    /// Resets `self` for scanning `piece_bounds`, clearing internal containers while preserving
    /// allocated heap capacities across pieces.
    pub fn reset_for_piece(
        &mut self,
        piece_owner: OwnerId,
        piece_bounds: Bounds,
        defs: DefLookup<'a>,
    ) {
        self.piece_owner = piece_owner;
        self.piece_bounds = piece_bounds;
        self.defs = defs;
        self.stack.clear();
        self.stack_flows.clear();
        self.stack_handles.clear();
        self.active_leaf = None;
        self.prose_lines.clear();
        self.prose_holes.clear();
        self.prior_prose_lines.clear();
        self.prior_prose_holes.clear();
        self.prefix_leaves.clear();
        self.peer_at_depth.clear();
        self.peer_at_depth.push(None);
        self.blank_at_depth.clear();
        self.blank_at_depth.push(false);
        self.headed_at_depth.clear();
        self.headed_at_depth.push(false);
        self.barren.clear();
        self.tape.reset(piece_bounds, self.text.len_bytes());
        self.emitted_defs.clear();
        self.unresolved_defs.clear();
        self.folded_cross_prior = None;
        self.sink.clear();
        self.queued_hosts.clear();
        self.settled_cross_prose.clear();
        self.settled_mid_hosts.clear();
        self.mid_host_slots.clear();
        self.out_mid_ops.clear();
        self.resume_pos = piece_bounds.start;
        self.cross_prose_end = 0;
        self.front_prose_slot = None;
        self.next_def_ord = 0;
        self.next_mid_seq = 0;
        self.min_held_depth = usize::MAX;
        self.eof_closers = 0;
        self.slice_limits = None;
        self.exit_slice = SliceResume::LINE_START;
        self.slice_cut_end = None;
        self.slice_closed_cells = 0;
        self.slice_row_fresh = false;
        self.has_slice_metrics = false;
        self.first_settled_def_end = None;
        self.container_run_end = None;
    }

    fn take_sink(&mut self) -> ClaimSink {
        let mut out = core::mem::take(&mut self.claimed_buf);
        out.clear();
        core::mem::swap(&mut self.sink, &mut out);
        out
    }

    fn return_sink(&mut self, mut sink: ClaimSink) {
        sink.clear();
        self.claimed_buf = sink;
    }

    pub fn set_slice_limits(&mut self, limits: Option<SliceLimits<'a>>) {
        self.slice_limits = limits;
    }

    pub fn set_container_run_end(&mut self, hook: ContainerRunEndFn<'a>) {
        self.container_run_end = Some(hook);
    }

    #[must_use]
    pub fn min_held_depth(&self) -> usize {
        self.min_held_depth
    }

    /// True iff the active leaf seeded at piece entry is still open without having closed.
    #[must_use]
    pub fn continued_prior_leaf(&self) -> bool {
        self.active_leaf
            .as_ref()
            .is_some_and(|leaf| leaf.seeded_at_entry)
    }

    /// Configures whether an inherited `FlowKind::Prose` leaf already emitted `ENTER` on a prior piece.
    pub fn set_prior_prose_body(&mut self, in_prose_body: bool) {
        if let Some(leaf) = self.active_leaf.as_mut() {
            if leaf.flow == FlowKind::Prose {
                leaf.tape_pre_entered = in_prose_body;
            }
        }
    }

    /// Seeds preceding prose lines and container-prefix holes of an open `FlowKind::Prose` block
    /// from earlier pieces so cross-piece `FoldPrior` probes see the full active prose span.
    pub fn seed_prior_prose_context(&mut self, lines: &[Bounds], holes: &[Bounds]) {
        self.prior_prose_lines.clear();
        self.prior_prose_lines.extend_from_slice(lines);
        self.prior_prose_holes.clear();
        for &h in holes {
            self.prior_prose_holes.push_merged(h);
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
            self.prefix_leaves.clone_from(&held.prefix_leaves);
            self.active_leaf = Some(ActiveLeaf {
                state: held.state,
                flow: FlowKind::Prose,
                handle: None,
                start: held.start,
                seeded_at_entry: true,
                tape_pre_entered: false,
            });
        }
        self.resume_pos = exit.resume_pos.max(self.piece_bounds.start);
        self.cross_prose_end = exit.cross_prose_end;
        if exit.cross_prose_end > self.piece_bounds.start {
            self.front_prose_slot = Some(self.tape.reserve_host());
        }
        let in_mid_enter = |rule: RuleId, aux: u32, ops: &[MidTapeOp]| {
            aux == NONE_LINK
                || ops.iter().any(|op| {
                    matches!(
                        op,
                        MidTapeOp::Enter { state, .. } if state.rule == rule && state.aux == aux
                    )
                })
        };
        for st in &mut self.stack {
            if !in_mid_enter(st.rule, st.aux, &exit.mid_ops) {
                st.aux = NONE_LINK;
            }
        }
        if let Some(ref mut leaf) = self.active_leaf {
            if !in_mid_enter(leaf.state.rule, leaf.state.aux, &exit.mid_ops) {
                leaf.state.aux = NONE_LINK;
            }
        }
        for slot in self.peer_at_depth.iter_mut().flatten() {
            if !in_mid_enter(slot.state.rule, slot.state.aux, &exit.mid_ops) {
                slot.state.aux = NONE_LINK;
            }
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
                seeded_at_entry: true,
                tape_pre_entered: true,
            });
        }
    }

    fn emit_mid_ops(&mut self, ops: &[MidTapeOp]) {
        let b_lo = self.piece_bounds.start;
        let b_hi = self.piece_bounds.end;
        let doc_len = self.text.len_bytes();
        let mut local_enters: Vec<(usize, RuleId, Option<OpenTapeHandle>)> = Vec::new();
        let mut rebinds: Vec<(RuleId, u32, u32)> = Vec::new();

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
                            rebinds.push((local_state.rule, old_aux, local_state.aux));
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
        self.rebind_inherited_aux(&rebinds);
    }

    fn rebind_inherited_aux(&mut self, rebinds: &[(RuleId, u32, u32)]) {
        if rebinds.is_empty() {
            return;
        }
        let map_one = |st: &mut ElemState| {
            for &(rule, old_aux, new_aux) in rebinds {
                if st.rule == rule && st.aux == old_aux {
                    st.aux = new_aux;
                    break;
                }
            }
        };
        for st in &mut self.stack {
            map_one(st);
        }
        if let Some(ref mut leaf) = self.active_leaf {
            map_one(&mut leaf.state);
        }
        for slot in self.peer_at_depth.iter_mut().flatten() {
            map_one(&mut slot.state);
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

    fn schedule_linked_host(&mut self, span: HostSpan, holes: HoleList, links: (bool, bool)) {
        let b_lo = self.piece_bounds.start;
        let b_hi = self.piece_bounds.end;
        if span.bounds.start >= b_lo && span.bounds.end <= b_hi {
            let host_id = self.tape.reserve_host();
            self.queued_hosts.push((host_id, span, holes, links));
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
        self.settled_mid_hosts.push(MidHost {
            id,
            span,
            holes,
            prefix_leaves: self.prefix_leaves.clone(),
        });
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
        let mut held_prefixes: Vec<PrefixLeaf> = Vec::new();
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
                        let mut pushed_any = false;
                        for ev in &self.sink.events {
                            if let DraftEvent::Leaf {
                                bounds,
                                tag,
                                flag,
                                rule_or_depth,
                                ..
                            } = *ev
                            {
                                if bounds.start < bounds.end {
                                    let pl = PrefixLeaf {
                                        bounds,
                                        tag,
                                        flag,
                                        depth: rule_or_depth,
                                    };
                                    held_prefixes.push(pl);
                                    self.prefix_leaves.push(pl);
                                    pushed_any = true;
                                }
                            }
                        }
                        if !pushed_any {
                            let pl = PrefixLeaf {
                                bounds: p_bounds,
                                tag: RecTag::PREFIX,
                                flag: 0,
                                depth: matched_depth as u16,
                            };
                            held_prefixes.push(pl);
                            self.prefix_leaves.push(pl);
                        }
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
                    self.min_held_depth = self.min_held_depth.min(matched_depth);
                    let close_at = cur.pos();
                    let claimed = self.take_sink();
                    deferred_close = Some((matched_depth, close_at, next_pos, state, claimed));
                    matched_depth += 1;
                }
                ContOutcome::ContinueSlice { read_to, .. } | ContOutcome::End { read_to } => {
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
                    self.min_held_depth = self.min_held_depth.min(close_depth);
                    self.close_active_leaf(prev_end);
                    self.close_containers_from(close_depth + 1, prev_end);
                    self.flush_prefixes(&mut held_prefixes);
                    if claimed.events.is_empty() {
                        self.return_sink(claimed);
                        if close_at < next_pos {
                            let _ = self.tape_push_leaf(
                                Bounds::new(close_at, next_pos),
                                RecTag::delimiter(MarkRole::Close, MarkState::Paired),
                                0,
                                state.rule.0,
                                NONE_LINK,
                            );
                        }
                    } else {
                        self.commit_claimed_events(claimed, HoleSlice::NONE);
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
        self.min_held_depth = self.min_held_depth.min(matched_depth);

        let full_depth = self.stack.len();
        let prose_open = matches!(self.active_flow(), Some(FlowKind::Prose));
        let headed_open = self.active_flow().is_none()
            && !self.blank_before_at(full_depth)
            && self.headed_before_at(full_depth);
        let prior_prose_interrupted = self.active_flow().is_none()
            && !self.blank_before_at(full_depth)
            && self
                .prior_peer_at(full_depth)
                .is_some_and(|p| self.table.is_prose_fallback(p.rule));

        let mut pierced = false;
        if !concrete_raw {
            let interrupts_prose_at_full = prose_open || prior_prose_interrupted;
            while let Some((open_start, next_pos, next_virt, state, flow, claimed)) = self
                .probe_open_container(
                    &mut cur,
                    line,
                    (col, virt_spaces),
                    matched_depth,
                    (
                        matched_depth == full_depth && interrupts_prose_at_full && !pierced,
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
        let can_continue_prose = prose_open || headed_open || prior_prose_interrupted;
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
        let prose_interrupt =
            prose_open || (is_lazy && headed_open) || (!pierced && prior_prose_interrupted);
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
                if self.prose_lines.is_empty() {
                    self.flush_prefixes(&mut held_prefixes);
                    let mut post_holes = HoleList::new();
                    let first = line_holes.as_slice().partition_end_le(flow_start);
                    for slot in &line_holes.as_slice().spans()[first..] {
                        let h = slot.bounds;
                        post_holes.push_merged(Bounds::new(h.start.max(flow_start), h.end));
                    }
                    self.append_prose_line(flow_start, line.end, post_holes.as_slice());
                } else {
                    self.append_prose_line(flow_start, line.end, line_holes.as_slice());
                }
            }
            FlowPick::Claim {
                rule,
                next_pos,
                state,
                flow,
            } if is_lazy && headed_open && self.table.is_prose_fallback(rule) => {
                let claimed = self.take_sink();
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
                let claimed = self.take_sink();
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
            FlowPick::ClaimSlice {
                rule,
                cut_at,
                state,
                resume,
                leaf_kept,
                closed_cells,
                row_fresh,
                ..
            } if prose_open && self.table.is_prose_fallback(rule) => {
                let claimed = self.take_sink();
                self.flush_prefixes(&mut held_prefixes);
                let pre_entered = self
                    .active_leaf
                    .as_ref()
                    .is_some_and(|l| l.tape_pre_entered);
                if !pre_entered {
                    let enter_st = self.active_leaf.as_ref().map_or(state, |l| l.state);
                    let _ = self.tape_enter(flow_start, enter_st, false);
                }
                let mut post_holes = HoleList::new();
                let first = line_holes.as_slice().partition_end_le(flow_start);
                for slot in &line_holes.as_slice().spans()[first..] {
                    let h = slot.bounds;
                    if h.start < cut_at {
                        post_holes
                            .push_merged(Bounds::new(h.start.max(flow_start), h.end.min(cut_at)));
                    }
                }
                self.commit_claimed_events(claimed, post_holes.as_slice());
                self.exit_slice = resume;
                self.slice_cut_end = (!resume.is_line_start()).then_some(cut_at);
                self.slice_closed_cells = closed_cells;
                self.slice_row_fresh = row_fresh;
                self.has_slice_metrics = true;
                let depth = self.stack.len();
                self.ensure_depth_slots(depth);
                self.blank_at_depth[depth] = false;
                self.headed_at_depth[depth] = false;
                if let Some((kept_st, kept_fl)) = leaf_kept {
                    self.active_leaf = Some(ActiveLeaf {
                        state: kept_st,
                        flow: kept_fl,
                        handle: None,
                        start: flow_start,
                        seeded_at_entry: false,
                        tape_pre_entered: true,
                    });
                    self.peer_at_depth[depth] = Some(PeerSlot {
                        state: kept_st,
                        handle: None,
                    });
                } else {
                    self.active_leaf = None;
                }
            }
            FlowPick::ClaimSlice {
                rule,
                cut_at,
                state,
                flow,
                resume,
                leaf_kept,
                enter_folded,
                closed_cells,
                row_fresh,
            } if is_lazy && headed_open && self.table.is_prose_fallback(rule) => {
                let claimed = self.take_sink();
                self.flush_prefixes(&mut held_prefixes);
                self.commit_flow_slice_claim(
                    self.stack.len(),
                    (flow_start, cut_at),
                    (state, flow, resume, leaf_kept, enter_folded),
                    (closed_cells, row_fresh),
                    claimed,
                    HoleSlice::NONE,
                );
            }
            FlowPick::ClaimSlice {
                cut_at,
                state,
                flow,
                resume,
                leaf_kept,
                enter_folded,
                closed_cells,
                row_fresh,
                ..
            } => {
                let claimed = self.take_sink();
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
                self.commit_flow_slice_claim(
                    claim_depth,
                    (flow_start, cut_at),
                    (state, flow, resume, leaf_kept, enter_folded),
                    (closed_cells, row_fresh),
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
                let claimed = self.take_sink();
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
        self.commit_partitioned_inline_out(inline_out, host.holes.as_slice(), &host.prefix_leaves);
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
                prefix_leaves: self.prefix_leaves.clone(),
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

    fn write_checkpoint_exit(&self, out: &mut BlockExitState) {
        out.containers.clear();
        out.containers.extend(
            self.stack
                .iter()
                .copied()
                .zip(self.stack_flows.iter().copied()),
        );
        out.leaf = self
            .active_leaf
            .as_ref()
            .map(|active| (active.state, active.flow));
        out.top_peer = self.prior_peer_at(self.stack.len());
        let max_depth = self.stack.len();
        out.peers_at_depth.clear();
        out.blanks_at_depth.clear();
        out.headed_at_depth.clear();
        for d in 0..=max_depth {
            out.peers_at_depth.push(self.prior_peer_at(d));
            out.blanks_at_depth.push(self.blank_before_at(d));
            out.headed_at_depth.push(self.headed_before_at(d));
        }
        out.resume_pos = self.resume_pos;
        out.cross_prose_end = self.cross_prose_end;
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
        for (host_id, host_span, holes, _links) in hosts {
            self.barren.clear();
            let mut inline_out: InlineHostOut = run_inline_host_with_cuts(
                self.text,
                self.table,
                self.piece_owner,
                (
                    host_span.bounds,
                    host_span.host_delim,
                    host_span.slot == 0,
                    holes.as_slice(),
                ),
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

    /// Seeds shift-invariant container, active-leaf, and per-depth peer/blank/header states
    /// at the entry boundary of an incremental piece (`L2`).
    pub fn seed_checkpoint(
        &mut self,
        containers: &[(ElemState, FlowKind)],
        leaf: Option<(ElemState, FlowKind)>,
        (peers, blanks, headed): (&[Option<ElemState>], &[bool], &[bool]),
    ) {
        self.resume_from(containers, leaf, None);
        let depth = self.stack.len();
        self.peer_at_depth.clear();
        for d in 0..=depth {
            self.peer_at_depth
                .push(peers.get(d).copied().flatten().map(|state| PeerSlot {
                    state,
                    handle: None,
                }));
        }
        self.blank_at_depth.clear();
        for d in 0..=depth {
            self.blank_at_depth
                .push(blanks.get(d).copied().unwrap_or(false));
        }
        self.headed_at_depth.clear();
        for d in 0..=depth {
            self.headed_at_depth
                .push(headed.get(d).copied().unwrap_or(false));
        }
    }

    /// Finalizes a block-only piece skeleton without running inline hosts (`0` inline work),
    /// preserving [`RecTag::HOST`] splice markers and multi-piece prose linkage flags (`L2`).
    pub fn finish_piece_skeleton(
        mut self,
        prose_continues_next: bool,
        non_prose_close_end: Option<usize>,
        close_containers_at_eof: bool,
    ) -> KernelSkeletonOut {
        let mut bufs = SkeletonBufs::default();
        let (tape, aux, exit_leaf, in_prose_body, min_held_depth, max_read_to, eof_closers) = self
            .finish_skeleton_into(
                (
                    prose_continues_next,
                    non_prose_close_end,
                    close_containers_at_eof,
                ),
                &mut bufs,
            );
        KernelSkeletonOut {
            tape,
            aux,
            hosts: bufs.hosts,
            defs: bufs.defs,
            exit_containers: bufs.exit_containers,
            exit_leaf,
            in_prose_body,
            peers_at_depth: bufs.peers,
            blanks_at_depth: bufs.blanks,
            headed_at_depth: bufs.headed,
            min_held_depth,
            max_read_to,
            eof_closers,
        }
    }

    #[allow(clippy::too_many_lines)]
    fn finish_skeleton_into(
        &mut self,
        (prose_continues_next, non_prose_close_end, close_containers_at_eof): (
            bool,
            Option<usize>,
            bool,
        ),
        bufs: &mut SkeletonBufs,
    ) -> FinishedSkeleton {
        let b_lo = self.piece_bounds.start;
        let b_hi = self.piece_bounds.end;

        let mut prose_body_open = false;
        if !self.exit_slice.is_line_start() {
            prose_body_open = self
                .active_leaf
                .as_ref()
                .is_some_and(|l| l.flow == FlowKind::Prose);
            if self
                .active_leaf
                .as_ref()
                .is_some_and(|l| matches!(l.flow, FlowKind::OneLine | FlowKind::ContainerHeader))
            {
                self.active_leaf = None;
            }
        } else if self
            .active_leaf
            .as_ref()
            .is_some_and(|l| l.flow == FlowKind::Prose)
        {
            let depth = self.stack.len();
            let saved_prose = self
                .active_leaf
                .as_ref()
                .map(|l| (l.state, l.tape_pre_entered));
            if let Some((_, false)) = saved_prose {
                self.settle_front_content_defs(depth, !prose_continues_next);
            }
            if prose_continues_next {
                if let Some(leaf) = self.active_leaf.clone() {
                    if leaf.flow == FlowKind::Prose && !self.prose_lines.is_empty() {
                        let start = self.prose_lines[0].start;
                        let host_end = self.prose_lines[self.prose_lines.len() - 1].end.min(b_hi);
                        let all_holes = core::mem::take(&mut self.prose_holes);
                        self.prose_lines.clear();
                        if !leaf.tape_pre_entered {
                            let _ = self.tape_enter(start, leaf.state, false);
                        }
                        let host_id = self.tape.reserve_host();
                        self.queued_hosts.push((
                            host_id,
                            HostSpan {
                                bounds: Bounds::new(start, host_end),
                                slot: 0,
                                host_delim: None,
                                links: None,
                            },
                            all_holes,
                            (leaf.tape_pre_entered, true),
                        ));
                        prose_body_open = true;
                    } else {
                        prose_body_open = leaf.tape_pre_entered;
                    }
                } else if let Some((prose_st, entered)) = saved_prose {
                    self.active_leaf = Some(ActiveLeaf {
                        state: prose_st,
                        flow: FlowKind::Prose,
                        handle: None,
                        start: b_hi,
                        seeded_at_entry: false,
                        tape_pre_entered: entered,
                    });
                    self.ensure_depth_slots(depth);
                    self.peer_at_depth[depth] = Some(PeerSlot {
                        state: prose_st,
                        handle: None,
                    });
                    prose_body_open = entered;
                }
            } else {
                let close_at = non_prose_close_end.unwrap_or(b_hi);
                self.close_active_leaf(close_at);
            }
        } else if let Some(close_at) = non_prose_close_end {
            self.close_active_leaf(close_at);
        }

        if close_containers_at_eof {
            self.close_containers_from(0, b_hi);
        }

        let max_depth = self.stack.len();
        bufs.peers.clear();
        bufs.blanks.clear();
        bufs.headed.clear();
        for d in 0..=max_depth {
            bufs.peers.push(self.prior_peer_at(d));
            bufs.blanks.push(self.blank_before_at(d));
            bufs.headed.push(self.headed_before_at(d));
        }

        bufs.exit_containers.clear();
        bufs.exit_containers.extend(
            self.stack
                .iter()
                .copied()
                .zip(self.stack_flows.iter().copied()),
        );
        let exit_leaf = self.active_leaf.take().map(|l| (l.state, l.flow));

        let mut max_host_id = 0usize;
        for &(hid, _, _, _) in &self.queued_hosts {
            max_host_id = max_host_id.max(hid as usize + 1);
        }
        bufs.host_spans.clear();
        bufs.host_spans.resize(max_host_id, Bounds::new(0, 0));
        for &(hid, ref hspan, _, _) in &self.queued_hosts {
            let rs = hspan.bounds.start.clamp(b_lo, b_hi) - b_lo;
            let re = hspan.bounds.end.clamp(b_lo, b_hi).max(b_lo + rs) - b_lo;
            bufs.host_spans[hid as usize] = Bounds::new(rs, re);
        }

        let min_held = self.min_held_depth;
        bufs.defs.clear();
        bufs.defs.append(&mut self.emitted_defs);
        let (tape, aux, max_read_to) = self.tape.seal_skeleton_into(
            &bufs.host_spans,
            (&mut bufs.tape_out, &mut bufs.remap, &mut bufs.host_pos),
        );

        bufs.hosts.clear();
        for (hid, hspan, hholes, (linked_prev, linked_next)) in self.queued_hosts.drain(..) {
            let rel_b = bufs.host_spans[hid as usize];
            let (rel_holes, rel_hole_leaves) = if hholes.is_empty() {
                (
                    Box::new([]) as Box<[Bounds]>,
                    Box::new([]) as Box<[PrefixLeaf]>,
                )
            } else {
                let mut rel_holes_vec = Vec::with_capacity(hholes.len());
                let mut rel_leaves_vec = Vec::new();
                for hb in hholes.as_slice().iter_bounds() {
                    let s = hb.start.max(b_lo);
                    let e = hb.end.min(b_hi);
                    if s < e {
                        rel_holes_vec.push(Bounds::new(s - b_lo, e - b_lo));
                        for_each_hole_leaf(
                            &self.prefix_leaves,
                            Bounds::new(s, e),
                            |lb, tag, flag, depth| {
                                rel_leaves_vec.push(PrefixLeaf {
                                    bounds: Bounds::new(lb.start - b_lo, lb.end - b_lo),
                                    tag,
                                    flag,
                                    depth,
                                });
                            },
                        );
                    }
                }
                (
                    rel_holes_vec.into_boxed_slice(),
                    rel_leaves_vec.into_boxed_slice(),
                )
            };
            bufs.hosts.push(SkeletonHost {
                rel_bounds: rel_b,
                rel_holes,
                rel_hole_leaves,
                host_delim: hspan.host_delim,
                trim_outer_ws: hspan.slot == 0,
                linked_prev,
                linked_next,
                is_cell: hspan.host_delim.is_some(),
                tape_pos: bufs.host_pos.get(hid as usize).copied().unwrap_or(0),
            });
        }
        bufs.hosts.sort_by_key(|h| h.tape_pos);

        (
            tape,
            aux,
            exit_leaf,
            prose_body_open,
            min_held,
            max_read_to,
            self.eof_closers,
        )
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
                    slice_limits: self.slice_limits,
                    indent_cols,
                    start_col: 1,
                    virt_spaces: 0,
                    out_virt_spaces: 0,
                    at_doc_start: true,
                    blank_before: false,
                    prose_open: false,
                    prior_prose_started: false,
                    pierced: false,
                    active_flow: None,
                    prior_peer: None,
                    uncontinued_container: None,
                    containers: &[],
                    lazy_containers: &[],
                    holes: HoleSlice::NONE,
                    prose_lines: &[],
                    prose_holes: HoleSlice::NONE,
                    container_run_end: self.container_run_end,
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
                    let pos_read = match flow {
                        FlowKind::RawLeaf { closer_mask, .. }
                            if closer_mask != 0 && read_to > line.end =>
                        {
                            self.eof_closers |= closer_mask;
                            line.end
                        }
                        _ => read_to,
                    };
                    self.tape.note_read(pos_read);
                    let claimed = self.take_sink();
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
                ProbeOutcome::ClaimSlice {
                    cut_at,
                    read_to,
                    state,
                    flow,
                    resume,
                    leaf_kept,
                    enter_folded,
                    closed_cells,
                    row_fresh,
                } => {
                    let pos_read = match flow {
                        FlowKind::RawLeaf { closer_mask, .. }
                            if closer_mask != 0 && read_to > line.end =>
                        {
                            self.eof_closers |= closer_mask;
                            line.end
                        }
                        _ => read_to,
                    };
                    self.tape.note_read(pos_read);
                    let claimed = self.take_sink();
                    self.commit_flow_slice_claim(
                        0,
                        (0, cut_at),
                        (state, flow, resume, leaf_kept, enter_folded),
                        (closed_cells, row_fresh),
                        claimed,
                        HoleSlice::NONE,
                    );
                    return true;
                }
                ProbeOutcome::FoldPrior { .. } => {}
                ProbeOutcome::Miss(miss) => {
                    if let Miss::Exhausted { read_to } = miss {
                        let cm = match (hooks.peer_kind)(ElemState {
                            rule: spec.id,
                            ..ElemState::default()
                        }) {
                            crate::kernel::probe::BlockPeerKind::RawLines {
                                closer_mask, ..
                            } => closer_mask,
                            _ => 0,
                        };
                        if cm != 0 && read_to > line.end {
                            self.eof_closers |= cm;
                            self.tape.note_read(line.end);
                        } else {
                            self.tape.note_read(read_to);
                        }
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
        let prior_prose_started = self
            .active_leaf
            .as_ref()
            .is_some_and(|l| l.flow == FlowKind::Prose && l.tape_pre_entered);
        let active_flow = self.active_flow();
        self.sink.clear();
        let mut probe = BlockProbe {
            features: self.table.features_mask(),
            table_opt: Some(self.table),
            store: self.text,
            cursor: *cur,
            line_bounds: line,
            slice_limits: None,
            indent_cols,
            start_col: col,
            virt_spaces,
            out_virt_spaces: 0,
            at_doc_start: line.start == 0 && depth == 0,
            blank_before,
            prose_open,
            prior_prose_started,
            pierced: false,
            active_flow,
            prior_peer: None,
            uncontinued_container: None,
            containers: &self.stack[..depth],
            lazy_containers: &self.stack[..depth],
            holes: HoleSlice::NONE,
            prose_lines: &[],
            prose_holes: HoleSlice::NONE,
            container_run_end: self.container_run_end,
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
        let prior_prose_started = self
            .active_leaf
            .as_ref()
            .is_some_and(|l| l.flow == FlowKind::Prose && l.tape_pre_entered);

        let (specs, cand_indices) = self.table.candidates_at(Phase::Container, byte);
        for &spec_idx in cand_indices {
            let spec = &specs[spec_idx as usize];
            let Some(hooks) = spec.block else {
                continue;
            };
            if virt_spaces == 0 && uncontinued_container.is_none() && prior_peer.is_none() {
                if let Some((cached, _)) = self.barren.lookup(spec.id, pos) {
                    match cached {
                        Miss::Refused { at } | Miss::Exhausted { read_to: at } => {
                            self.tape.note_read(at);
                        }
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
                    slice_limits: None,
                    indent_cols,
                    start_col: col,
                    virt_spaces,
                    out_virt_spaces: 0,
                    at_doc_start: line.start == 0 && depth == 0,
                    blank_before,
                    prose_open,
                    prior_prose_started,
                    pierced,
                    active_flow,
                    prior_peer,
                    uncontinued_container,
                    containers: &self.stack[..depth],
                    lazy_containers: &self.stack[..depth],
                    holes: HoleSlice::NONE,
                    prose_lines: &[],
                    prose_holes: HoleSlice::NONE,
                    container_run_end: self.container_run_end,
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
                    let claimed = self.take_sink();
                    return Some((pos, next_pos, next_virt, state, flow, claimed));
                }
                ProbeOutcome::ClaimSlice { .. } | ProbeOutcome::FoldPrior { .. } => {}
                ProbeOutcome::Miss(miss) => {
                    match miss {
                        Miss::Refused { at } | Miss::Exhausted { read_to: at } => {
                            self.tape.note_read(at);
                        }
                    }
                    if virt_spaces == 0 && uncontinued_container.is_none() && prior_peer.is_none() {
                        self.barren.insert(spec.id, pos, miss, None);
                    }
                }
            }
        }
        None
    }

    #[allow(clippy::too_many_lines)]
    fn step_active_non_prose_leaf(
        &mut self,
        cur: &mut RopeCursor<'a>,
        line: Bounds,
        prev_end: usize,
        (col, virt_spaces): (usize, u8),
        depth: usize,
        held_prefixes: &mut Vec<PrefixLeaf>,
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
                slice_limits: self.slice_limits,
                indent_cols,
                start_col: col,
                virt_spaces,
                out_virt_spaces: 0,
                at_doc_start: false,
                blank_before,
                prose_open: false,
                prior_prose_started: false,
                pierced: false,
                active_flow: Some(active.flow),
                prior_peer: None,
                uncontinued_container: None,
                containers: &self.stack[..depth],
                lazy_containers: &self.stack[..depth],
                holes: HoleSlice::NONE,
                prose_lines: &[],
                prose_holes: HoleSlice::NONE,
                container_run_end: self.container_run_end,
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
                let mut claimed = self.take_sink();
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
            ContOutcome::ContinueSlice {
                cut_at,
                read_to,
                mut state,
                resume,
                leaf_kept,
                closed_cells,
                row_fresh,
            } => {
                self.tape.note_read(read_to);
                self.flush_prefixes(held_prefixes);
                let mut claimed = self.take_sink();
                state = self.remap_state_side(state, Some(active.state.aux), &mut claimed);
                self.commit_claimed_events(claimed, HoleSlice::NONE);
                if cur.pos() < cut_at && cut_at <= line.end {
                    cur.advance_to(cut_at);
                }
                self.exit_slice = resume;
                self.slice_cut_end = (!resume.is_line_start()).then_some(cut_at);
                self.slice_closed_cells = closed_cells;
                self.slice_row_fresh = row_fresh;
                self.has_slice_metrics = true;
                if let Some((mut kept_st, kept_fl)) = leaf_kept {
                    if kept_st.rule == state.rule && kept_st.aux == NONE_LINK {
                        kept_st.aux = state.aux;
                    }
                    if let Some(leaf) = self.active_leaf.as_mut() {
                        leaf.state = kept_st;
                        leaf.flow = kept_fl;
                        if let Some(handle) = leaf.handle {
                            self.tape.update_local_state(handle, kept_st);
                        }
                    }
                    self.ensure_depth_slots(depth);
                    self.peer_at_depth[depth] = Some(PeerSlot {
                        state: kept_st,
                        handle: active.handle,
                    });
                    self.blank_at_depth[depth] = false;
                    self.headed_at_depth[depth] = false;
                } else {
                    self.active_leaf = None;
                    self.ensure_depth_slots(depth);
                    self.blank_at_depth[depth] = false;
                    self.headed_at_depth[depth] = false;
                }
                true
            }
            ContOutcome::Close {
                next_pos,
                mut state,
            } => {
                self.flush_prefixes(held_prefixes);
                let mut claimed = self.take_sink();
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

    #[allow(clippy::too_many_lines)]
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
        let prior_prose_started = self
            .active_leaf
            .as_ref()
            .is_some_and(|l| l.flow == FlowKind::Prose && l.tape_pre_entered);
        let probe_containers = if is_lazy && prose_open {
            &self.stack[..]
        } else {
            &self.stack[..depth]
        };

        let (combined_lines, combined_holes) = if prose_open && !self.prior_prose_lines.is_empty() {
            self.combine_prose_context()
        } else {
            (Vec::new(), HoleList::new())
        };
        let (p_lines_ref, p_holes_ref) = if prose_open && !self.prior_prose_lines.is_empty() {
            (&combined_lines[..], combined_holes.as_slice())
        } else {
            (&self.prose_lines[..], self.prose_holes.as_slice())
        };

        let (specs, cand_indices) = self.table.candidates_at(Phase::FlowLeaf, byte);
        let mut miss_read_to = pos;
        let mut miss_eof_closers = 0u16;
        for &spec_idx in cand_indices {
            let spec = &specs[spec_idx as usize];
            let Some(hooks) = spec.block else {
                continue;
            };
            if virt_spaces == 0 && !pierced && prior_peer.is_none() && !prose_open {
                if let Some((cached, _)) = self.barren.lookup(spec.id, pos) {
                    match cached {
                        Miss::Refused { at } | Miss::Exhausted { read_to: at } => {
                            miss_read_to = miss_read_to.max(at);
                        }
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
                    slice_limits: self.slice_limits,
                    indent_cols,
                    start_col: col,
                    virt_spaces,
                    out_virt_spaces: 0,
                    at_doc_start: line.start == 0 && depth == 0,
                    blank_before,
                    prose_open,
                    prior_prose_started,
                    pierced,
                    active_flow,
                    prior_peer,
                    uncontinued_container: None,
                    containers: &self.stack[..depth],
                    lazy_containers: probe_containers,
                    holes: HoleSlice::NONE,
                    prose_lines: p_lines_ref,
                    prose_holes: p_holes_ref,
                    container_run_end: self.container_run_end,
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
                    self.eof_closers |= miss_eof_closers;
                    let pos_read = match flow {
                        FlowKind::RawLeaf { closer_mask, .. }
                            if closer_mask != 0 && read_to > line.end =>
                        {
                            self.eof_closers |= closer_mask;
                            line.end
                        }
                        _ => read_to,
                    };
                    self.tape.note_read(miss_read_to.max(pos_read));
                    return FlowPick::Claim {
                        rule: state.rule,
                        next_pos,
                        state,
                        flow,
                    };
                }
                ProbeOutcome::ClaimSlice {
                    cut_at,
                    read_to,
                    state,
                    flow,
                    resume,
                    leaf_kept,
                    enter_folded,
                    closed_cells,
                    row_fresh,
                } => {
                    self.eof_closers |= miss_eof_closers;
                    let pos_read = match flow {
                        FlowKind::RawLeaf { closer_mask, .. }
                            if closer_mask != 0 && read_to > line.end =>
                        {
                            self.eof_closers |= closer_mask;
                            line.end
                        }
                        _ => read_to,
                    };
                    self.tape.note_read(pos_read);
                    return FlowPick::ClaimSlice {
                        rule: state.rule,
                        cut_at,
                        state,
                        flow,
                        resume,
                        leaf_kept,
                        enter_folded,
                        closed_cells,
                        row_fresh,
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
                        self.eof_closers |= miss_eof_closers;
                        self.tape.note_read(miss_read_to.max(read_to));
                        return FlowPick::FoldPrior {
                            next_pos,
                            updated_prior,
                            close_prior,
                            prose_end,
                        };
                    }
                }
                ProbeOutcome::Miss(miss) => {
                    match miss {
                        Miss::Refused { at } => {
                            miss_read_to = miss_read_to.max(at);
                        }
                        Miss::Exhausted { read_to } => {
                            let cm = match (hooks.peer_kind)(ElemState {
                                rule: spec.id,
                                ..ElemState::default()
                            }) {
                                crate::kernel::probe::BlockPeerKind::RawLines {
                                    closer_mask,
                                    ..
                                } => closer_mask,
                                _ => 0,
                            };
                            if cm != 0 && read_to > line.end {
                                miss_eof_closers |= cm;
                                miss_read_to = miss_read_to.max(line.end);
                            } else {
                                miss_read_to = miss_read_to.max(read_to);
                            }
                        }
                    }
                    if virt_spaces == 0 && !pierced && prior_peer.is_none() && !prose_open {
                        self.barren.insert(spec.id, pos, miss, None);
                    }
                }
            }
        }
        self.eof_closers |= miss_eof_closers;
        self.tape.note_read(miss_read_to);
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
            self.prior_prose_lines.clear();
            self.prior_prose_holes.clear();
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
                seeded_at_entry: false,
                tape_pre_entered: false,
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
                    seeded_at_entry: false,
                    tape_pre_entered: false,
                });
                self.peer_at_depth[depth] = Some(PeerSlot { state, handle });
            }
            FlowKind::Prose => unreachable!("handled above"),
        }
    }

    fn commit_flow_slice_claim(
        &mut self,
        depth: usize,
        (flow_start, cut_at): (usize, usize),
        (mut state, flow, resume, leaf_kept, enter_folded): FlowSliceClaim,
        (closed_cells, row_fresh): (usize, bool),
        mut claimed: ClaimSink,
        line_holes: HoleSlice<'_>,
    ) {
        self.ensure_depth_slots(depth);
        self.blank_at_depth[depth] = false;
        self.headed_at_depth[depth] = flow == FlowKind::ContainerHeader;
        self.prose_lines.clear();
        self.prose_holes.clear();
        self.prior_prose_lines.clear();
        self.prior_prose_holes.clear();

        state = self.remap_state_side(state, None, &mut claimed);
        let mut enter_at = flow_start;
        for ev in &claimed.pre_events {
            if let DraftEvent::Leaf { bounds, .. } = *ev {
                enter_at = enter_at.max(bounds.end);
            }
        }
        if !claimed.pre_events.is_empty() {
            let pre_sink = ClaimSink {
                events: core::mem::take(&mut claimed.pre_events),
                ..ClaimSink::default()
            };
            self.commit_claimed_events(pre_sink, HoleSlice::NONE);
        }
        let handle = if let Some((open_at, folded_st)) = enter_folded {
            self.tape_enter(open_at, folded_st, true)
        } else {
            self.tape_enter(enter_at, state, false)
        };

        let mut post_holes = HoleList::new();
        let first = line_holes.partition_end_le(flow_start);
        for slot in &line_holes.spans()[first..] {
            let h = slot.bounds;
            if h.start < cut_at {
                post_holes.push_merged(Bounds::new(h.start.max(flow_start), h.end.min(cut_at)));
            }
        }
        self.commit_claimed_events(claimed, post_holes.as_slice());

        self.exit_slice = resume;
        self.slice_cut_end = (!resume.is_line_start()).then_some(cut_at);
        self.slice_closed_cells = closed_cells;
        self.slice_row_fresh = row_fresh;
        self.has_slice_metrics = true;

        if let Some((mut kept_st, kept_fl)) = leaf_kept {
            if kept_st.rule == state.rule && kept_st.aux == NONE_LINK {
                kept_st.aux = state.aux;
            }
            self.active_leaf = Some(ActiveLeaf {
                state: kept_st,
                flow: kept_fl,
                handle,
                start: flow_start,
                seeded_at_entry: false,
                tape_pre_entered: true,
            });
        } else {
            self.active_leaf = None;
        }
        self.peer_at_depth[depth] = Some(PeerSlot { state, handle });
    }

    #[allow(clippy::too_many_lines)]
    fn commit_fold_prior(
        &mut self,
        depth: usize,
        (flow_start, next_pos, line_end): (usize, usize, usize),
        mut updated_prior: ElemState,
        (close_prior, folded_prose_end): (bool, Option<usize>),
        mut claimed: ClaimSink,
        held_prefixes: &mut Vec<PrefixLeaf>,
    ) {
        self.ensure_depth_slots(depth);
        self.headed_at_depth[depth] = false;
        let prev_aux = self.prior_peer_at(depth).map(|p| p.aux);

        if matches!(self.active_flow(), Some(FlowKind::Prose)) {
            if !self
                .active_leaf
                .as_ref()
                .is_some_and(|l| l.tape_pre_entered)
            {
                self.settle_front_content_defs(depth, true);
            }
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
                self.prior_prose_lines.clear();
                self.prior_prose_holes.clear();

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
                        prefix_leaves: self.prefix_leaves.clone(),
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
                let handle = if leaf.tape_pre_entered {
                    None
                } else {
                    self.tape_enter(prose_start, updated_prior, false)
                };
                if prose_start < prose_end {
                    self.schedule_linked_host(
                        HostSpan {
                            bounds: Bounds::new(prose_start, prose_end.max(prose_start)),
                            slot: 0,
                            host_delim: None,
                            links: None,
                        },
                        host_holes,
                        (leaf.tape_pre_entered, !close_prior),
                    );
                }
                self.emit_hole_bounds(tail_holes.as_slice());
                if !claimed.pre_events.is_empty() {
                    let pre_sink = ClaimSink {
                        events: core::mem::take(&mut claimed.pre_events),
                        ..ClaimSink::default()
                    };
                    self.commit_claimed_events(pre_sink, HoleSlice::NONE);
                }
                self.flush_prefixes(held_prefixes);
                self.commit_claimed_events(claimed, HoleSlice::NONE);
                if close_prior {
                    if leaf.tape_pre_entered {
                        self.folded_cross_prior = Some(updated_prior);
                        self.tape_exit(None, 0, end_at, updated_prior.rule, Some(updated_prior));
                    } else {
                        self.tape_exit(handle, prose_start, end_at, updated_prior.rule, None);
                    }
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

    /// True when an active prose block started strictly before `limit`.
    #[must_use]
    pub fn prose_starts_before(&self, limit: usize) -> bool {
        self.prose_lines.first().is_some_and(|l| l.start < limit)
    }

    /// Probes whether the leading line(s) of `self.prose_lines` form a `Phase::ContentDef`
    /// definition and returns `(claimed_next_pos, max_read_to)`.
    pub fn front_content_def_probe(&mut self, at_prose_end: bool) -> (Option<usize>, usize) {
        let def_specs = self.table.rules_in(Phase::ContentDef);
        if def_specs.is_empty() || self.prose_lines.is_empty() {
            return (None, 0);
        }
        let first_line = self.prose_lines[0];
        let prose_end = self.prose_lines[self.prose_lines.len() - 1].end;
        let span = Bounds::new(first_line.start, prose_end);
        let cur = self.text.cursor_in(span);
        let Some(byte) = cur.peek() else {
            return (None, first_line.start);
        };
        let (indent_cols, _) = scan_indent(cur, 1);
        let depth = self.stack.len();
        let active_holes = self.prose_holes.as_slice();
        let mut max_read = first_line.start;
        for spec in def_specs {
            if !spec.starts.has(byte) {
                continue;
            }
            let Some(hooks) = spec.block else {
                continue;
            };
            self.sink.clear();
            let mut probe = BlockProbe {
                features: self.table.features_mask(),
                table_opt: Some(self.table),
                store: self.text,
                cursor: cur,
                line_bounds: span,
                slice_limits: None,
                indent_cols,
                start_col: 1,
                virt_spaces: 0,
                out_virt_spaces: 0,
                at_doc_start: first_line.start == 0 && depth == 0,
                blank_before: false,
                prose_open: !at_prose_end,
                prior_prose_started: false,
                pierced: false,
                active_flow: None,
                prior_peer: None,
                uncontinued_container: None,
                containers: &self.stack,
                lazy_containers: &self.stack,
                holes: active_holes,
                prose_lines: &[],
                prose_holes: HoleSlice::NONE,
                container_run_end: self.container_run_end,
                barren: &mut self.barren,
                sink: &mut self.sink,
            };
            match (hooks.open)(&mut probe) {
                ProbeOutcome::Claim {
                    next_pos, read_to, ..
                } => return (Some(next_pos), read_to.max(next_pos)),
                ProbeOutcome::ClaimSlice {
                    cut_at, read_to, ..
                } => {
                    max_read = max_read.max(read_to).max(cut_at);
                }
                ProbeOutcome::FoldPrior {
                    next_pos, read_to, ..
                } => {
                    max_read = max_read.max(read_to).max(next_pos);
                }
                ProbeOutcome::Miss(Miss::Exhausted { read_to }) => {
                    max_read = max_read.max(read_to);
                }
                ProbeOutcome::Miss(Miss::Refused { at }) => {
                    max_read = max_read.max(at);
                }
            }
        }
        (None, max_read)
    }

    /// Probes whether the leading line(s) of `self.prose_lines` form a `Phase::ContentDef`
    /// definition and returns its ending byte offset (`next_pos`).
    pub fn front_content_def_end(&mut self) -> Option<usize> {
        self.front_content_def_probe(true).0
    }

    #[must_use]
    pub const fn first_settled_def_end(&self) -> Option<usize> {
        self.first_settled_def_end
    }

    fn settle_front_content_defs(&mut self, depth: usize, at_prose_end: bool) {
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
                        slice_limits: None,
                        indent_cols,
                        start_col: 1,
                        virt_spaces: 0,
                        out_virt_spaces: 0,
                        at_doc_start: first_line.start == 0 && depth == 0,
                        blank_before: false,
                        prose_open: !at_prose_end,
                        prior_prose_started: false,
                        pierced: false,
                        active_flow: None,
                        prior_peer: None,
                        uncontinued_container: None,
                        containers: &self.stack[..depth.min(self.stack.len())],
                        lazy_containers: &self.stack[..depth.min(self.stack.len())],
                        holes: active_holes,
                        prose_lines: &[],
                        prose_holes: HoleSlice::NONE,
                        container_run_end: self.container_run_end,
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
                        ..
                    } => {
                        self.tape.note_read(read_to);
                        matched_end = Some((next_pos, state, self.take_sink()));
                        break;
                    }
                    ProbeOutcome::ClaimSlice {
                        cut_at, read_to, ..
                    } => {
                        self.tape.note_read(read_to.max(cut_at));
                    }
                    ProbeOutcome::FoldPrior {
                        next_pos, read_to, ..
                    } => {
                        self.tape.note_read(read_to.max(next_pos));
                    }
                    ProbeOutcome::Miss(
                        Miss::Exhausted { read_to } | Miss::Refused { at: read_to },
                    ) => {
                        self.tape.note_read(read_to);
                    }
                }
            }

            let Some((def_end, mut def_state, mut claimed)) = matched_end else {
                break;
            };
            if self.first_settled_def_end.is_none() {
                self.first_settled_def_end = Some(def_end);
            }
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
                    prefix_leaves: self.prefix_leaves.clone(),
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
        if matches!(self.active_flow(), Some(FlowKind::Prose))
            && !self
                .active_leaf
                .as_ref()
                .is_some_and(|l| l.tape_pre_entered)
        {
            self.settle_front_content_defs(depth, true);
        }
        let Some(leaf) = self.active_leaf.take() else {
            return;
        };
        if leaf.flow == FlowKind::Prose {
            let folded_exit = (leaf.tape_pre_entered
                && !self.table.is_prose_fallback(leaf.state.rule))
            .then_some(leaf.state);
            if self.prose_lines.is_empty() {
                self.prior_prose_lines.clear();
                self.prior_prose_holes.clear();
                if leaf.tape_pre_entered {
                    self.tape_exit(None, 0, end_pos, leaf.state.rule, folded_exit);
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
                let (combined_lines, combined_holes) = if self.prior_prose_lines.is_empty() {
                    (Vec::new(), HoleList::new())
                } else {
                    self.combine_prose_context()
                };
                let (p_lines_ref, p_holes_ref) = if self.prior_prose_lines.is_empty() {
                    (&self.prose_lines[..], self.prose_holes.as_slice())
                } else {
                    (&combined_lines[..], combined_holes.as_slice())
                };
                for spec in self.table.rules_in(Phase::FlowLeaf) {
                    let Some(peel_fn) = spec.block.and_then(|b| b.peel_prose_tail) else {
                        continue;
                    };
                    tail_sink.clear();
                    if let Some(trimmed_end) = peel_fn(
                        self.text,
                        p_lines_ref,
                        p_holes_ref,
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
            self.prior_prose_lines.clear();
            self.prior_prose_holes.clear();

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
                    prefix_leaves: self.prefix_leaves.clone(),
                });
                self.ensure_depth_slots(depth);
                self.peer_at_depth[depth] = Some(PeerSlot {
                    state: leaf.state,
                    handle: None,
                });
                self.headed_at_depth[depth] = false;
                return;
            }

            let handle = if leaf.tape_pre_entered {
                None
            } else {
                self.tape_enter(start, leaf.state, false)
            };
            if start < host_end {
                self.schedule_linked_host(
                    HostSpan {
                        bounds: Bounds::new(start, host_end.max(start)),
                        slot: 0,
                        host_delim: None,
                        links: None,
                    },
                    host_holes,
                    (leaf.tape_pre_entered, false),
                );
            }
            self.emit_hole_bounds(tail_holes.as_slice());
            if !tail_sink.events.is_empty() || !tail_sink.pre_events.is_empty() {
                self.commit_claimed_events(tail_sink, HoleSlice::NONE);
            }
            self.tape_exit(handle, start, clean_end, leaf.state.rule, folded_exit);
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

    #[allow(clippy::cast_possible_truncation)]
    fn note_blank_line_at(&mut self, depth: usize, from: usize, line_end: usize) {
        self.ensure_depth_slots(depth);
        self.blank_at_depth[depth] = true;
        self.headed_at_depth[depth] = false;
        if let Some(slot) = self.peer_at_depth[depth] {
            let is_def_term = self
                .table
                .spec_of(slot.state.rule)
                .and_then(|s| s.block)
                .is_some_and(|b| {
                    matches!(
                        (b.peer_kind)(slot.state),
                        super::probe::BlockPeerKind::DefTerm
                    )
                });
            if !is_def_term {
                self.peer_at_depth[depth] = None;
            }
        }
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
        let line_no_eol = strip_line_break_end(self.text, Bounds::new(from, line_end));
        let handle = self.tape_enter(
            from,
            ElemState {
                rule: blank_rule,
                word_a: line_no_eol.saturating_sub(from) as u32,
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
        let mut sink = self.take_sink();
        let _ = self.remap_state_side(ElemState::default(), None, &mut sink);
        self.commit_claimed_defs(sink);
    }

    fn commit_claimed_defs(&mut self, mut sink: ClaimSink) {
        self.drain_defs_into_emitted(&mut sink.defs);
        self.return_sink(sink);
    }

    fn drain_defs_into_emitted(&mut self, defs: &mut Vec<DefRecord>) {
        for mut def in defs.drain(..) {
            def.local_ord = self.next_def_ord;
            self.next_def_ord += 1;
            self.emitted_defs.push(def);
        }
    }

    fn flush_prefixes(&mut self, held: &mut Vec<PrefixLeaf>) {
        for pl in held.drain(..) {
            let _ = self.tape_push_leaf(pl.bounds, pl.tag, pl.flag, pl.depth, NONE_LINK);
        }
    }

    fn emit_hole_via_tape(&mut self, hole: Bounds) {
        let idx = self
            .prefix_leaves
            .partition_point(|pl| pl.bounds.end <= hole.start);
        let len = self.prefix_leaves.len();
        let mut cur = hole.start;
        let mut i = idx;
        while i < len {
            let pl = self.prefix_leaves[i];
            if pl.bounds.start >= hole.end {
                break;
            }
            let s = pl.bounds.start.max(cur);
            let e = pl.bounds.end.min(hole.end);
            if cur < s {
                let _ = self.tape_push_leaf(Bounds::new(cur, s), RecTag::PREFIX, 0, 0, NONE_LINK);
            }
            if s < e {
                let _ =
                    self.tape_push_leaf(Bounds::new(s, e), pl.tag, pl.flag, pl.depth, NONE_LINK);
                cur = e;
            }
            i += 1;
        }
        if cur < hole.end {
            let _ =
                self.tape_push_leaf(Bounds::new(cur, hole.end), RecTag::PREFIX, 0, 0, NONE_LINK);
        }
    }

    fn emit_hole_bounds(&mut self, holes: HoleSlice<'_>) {
        for h in holes.iter_bounds() {
            self.emit_hole_via_tape(h);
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
            self.commit_partitioned_inline_out(inline_out, h_holes.as_slice(), &sp.prefix_leaves);
        }

        let tail_slice = sp.tail_holes.as_slice();
        let t_lo = tail_slice.partition_end_le(b_lo);
        let t_hi = tail_slice.partition_start_lt(b_hi);
        for slot in &tail_slice.spans()[t_lo..t_hi] {
            let h = slot.bounds;
            if h.end <= sp.exit_at {
                emit_local_hole(&mut self.tape, &sp.prefix_leaves, h);
            }
        }
        if !local_claimed.pre_events.is_empty() {
            let pre_sink = ClaimSink {
                events: core::mem::take(&mut local_claimed.pre_events),
                ..ClaimSink::default()
            };
            self.commit_partitioned_events(pre_sink, HoleSlice::NONE, &sp.prefix_leaves);
        }
        for pl in &sp.fold_prefixes {
            self.tape
                .push_leaf(pl.bounds, pl.tag, pl.flag, pl.depth, NONE_LINK);
        }
        self.commit_partitioned_events(
            local_claimed,
            sp.claimed_holes.as_slice(),
            &sp.prefix_leaves,
        );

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
                    emit_local_hole(&mut self.tape, &sp.prefix_leaves, Bounds::new(s, h.end));
                }
            }
        }

        self.tape.set_active_host(None);
    }

    fn commit_partitioned_events(
        &mut self,
        mut sink: ClaimSink,
        holes: HoleSlice<'_>,
        prefix_leaves: &[PrefixLeaf],
    ) {
        self.tape.note_read(sink.max_read_to);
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
                            prefix_leaves,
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
                        emit_local_holes_before(
                            &mut self.tape,
                            piece_slice,
                            prefix_leaves,
                            &mut hole_cursor,
                            end,
                        );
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
                                prefix_leaves,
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
                                prefix_leaves,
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
                                prefix_leaves,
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
            emit_local_hole(&mut self.tape, prefix_leaves, slot.bounds);
        }
    }

    fn commit_partitioned_inline_out(
        &mut self,
        inline_out: &InlineHostOut,
        holes: HoleSlice<'_>,
        prefix_leaves: &[PrefixLeaf],
    ) {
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
                            prefix_leaves,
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
                        emit_local_holes_before(
                            &mut self.tape,
                            piece_slice,
                            prefix_leaves,
                            &mut hole_cursor,
                            end,
                        );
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
                                prefix_leaves,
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
                                    prefix_leaves,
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
                                    prefix_leaves,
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
            emit_local_hole(&mut self.tape, prefix_leaves, slot.bounds);
        }
    }

    fn commit_claimed_events(&mut self, mut sink: ClaimSink, line_holes: HoleSlice<'_>) {
        self.tape.note_read(sink.max_read_to);
        if !sink.texts.is_empty() || !sink.attrs.is_empty() {
            let _ = self.remap_state_side(ElemState::default(), None, &mut sink);
        }
        let spans = line_holes.spans();
        let mut local_stack = core::mem::take(&mut self.claim_stack_buf);
        local_stack.clear();
        let mut hole_cursor = 0usize;
        for ev in sink.pre_events.drain(..).chain(sink.events.drain(..)) {
            match ev {
                DraftEvent::Enter { start, state } => {
                    self.emit_holes_before_via_tape(line_holes, &mut hole_cursor, start);
                    let h = self.tape_enter(start, state, false);
                    local_stack.push((start, state.rule, h));
                }
                DraftEvent::Exit { end, rule } => {
                    self.emit_holes_before_via_tape(line_holes, &mut hole_cursor, end);
                    let (open_at, h) = if local_stack.last().is_some_and(|top| top.1 == rule) {
                        let (s, _, h_opt) = local_stack.pop().unwrap_or((end, rule, None));
                        (s, h_opt)
                    } else {
                        (0, None)
                    };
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
                    let links = host.links.unwrap_or((false, false));
                    self.schedule_linked_host(host, host_holes, links);
                }
            }
        }
        for slot in &spans[hole_cursor..] {
            self.emit_hole_via_tape(slot.bounds);
        }
        local_stack.clear();
        self.claim_stack_buf = local_stack;
        self.drain_defs_into_emitted(&mut sink.defs);
        self.return_sink(sink);
    }

    fn emit_holes_before_via_tape(
        &mut self,
        holes: HoleSlice<'_>,
        hole_cursor: &mut usize,
        limit: usize,
    ) {
        let spans = holes.spans();
        while *hole_cursor < spans.len() && spans[*hole_cursor].bounds.end <= limit {
            self.emit_hole_via_tape(spans[*hole_cursor].bounds);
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
            self.emit_hole_via_tape(h);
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
                    emit_local_holes_before(
                        &mut self.tape,
                        holes,
                        &self.prefix_leaves,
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
                    open_stack.push(h);
                }
                DraftEvent::Exit { end, rule } => {
                    emit_local_holes_before(
                        &mut self.tape,
                        holes,
                        &self.prefix_leaves,
                        &mut hole_cursor,
                        end,
                    );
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
                        &self.prefix_leaves,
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
            emit_local_hole(&mut self.tape, &self.prefix_leaves, slot.bounds);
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
        (*host_bounds, None, true, host_holes.as_slice()),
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
            host.span.slot == 0,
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

pub(crate) fn for_each_hole_leaf(
    prefix_leaves: &[PrefixLeaf],
    hole: Bounds,
    mut emit: impl FnMut(Bounds, RecTag, u8, u16),
) {
    if hole.start >= hole.end {
        return;
    }
    let idx = prefix_leaves.partition_point(|pl| pl.bounds.end <= hole.start);
    let mut cur = hole.start;
    for pl in &prefix_leaves[idx..] {
        if pl.bounds.start >= hole.end {
            break;
        }
        let s = pl.bounds.start.max(cur);
        let e = pl.bounds.end.min(hole.end);
        if cur < s {
            emit(Bounds::new(cur, s), RecTag::PREFIX, 0, 0);
        }
        if s < e {
            emit(Bounds::new(s, e), pl.tag, pl.flag, pl.depth);
            cur = e;
        }
    }
    if cur < hole.end {
        emit(Bounds::new(cur, hole.end), RecTag::PREFIX, 0, 0);
    }
}

fn emit_local_hole(tape: &mut TapeBuilder, prefix_leaves: &[PrefixLeaf], hole: Bounds) {
    for_each_hole_leaf(prefix_leaves, hole, |b, tag, flag, depth| {
        let _ = tape.push_leaf(b, tag, flag, depth, NONE_LINK);
    });
}

fn emit_local_holes_before(
    tape: &mut TapeBuilder,
    holes: HoleSlice<'_>,
    prefix_leaves: &[PrefixLeaf],
    hole_cursor: &mut usize,
    limit: usize,
) {
    let spans = holes.spans();
    while *hole_cursor < spans.len() && spans[*hole_cursor].bounds.end <= limit {
        emit_local_hole(tape, prefix_leaves, spans[*hole_cursor].bounds);
        *hole_cursor += 1;
    }
}

fn push_local_leaf_around_holes(
    tape: &mut TapeBuilder,
    holes: HoleSlice<'_>,
    prefix_leaves: &[PrefixLeaf],
    hole_cursor: &mut usize,
    mut bounds: Bounds,
    (kind_rec, rec_bits, rule_or_depth, mut text_slot): (RecTag, u8, u16, u32),
) -> Option<u32> {
    emit_local_holes_before(tape, holes, prefix_leaves, hole_cursor, bounds.start);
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
        emit_local_hole(tape, prefix_leaves, h);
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

impl<'a> Kernel<'a> {
    /// Verifies in `O(log N)` whether a multi-piece sliced line starting at `line0_start`
    /// (inside `l0_rec` starting at `piece0_start`) still claims `expected_rule` under `entry`
    /// with matching `expected_containers` (`L2`).
    #[must_use]
    pub fn sliced_line0_holds(
        text: &'a TextStore,
        table: &'a PhaseTable,
        (piece0_start, line0_start): (usize, usize),
        entry: PieceEntryRef<'_>,
        expected_containers: &[(ElemState, FlowKind)],
        expected_rule: RuleId,
    ) -> super::probe::SliceRewind {
        use super::probe::SliceRewind;
        if !entry.slice.is_line_start() {
            return SliceRewind::Line0;
        }
        let doc_len = text.len_bytes();
        let new_l0_end = text.next_line_end(line0_start).min(doc_len);
        if new_l0_end <= piece0_start {
            return SliceRewind::Line0;
        }
        if !entry.in_prose_body
            && !table.rules_in(Phase::ContentDef).is_empty()
            && find_unsettled_def_end(text, table, piece0_start, new_l0_end, entry, None)
                .0
                .is_some()
        {
            return SliceRewind::Line0;
        }
        let mut k = Self::new(
            text,
            table,
            OwnerId(0),
            Bounds::new(piece0_start, new_l0_end),
            DefLookup::none(),
        );
        k.set_slice_limits(Some(SliceLimits {
            prose_span: 64,
            row_limits: (8, 128),
            prior_cut: None,
        }));
        k.seed_checkpoint(
            entry.containers,
            entry.leaf,
            (
                entry.peers_at_depth,
                entry.blanks_at_depth,
                entry.headed_at_depth,
            ),
        );
        k.set_prior_prose_body(entry.in_prose_body);
        let mut cur = piece0_start;
        while cur < new_l0_end {
            let le = text.next_line_end(cur).min(new_l0_end);
            if le <= cur {
                break;
            }
            k.step_line(Bounds::new(cur, le));
            if !k.exit_slice.is_line_start() {
                if cur < line0_start {
                    return SliceRewind::Line0;
                }
                break;
            }
            cur = le;
        }
        if k.folded_cross_prior.is_some() {
            return SliceRewind::PrevPiece;
        }
        let ex = k.block_exit_state();
        if ex.containers.len() != expected_containers.len() {
            return SliceRewind::Line0;
        }
        for (&(st_a, fl_a), &(st_b, fl_b)) in ex.containers.iter().zip(expected_containers.iter()) {
            if st_a.rule != st_b.rule
                || st_a.flag != st_b.flag
                || st_a.word_a != st_b.word_a
                || st_a.word_b != st_b.word_b
                || fl_a != fl_b
            {
                return SliceRewind::Line0;
            }
        }
        let claimed_rule = if k.exit_slice.is_line_start() {
            ex.leaf.map(|(s, _)| s.rule)
        } else {
            k.exit_slice.state.map(|s| s.rule)
        };
        if claimed_rule != Some(expected_rule) {
            return SliceRewind::Line0;
        }
        SliceRewind::Keep
    }

    /// Unified single-pass `L2` block-piece skeleton scanner (`0` syntax rules in `L2`).
    pub fn scan_piece_skeleton(
        text: &'a TextStore,
        table: &'a PhaseTable,
        piece_start: usize,
        entry: PieceEntryRef<'_>,
        limits: SliceLimits<'a>,
        hooks: PieceScanHooks<'a>,
        weak_fence_check: bool,
    ) -> PieceScanOut {
        let mut scanner = PieceScanner::new();
        scanner
            .scan_piece(
                (text, table),
                piece_start,
                entry,
                (limits, hooks),
                weak_fence_check,
            )
            .into_owned()
    }

    #[allow(clippy::cast_possible_truncation, clippy::too_many_lines)]
    fn step_entry_slice(
        &mut self,
        slice: SliceResume,
        (piece_start, line0_no_eol, line0_end): (usize, usize, usize),
        limits: SliceLimits<'a>,
        prior_prose_ctx: Option<PriorProseCtxFn<'a>>,
    ) -> (usize, bool) {
        let Some(slice_st) = slice.state else {
            self.exit_slice = SliceResume::LINE_START;
            return (line0_end, false);
        };
        let Some(step_fn) = self
            .table
            .spec_of(slice_st.rule)
            .and_then(|s| s.block)
            .and_then(|b| b.step_slice)
        else {
            self.exit_slice = SliceResume::LINE_START;
            return (line0_end, false);
        };

        let line = Bounds::new(piece_start, line0_end);
        let mut cur = self.text.cursor_in(line);
        let mut col = 1usize;
        let mut virt_spaces = 0u8;

        if slice.at_line_border && !self.stack.is_empty() {
            let mut matched_depth = 0usize;
            let mut ws_cache: Option<(usize, usize)> = None;
            let mut held_prefixes: Vec<PrefixLeaf> = Vec::new();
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
                            let mut pushed_any = false;
                            for ev in &self.sink.events {
                                if let DraftEvent::Leaf {
                                    bounds,
                                    tag,
                                    flag,
                                    rule_or_depth,
                                    ..
                                } = *ev
                                {
                                    if bounds.start < bounds.end {
                                        let pl = PrefixLeaf {
                                            bounds,
                                            tag,
                                            flag,
                                            depth: rule_or_depth,
                                        };
                                        held_prefixes.push(pl);
                                        self.prefix_leaves.push(pl);
                                        pushed_any = true;
                                    }
                                }
                            }
                            if !pushed_any {
                                let pl = PrefixLeaf {
                                    bounds: p_bounds,
                                    tag: RecTag::PREFIX,
                                    flag: 0,
                                    depth: matched_depth as u16,
                                };
                                held_prefixes.push(pl);
                                self.prefix_leaves.push(pl);
                            }
                        }
                        self.commit_sink_side();
                        cur.advance_to(next_pos);
                        self.stack[matched_depth] = state;
                        matched_depth += 1;
                    }
                    ContOutcome::ContinueSlice { .. }
                    | ContOutcome::Close { .. }
                    | ContOutcome::End { .. } => {
                        self.sink.clear();
                        break;
                    }
                }
            }
            self.min_held_depth = self.min_held_depth.min(matched_depth);
            self.flush_prefixes(&mut held_prefixes);
        } else {
            self.min_held_depth = self.min_held_depth.min(self.stack.len());
        }

        let cur_from = cur.pos();
        let most_prose = SliceLimits::most_span(limits.prose_span);
        if slice.mid_inline_host {
            let tail_mask = self.table.tail_end_mask();
            if tail_mask != ByteMask::NONE {
                let trim_end = crate::util::parts::trim_end_spaces_tabs(self.text, 0, line0_no_eol);
                let has_tail_mark = trim_end > 0
                    && self
                        .text
                        .byte_at(trim_end - 1)
                        .is_some_and(|b| tail_mask.has(b));
                let reaches_line_end = line0_no_eol.saturating_sub(cur_from) <= most_prose
                    || (has_tail_mark
                        && self
                            .table
                            .find_tail_open(self.text, cur_from, line0_no_eol, slice_st.rule)
                            .is_some_and(|open_pos| open_pos <= cur_from));
                if has_tail_mark && reaches_line_end {
                    if let Some(ctx_fn) = prior_prose_ctx {
                        let (pl, ph) = ctx_fn(piece_start);
                        self.seed_prior_prose_context(&pl, &ph);
                    }
                }
            }
        }

        let active_flow = self.active_flow();
        let depth = self.stack.len();
        self.sink.clear();
        let step_out = {
            let mut probe = BlockProbe {
                features: self.table.features_mask(),
                table_opt: Some(self.table),
                store: self.text,
                cursor: cur,
                line_bounds: line,
                slice_limits: Some(limits),
                indent_cols: 0,
                start_col: col,
                virt_spaces,
                out_virt_spaces: 0,
                at_doc_start: false,
                blank_before: false,
                prose_open: slice.mid_inline_host,
                prior_prose_started: true,
                pierced: false,
                active_flow,
                prior_peer: None,
                uncontinued_container: None,
                containers: &self.stack,
                lazy_containers: &self.stack,
                holes: HoleSlice::NONE,
                prose_lines: &self.prior_prose_lines,
                prose_holes: self.prior_prose_holes.as_slice(),
                container_run_end: self.container_run_end,
                barren: &mut self.barren,
                sink: &mut self.sink,
            };
            step_fn(&mut probe, slice)
        };

        self.tape.note_read(step_out.read_to);
        let mut claimed = self.take_sink();
        if let Some((en_at, mut en_st, folded)) = step_out.enter_frame {
            en_st = self.remap_state_side(en_st, None, &mut claimed);
            let _ = self.tape_enter(en_at, en_st, folded);
        }
        self.commit_claimed_events(claimed, HoleSlice::NONE);
        if let Some((sub_end, sub_rule)) = step_out.exit_sub_frame {
            self.tape_exit(None, 0, sub_end, sub_rule, None);
        }
        if let Some((ex_end, ex_st, folded)) = step_out.exit_frame {
            self.tape_exit(None, 0, ex_end, ex_st.rule, folded.then_some(ex_st));
        }

        self.exit_slice = step_out.resume;
        self.slice_cut_end = (!step_out.resume.is_line_start()).then_some(step_out.slice_end);
        self.slice_closed_cells = step_out.closed_cells;
        self.slice_row_fresh = step_out.row_fresh;
        self.has_slice_metrics = true;

        self.ensure_depth_slots(depth);
        self.blank_at_depth[depth] = false;
        self.headed_at_depth[depth] = step_out.is_header;
        if let Some(peer_st) = step_out.record_peer {
            self.peer_at_depth[depth] = Some(PeerSlot {
                state: peer_st,
                handle: None,
            });
        }
        self.active_leaf = step_out.leaf_after.map(|(st, fl)| ActiveLeaf {
            state: st,
            flow: fl,
            handle: None,
            start: piece_start,
            seeded_at_entry: true,
            tape_pre_entered: true,
        });
        if step_out.check_prose_after {
            self.append_prose_line(cur_from, line0_end, HoleSlice::NONE);
        }
        (step_out.slice_end, step_out.check_prose_after)
    }

    fn combine_prose_context(&self) -> (Vec<Bounds>, HoleList) {
        let mut combined_lines =
            Vec::with_capacity(self.prior_prose_lines.len() + self.prose_lines.len());
        combined_lines.extend_from_slice(&self.prior_prose_lines);
        for &loc in &self.prose_lines {
            if let Some(last) = combined_lines.last_mut().filter(|prev| {
                prev.end == loc.start
                    && prev.end > 0
                    && !matches!(self.text.byte_at(prev.end - 1), Some(b'\n' | b'\r'))
            }) {
                last.end = loc.end;
            } else {
                combined_lines.push(loc);
            }
        }
        let mut combined_holes = HoleList::new();
        for s in self.prior_prose_holes.as_slice().spans() {
            combined_holes.push_merged(s.bounds);
        }
        for s in self.prose_holes.as_slice().spans() {
            combined_holes.push_merged(s.bounds);
        }
        (combined_lines, combined_holes)
    }

    fn combine_prose_context_into(
        &self,
        combined_lines: &mut Vec<Bounds>,
        combined_holes: &mut Vec<Bounds>,
    ) {
        combined_lines.clear();
        combined_lines.extend_from_slice(&self.prior_prose_lines);
        for &loc in &self.prose_lines {
            if let Some(last) = combined_lines.last_mut().filter(|prev| {
                prev.end == loc.start
                    && prev.end > 0
                    && !matches!(self.text.byte_at(prev.end - 1), Some(b'\n' | b'\r'))
            }) {
                last.end = loc.end;
            } else {
                combined_lines.push(loc);
            }
        }
        combined_holes.clear();
        let push_hole = |dst: &mut Vec<Bounds>, b: Bounds| {
            if b.start >= b.end {
                return;
            }
            if let Some(last) = dst.last_mut().filter(|prev| prev.end >= b.start) {
                last.end = last.end.max(b.end);
            } else {
                dst.push(b);
            }
        };
        for s in self.prior_prose_holes.as_slice().spans() {
            push_hole(combined_holes, s.bounds);
        }
        for s in self.prose_holes.as_slice().spans() {
            push_hole(combined_holes, s.bounds);
        }
    }
}

#[derive(Default)]
struct BlankMatchBufs {
    states: Vec<ElemState>,
    barren: BarrenCache,
    sink: ClaimSink,
}

const fn is_blank_safe_raw_leaf(flow: FlowKind) -> bool {
    matches!(
        flow,
        FlowKind::RawLeaf {
            concrete: true,
            closer_mask,
        } if (closer_mask & crate::text::CloserMask::BLANK_LINE) == 0
    )
}

fn match_containers_for_blank_with_buf(
    store: &TextStore,
    table: &PhaseTable,
    line: Bounds,
    containers: &[(ElemState, FlowKind)],
    bufs: &mut BlankMatchBufs,
) -> (usize, usize, bool) {
    let mut pos = line.start;
    let mut col = 1usize;
    let mut virt_spaces = 0u8;
    let mut matched = 0usize;
    let mut ws_cache: Option<(usize, usize)> = None;
    let mut close_hit: Option<usize> = None;
    bufs.states.clear();
    bufs.states.extend(containers.iter().map(|&(st, _)| st));
    bufs.barren.clear();

    while matched < containers.len() {
        let (frame_st, _) = containers[matched];
        let Some(cont_fn) = table
            .spec_of(frame_st.rule)
            .and_then(|s| s.block)
            .and_then(|b| b.cont)
        else {
            break;
        };
        let cur = store.cursor_in(Bounds::new(pos, line.end));
        let raw_indent = line_indent_at(cur, col + usize::from(virt_spaces), &mut ws_cache);
        let indent_cols = usize::from(virt_spaces) + raw_indent;
        bufs.sink.clear();
        let mut probe = BlockProbe {
            features: table.features_mask(),
            table_opt: Some(table),
            store,
            cursor: cur,
            line_bounds: line,
            slice_limits: None,
            indent_cols,
            start_col: col,
            virt_spaces,
            out_virt_spaces: 0,
            at_doc_start: false,
            blank_before: false,
            prose_open: false,
            prior_prose_started: false,
            pierced: false,
            active_flow: None,
            prior_peer: None,
            uncontinued_container: None,
            containers: &bufs.states[..matched],
            lazy_containers: &bufs.states[..matched],
            holes: HoleSlice::NONE,
            prose_lines: &[],
            prose_holes: HoleSlice::NONE,
            container_run_end: None,
            barren: &mut bufs.barren,
            sink: &mut bufs.sink,
        };
        match cont_fn(&mut probe, frame_st) {
            ContOutcome::Continue { next_pos, .. } => {
                let next_p = next_pos.clamp(pos, line.end);
                let out_v = probe.out_virt_spaces;
                col = advance_col_in(store, pos, next_p, col, virt_spaces, out_v);
                pos = next_p;
                virt_spaces = out_v;
                matched += 1;
            }
            ContOutcome::Close { .. } => {
                close_hit = Some(matched);
                matched += 1;
            }
            ContOutcome::ContinueSlice { .. } | ContOutcome::End { .. } => break,
        }
    }
    if let Some(cl_d) = close_hit {
        if cl_d + 1 != matched {
            close_hit = None;
        }
    }
    (matched, pos, close_hit.is_some())
}

fn is_blank_line_under_containers_with_buf(
    store: &TextStore,
    table: &PhaseTable,
    line: Bounds,
    containers: &[(ElemState, FlowKind)],
    bufs: &mut BlankMatchBufs,
) -> bool {
    let (matched, rest_pos, closed) =
        match_containers_for_blank_with_buf(store, table, line, containers, bufs);
    matched == containers.len()
        && !closed
        && is_blank_rest(store.cursor_in(Bounds::new(rest_pos, line.end)))
}

fn count_quote_prefixes(
    table: &PhaseTable,
    containers: &[(ElemState, FlowKind)],
    matched: usize,
) -> u16 {
    let mut q = 0u16;
    for &(st, _) in containers.iter().take(matched) {
        let is_callout = table
            .spec_of(st.rule)
            .and_then(|s| s.block)
            .and_then(|b| b.shell_of)
            .is_some();
        let wraps = table
            .spec_of(st.rule)
            .and_then(|s| s.block)
            .is_some_and(|b| b.wrap_shell.is_some());
        let is_fenced = table
            .spec_of(st.rule)
            .and_then(|s| s.block)
            .is_some_and(|b| {
                matches!(
                    (b.peer_kind)(st),
                    super::probe::BlockPeerKind::FencedBox { .. }
                )
            });
        if is_callout && !wraps && !is_fenced {
            q += 1;
        }
    }
    q
}

fn absorb_tail_blanks_with_buf(
    store: &TextStore,
    table: &PhaseTable,
    mut pos: usize,
    containers: &[(ElemState, FlowKind)],
    bufs: &mut BlankMatchBufs,
) -> (usize, bool, Option<u16>, usize) {
    let doc_len = store.len_bytes();
    let mut absorbed = false;
    let mut last_quotes: Option<u16> = None;
    let mut active = containers;
    let mut probe_read_to = pos;

    while pos < doc_len {
        let next_end = store.next_line_end(pos).min(doc_len);
        if next_end <= pos {
            break;
        }
        let line = Bounds::new(pos, next_end);
        let (matched, rest_pos, closed) =
            match_containers_for_blank_with_buf(store, table, line, active, bufs);
        if closed {
            probe_read_to = next_end;
            break;
        }
        let mut cur = store.cursor_in(Bounds::new(rest_pos, next_end));
        let mut is_blank = true;
        while let Some(ch) = cur.peek() {
            if !matches!(ch, b' ' | b'\t' | b'\r' | b'\n') {
                is_blank = false;
                probe_read_to = (cur.pos() + 1).min(next_end);
                break;
            }
            cur.step(1);
        }
        if !is_blank {
            break;
        }
        active = &active[..matched];
        absorbed = true;
        last_quotes = Some(count_quote_prefixes(table, active, matched));
        pos = next_end;
        probe_read_to = pos;
    }
    (pos, absorbed, last_quotes, probe_read_to)
}

fn compute_kept_depth(
    table: &PhaseTable,
    tape: &[TapeRec],
    entry_depth: usize,
    exit_depth: usize,
) -> usize {
    let mut cur = entry_depth;
    let mut min_d = entry_depth.min(exit_depth);
    for rec in tape {
        if rec.tag == RecTag::ENTER {
            if table
                .spec_of(RuleId(rec.rule_or_depth))
                .is_some_and(|s| s.phase == Phase::Container)
            {
                cur += 1;
            }
        } else if rec.tag == RecTag::EXIT
            && table
                .spec_of(RuleId(rec.rule_or_depth))
                .is_some_and(|s| s.phase == Phase::Container)
        {
            cur = cur.saturating_sub(1);
            min_d = min_d.min(cur);
        }
    }
    min_d.min(entry_depth)
}

fn count_row_cells_in_tape(table: &PhaseTable, tape: &[TapeRec]) -> (usize, bool) {
    let mut cells = 0usize;
    let mut fresh = false;
    for rec in tape {
        if rec.tag == RecTag::ENTER {
            let pk = table
                .spec_of(RuleId(rec.rule_or_depth))
                .and_then(|s| s.block)
                .map(|b| {
                    (b.peer_kind)(ElemState {
                        rule: RuleId(rec.rule_or_depth),
                        ..ElemState::default()
                    })
                });
            if matches!(pk, Some(super::probe::BlockPeerKind::TableRow { .. })) {
                fresh = true;
            } else if matches!(pk, Some(super::probe::BlockPeerKind::TableCell)) {
                cells += 1;
            }
        }
    }
    (cells, fresh)
}

fn find_unsettled_def_end<'a>(
    store: &'a TextStore,
    table: &'a PhaseTable,
    piece_start: usize,
    line0_end: usize,
    entry: PieceEntryRef<'_>,
    container_run_end: Option<ContainerRunEndFn<'a>>,
) -> (Option<usize>, usize) {
    let mut k = Kernel::new(
        store,
        table,
        OwnerId(0),
        Bounds::new(piece_start, piece_start),
        DefLookup::none(),
    );
    let mut ex_buf = BlockExitState::default();
    let mut base_buf = Vec::new();
    find_unsettled_def_end_with_probe(
        store,
        table,
        (piece_start, line0_end),
        entry,
        container_run_end,
        (&mut k, &mut ex_buf, &mut base_buf),
    )
}

fn find_unsettled_def_end_with_probe<'a>(
    store: &'a TextStore,
    table: &'a PhaseTable,
    (piece_start, line0_end): (usize, usize),
    entry: PieceEntryRef<'_>,
    container_run_end: Option<ContainerRunEndFn<'a>>,
    (k, ex_buf, base_containers): (
        &mut Kernel<'a>,
        &mut BlockExitState,
        &mut Vec<(ElemState, FlowKind)>,
    ),
) -> (Option<usize>, usize) {
    let def_specs = table.rules_in(Phase::ContentDef);
    let doc_len = store.len_bytes();
    if entry.containers.is_empty() {
        let mut line_cur = store.cursor_in(Bounds::new(piece_start, line0_end));
        while matches!(line_cur.peek(), Some(b' ' | b'\t')) {
            line_cur.step(1);
        }
        let can_open = line_cur.peek().is_some_and(|b| {
            !table.candidates_at(Phase::Container, b).1.is_empty()
                || def_specs.iter().any(|sp| sp.starts.has(b))
        });
        if !can_open {
            return (None, piece_start);
        }
    }

    k.reset_for_piece(
        OwnerId(0),
        Bounds::new(piece_start, doc_len),
        DefLookup::none(),
    );
    k.set_slice_limits(Some(SliceLimits {
        prose_span: doc_len.saturating_add(1),
        row_limits: (8, 128),
        prior_cut: None,
    }));
    if let Some(hook) = container_run_end {
        k.set_container_run_end(hook);
    }
    k.seed_checkpoint(
        entry.containers,
        entry.leaf,
        (
            entry.peers_at_depth,
            entry.blanks_at_depth,
            entry.headed_at_depth,
        ),
    );
    k.set_prior_prose_body(entry.in_prose_body);

    let mut best_end: Option<usize> = None;
    let mut max_read = piece_start;
    let mut has_base = false;
    base_containers.clear();
    let mut scan_pos = piece_start;
    let mut lines_stepped = 0usize;
    let mut next_probe_step = 1usize;
    let mut unprobed = false;
    while scan_pos < doc_len {
        let nl = store.next_line_end(scan_pos).min(doc_len);
        if nl <= scan_pos {
            break;
        }
        k.step_line(Bounds::new(scan_pos, nl));
        lines_stepped += 1;
        k.write_checkpoint_exit(ex_buf);
        if !has_base {
            base_containers.extend_from_slice(&ex_buf.containers);
            has_base = true;
        }
        if !matches!(ex_buf.leaf, Some((_, FlowKind::Prose)))
            || ex_buf.containers.as_slice() != base_containers.as_slice()
            || !k.prose_starts_before(line0_end)
        {
            if let Some(de) = k.first_settled_def_end() {
                best_end = Some(de);
            } else {
                let (ce, rt) = k.front_content_def_probe(true);
                max_read = max_read.max(rt);
                best_end = ce;
            }
            if scan_pos > piece_start {
                max_read = max_read.max(k.tape.noted_read_to().max((scan_pos + 1).min(nl)));
            }
            unprobed = false;
            break;
        }
        if lines_stepped >= next_probe_step {
            let (claimed_end, read_to) = k.front_content_def_probe(nl >= doc_len);
            max_read = max_read.max(read_to);
            best_end = claimed_end;
            unprobed = false;
            if read_to < nl {
                break;
            }
            next_probe_step = next_probe_step.saturating_mul(2);
        } else {
            unprobed = true;
        }
        scan_pos = nl;
    }
    if unprobed {
        let (claimed_end, read_to) = k.front_content_def_probe(scan_pos >= doc_len);
        max_read = max_read.max(read_to);
        best_end = claimed_end;
    }
    (
        best_end.map(|de| de.max(line0_end).min(doc_len)),
        max_read.min(doc_len),
    )
}

fn detect_prose_fold_end_with_probe<'a>(
    (store, table): (&'a TextStore, &'a PhaseTable),
    next_start: usize,
    containers: &[(ElemState, FlowKind)],
    prose_state: ElemState,
    (peers, blanks, headed): (&[Option<ElemState>], &[bool], &[bool]),
    (prose_lines, prose_holes): (&[Bounds], &[Bounds]),
    (kf, ex_buf, sink_buf): (&mut Kernel<'a>, &mut BlockExitState, &mut ClaimSink),
) -> (Option<usize>, Option<usize>) {
    let doc_len = store.len_bytes();
    if next_start >= doc_len {
        return (None, None);
    }
    let line1_end = store.next_line_end(next_start).min(doc_len);
    if line1_end <= next_start {
        return (None, None);
    }
    kf.reset_for_piece(
        OwnerId(0),
        Bounds::new(next_start, doc_len),
        DefLookup::none(),
    );
    kf.seed_checkpoint(
        containers,
        Some((prose_state, FlowKind::Prose)),
        (peers, blanks, headed),
    );
    kf.set_prior_prose_body(true);
    kf.seed_prior_prose_context(prose_lines, prose_holes);
    kf.step_line(Bounds::new(next_start, line1_end));
    if kf.folded_cross_prior.is_some() && kf.active_leaf.is_none() {
        return (Some(line1_end), None);
    }
    if kf.folded_cross_prior.is_none() && kf.continued_prior_leaf() && line1_end < doc_len {
        kf.write_checkpoint_exit(ex_buf);
        let still_prose = ex_buf
            .leaf
            .is_some_and(|(st, fl)| fl == FlowKind::Prose && st.rule == prose_state.rule)
            && ex_buf.containers.len() <= containers.len();
        if still_prose {
            let (_, kf_holes) = kf.combine_prose_context();
            let hole_slice = kf_holes.as_slice();
            let line1_no_eol = strip_line_break_end(store, Bounds::new(next_start, line1_end));
            let mut line1_start = next_start;
            let idx = hole_slice.partition_end_le(line1_start);
            for slot in &hole_slice.spans()[idx..] {
                let h = slot.bounds;
                if h.start <= line1_start && line1_start < h.end {
                    line1_start = h.end.min(line1_no_eol);
                } else {
                    break;
                }
            }
            let mut alone_sidecar = false;
            if line1_start < line1_no_eol {
                for spec in table.rules_in(Phase::InlineLexical) {
                    let Some(peel_fn) = spec.inline.and_then(|ih| ih.peel_line_tail) else {
                        continue;
                    };
                    sink_buf.clear();
                    if let Some((text_end, attr_bounds)) =
                        peel_fn(store, line1_start, line1_no_eol, sink_buf)
                    {
                        let first_ink = crate::util::parts::skip_spaces_tabs(
                            store,
                            line1_start,
                            attr_bounds.start,
                        );
                        if text_end <= first_ink {
                            alone_sidecar = true;
                            break;
                        }
                    }
                }
            }
            if alone_sidecar {
                let line2_end = store.next_line_end(line1_end).min(doc_len);
                if line2_end > line1_end {
                    kf.step_line(Bounds::new(line1_end, line2_end));
                    if kf.folded_cross_prior.is_some() && kf.active_leaf.is_none() {
                        return (Some(line2_end), None);
                    }
                    return (None, Some(kf.tape.max_read_to()));
                }
            }
        }
    }
    (None, None)
}

fn next_line_continues_prose_with_probe<'a>(
    store: &'a TextStore,
    next_start: usize,
    containers: &[(ElemState, FlowKind)],
    (prose_state, in_prose_body): (ElemState, bool),
    (peers, blanks, headed): (&[Option<ElemState>], &[bool], &[bool]),
    (k, ex_buf): (&mut Kernel<'a>, &mut BlockExitState),
) -> (bool, usize, u16) {
    let doc_len = store.len_bytes();
    if next_start >= doc_len {
        return (false, next_start, 0);
    }
    let line_end = store.next_line_end(next_start).min(doc_len);
    if line_end <= next_start {
        return (false, next_start, 0);
    }
    k.reset_for_piece(
        OwnerId(0),
        Bounds::new(next_start, line_end),
        DefLookup::none(),
    );
    k.seed_checkpoint(
        containers,
        Some((prose_state, FlowKind::Prose)),
        (peers, blanks, headed),
    );
    k.set_prior_prose_body(in_prose_body);
    k.step_line(Bounds::new(next_start, line_end));
    let read_to = k.tape.max_read_to();
    let closers = k.eof_closers;
    let kept = k.continued_prior_leaf();
    k.write_checkpoint_exit(ex_buf);
    let continues = kept
        && ex_buf
            .leaf
            .is_some_and(|(st, fl)| fl == FlowKind::Prose && st.rule == prose_state.rule)
        && ex_buf.containers.len() <= containers.len();
    (continues, read_to, closers)
}

fn next_line_continues_non_prose_leaf_with_probe<'a>(
    store: &'a TextStore,
    next_start: usize,
    containers: &[(ElemState, FlowKind)],
    leaf: (ElemState, FlowKind),
    (peers, blanks, headed): (&[Option<ElemState>], &[bool], &[bool]),
    (k, ex_buf, probe_bufs): (&mut Kernel<'a>, &mut BlockExitState, &mut SkeletonBufs),
) -> (bool, usize, u16) {
    let doc_len = store.len_bytes();
    if next_start >= doc_len {
        return (false, next_start, 0);
    }
    let line_end = store.next_line_end(next_start).min(doc_len);
    if line_end <= next_start {
        return (false, next_start, 0);
    }
    k.reset_for_piece(
        OwnerId(0),
        Bounds::new(next_start, line_end),
        DefLookup::none(),
    );
    k.seed_checkpoint(containers, Some(leaf), (peers, blanks, headed));
    k.step_line(Bounds::new(next_start, line_end));
    let read_to = k.tape.max_read_to();
    let closers = k.eof_closers;
    let kept = k.continued_prior_leaf();
    k.write_checkpoint_exit(ex_buf);
    if ex_buf.containers.len() != containers.len() {
        return (false, read_to, closers);
    }
    if kept && ex_buf.leaf.is_some_and(|(st, _)| st.rule == leaf.0.rule) {
        return (true, read_to, closers);
    }
    let (sk_tape, _, _, _, _, sk_read_to, _) =
        k.finish_skeleton_into((false, None, false), probe_bufs);
    let exited_before = sk_tape
        .iter()
        .take_while(|tr| tr.tag != RecTag::ENTER)
        .any(|tr| {
            tr.tag == RecTag::EXIT
                && (tr.flag & super::probe::EXIT_BEFORE_PIECE) != 0
                && tr.rule_or_depth == leaf.0.rule.0
        });
    (!exited_before, sk_read_to.max(read_to), closers)
}

impl PieceScanRef<'_> {
    #[must_use]
    pub fn into_owned(self) -> PieceScanOut {
        let mut hosts = Vec::with_capacity(self.hosts.len());
        for h in self.hosts.iter_mut() {
            hosts.push(SkeletonHost {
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
        let defs = if self.defs.is_empty() {
            Vec::new()
        } else {
            let mut out = Vec::with_capacity(self.defs.len());
            out.append(self.defs);
            out
        };
        let sk = KernelSkeletonOut {
            tape: self.tape,
            aux: self.aux,
            hosts,
            defs,
            exit_containers: self.exit_containers.to_vec(),
            exit_leaf: self.exit_leaf,
            in_prose_body: self.in_prose_body,
            peers_at_depth: self.peers_at_depth.to_vec(),
            blanks_at_depth: self.blanks_at_depth.to_vec(),
            headed_at_depth: self.headed_at_depth.to_vec(),
            min_held_depth: self.min_held_depth,
            max_read_to: self.max_read_to,
            eof_closers: self.eof_closers,
        };
        PieceScanOut {
            skeleton: sk,
            piece_end: self.piece_end,
            exit_slice: self.exit_slice,
            kept_depth: self.kept_depth,
            held_depth: self.held_depth,
            ended_with_blank: self.ended_with_blank,
            tail_blank_quotes: self.tail_blank_quotes,
            row_cells: self.row_cells,
            row_fresh: self.row_fresh,
            block_read_ahead: self.block_read_ahead,
            lines_scanned: self.lines_scanned,
        }
    }
}

impl PieceScanner {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Scans one block-piece skeleton reusing all internal `L2` buffers (`0` freed temporary chunks).
    #[allow(clippy::too_many_lines)]
    pub fn scan_piece<'h>(
        &mut self,
        (text, table): (&'h TextStore, &'h PhaseTable),
        piece_start: usize,
        entry: PieceEntryRef<'_>,
        (limits, hooks): (SliceLimits<'h>, PieceScanHooks<'h>),
        weak_fence_check: bool,
    ) -> PieceScanRef<'_> {
        let doc_len = text.len_bytes();
        let line0_end = text.next_line_end(piece_start).min(doc_len);
        let line0_no_eol = strip_line_break_end(text, Bounds::new(piece_start, line0_end));

        let mut main_kernel = Kernel::from_mem(
            text,
            table,
            OwnerId(0),
            Bounds::new(piece_start, doc_len),
            DefLookup::none(),
            core::mem::take(&mut self.main_mem),
        );
        let mut probe_kernel = Kernel::from_mem(
            text,
            table,
            OwnerId(0),
            Bounds::new(0, 0),
            DefLookup::none(),
            core::mem::take(&mut self.probe_mem),
        );
        main_kernel.set_slice_limits(Some(limits));
        if let Some(hook) = hooks.container_run_end {
            main_kernel.set_container_run_end(hook);
        }
        main_kernel.seed_checkpoint(
            entry.containers,
            entry.leaf,
            (
                entry.peers_at_depth,
                entry.blanks_at_depth,
                entry.headed_at_depth,
            ),
        );
        main_kernel.set_prior_prose_body(entry.in_prose_body);

        let mut lines_scanned = 0usize;
        let mut cur_pos = line0_end;
        let mut done_mid_slice = false;
        let mut final_end = line0_end;
        let mut pre_def_end: Option<usize> = None;

        if entry.slice.is_line_start() {
            let tail_mask = table.tail_end_mask();
            if entry.in_prose_body && tail_mask != ByteMask::NONE {
                let check_hi = text.next_line_end(line0_end).min(doc_len);
                let mut has_tail_mark = false;
                let mut cur_m = text.cursor_in(Bounds::new(piece_start, check_hi));
                while let Some(b) = cur_m.peek() {
                    if tail_mask.has(b) {
                        has_tail_mark = true;
                        break;
                    }
                    cur_m.step(1);
                }
                if !has_tail_mark && piece_start > 0 {
                    let prev_no_eol = strip_line_break_end(text, Bounds::new(0, piece_start));
                    let prev_trim = crate::util::parts::trim_end_spaces_tabs(text, 0, prev_no_eol);
                    if prev_trim > 0
                        && text
                            .byte_at(prev_trim - 1)
                            .is_some_and(|b| tail_mask.has(b))
                    {
                        has_tail_mark = true;
                    }
                }
                if has_tail_mark {
                    if let Some(ctx_fn) = hooks.prior_prose_ctx {
                        let (pl, ph) = ctx_fn(piece_start);
                        main_kernel.seed_prior_prose_context(&pl, &ph);
                    }
                }
            }

            let pre_def_read_to;
            (pre_def_end, pre_def_read_to) =
                if !entry.in_prose_body && !table.rules_in(Phase::ContentDef).is_empty() {
                    find_unsettled_def_end_with_probe(
                        text,
                        table,
                        (piece_start, line0_end),
                        entry,
                        hooks.container_run_end,
                        (
                            &mut probe_kernel,
                            &mut self.probe_exit_buf,
                            &mut self.base_containers_buf,
                        ),
                    )
                } else {
                    (None, piece_start)
                };
            main_kernel.tape.note_read(pre_def_read_to);
            if pre_def_end.is_some() {
                main_kernel.set_slice_limits(None);
            }

            if line0_end > piece_start {
                main_kernel.step_line(Bounds::new(piece_start, line0_end));
                lines_scanned += 1;
            }
            main_kernel.set_slice_limits(None);

            if main_kernel.exit_slice.is_line_start() {
                cur_pos = line0_end;
                let in_fenced_raw = entry
                    .leaf
                    .is_some_and(|(_, lfl)| is_blank_safe_raw_leaf(lfl));

                if !in_fenced_raw {
                    if matches!(main_kernel.active_flow(), Some(FlowKind::TableRows))
                        && !matches!(entry.leaf, Some((_, FlowKind::TableRows)))
                        && cur_pos < doc_len
                    {
                        let nl = text.next_line_end(cur_pos).min(doc_len);
                        if nl > cur_pos {
                            main_kernel.step_line(Bounds::new(cur_pos, nl));
                            lines_scanned += 1;
                            cur_pos = nl;
                        }
                    } else if let Some(def_end) = pre_def_end {
                        while cur_pos < def_end && cur_pos < doc_len {
                            let nl = text.next_line_end(cur_pos).min(doc_len);
                            if nl <= cur_pos {
                                break;
                            }
                            main_kernel.step_line(Bounds::new(cur_pos, nl));
                            lines_scanned += 1;
                            cur_pos = nl;
                        }
                    }
                }
            } else {
                final_end = main_kernel.slice_cut_end.unwrap_or(line0_end);
                done_mid_slice = true;
            }
        } else {
            let (slice_end, check_prose_after) = main_kernel.step_entry_slice(
                entry.slice,
                (piece_start, line0_no_eol, line0_end),
                limits,
                hooks.prior_prose_ctx,
            );
            main_kernel.set_slice_limits(None);
            if main_kernel.exit_slice.is_line_start() {
                cur_pos = slice_end;
                if !check_prose_after
                    && matches!(main_kernel.active_flow(), Some(FlowKind::TableRows))
                    && cur_pos < doc_len
                {
                    let nl = text.next_line_end(cur_pos).min(doc_len);
                    if nl > cur_pos {
                        main_kernel.step_line(Bounds::new(cur_pos, nl));
                        lines_scanned += 1;
                        cur_pos = nl;
                    }
                }
            } else {
                final_end = slice_end;
                done_mid_slice = true;
            }
        }

        let mut content_end = cur_pos;
        let mut prose_continues = false;
        let mut ended_with_blank = false;
        let mut tail_quotes: Option<u16> = None;
        let mut at_eof = false;
        let mut eof_leaf_close: Option<usize> = None;

        if !done_mid_slice {
            let settled_front_def = if entry.in_prose_body {
                None
            } else if entry.slice.is_line_start() {
                pre_def_end
            } else {
                main_kernel
                    .front_content_def_probe(content_end >= doc_len)
                    .0
            };
            let prose_open_now =
                entry.in_prose_body || settled_front_def.is_none_or(|de| de < content_end);
            main_kernel.write_checkpoint_exit(&mut self.exit_buf);
            let mut non_prose_close: Option<usize> = None;

            if let Some((lst, lfl)) = self.exit_buf.leaf {
                if lfl == FlowKind::Prose {
                    let (fold_end, fold_read_to) = if prose_open_now {
                        main_kernel.combine_prose_context_into(
                            &mut self.combined_lines_buf,
                            &mut self.combined_holes_buf,
                        );
                        detect_prose_fold_end_with_probe(
                            (text, table),
                            content_end,
                            &self.exit_buf.containers,
                            lst,
                            (
                                &self.exit_buf.peers_at_depth,
                                &self.exit_buf.blanks_at_depth,
                                &self.exit_buf.headed_at_depth,
                            ),
                            (&self.combined_lines_buf, &self.combined_holes_buf),
                            (
                                &mut probe_kernel,
                                &mut self.probe_exit_buf,
                                &mut self.probe_sink_buf,
                            ),
                        )
                    } else {
                        (None, None)
                    };
                    if fold_end.is_none() {
                        if let Some(rt) = fold_read_to {
                            main_kernel.tape.note_read(rt);
                        }
                        let (continues, cont_read_to, cont_closers) =
                            next_line_continues_prose_with_probe(
                                text,
                                content_end,
                                &self.exit_buf.containers,
                                (lst, prose_open_now),
                                (
                                    &self.exit_buf.peers_at_depth,
                                    &self.exit_buf.blanks_at_depth,
                                    &self.exit_buf.headed_at_depth,
                                ),
                                (&mut probe_kernel, &mut self.probe_exit_buf),
                            );
                        prose_continues = continues;
                        if !prose_continues {
                            main_kernel.tape.note_read(cont_read_to);
                            main_kernel.eof_closers |= cont_closers;
                        }
                    }
                    if !prose_continues {
                        if let Some(se_end) = fold_end {
                            while cur_pos < se_end && cur_pos < doc_len {
                                let nl = text.next_line_end(cur_pos).min(doc_len);
                                if nl <= cur_pos {
                                    break;
                                }
                                main_kernel.step_line(Bounds::new(cur_pos, nl));
                                lines_scanned += 1;
                                cur_pos = nl;
                            }
                            content_end = cur_pos;
                            main_kernel.write_checkpoint_exit(&mut self.exit_buf);
                        } else {
                            non_prose_close = Some(strip_line_break_end(
                                text,
                                Bounds::new(piece_start, content_end),
                            ));
                        }
                    }
                } else if !is_blank_safe_raw_leaf(lfl) {
                    let (continues, cont_read_to, cont_closers) =
                        next_line_continues_non_prose_leaf_with_probe(
                            text,
                            content_end,
                            &self.exit_buf.containers,
                            (lst, lfl),
                            (
                                &self.exit_buf.peers_at_depth,
                                &self.exit_buf.blanks_at_depth,
                                &self.exit_buf.headed_at_depth,
                            ),
                            (
                                &mut probe_kernel,
                                &mut self.probe_exit_buf,
                                &mut self.probe_bufs,
                            ),
                        );
                    if !continues {
                        main_kernel.tape.note_read(cont_read_to);
                        main_kernel.eof_closers |= cont_closers;
                        non_prose_close = Some(strip_line_break_end(
                            text,
                            Bounds::new(piece_start, content_end),
                        ));
                    }
                }
            }

            final_end = content_end;
            let leaf_kept_open = prose_continues
                || (self.exit_buf.leaf.is_some()
                    && non_prose_close.is_none()
                    && !matches!(self.exit_buf.leaf, Some((_, FlowKind::Prose))));

            if !leaf_kept_open {
                if entry.slice.is_line_start() && content_end == line0_end {
                    let line0_was_blank = is_blank_line_under_containers_with_buf(
                        text,
                        table,
                        Bounds::new(piece_start, line0_end),
                        &self.exit_buf.containers,
                        &mut self.blank_bufs,
                    );
                    if line0_was_blank {
                        ended_with_blank = true;
                        tail_quotes = Some(count_quote_prefixes(
                            table,
                            &self.exit_buf.containers,
                            self.exit_buf.containers.len(),
                        ));
                    }
                }
                let (after_bl, bl, tq, bl_read_to) = absorb_tail_blanks_with_buf(
                    text,
                    table,
                    content_end,
                    &self.exit_buf.containers,
                    &mut self.blank_bufs,
                );
                main_kernel.tape.note_read(bl_read_to);
                if bl {
                    if let Some(close_at) = non_prose_close.take() {
                        main_kernel.close_active_leaf(close_at);
                    }
                    while cur_pos < after_bl {
                        let nl = text.next_line_end(cur_pos).min(after_bl);
                        if nl <= cur_pos {
                            break;
                        }
                        main_kernel.step_line(Bounds::new(cur_pos, nl));
                        lines_scanned += 1;
                        cur_pos = nl;
                    }
                    final_end = after_bl;
                    ended_with_blank = true;
                    tail_quotes = tq;
                }
            }

            at_eof = final_end == doc_len;
            eof_leaf_close = if at_eof && !prose_continues {
                non_prose_close.or(Some(final_end))
            } else {
                non_prose_close
            };
        }

        main_kernel.piece_bounds.end = final_end;
        main_kernel.tape.set_piece_end(final_end);
        let has_slice_metrics = main_kernel.has_slice_metrics;
        let slice_closed_cells = main_kernel.slice_closed_cells;
        let slice_row_fresh = main_kernel.slice_row_fresh;
        let exit_slice = main_kernel.exit_slice;

        let (
            sk_tape,
            sk_aux,
            mut sk_exit_leaf,
            sk_in_prose,
            sk_min_held,
            sk_max_read_to,
            sk_eof_closers,
        ) = main_kernel
            .finish_skeleton_into((prose_continues, eof_leaf_close, at_eof), &mut self.bufs);

        self.main_mem = main_kernel.into_mem();
        self.probe_mem = probe_kernel.into_mem();

        if !done_mid_slice {
            if ended_with_blank
                && entry.slice.is_line_start()
                && final_end == content_end
                && content_end == line0_end
                && matches!(
                    entry.leaf,
                    Some((
                        _,
                        FlowKind::RawLeaf {
                            concrete: false,
                            closer_mask: 0
                        }
                    ))
                )
            {
                let has_code_blank = sk_tape.iter().any(|r| {
                    r.tag == RecTag::CONTENT
                        || (r.tag == RecTag::SPACE
                            && (r.flag & super::probe::INDENTED_CODE_BLANK) != 0)
                });
                if has_code_blank {
                    ended_with_blank = false;
                    tail_quotes = None;
                }
            }

            if weak_fence_check
                && exit_slice.is_line_start()
                && sk_exit_leaf.is_some_and(|(_, lfl)| is_blank_safe_raw_leaf(lfl))
                && is_blank_line_under_containers_with_buf(
                    text,
                    table,
                    Bounds::new(piece_start, final_end),
                    &self.bufs.exit_containers,
                    &mut self.blank_bufs,
                )
            {
                sk_exit_leaf = None;
            }
        }

        let entry_d = entry.containers.len();
        let kept_d = compute_kept_depth(table, &sk_tape, entry_d, self.bufs.exit_containers.len());
        let held_d = sk_min_held.min(kept_d);

        let block_read_ahead = sk_max_read_to.saturating_sub(final_end);
        let (row_cells, row_fresh) = if has_slice_metrics {
            (slice_closed_cells, slice_row_fresh)
        } else {
            count_row_cells_in_tape(table, &sk_tape)
        };

        PieceScanRef {
            tape: sk_tape,
            aux: sk_aux,
            hosts: &mut self.bufs.hosts,
            defs: &mut self.bufs.defs,
            exit_containers: &self.bufs.exit_containers,
            exit_leaf: sk_exit_leaf,
            in_prose_body: sk_in_prose,
            peers_at_depth: &self.bufs.peers,
            blanks_at_depth: &self.bufs.blanks,
            headed_at_depth: &self.bufs.headed,
            min_held_depth: sk_min_held,
            max_read_to: sk_max_read_to,
            eof_closers: sk_eof_closers,
            piece_end: final_end,
            exit_slice,
            kept_depth: kept_d,
            held_depth: held_d,
            ended_with_blank,
            tail_blank_quotes: tail_quotes,
            row_cells,
            row_fresh,
            block_read_ahead,
            lines_scanned,
        }
    }
}
