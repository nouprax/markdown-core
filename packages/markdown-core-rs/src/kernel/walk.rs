//! Iterative `O(N)` `TapeWalker` lowering `(Box<[TapeRec]>, TapeAux)` across `1..=P`
//! pieces into canonical [`Node`]s, definitions, and delimiter tokens (`L2`).
//!
//! Zero construct-specific `RuleId` or construct `Kind` branches; zero recursion
//! on AST or document depth (`check-rust-recursion.mjs`).

use super::probe::{
    attach_attrs_to_node, leaf_bra_delta, leaf_span_around_holes, unescape_host_delim,
    BlockGroupEnv, BlockSeqOut, BlockSeqState, BlockSidecar, BraDelta, BuiltChild, DefLookup,
    ElemRole, ElemState, InlineNodeAction, LowerView, SpanAhead, TextDraft, WalkLeaf,
    WindowTapeAccess, EXIT_BEFORE_PIECE, SPLIT_CONT_LEAF,
};
use super::run::{
    run_mid_host, run_settled_prose_host, BlockExitState, Kernel, KernelPieceOut, MidHost,
    SettledProse,
};
use super::seam::PeerTail;
use super::table::PhaseTable;
use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{
    DefKey, DefRecord, MarkRole, MarkState, OwnerId, Phase, RecTag, RuleId, TapeAux, TapeRec,
    EXIT_FOLDED, NONE_LINK,
};
use crate::sum::TreeStats;
use crate::text::{HoleList, HoleSlice, TextStore};
use crate::util::parts::strip_line_end;
use std::collections::BTreeMap;

/// Delimiter / syntax marker token projected from the tape.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WalkToken {
    pub bounds: Bounds,
    pub rule: RuleId,
    pub role: MarkRole,
    pub state: MarkState,
}

/// Complete output of [`parse_with_kernel`] / [`parse_pieces_with_kernel`].
#[derive(Debug)]
pub struct WalkOutput {
    pub root: Node,
    pub defs: BTreeMap<DefKey, DefRecord>,
    pub tokens: Vec<WalkToken>,
}

/// Parses `source` in a single piece through `Kernel` (`L2`) + `PhaseTable` (`L2`/`L3`)
/// and lowers the resulting tape via [`TapeWalker`].
pub fn parse_with_kernel(source: &str, table: &PhaseTable) -> WalkOutput {
    let store = TextStore::from_text(source);
    let len = store.len_bytes();
    parse_pieces_with_kernel(&store, &[0, len], table, None)
}

/// Parses `store` across arbitrary forced piece boundaries `cuts` (`cuts[0] == 0`,
/// `cuts.last() == Some(&store.len_bytes())`, monotonic UTF-8 char boundaries — including
/// arbitrary intra-line cuts) through the two-pass block + inline `Kernel` protocol and [`TapeWalker`].
pub fn parse_pieces_with_kernel(
    store: &TextStore,
    cuts: &[usize],
    table: &PhaseTable,
    ahead: Option<SpanAhead<'_>>,
) -> WalkOutput {
    let doc_len = store.len_bytes();
    let default_cuts = [0usize, doc_len];
    let raw_cuts = if cuts.len() < 2 { &default_cuts } else { cuts };
    let mut clean_cuts: Vec<usize> = Vec::with_capacity(raw_cuts.len().max(2));
    clean_cuts.push(0);
    for &c in raw_cuts {
        let clamped = c.min(doc_len);
        if clamped > 0 && clamped < doc_len && clean_cuts.last().copied() != Some(clamped) {
            clean_cuts.push(clamped);
        }
    }
    if clean_cuts.last().copied() != Some(doc_len) || clean_cuts.len() < 2 {
        clean_cuts.push(doc_len);
    }

    let piece_count = clean_cuts.len() - 1;
    let mut kernels: Vec<(OwnerId, Bounds, Kernel<'_>)> = Vec::with_capacity(piece_count);
    let mut defs: BTreeMap<DefKey, DefRecord> = BTreeMap::new();
    let mut settled_items: Vec<(usize, OwnerId, SettledProse)> = Vec::new();
    let mut mid_hosts: Vec<(usize, OwnerId, MidHost)> = Vec::new();
    let mut prev_exit = BlockExitState::default();

    for idx in 0..piece_count {
        let piece_bounds = Bounds::new(clean_cuts[idx], clean_cuts[idx + 1]);
        let owner = OwnerId((idx + 1) as u64);
        let mut kernel = Kernel::new(store, table, owner, piece_bounds, DefLookup::none());
        if idx > 0 {
            kernel.resume_from_exit(&prev_exit);
        }
        kernel.step_piece_lines();
        let is_last = idx + 1 == piece_count;
        kernel.finish_blocks(is_last);
        for rec in kernel.emitted_defs() {
            defs.entry(rec.key.clone()).or_insert_with(|| rec.clone());
        }
        for sp in kernel.take_settled_cross_prose() {
            settled_items.push((idx, owner, sp));
        }
        for mh in kernel.take_settled_mid_hosts() {
            mid_hosts.push((idx, owner, mh));
        }
        prev_exit = kernel.block_exit_state();
        kernels.push((owner, piece_bounds, kernel));
    }

    let lookup_fn = |key: &DefKey| defs.contains_key(key);
    let def_lookup = DefLookup::of(&lookup_fn);

    for (end_idx, end_owner, sp) in &settled_items {
        let inline_out = run_settled_prose_host(
            (store, table, *end_owner),
            sp,
            def_lookup,
            (ahead, Some(&clean_cuts)),
        );
        let first_idx = clean_cuts[1..]
            .partition_point(|&hi| hi <= sp.enter_at)
            .min(piece_count);
        let mut saw_end = false;
        for (rel_idx, (_, p_bounds, kernel)) in kernels[first_idx..].iter_mut().enumerate() {
            let piece_idx = first_idx + rel_idx;
            if p_bounds.start > sp.exit_at {
                break;
            }
            if piece_idx == *end_idx {
                saw_end = true;
            }
            kernel.emit_settled_prose_slice(sp, inline_out.as_ref(), piece_idx.cmp(end_idx));
        }
        if !saw_end {
            kernels[*end_idx].2.emit_settled_prose_slice(
                sp,
                inline_out.as_ref(),
                core::cmp::Ordering::Equal,
            );
        }
    }

    for (start_idx, start_owner, mh) in &mid_hosts {
        let inline_out = run_mid_host(
            (store, table, *start_owner),
            mh,
            def_lookup,
            (ahead, Some(&clean_cuts)),
        );
        for (rel_idx, (_, p_bounds, kernel)) in kernels[*start_idx..].iter_mut().enumerate() {
            let abs_idx = *start_idx + rel_idx;
            if let Some(slot) = kernel.mid_host_slot(mh.id) {
                kernel.emit_mid_host_slice(mh, &inline_out, slot, abs_idx == *start_idx);
            }
            if (mh.span.bounds.end > mh.span.bounds.start && p_bounds.end >= mh.span.bounds.end)
                || p_bounds.end > mh.span.bounds.end
            {
                break;
            }
        }
    }

    let mut piece_outs: Vec<(OwnerId, Bounds, KernelPieceOut)> = Vec::with_capacity(piece_count);
    for (owner, bounds, kernel) in kernels {
        let out = kernel.finish_inlines_with_cuts(def_lookup, ahead, Some(&clean_cuts));
        piece_outs.push((owner, bounds, out));
    }

    let slice_refs: Vec<(Bounds, &[TapeRec], &TapeAux)> = piece_outs
        .iter()
        .map(|(_, b, out)| (*b, &*out.tape, &out.aux))
        .collect();
    let (root, tokens) = TapeWalker::lower_document(store, table, &slice_refs);
    WalkOutput { root, defs, tokens }
}

/// Iterative tape walker (`L2`).
pub struct TapeWalker;

/// Pre-opened enclosing frame seeded before the start of a windowed piece slice (`L2`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct SeedFrame<'a> {
    pub state: ElemState,
    pub aux: &'a TapeAux,
    pub start: usize,
    pub actual_end: Option<usize>,
    pub is_path_head: bool,
}

/// Enclosing container or multi-piece block frame reaching outside a windowed piece slice (`L2`).
#[derive(Debug)]
pub(crate) struct WindowPathFrame<'a> {
    pub state: ElemState,
    pub aux: &'a TapeAux,
    pub start: usize,
    pub end_in_win: Option<usize>,
    pub opened_in_win: bool,
    pub leaves: Vec<WalkLeaf>,
    pub children: Vec<BuiltChild>,
    pub attached_anc: Option<String>,
    pub attached_attrs: Attributes,
}

/// Lowered output of [`TapeWalker::lower_window`] over a contiguous stretch of pieces (`L2`).
#[derive(Debug)]
pub(crate) struct WindowLowerOut<'a> {
    pub path_frames: Vec<WindowPathFrame<'a>>,
    pub root_children: Vec<BuiltChild>,
    pub root_leaves: Vec<WalkLeaf>,
    pub holes: HoleList,
}

#[derive(Clone, Copy)]
struct WalkEnv<'a> {
    store: &'a TextStore,
    table: &'a PhaseTable,
    ahead: Option<SpanAhead<'a>>,
    window_tapes: Option<&'a dyn WindowTapeAccess>,
    holes: HoleSlice<'a>,
    doc_len: usize,
    omit_text_data: bool,
}

#[derive(Debug)]
struct OpenFrame<'a> {
    rule: RuleId,
    state: ElemState,
    frame_aux: &'a TapeAux,
    start: usize,
    actual_end: Option<usize>,
    opened_in_win: bool,
    is_path_head: bool,
    host_delim: Option<u8>,
    leaves: Vec<WalkLeaf>,
    children: Vec<BuiltChild>,
    reopened_prior: Option<BuiltChild>,
    saw_own_open_tok: bool,
    unclosed_open_tok: Option<usize>,
    direct_toks: Vec<usize>,
}

impl TapeWalker {
    /// Lowers `1..=P` piece tapes into a `Kind::Document` root [`Node`] and flat [`WalkToken`] list.
    #[allow(clippy::too_many_lines)]
    pub fn lower_document(
        store: &TextStore,
        table: &PhaseTable,
        pieces: &[(Bounds, &[TapeRec], &TapeAux)],
    ) -> (Node, Vec<WalkToken>) {
        let doc_len = store.len_bytes();
        let mut holes = HoleList::new();

        // Pass 1 over tape records: collect container prefix holes across all pieces.
        for &(piece_bounds, records, _aux) in pieces {
            let base = piece_bounds.start;
            for rec in records {
                if super::probe::is_hole_rec(*rec) {
                    holes.push_merged(Bounds::new(
                        base + rec.rel_start as usize,
                        base + rec.rel_end as usize,
                    ));
                }
            }
        }

        // Pass 2: iterative explicit-stack frame evaluation and token projection across all pieces.
        let env = WalkEnv {
            store,
            table,
            ahead: None,
            window_tapes: None,
            holes: holes.as_slice(),
            doc_len,
            omit_text_data: false,
        };
        let mut tokens: Vec<WalkToken> = Vec::new();
        let mut dead_toks: Vec<bool> = Vec::new();
        let mut stack: Vec<OpenFrame<'_>> = Vec::new();
        let mut cell_meta: Vec<(Option<usize>, usize, Option<usize>)> = Vec::new();
        let mut root_children: Vec<BuiltChild> = Vec::new();
        let mut root_leaves: Vec<WalkLeaf> = Vec::new();

        for &(piece_bounds, records, aux) in pieces {
            let base = piece_bounds.start;
            let mut idx = 0usize;
            while idx < records.len() {
                let rec = records[idx];
                let tag = rec.tag;
                if tag == RecTag::ENTER {
                    let state = aux
                        .states
                        .get(rec.link as usize)
                        .copied()
                        .unwrap_or(ElemState {
                            rule: RuleId(rec.rule_or_depth),
                            ..ElemState::default()
                        });
                    let reopened_prior = if (rec.flag & EXIT_FOLDED) != 0 {
                        let parent_children = stack
                            .last_mut()
                            .map_or(&mut root_children, |p| &mut p.children);
                        if parent_children.last().is_some_and(|c| c.rule == state.rule) {
                            parent_children.pop()
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    let eff_st = reopened_prior.as_ref().map_or(state, |pb| pb.state);
                    let pk_opt = table
                        .spec_of(eff_st.rule)
                        .and_then(|s| s.block)
                        .map(|b| (b.peer_kind)(eff_st));
                    let inherited_cols = cell_meta.last().and_then(|m| m.0);
                    let this_cols = match pk_opt {
                        Some(super::probe::BlockPeerKind::Table { cols }) => Some(cols as usize),
                        _ => None,
                    };
                    let active_cols = this_cols.or(inherited_cols);
                    let prune_from = if pk_opt == Some(super::probe::BlockPeerKind::TableCell) {
                        let cur_ord = cell_meta.last_mut().map_or(0, |pm| {
                            let ord = pm.1;
                            pm.1 += 1;
                            ord
                        });
                        active_cols
                            .filter(|&cols| cur_ord >= cols)
                            .map(|_| tokens.len())
                    } else {
                        None
                    };
                    cell_meta.push((active_cols, 0, prune_from));
                    let parent_delim = stack.last().and_then(|f| f.host_delim);
                    let this_delim = table
                        .spec_of(state.rule)
                        .and_then(|s| s.block)
                        .and_then(|b| b.host_delim);
                    let host_delim = this_delim.or(parent_delim);
                    stack.push(OpenFrame {
                        rule: state.rule,
                        state,
                        frame_aux: aux,
                        start: base + rec.rel_start as usize,
                        actual_end: None,
                        opened_in_win: true,
                        is_path_head: false,
                        host_delim,
                        leaves: Vec::new(),
                        children: Vec::new(),
                        reopened_prior,
                        saw_own_open_tok: false,
                        unclosed_open_tok: None,
                        direct_toks: Vec::new(),
                    });
                    idx += 1;
                    continue;
                }

                if tag == RecTag::EXIT {
                    let is_folded = (rec.flag & EXIT_FOLDED) != 0;
                    let before_piece = (rec.flag & EXIT_BEFORE_PIECE) != 0;
                    if let Some((_, _, Some(from_tok))) = cell_meta.pop() {
                        for d in &mut dead_toks[from_tok..] {
                            *d = true;
                        }
                    }
                    if let Some(mut frame) = stack.pop() {
                        let end = if before_piece {
                            strip_line_end(store, Bounds::new(frame.start, base))
                        } else {
                            base + rec.rel_end as usize
                        };
                        if let Some(mut prior_built) = frame.reopened_prior.take() {
                            let folded_tail = PeerTail {
                                state: aux.states.get(rec.link as usize).copied(),
                            };
                            if let Some(combined_state) =
                                PeerTail::of(prior_built.state).combine(&folded_tail).state
                            {
                                prior_built.state = combined_state;
                                prior_built.rule = combined_state.rule;
                            }
                            if let Some(ref mut p_node) = prior_built.node {
                                if let Some(ext_fn) = table
                                    .spec_of(prior_built.rule)
                                    .and_then(|s| s.semantic.extend_folded)
                                {
                                    ext_fn(p_node, prior_built.state, frame.children, end);
                                }
                                p_node.span.end = end.max(p_node.span.start);
                            }
                            prior_built.raw_bounds.end = end.max(prior_built.raw_bounds.end);
                            prior_built.untrimmed_content_end =
                                prior_built.node.as_ref().map(Node::end);
                            if let Some(parent) = stack.last_mut() {
                                parent.children.push(prior_built);
                            } else {
                                root_children.push(prior_built);
                            }
                        } else {
                            if is_folded {
                                if let Some(&folded_state) = aux.states.get(rec.link as usize) {
                                    let keep_base_aux = frame.rule == folded_state.rule
                                        && folded_state.aux == NONE_LINK;
                                    let base_aux = frame.state.aux;
                                    frame.rule = folded_state.rule;
                                    frame.state = folded_state;
                                    if keep_base_aux {
                                        frame.state.aux = base_aux;
                                    } else if folded_state.aux != NONE_LINK {
                                        frame.frame_aux = aux;
                                    }
                                }
                            }
                            let frame_toks = core::mem::take(&mut frame.direct_toks);
                            let built = finish_frame(&env, frame, end);
                            if built.suppress_delimiters {
                                for tok_idx in frame_toks {
                                    if tok_idx < dead_toks.len() {
                                        dead_toks[tok_idx] = true;
                                    }
                                }
                            }
                            if let Some(parent) = stack.last_mut() {
                                parent.children.push(built);
                            } else {
                                root_children.push(built);
                            }
                        }
                    }
                    idx += 1;
                    continue;
                }

                let bounds =
                    Bounds::new(base + rec.rel_start as usize, base + rec.rel_end as usize);
                let is_split_cont = (rec.flag & SPLIT_CONT_LEAF) != 0;

                if let Some((role, mstate)) = tag.as_delimiter() {
                    let tok_rule = RuleId(rec.rule_or_depth);
                    let mut fused = false;
                    if is_split_cont {
                        if let Some(prev_tok) = tokens
                            .iter_mut()
                            .rev()
                            .find(|t| t.rule == tok_rule && t.bounds.end == bounds.start)
                        {
                            prev_tok.bounds.end = bounds.end;
                            fused = true;
                        }
                    }
                    if !fused {
                        let tok_idx = tokens.len();
                        tokens.push(WalkToken {
                            bounds,
                            rule: tok_rule,
                            role,
                            state: mstate,
                        });
                        dead_toks.push(false);
                        if let Some(top) = stack.last_mut() {
                            top.direct_toks.push(tok_idx);
                            if tok_rule == top.rule {
                                if !top.saw_own_open_tok {
                                    top.saw_own_open_tok = true;
                                    if role == MarkRole::Open && mstate == MarkState::Unclosed {
                                        top.unclosed_open_tok = Some(tok_idx);
                                    }
                                } else if role == MarkRole::Close && mstate == MarkState::Paired {
                                    if let Some(open_idx) = top.unclosed_open_tok.take() {
                                        tokens[open_idx].state = MarkState::Paired;
                                    }
                                }
                            }
                        }
                    }
                }

                let text = if rec.link == NONE_LINK || tag.as_delimiter().is_some() {
                    None
                } else {
                    aux.texts.get(rec.link as usize).cloned()
                };
                let dst_leaves = stack
                    .last_mut()
                    .map_or(&mut root_leaves, |top| &mut top.leaves);
                let clean_flag = rec.flag & !SPLIT_CONT_LEAF;
                let mut fused_leaf = false;
                if is_split_cont
                    && (tag.as_delimiter().is_some()
                        || tag == RecTag::SPACE
                        || tag == RecTag::LITERAL)
                {
                    if let Some(prev_leaf) = dst_leaves.last_mut() {
                        if prev_leaf.tag == tag
                            && prev_leaf.flag == clean_flag
                            && prev_leaf.rule_or_depth == rec.rule_or_depth
                            && prev_leaf.bounds.end == bounds.start
                        {
                            prev_leaf.bounds.end = bounds.end;
                            fused_leaf = true;
                        }
                    }
                }
                if !fused_leaf {
                    dst_leaves.push(WalkLeaf {
                        bounds,
                        tag,
                        flag: clean_flag,
                        rule_or_depth: rec.rule_or_depth,
                        text,
                    });
                }
                idx += 1;
            }
        }

        // Close any frames left open at document end.
        while let Some(mut frame) = stack.pop() {
            if let Some((_, _, Some(from_tok))) = cell_meta.pop() {
                for d in &mut dead_toks[from_tok..] {
                    *d = true;
                }
            }
            let frame_toks = core::mem::take(&mut frame.direct_toks);
            let built = finish_frame(&env, frame, doc_len);
            if built.suppress_delimiters {
                for tok_idx in frame_toks {
                    if tok_idx < dead_toks.len() {
                        dead_toks[tok_idx] = true;
                    }
                }
            }
            if let Some(parent) = stack.last_mut() {
                parent.children.push(built);
            } else {
                root_children.push(built);
            }
        }

        let _ = root_leaves;
        let seq = assemble_block_sequence(
            store,
            table,
            env.holes,
            doc_len,
            doc_len,
            &mut root_children,
            None,
        );
        let doc_span_end = strip_line_end(store, Bounds::new(0, doc_len));
        let root = Node::new(
            Kind::Document {
                metadata: seq.metadata,
                content: seq.content,
            },
            Bounds::new(0, doc_span_end),
        );

        // Any paired block-phase delimiter whose bytes end up inside a `Kind::Text` node formed
        // nothing and was refused into literal content (`session/read.rs:608-610`).
        let mut text_spans: Vec<Bounds> = Vec::new();
        let mut visit_stack: Vec<&Node> = vec![&root];
        while let Some(cur_node) = visit_stack.pop() {
            if matches!(cur_node.kind, Kind::Text { .. }) {
                text_spans.push(cur_node.span);
            } else {
                let kids = cur_node.owned();
                for ch in kids.into_iter().rev() {
                    visit_stack.push(ch);
                }
            }
        }
        if !text_spans.is_empty() {
            text_spans.sort_by_key(|a| a.start);
            for (tok_i, tok) in tokens.iter().enumerate() {
                let is_block_delim = tok.state == MarkState::Paired
                    && table.spec_of(tok.rule).is_some_and(|s| {
                        matches!(
                            s.phase,
                            crate::contract::Phase::Container | crate::contract::Phase::FlowLeaf
                        )
                    });
                if is_block_delim && !dead_toks[tok_i] {
                    let at = text_spans.partition_point(|ts| ts.end <= tok.bounds.start);
                    let in_text = text_spans
                        .get(at)
                        .is_some_and(|ts| ts.start <= tok.bounds.start && tok.bounds.end <= ts.end);
                    if in_text {
                        dead_toks[tok_i] = true;
                    }
                }
            }
        }

        if dead_toks.iter().any(|&d| d) {
            let mut keep_idx = 0usize;
            tokens.retain(|_| {
                let keep = !dead_toks[keep_idx];
                keep_idx += 1;
                keep
            });
        }

        (root, tokens)
    }

    /// Lowers a contiguous window of `1..=k` piece tapes `[win_bounds.start .. win_bounds.end)`
    /// seeded with `seeds` (enclosing frames that opened before `win_bounds.start`) into
    /// enclosing [`WindowPathFrame`]s and window-local [`BuiltChild`]ren (`L2`).
    #[allow(clippy::too_many_lines)]
    pub(crate) fn lower_window<'a>(
        store: &'a TextStore,
        table: &'a PhaseTable,
        window_tapes: Option<&'a dyn WindowTapeAccess>,
        seeds: &[SeedFrame<'a>],
        pieces: &[(Bounds, &[TapeRec], &'a TapeAux)],
        win_bounds: Bounds,
        unwound_inline_ends: &[usize],
    ) -> WindowLowerOut<'a> {
        Self::lower_window_mode(
            (store, table),
            window_tapes,
            seeds,
            pieces,
            (win_bounds, false),
            unwound_inline_ends,
        )
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn lower_window_mode<'a>(
        (store, table): (&'a TextStore, &'a PhaseTable),
        window_tapes: Option<&'a dyn WindowTapeAccess>,
        seeds: &[SeedFrame<'a>],
        pieces: &[(Bounds, &[TapeRec], &'a TapeAux)],
        (win_bounds, omit_text_data): (Bounds, bool),
        unwound_inline_ends: &[usize],
    ) -> WindowLowerOut<'a> {
        let doc_len = store.len_bytes();
        let mut holes = HoleList::new();
        for &(piece_bounds, records, _aux) in pieces {
            let base = piece_bounds.start;
            for rec in records {
                if super::probe::is_hole_rec(*rec) {
                    holes.push_merged(Bounds::new(
                        base + rec.rel_start as usize,
                        base + rec.rel_end as usize,
                    ));
                }
            }
        }

        let env = WalkEnv {
            store,
            table,
            ahead: None,
            window_tapes,
            holes: holes.as_slice(),
            doc_len,
            omit_text_data,
        };
        let mut stack: Vec<OpenFrame<'a>> = Vec::with_capacity(seeds.len() + 8);
        for seed in seeds {
            let parent_delim = stack.last().and_then(|f| f.host_delim);
            let this_delim = table
                .spec_of(seed.state.rule)
                .and_then(|s| s.block)
                .and_then(|b| b.host_delim);
            stack.push(OpenFrame {
                rule: seed.state.rule,
                state: seed.state,
                frame_aux: seed.aux,
                start: seed.start,
                actual_end: seed.actual_end,
                opened_in_win: false,
                is_path_head: seed.is_path_head,
                host_delim: this_delim.or(parent_delim),
                leaves: Vec::new(),
                children: Vec::new(),
                reopened_prior: None,
                saw_own_open_tok: false,
                unclosed_open_tok: None,
                direct_toks: Vec::new(),
            });
        }

        let mut path_frames: Vec<WindowPathFrame<'a>> = Vec::new();
        let mut root_children: Vec<BuiltChild> = Vec::new();
        let mut root_leaves: Vec<WalkLeaf> = Vec::new();
        let mut saw_real_piece = false;
        let mut promoted_len = 0usize;

        for &(piece_bounds, records, aux) in pieces {
            if piece_bounds.start < piece_bounds.end {
                if saw_real_piece {
                    for f in &mut stack[promoted_len..] {
                        let is_cont_or_table = table.spec_of(f.rule).is_some_and(|s| {
                            s.phase == Phase::Container
                                || s.block.is_some_and(|b| {
                                    matches!(
                                        (b.peer_kind)(f.state),
                                        super::probe::BlockPeerKind::Table { .. }
                                    )
                                })
                        });
                        if is_cont_or_table {
                            f.is_path_head = true;
                        }
                    }
                    promoted_len = stack.len();
                }
                saw_real_piece = true;
            }
            let base = piece_bounds.start;
            let mut idx = 0usize;
            while idx < records.len() {
                let rec = records[idx];
                let tag = rec.tag;
                if tag == RecTag::ENTER {
                    let state = aux
                        .states
                        .get(rec.link as usize)
                        .copied()
                        .unwrap_or(ElemState {
                            rule: RuleId(rec.rule_or_depth),
                            ..ElemState::default()
                        });
                    let reopened_prior = if (rec.flag & EXIT_FOLDED) != 0 {
                        let parent_children = stack
                            .last_mut()
                            .map_or(&mut root_children, |p| &mut p.children);
                        if parent_children.last().is_some_and(|c| c.rule == state.rule) {
                            parent_children.pop()
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    let parent_delim = stack.last().and_then(|f| f.host_delim);
                    let this_delim = table
                        .spec_of(state.rule)
                        .and_then(|s| s.block)
                        .and_then(|b| b.host_delim);
                    stack.push(OpenFrame {
                        rule: state.rule,
                        state,
                        frame_aux: aux,
                        start: base + rec.rel_start as usize,
                        actual_end: None,
                        opened_in_win: true,
                        is_path_head: false,
                        host_delim: this_delim.or(parent_delim),
                        leaves: Vec::new(),
                        children: Vec::new(),
                        reopened_prior,
                        saw_own_open_tok: false,
                        unclosed_open_tok: None,
                        direct_toks: Vec::new(),
                    });
                    idx += 1;
                    continue;
                }

                if tag == RecTag::EXIT {
                    let is_folded = (rec.flag & EXIT_FOLDED) != 0;
                    let before_piece = (rec.flag & EXIT_BEFORE_PIECE) != 0;
                    if let Some(mut frame) = stack.pop() {
                        promoted_len = promoted_len.min(stack.len());
                        let end = if before_piece {
                            strip_line_end(store, Bounds::new(frame.start, base))
                        } else {
                            base + rec.rel_end as usize
                        };
                        if let Some(mut prior_built) = frame.reopened_prior.take() {
                            let folded_tail = PeerTail {
                                state: aux.states.get(rec.link as usize).copied(),
                            };
                            if let Some(combined_state) =
                                PeerTail::of(prior_built.state).combine(&folded_tail).state
                            {
                                prior_built.state = combined_state;
                                prior_built.rule = combined_state.rule;
                            }
                            if let Some(ref mut p_node) = prior_built.node {
                                if let Some(ext_fn) = table
                                    .spec_of(prior_built.rule)
                                    .and_then(|s| s.semantic.extend_folded)
                                {
                                    ext_fn(p_node, prior_built.state, frame.children, end);
                                }
                                p_node.span.end = end.max(p_node.span.start);
                            }
                            prior_built.raw_bounds.end = end.max(prior_built.raw_bounds.end);
                            prior_built.untrimmed_content_end =
                                prior_built.node.as_ref().map(Node::end);
                            if let Some(parent) = stack.last_mut() {
                                parent.children.push(prior_built);
                            } else {
                                root_children.push(prior_built);
                            }
                        } else {
                            if is_folded {
                                if let Some(&folded_state) = aux.states.get(rec.link as usize) {
                                    let keep_base_aux = frame.rule == folded_state.rule
                                        && folded_state.aux == NONE_LINK;
                                    let base_aux = frame.state.aux;
                                    frame.rule = folded_state.rule;
                                    frame.state = folded_state;
                                    if keep_base_aux {
                                        frame.state.aux = base_aux;
                                    } else if folded_state.aux != NONE_LINK {
                                        frame.frame_aux = aux;
                                    }
                                }
                            }
                            if frame.is_path_head {
                                if !(before_piece && base <= win_bounds.start) {
                                    let (attached_anc, attached_attrs) =
                                        extract_block_attrs(&mut frame.children);
                                    path_frames.push(WindowPathFrame {
                                        state: frame.state,
                                        aux: frame.frame_aux,
                                        start: frame.start,
                                        end_in_win: Some(end),
                                        opened_in_win: frame.opened_in_win,
                                        leaves: frame.leaves,
                                        children: frame.children,
                                        attached_anc,
                                        attached_attrs,
                                    });
                                }
                            } else {
                                let win_clamp = (!frame.opened_in_win).then_some(win_bounds);
                                let built =
                                    finish_frame_windowed(&env, frame, end, win_clamp, true);
                                if let Some(parent) = stack.last_mut() {
                                    parent.children.push(built);
                                } else {
                                    root_children.push(built);
                                }
                            }
                        }
                    }
                    idx += 1;
                    continue;
                }

                let bounds =
                    Bounds::new(base + rec.rel_start as usize, base + rec.rel_end as usize);
                let is_split_cont = (rec.flag & SPLIT_CONT_LEAF) != 0;
                let text = if rec.link == NONE_LINK || tag.as_delimiter().is_some() {
                    None
                } else {
                    aux.texts.get(rec.link as usize).cloned()
                };
                let dst_leaves = stack
                    .last_mut()
                    .map_or(&mut root_leaves, |top| &mut top.leaves);
                let clean_flag = rec.flag & !SPLIT_CONT_LEAF;
                let mut fused_leaf = false;
                if is_split_cont
                    && (tag.as_delimiter().is_some()
                        || tag == RecTag::SPACE
                        || tag == RecTag::LITERAL)
                {
                    if let Some(prev_leaf) = dst_leaves.last_mut() {
                        if prev_leaf.tag == tag
                            && prev_leaf.flag == clean_flag
                            && prev_leaf.rule_or_depth == rec.rule_or_depth
                            && prev_leaf.bounds.end == bounds.start
                        {
                            prev_leaf.bounds.end = bounds.end;
                            fused_leaf = true;
                        }
                    }
                }
                if !fused_leaf {
                    dst_leaves.push(WalkLeaf {
                        bounds,
                        tag,
                        flag: clean_flag,
                        rule_or_depth: rec.rule_or_depth,
                        text,
                    });
                }
                idx += 1;
            }
        }

        // Unwind frames still open at `win_bounds.end`:
        // - Inline frames and mid-cut table cells (`BlockPeerKind::TableCell`) clip into `BuiltChild` nodes.
        // - Containers and multi-piece blocks reaching past `win_bounds.end` become `WindowPathFrame`s.
        let mut inline_end_idx = 0usize;
        while let Some(mut frame) = stack.pop() {
            let spec_opt = table.spec_of(frame.rule);
            let role = spec_opt.map_or(ElemRole::Block, |s| s.semantic.role);
            let is_inline_role = matches!(role, ElemRole::Inline | ElemRole::InlineSidecar);
            let is_cell_or_header = spec_opt.and_then(|s| s.block).is_some_and(|b| {
                matches!(
                    (b.peer_kind)(frame.state),
                    super::probe::BlockPeerKind::TableCell | super::probe::BlockPeerKind::Header
                )
            });
            let clips_to_node = !frame.is_path_head && (is_inline_role || is_cell_or_header);
            if clips_to_node {
                if is_inline_role {
                    if frame.actual_end.is_none() {
                        frame.actual_end = unwound_inline_ends.get(inline_end_idx).copied();
                    }
                    inline_end_idx += 1;
                }
                let end = frame.actual_end.unwrap_or(win_bounds.end);
                let built = finish_frame_windowed(&env, frame, end, Some(win_bounds), false);
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(built);
                } else {
                    root_children.push(built);
                }
            } else {
                let (attached_anc, attached_attrs) = extract_block_attrs(&mut frame.children);
                path_frames.push(WindowPathFrame {
                    state: frame.state,
                    aux: frame.frame_aux,
                    start: frame.start,
                    end_in_win: None,
                    opened_in_win: frame.opened_in_win,
                    leaves: frame.leaves,
                    children: frame.children,
                    attached_anc,
                    attached_attrs,
                });
            }
        }

        // `path_frames` were pushed innermost-first during unwind/exit; sort outermost-first by `(start, !opened_in_win)`.
        path_frames.reverse();

        WindowLowerOut {
            path_frames,
            root_children,
            root_leaves,
            holes,
        }
    }
}

fn skip_spaces_tabs_in(store: &TextStore, mut at: usize, end: usize) -> usize {
    while at < end && matches!(store.byte_at(at), Some(b' ' | b'\t')) {
        at += 1;
    }
    at
}

fn content_bounds_of_leaves(leaves: &[WalkLeaf], fallback: Bounds) -> Bounds {
    let mut acc: Option<Bounds> = None;
    for l in leaves {
        if l.tag == RecTag::CONTENT {
            acc = Some(match acc {
                Some(b) => Bounds::new(b.start.min(l.bounds.start), b.end.max(l.bounds.end)),
                None => l.bounds,
            });
        }
    }
    acc.unwrap_or(fallback)
}

/// Builds a [`LowerView`] for querying `BlockHooks::{shell_of, piece_literal, table_columns}`
/// in `L4`/`L5` without duplicating view construction.
pub(crate) fn shell_lower_view<'a>(
    store: &'a TextStore,
    table: &'a PhaseTable,
    aux: &'a TapeAux,
    (bounds, raw_bounds): (Bounds, Bounds),
    leaves: &'a [WalkLeaf],
    holes: HoleSlice<'a>,
) -> LowerView<'a> {
    shell_lower_view_mode(
        (store, table),
        aux,
        (bounds, raw_bounds),
        leaves,
        holes,
        false,
    )
}

pub(crate) fn shell_lower_view_mode<'a>(
    (store, table): (&'a TextStore, &'a PhaseTable),
    aux: &'a TapeAux,
    (bounds, raw_bounds): (Bounds, Bounds),
    leaves: &'a [WalkLeaf],
    holes: HoleSlice<'a>,
    omit_text_data: bool,
) -> LowerView<'a> {
    let lead_start = skip_spaces_tabs_in(store, raw_bounds.start, raw_bounds.end);
    LowerView {
        text: store,
        table_opt: Some(table),
        ahead: None,
        window_tapes: None,
        bounds,
        raw_bounds,
        actual_bounds: raw_bounds,
        lead_start,
        content_bounds: content_bounds_of_leaves(leaves, bounds),
        aux,
        leaves,
        holes,
        doc_len: store.len_bytes(),
        features: table.features_mask(),
        host_delim: None,
        excludes_tail_blanks: false,
        at_doc_end: raw_bounds.end >= store.len_bytes(),
        whole_in_window: bounds == raw_bounds,
        at_frame_start: bounds.start <= raw_bounds.start,
        at_frame_end: bounds.end >= raw_bounds.end,
        omit_text_data,
    }
}

fn make_lower_view<'a>(
    env: &WalkEnv<'a>,
    aux: &'a TapeAux,
    (bounds, raw_bounds, actual_bounds, lead_start): (Bounds, Bounds, Bounds, usize),
    leaves: &'a [WalkLeaf],
    (host_delim, excludes_tail_blanks, whole_in_window, at_frame_start, at_frame_end): (
        Option<u8>,
        bool,
        bool,
        bool,
        bool,
    ),
) -> LowerView<'a> {
    LowerView {
        text: env.store,
        table_opt: Some(env.table),
        ahead: env.ahead,
        window_tapes: env.window_tapes,
        bounds,
        raw_bounds,
        actual_bounds,
        lead_start,
        content_bounds: content_bounds_of_leaves(leaves, bounds),
        aux,
        leaves,
        holes: env.holes,
        doc_len: env.doc_len,
        features: env.table.features_mask(),
        host_delim,
        excludes_tail_blanks,
        at_doc_end: true,
        whole_in_window,
        at_frame_start,
        at_frame_end,
        omit_text_data: env.omit_text_data,
    }
}

fn extract_block_attrs(children: &mut Vec<BuiltChild>) -> (Option<String>, Attributes) {
    let mut block_anc: Option<String> = None;
    let mut block_attrs = Attributes::default();
    children.retain(|c| {
        if let Some(BlockSidecar::Attrs {
            ref anchor,
            ref attrs,
        }) = c.sidecar
        {
            if let Some(a) = anchor.clone() {
                block_anc = Some(a);
            }
            block_attrs.classes.extend(attrs.classes.clone());
            block_attrs.records.extend(attrs.records.clone());
            false
        } else {
            true
        }
    });
    (block_anc, block_attrs)
}

fn transparent_bra_delta(
    table: &PhaseTable,
    leaves: &[WalkLeaf],
    children: &[BuiltChild],
) -> BraDelta {
    let mut delta = BraDelta::VACANT;
    let mut l_idx = 0usize;
    for child in children {
        while l_idx < leaves.len() && leaves[l_idx].bounds.end <= child.raw_bounds.start {
            delta = delta.combine(leaf_bra_delta(Some(table), &leaves[l_idx]));
            l_idx += 1;
        }
        delta = delta.combine(child.bra_delta);
    }
    while l_idx < leaves.len() {
        delta = delta.combine(leaf_bra_delta(Some(table), &leaves[l_idx]));
        l_idx += 1;
    }
    delta
}

fn finish_frame(env: &WalkEnv<'_>, frame: OpenFrame<'_>, end: usize) -> BuiltChild {
    finish_frame_windowed(env, frame, end, None, true)
}

fn finish_frame_windowed(
    env: &WalkEnv<'_>,
    mut frame: OpenFrame<'_>,
    end: usize,
    win_clamp: Option<Bounds>,
    closed_in_win: bool,
) -> BuiltChild {
    let full_end = frame.actual_end.unwrap_or(end).max(frame.start);
    let raw_bounds = Bounds::new(frame.start, full_end);
    let (clamped_bounds, whole_in_window) = match win_clamp {
        Some(win) => {
            let s = raw_bounds.start.clamp(win.start, win.end);
            let e = raw_bounds.end.clamp(s, win.end);
            (
                Bounds::new(s, e),
                frame.opened_in_win
                    && closed_in_win
                    && raw_bounds.start >= win.start
                    && raw_bounds.end <= win.end,
            )
        }
        None => (raw_bounds, closed_in_win),
    };
    let rule = frame.rule;
    let state = frame.state;
    let spec_opt = env.table.spec_of(rule);
    let elem_role = spec_opt.map_or(ElemRole::Block, |s| s.semantic.role);

    if elem_role == ElemRole::BlankLine {
        return BuiltChild::blank_line(rule, state, clamped_bounds);
    }

    let at_frame_start = frame.opened_in_win && clamped_bounds.start == raw_bounds.start;
    let at_frame_end = closed_in_win && clamped_bounds.end == raw_bounds.end;
    let lead_start =
        if frame.opened_in_win && (whole_in_window || clamped_bounds.start == raw_bounds.start) {
            skip_spaces_tabs_in(env.store, clamped_bounds.start, clamped_bounds.end)
        } else {
            clamped_bounds.start
        };

    if matches!(elem_role, ElemRole::Inline | ElemRole::InlineSidecar) {
        let absorbs_tail_attrs = elem_role == ElemRole::Inline
            && spec_opt
                .and_then(|s| s.inline)
                .is_none_or(|ih| ih.absorbs_tail_attrs);
        let mut attached_anc: Option<String> = None;
        let mut attached_attrs = Attributes::default();
        if absorbs_tail_attrs {
            frame.children.retain(|c| {
                if c.raw_bounds.end == raw_bounds.end {
                    if let Some(InlineNodeAction::InlineAttrs {
                        ref anchor,
                        ref attrs,
                        ..
                    }) = c.inline_action
                    {
                        if let Some(a) = anchor.clone() {
                            attached_anc = Some(a);
                        }
                        attached_attrs.classes.extend(attrs.classes.clone());
                        attached_attrs.records.extend(attrs.records.clone());
                        return false;
                    }
                }
                true
            });
        }

        let bra_delta = if spec_opt.is_some_and(|s| s.phase == Phase::Delimiter) {
            transparent_bra_delta(env.table, &frame.leaves, &frame.children)
        } else {
            BraDelta::VACANT
        };

        let span = leaf_span_around_holes(clamped_bounds.start, clamped_bounds.end, env.holes);
        let view = make_lower_view(
            env,
            frame.frame_aux,
            (span, clamped_bounds, raw_bounds, lead_start),
            &frame.leaves,
            (
                frame.host_delim,
                false,
                whole_in_window,
                at_frame_start,
                at_frame_end,
            ),
        );
        if let Some(lower_inline) = spec_opt.and_then(|s| s.semantic.lower_inline) {
            let action = lower_inline(&view, state, frame.children, attached_anc, attached_attrs);
            let mut built =
                BuiltChild::inline_action(rule, elem_role, state, clamped_bounds, action);
            built.bra_delta = bra_delta;
            if state.flag != 0 {
                if let Some(InlineNodeAction::InlineAttrs {
                    ref anchor,
                    ref attrs,
                    ..
                }) = built.inline_action
                {
                    built.sidecar = Some(BlockSidecar::Attrs {
                        anchor: anchor.clone(),
                        attrs: attrs.clone(),
                    });
                }
            }
            return built;
        }

        let inner_nodes = assemble_inline_content(
            env.store,
            Some(env.table),
            env.holes,
            &frame.leaves,
            frame.children,
            frame.host_delim,
            false,
        );
        let kind = spec_opt.map_or_else(
            || Kind::Text {
                literal: env.store.slice_str(span),
            },
            |s| (s.semantic.lower)(&view, state, inner_nodes),
        );
        let mut node = Node::new(kind, span);
        attach_attrs_to_node(&mut node, attached_anc, attached_attrs);
        let mut built = BuiltChild::inline_action(
            rule,
            elem_role,
            state,
            clamped_bounds,
            InlineNodeAction::Node(node),
        );
        built.bra_delta = bra_delta;
        return built;
    }

    let (block_anc, block_attrs) = extract_block_attrs(&mut frame.children);
    let excludes_tail_blanks = spec_opt
        .and_then(|s| s.block)
        .is_some_and(|b| b.excludes_tail_blanks);
    let span = leaf_span_around_holes(lead_start, clamped_bounds.end, env.holes);
    let view = make_lower_view(
        env,
        frame.frame_aux,
        (clamped_bounds, clamped_bounds, raw_bounds, lead_start),
        &frame.leaves,
        (
            frame.host_delim,
            excludes_tail_blanks,
            whole_in_window,
            at_frame_start,
            at_frame_end,
        ),
    );

    let is_header = spec_opt
        .and_then(|s| s.block)
        .is_some_and(|b| (b.peer_kind)(state) == super::probe::BlockPeerKind::Header);
    if whole_in_window || is_header {
        if let Some(lower_block) = spec_opt.and_then(|s| s.semantic.lower_block) {
            let mut built = lower_block(&view, state, frame.children, block_anc, block_attrs);
            built.role = elem_role;
            if excludes_tail_blanks {
                if let Some(ref mut holder) = built.node {
                    if let Some(clamp_end) = built.untrimmed_content_end {
                        clamp_last_spine_in_owner(holder, clamp_end);
                    }
                }
            }
            return built;
        }
    } else if spec_opt
        .and_then(|s| s.block)
        .is_some_and(|b| (b.peer_kind)(state) == super::probe::BlockPeerKind::TableCell)
    {
        let at_start = at_frame_start;
        let at_end = at_frame_end;
        let cell_span = leaf_span_around_holes(clamped_bounds.start, clamped_bounds.end, env.holes);
        let inner = assemble_inline_slice(
            env.store,
            Some(env.table),
            env.holes,
            &frame.leaves,
            frame.children,
            (frame.host_delim, at_start, at_end),
        );
        let kind = spec_opt.map_or_else(
            || Kind::Text {
                literal: env.store.slice_str(cell_span),
            },
            |s| (s.semantic.lower)(&view, state, inner),
        );
        let mut node = Node::new(kind, cell_span);
        attach_attrs_to_node(&mut node, block_anc, block_attrs);
        let mut built = BuiltChild::block_node(rule, state, clamped_bounds, node);
        built.role = elem_role;
        return built;
    }

    let child_nodes: Vec<Node> = frame.children.into_iter().filter_map(|c| c.node).collect();
    let kind = spec_opt.map_or_else(
        || Kind::Text {
            literal: env.store.slice_str(span),
        },
        |s| (s.semantic.lower)(&view, state, child_nodes),
    );
    let mut node = Node::new(kind, span);
    attach_attrs_to_node(&mut node, block_anc, block_attrs);
    let mut built = BuiltChild::block_node(rule, state, clamped_bounds, node);
    built.role = elem_role;
    built
}

/// Iteratively clamps the rightmost block spine inside `owner` down to `clamp_end`
/// when an enclosing container declares `BlockHooks::excludes_tail_blanks` (`0` recursion).
pub(crate) fn clamp_last_spine(content: &mut [Node], clamp_end_opt: Option<usize>) {
    let Some(clamp_end) = clamp_end_opt else {
        return;
    };
    let Some(last_top) = content.last_mut() else {
        return;
    };
    if last_top.span.end > clamp_end {
        last_top.span.end = clamp_end.max(last_top.span.start);
        let mut cur = last_top;
        while let Some(last_child) = cur.owned_mut().pop() {
            if last_child.span.end > clamp_end {
                last_child.span.end = clamp_end.max(last_child.span.start);
                cur = last_child;
            } else {
                break;
            }
        }
    }
}

fn clamp_last_spine_in_owner(owner: &mut Node, clamp_end: usize) {
    let mut cur = owner;
    while let Some(last_child) = cur.owned_mut().pop() {
        if last_child.span.end > clamp_end {
            last_child.span.end = clamp_end.max(last_child.span.start);
            cur = last_child;
        } else {
            break;
        }
    }
}

/// Assembles sorted `leaves` and `children` of an inline host or container into canonical inline [`Node`]s.
pub(crate) fn assemble_inline_content(
    store: &TextStore,
    table_opt: Option<&PhaseTable>,
    holes: HoleSlice<'_>,
    leaves: &[WalkLeaf],
    children: Vec<BuiltChild>,
    host_delim: Option<u8>,
    trim_end: bool,
) -> Vec<Node> {
    assemble_inline_slice(
        store,
        table_opt,
        holes,
        leaves,
        children,
        (host_delim, trim_end, trim_end),
    )
}

/// Assembles sorted `leaves` and `children` of a (possibly mid-line cut) inline slice into [`Node`]s.
#[allow(clippy::too_many_lines)]
pub(crate) fn assemble_inline_slice(
    store: &TextStore,
    table_opt: Option<&PhaseTable>,
    holes: HoleSlice<'_>,
    leaves: &[WalkLeaf],
    children: Vec<BuiltChild>,
    (host_delim, at_line_start, trim_end): (Option<u8>, bool, bool),
) -> Vec<Node> {
    enum Step {
        Leaf(WalkLeaf),
        Child(Box<BuiltChild>),
    }

    let mut steps: Vec<Step> = Vec::with_capacity(leaves.len() + children.len());
    let mut l_iter = leaves.iter().cloned().peekable();
    let mut c_iter = children.into_iter().peekable();
    loop {
        let take_l = match (l_iter.peek(), c_iter.peek()) {
            (Some(l), Some(c)) => l.bounds.start <= c.raw_bounds.start,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => break,
        };
        if take_l {
            steps.push(Step::Leaf(l_iter.next().expect("peeked")));
        } else {
            steps.push(Step::Child(Box::new(c_iter.next().expect("peeked"))));
        }
    }

    let doc_len = store.len_bytes();
    let esc_code = table_opt.and_then(PhaseTable::escape_code);
    let mut read_cur: Option<crate::text::RopeCursor<'_>> = None;
    let mut raw_buf: Vec<u8> = Vec::new();
    let mut nodes: Vec<Node> = Vec::new();
    let mut last_node_rule: Option<RuleId> = None;
    let mut last_node_state: Option<ElemState> = None;
    let mut draft: Option<TextDraft> = None;
    let mut line_start = at_line_start;
    let mut hard_due: Option<Kind> = None;
    let mut skip_next_eol = false;

    let mut step_idx = 0usize;
    while step_idx < steps.len() {
        let next_eol_end = match steps.get(step_idx + 1) {
            Some(Step::Leaf(next_l)) if next_l.tag == RecTag::SPACE && next_l.flag == 1 => {
                Some(next_l.bounds.end)
            }
            _ => None,
        };
        let step = &mut steps[step_idx];
        step_idx += 1;
        match step {
            Step::Leaf(leaf) => {
                if leaf.tag == RecTag::PREFIX {
                    continue;
                }
                if let Some((_, mstate)) = leaf.tag.as_delimiter() {
                    if mstate == MarkState::Paired {
                        continue;
                    }
                }

                // Line break (`RecTag::SPACE` with `flag == 1`); line-suffix whitespace (`LINE_TAIL_SPACE_LEAF`)
                // extends the active text span before a break, while structural padding is skipped.
                if leaf.tag == RecTag::SPACE {
                    if leaf.flag == super::probe::LINE_TAIL_SPACE_LEAF {
                        if line_start {
                            continue;
                        }
                    } else if leaf.flag != 1 {
                        continue;
                    } else {
                        line_start = true;
                        if skip_next_eol {
                            skip_next_eol = false;
                            continue;
                        }
                        if let Some(d) = &mut draft {
                            let keep = d.literal.len().saturating_sub(d.tail_spaces);
                            d.literal.truncate(keep);
                        }
                        flush_text_draft(&mut nodes, &mut last_node_rule, &mut draft, holes);
                        last_node_state = None;
                        let kind = hard_due.take().unwrap_or(Kind::SoftBreak);
                        nodes.push(Node::new(
                            kind,
                            leaf_span_around_holes(leaf.bounds.start, leaf.bounds.end, holes),
                        ));
                        last_node_rule = None;
                        continue;
                    }
                }

                let mut part_start = leaf.bounds.start;
                let part_end = leaf.bounds.end;
                if part_start >= part_end && leaf.text.is_none() {
                    continue;
                }
                if line_start && leaf.text.is_none() {
                    let skipped = skip_spaces_tabs_in(store, part_start, part_end);
                    if skipped >= part_end {
                        continue;
                    }
                    part_start = skipped;
                }
                line_start = false;

                let raw_str: &str = if let Some(ref t) = leaf.text {
                    t
                } else {
                    raw_buf.clear();
                    let cur = match read_cur {
                        Some(ref mut c) if part_start >= c.pos() => c,
                        _ => read_cur.insert(store.cursor_in(Bounds::new(part_start, doc_len))),
                    };
                    cur.advance_to(part_start);
                    cur.read_into(Bounds::new(part_start, part_end), &mut raw_buf);
                    core::str::from_utf8(&raw_buf).unwrap_or("")
                };
                if let (Some(esc), Some(_)) = (esc_code, host_delim) {
                    if raw_str.as_bytes().contains(&esc) {
                        let piece = unescape_host_delim(raw_str, esc_code, host_delim);
                        push_to_draft(&mut draft, part_start, part_end, &piece, true);
                    } else {
                        push_to_draft(&mut draft, part_start, part_end, raw_str, true);
                    }
                } else {
                    push_to_draft(&mut draft, part_start, part_end, raw_str, true);
                }
            }
            Step::Child(child) => {
                let action = child
                    .inline_action
                    .take()
                    .or_else(|| child.node.take().map(InlineNodeAction::Node));
                let Some(act) = action else {
                    continue;
                };
                match act {
                    InlineNodeAction::AppendText { literal, written } => {
                        line_start = false;
                        push_to_draft(
                            &mut draft,
                            child.raw_bounds.start,
                            child.raw_bounds.end,
                            &literal,
                            written,
                        );
                    }
                    InlineNodeAction::SpaceHardBreak(break_kind) => {
                        line_start = false;
                        push_to_draft(
                            &mut draft,
                            child.raw_bounds.start,
                            child.raw_bounds.end,
                            "",
                            true,
                        );
                        hard_due = Some(break_kind);
                    }
                    InlineNodeAction::EscapeHardBreak(break_kind) => {
                        line_start = true;
                        flush_text_draft(&mut nodes, &mut last_node_rule, &mut draft, holes);
                        let mut break_end = child.raw_bounds.end;
                        if let Some(eol_end) = next_eol_end {
                            break_end = eol_end;
                            skip_next_eol = true;
                        }
                        nodes.push(Node::new(
                            break_kind,
                            leaf_span_around_holes(child.raw_bounds.start, break_end, holes),
                        ));
                        last_node_rule = None;
                        last_node_state = None;
                    }
                    InlineNodeAction::InlineAttrs {
                        anchor,
                        attrs,
                        fallback_literal,
                    } => {
                        let prev_attaches = last_node_state
                            .filter(|st| Some(st.rule) == last_node_rule)
                            .and_then(|st| {
                                table_opt
                                    .and_then(|t| t.spec_of(st.rule))
                                    .and_then(|s| s.inline)
                                    .map(|ih| (ih.attaches_inline_attrs)(st))
                            })
                            .unwrap_or(false);
                        let can_attach = draft.is_none()
                            && prev_attaches
                            && nodes
                                .last()
                                .is_some_and(|n| n.span.end == child.raw_bounds.start);
                        if can_attach {
                            if let Some(prev) = nodes.last_mut() {
                                attach_attrs_to_node(prev, anchor, attrs);
                                prev.span.end = child.raw_bounds.end.max(prev.span.end);
                            }
                            last_node_rule = None;
                            last_node_state = None;
                        } else {
                            line_start = false;
                            let piece =
                                unescape_host_delim(&fallback_literal, esc_code, host_delim);
                            push_to_draft(
                                &mut draft,
                                child.raw_bounds.start,
                                child.raw_bounds.end,
                                &piece,
                                true,
                            );
                        }
                    }
                    InlineNodeAction::Node(node) => {
                        let next_node = if let Some(coalesce_fn) = table_opt
                            .and_then(|t| t.spec_of(child.rule))
                            .and_then(|s| s.semantic.coalesce_inline)
                        {
                            coalesce_fn(
                                child.state,
                                node,
                                &mut nodes,
                                &mut last_node_rule,
                                &mut draft,
                                holes,
                            )
                        } else {
                            Some(node)
                        };
                        let Some(final_node) = next_node else {
                            line_start = false;
                            last_node_state = None;
                            continue;
                        };
                        line_start = false;
                        flush_text_draft(&mut nodes, &mut last_node_rule, &mut draft, holes);
                        nodes.push(final_node);
                        last_node_rule = Some(child.rule);
                        last_node_state = Some(child.state);
                    }
                }
            }
        }
    }

    if trim_end {
        if let Some(d) = &mut draft {
            let cut = d.tail_spaces;
            d.literal.truncate(d.literal.len().saturating_sub(cut));
            d.end = d.end.saturating_sub(cut.min(d.end.saturating_sub(d.start)));
        }
    }
    flush_text_draft(&mut nodes, &mut last_node_rule, &mut draft, holes);
    nodes
}

pub(crate) fn push_to_draft(
    draft: &mut Option<TextDraft>,
    start: usize,
    end: usize,
    literal: &str,
    written: bool,
) {
    let tail_blank = literal.len() - literal.trim_end_matches([' ', '\t']).len();
    let d = draft.get_or_insert_with(|| TextDraft {
        start,
        end,
        literal: String::new(),
        tail_spaces: 0,
    });
    d.end = end;
    d.literal.push_str(literal);
    d.tail_spaces = if !written {
        0
    } else if tail_blank == literal.len() {
        d.tail_spaces + tail_blank
    } else {
        tail_blank
    };
}

pub(crate) fn flush_text_draft(
    nodes: &mut Vec<Node>,
    last_rule: &mut Option<RuleId>,
    draft: &mut Option<TextDraft>,
    holes: HoleSlice<'_>,
) {
    if let Some(d) = draft.take() {
        if !d.literal.is_empty() {
            nodes.push(Node::new(
                Kind::Text { literal: d.literal },
                leaf_span_around_holes(d.start, d.end, holes),
            ));
            *last_rule = None;
        }
    }
}

/// Assembles a child block sequence via declarative [`ElemRole`]s and [`SemanticHooks::group_blocks`].
pub(crate) fn assemble_block_sequence(
    store: &TextStore,
    table: &PhaseTable,
    holes: HoleSlice<'_>,
    doc_len: usize,
    seq_limit: usize,
    children: &mut [BuiltChild],
    item_first_line_hook: Option<(usize, &mut Option<String>)>,
) -> BlockSeqOut {
    let item_open_line_end = item_first_line_hook.as_ref().map_or(0, |(ole, _)| *ole);
    let mut metadata: Option<Box<Node>> = None;
    let mut state = BlockSeqState {
        out: Vec::new(),
        out_accepts_block_id: false,
        out_absorbs_tail_blank: false,
        last_untrimmed_end: None,
        out_had_tail_blank: false,
        can_extend_blank_tail: false,
        seen_blank_after_open: false,
        saw_first_non_blank: false,
        inner_loose: false,
        tail_blank: false,
        last_blank_no_eol: None,
        item_first_line_hook,
    };
    let group_env = BlockGroupEnv {
        store,
        table,
        holes,
        doc_len,
        seq_limit,
    };

    let mut idx = 0usize;
    while idx < children.len() {
        let elem_role = children[idx].role;
        let cur_rule = children[idx].rule;

        if elem_role == ElemRole::BlankLine {
            let blank_no_eol = strip_line_end(store, children[idx].raw_bounds);
            if state.can_extend_blank_tail && state.out_absorbs_tail_blank {
                if let Some(prev) = state.out.last_mut() {
                    prev.span.end = prev.span.end.max(blank_no_eol);
                }
            }
            if children[idx].raw_bounds.start >= item_open_line_end {
                state.seen_blank_after_open = true;
                state.tail_blank = true;
            }
            state.last_blank_no_eol = Some(blank_no_eol);
            state.out_had_tail_blank = true;
            idx += 1;
            continue;
        }

        if elem_role == ElemRole::Metadata && metadata.is_none() && state.out.is_empty() {
            if let Some(node) = children[idx].node.take() {
                metadata = Some(Box::new(node));
            }
            state.tail_blank = false;
            state.last_blank_no_eol = None;
            state.out_had_tail_blank = false;
            state.can_extend_blank_tail = false;
            state.out_absorbs_tail_blank = false;
            state.out_accepts_block_id = false;
            idx += 1;
            continue;
        }

        if let Some(group_fn) = table
            .spec_of(cur_rule)
            .and_then(|s| s.semantic.group_blocks)
        {
            if let Some(next_idx) = group_fn(&group_env, children, idx, &mut state) {
                idx = next_idx;
                continue;
            }
        }

        state.saw_first_non_blank = true;
        if state.seen_blank_after_open {
            state.inner_loose = true;
        }
        let end_has_blank = children[idx].has_tail_blank;
        let child_untrimmed = children[idx].untrimmed_content_end;
        let child_absorbs = children[idx].absorbs_tail_blank;
        let child_accepts_id = children[idx].accepts_tail_block_id;
        let child_tail_blank_end = children[idx].tail_blank_end;
        if let Some(node) = children[idx].node.take() {
            state.last_untrimmed_end = child_untrimmed.or(Some(node.span.end));
            state.out.push(node);
            state.can_extend_blank_tail = true;
            state.out_absorbs_tail_blank = child_absorbs;
            state.out_accepts_block_id = child_accepts_id;
        }
        if end_has_blank {
            state.seen_blank_after_open = true;
        }
        state.tail_blank = end_has_blank;
        state.last_blank_no_eol = child_tail_blank_end;
        state.out_had_tail_blank = false;
        idx += 1;
    }

    BlockSeqOut {
        metadata,
        content: state.out,
        has_inner_loose: state.inner_loose,
        has_tail_blank: state.tail_blank,
        tail_blank_end: state.last_blank_no_eol,
        last_untrimmed_end: state.last_untrimmed_end,
    }
}
