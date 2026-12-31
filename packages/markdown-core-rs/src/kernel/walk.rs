//! Iterative `O(N)` `TapeWalker` lowering `(Box<[TapeRec]>, TapeAux)` across `1..=P`
//! pieces into canonical [`Node`]s (`L2`).
//!
//! Zero construct-specific `RuleId` or construct `Kind` branches; zero recursion
//! on AST or document depth (`check-rust-recursion.mjs`).

use super::probe::{
    attach_attrs_to_node, leaf_bra_delta, leaf_span_around_holes, slice_without_lead_line_ws,
    unescape_host_delim, BlockGroupEnv, BlockSeqOut, BlockSeqState, BlockSidecar, BraDelta,
    BuiltChild, ElemRole, ElemState, InlineNodeAction, LowerView, SpanAhead, TextDraft, WalkLeaf,
    WindowTapeAccess, EXIT_BEFORE_PIECE, SPLIT_CONT_LEAF,
};
use super::seam::PeerTail;
use super::table::PhaseTable;
use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{MarkState, Phase, RecTag, RuleId, TapeAux, TapeRec, EXIT_FOLDED, NONE_LINK};
use crate::sum::TreeStats;
use crate::text::{HoleList, HoleSlice, TextStore};
use crate::util::parts::strip_line_end;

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
pub(crate) struct WindowLowerOut<'a> {
    pub path_frames: Vec<WindowPathFrame<'a>>,
    pub root_children: Vec<BuiltChild>,
    pub root_leaves: Vec<WalkLeaf>,
    pub holes: HoleList,
    pub read_buf: InlineReadBuf<'a>,
}

#[derive(Clone, Copy)]
struct WalkEnv<'a, 'h> {
    store: &'a TextStore,
    table: &'a PhaseTable,
    ahead: Option<SpanAhead<'a>>,
    window_tapes: Option<&'a dyn WindowTapeAccess>,
    holes: HoleSlice<'h>,
    doc_len: usize,
    omit_text_data: bool,
    clip_window: Option<Bounds>,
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
}

impl TapeWalker {
    /// Lowers `1..=P` piece tapes into a `Kind::Document` root [`Node`].
    #[allow(clippy::too_many_lines)]
    pub fn lower_document(
        store: &TextStore,
        table: &PhaseTable,
        pieces: &[(Bounds, &[TapeRec], &TapeAux)],
    ) -> Node {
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
            window_tapes: None,
            holes: holes.as_slice(),
            doc_len,
            omit_text_data: false,
            clip_window: None,
        };
        let mut stack: Vec<OpenFrame<'_>> = Vec::new();
        let mut root_children: Vec<BuiltChild> = Vec::new();
        let mut root_leaves: Vec<WalkLeaf> = Vec::new();
        let mut read_buf = InlineReadBuf::default();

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
                    });
                    idx += 1;
                    continue;
                }

                if tag == RecTag::EXIT {
                    let is_folded = (rec.flag & EXIT_FOLDED) != 0;
                    let before_piece = (rec.flag & EXIT_BEFORE_PIECE) != 0;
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
                            let built = finish_frame(&env, frame, end, &mut read_buf);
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

        while let Some(frame) = stack.pop() {
            let built = finish_frame(&env, frame, doc_len, &mut read_buf);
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
        Node::new(
            Kind::Document {
                metadata: seq.metadata,
                content: seq.content,
            },
            Bounds::new(0, doc_span_end),
        )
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

    pub(crate) fn lower_window_mode<'a>(
        (store, table): (&'a TextStore, &'a PhaseTable),
        window_tapes: Option<&'a dyn WindowTapeAccess>,
        seeds: &[SeedFrame<'a>],
        pieces: &[(Bounds, &[TapeRec], &'a TapeAux)],
        (win_bounds, omit_text_data): (Bounds, bool),
        unwound_inline_ends: &[usize],
    ) -> WindowLowerOut<'a> {
        Self::lower_window_clipped(
            (store, table),
            window_tapes,
            seeds,
            pieces,
            (win_bounds, omit_text_data, None, false),
            unwound_inline_ends,
            None,
        )
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn lower_window_clipped<'a>(
        (store, table): (&'a TextStore, &'a PhaseTable),
        window_tapes: Option<&'a dyn WindowTapeAccess>,
        seeds: &[SeedFrame<'a>],
        pieces: &[(Bounds, &[TapeRec], &'a TapeAux)],
        (win_bounds, omit_text_data, clip_window, omit_delim_frames): (
            Bounds,
            bool,
            Option<Bounds>,
            bool,
        ),
        unwound_inline_ends: &[usize],
        pre_holes: Option<HoleList>,
    ) -> WindowLowerOut<'a> {
        let doc_len = store.len_bytes();
        let holes = if let Some(h_list) = pre_holes {
            h_list
        } else {
            let mut h_list = HoleList::new();
            for &(piece_bounds, records, _aux) in pieces {
                let base = piece_bounds.start;
                for rec in records {
                    if super::probe::is_hole_rec(*rec) {
                        h_list.push_merged(Bounds::new(
                            base + rec.rel_start as usize,
                            base + rec.rel_end as usize,
                        ));
                    }
                }
            }
            h_list
        };
        let mut delim_mask = 0u64;
        let mut delim_mask_all = true;
        if omit_delim_frames {
            for sp in table.rules_in(Phase::Delimiter) {
                if u32::from(sp.id.0) < 64 {
                    delim_mask |= 1u64 << sp.id.0;
                } else {
                    delim_mask_all = false;
                }
            }
        }
        let is_delim_rule = |raw_id: u16| -> bool {
            if u32::from(raw_id) < 64 && delim_mask_all {
                (delim_mask & (1u64 << raw_id)) != 0
            } else {
                raw_id != 0
                    && table
                        .spec_of(RuleId(raw_id))
                        .is_some_and(|s| s.phase == Phase::Delimiter)
            }
        };

        let env = WalkEnv {
            store,
            table,
            ahead: None,
            window_tapes,
            holes: holes.as_slice(),
            doc_len,
            omit_text_data,
            clip_window,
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
            });
        }

        let mut path_frames: Vec<WindowPathFrame<'a>> = Vec::new();
        let mut root_children: Vec<BuiltChild> = Vec::new();
        let mut root_leaves: Vec<WalkLeaf> = Vec::new();
        let mut read_buf = InlineReadBuf::default();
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
                    let enter_rule = RuleId(rec.rule_or_depth);
                    if omit_delim_frames
                        && (rec.flag & EXIT_FOLDED) == 0
                        && is_delim_rule(rec.rule_or_depth)
                    {
                        idx += 1;
                        continue;
                    }
                    let state = aux
                        .states
                        .get(rec.link as usize)
                        .copied()
                        .unwrap_or(ElemState {
                            rule: enter_rule,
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
                    });
                    idx += 1;
                    continue;
                }

                if tag == RecTag::EXIT {
                    let is_folded = (rec.flag & EXIT_FOLDED) != 0;
                    let before_piece = (rec.flag & EXIT_BEFORE_PIECE) != 0;
                    let exit_rule = RuleId(rec.rule_or_depth);
                    if omit_delim_frames && !is_folded && is_delim_rule(rec.rule_or_depth) {
                        idx += 1;
                        continue;
                    }
                    let unseeded_inline_exit = !is_folded
                        && table.spec_of(exit_rule).is_some_and(|s| {
                            matches!(
                                s.phase,
                                Phase::InlineLexical
                                    | Phase::Bracket
                                    | Phase::Delimiter
                                    | Phase::PostText
                            )
                        })
                        && stack.last().is_none_or(|top| {
                            table.spec_of(top.rule).is_none_or(|s| {
                                !matches!(
                                    s.phase,
                                    Phase::InlineLexical
                                        | Phase::Bracket
                                        | Phase::Delimiter
                                        | Phase::PostText
                                )
                            })
                        });
                    if unseeded_inline_exit {
                        idx += 1;
                        continue;
                    }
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
                                if parent.children.is_empty() {
                                    if let Some(buf) = read_buf.child_pool.pop() {
                                        parent.children = buf;
                                    }
                                }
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
                                let built = finish_frame_windowed(
                                    &env,
                                    frame,
                                    end,
                                    win_clamp,
                                    true,
                                    &mut read_buf,
                                );
                                if let Some(parent) = stack.last_mut() {
                                    if parent.children.is_empty() {
                                        if let Some(buf) = read_buf.child_pool.pop() {
                                            parent.children = buf;
                                        }
                                    }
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

                if omit_delim_frames
                    && omit_text_data
                    && rec.rule_or_depth != 0
                    && tag
                        .as_delimiter()
                        .is_some_and(|(_, ms)| ms == MarkState::Paired)
                    && is_delim_rule(rec.rule_or_depth)
                {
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
                let (dst_leaves, last_child_end) = if let Some(top) = stack.last_mut() {
                    let end_b = top.children.last().map_or(0, |c| c.raw_bounds.end);
                    (&mut top.leaves, end_b)
                } else {
                    let end_b = root_children.last().map_or(0, |c| c.raw_bounds.end);
                    (&mut root_leaves, end_b)
                };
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
                if !fused_leaf
                    && omit_delim_frames
                    && omit_text_data
                    && holes.is_empty()
                    && tag == RecTag::CONTENT
                    && text.is_none()
                    && clean_flag == 0
                    && rec.rule_or_depth == 0
                    && bounds.start < bounds.end
                    && dst_leaves
                        .split_first()
                        .is_some_and(|(_, tail)| !tail.is_empty())
                {
                    if let Some(prev_leaf) = dst_leaves.last_mut() {
                        if prev_leaf.tag == RecTag::CONTENT
                            && prev_leaf.text.is_none()
                            && prev_leaf.flag == 0
                            && prev_leaf.rule_or_depth == 0
                            && prev_leaf.bounds.start < prev_leaf.bounds.end
                            && prev_leaf.bounds.end <= bounds.start
                            && last_child_end <= prev_leaf.bounds.start
                        {
                            prev_leaf.bounds.end = bounds.end;
                            fused_leaf = true;
                        }
                    }
                }
                if !fused_leaf {
                    if dst_leaves.is_empty() {
                        if let Some(buf) = read_buf.leaf_pool.pop() {
                            *dst_leaves = buf;
                        }
                    }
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
                let built =
                    finish_frame_windowed(&env, frame, end, Some(win_bounds), false, &mut read_buf);
                if let Some(parent) = stack.last_mut() {
                    if parent.children.is_empty() {
                        if let Some(buf) = read_buf.child_pool.pop() {
                            parent.children = buf;
                        }
                    }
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
            read_buf,
        }
    }

    /// Evaluates an `ElemRole::InlineSidecar` (`st.flag != 0`) frame starting at `enter_at` on `(p_start, tape, aux)`.
    pub(crate) fn lower_inline_sidecar_at(
        store: &TextStore,
        table: &PhaseTable,
        (p_start, tape, aux): (usize, &[TapeRec], &TapeAux),
        enter_at: usize,
    ) -> Option<(BuiltChild, usize)> {
        let sr = *tape.get(enter_at)?;
        if sr.tag != RecTag::ENTER {
            return None;
        }
        let isc_st = aux
            .states
            .get(sr.link as usize)
            .copied()
            .unwrap_or(ElemState {
                rule: RuleId(sr.rule_or_depth),
                ..ElemState::default()
            });
        let isc_spec = table.spec_of(isc_st.rule)?;
        if isc_spec.semantic.role != ElemRole::InlineSidecar || isc_st.flag == 0 {
            return None;
        }
        let mut isc_leaves = Vec::new();
        let mut isc_d = 0usize;
        let mut isc_idx = enter_at + 1;
        let mut isc_end = sr.rel_end as usize;
        while let Some(ir) = tape.get(isc_idx) {
            if ir.tag == RecTag::ENTER {
                isc_d += 1;
            } else if ir.tag == RecTag::EXIT {
                if isc_d == 0 {
                    isc_end = isc_end.max(ir.rel_end as usize);
                    break;
                }
                isc_d -= 1;
            } else if isc_d == 0 && ir.tag != RecTag::HOST {
                let l_txt = (ir.link != NONE_LINK && ir.tag.as_delimiter().is_none())
                    .then(|| aux.texts.get(ir.link as usize).cloned())
                    .flatten();
                isc_leaves.push(WalkLeaf {
                    bounds: Bounds::new(
                        p_start + ir.rel_start as usize,
                        p_start + ir.rel_end as usize,
                    ),
                    tag: ir.tag,
                    flag: ir.flag,
                    rule_or_depth: ir.rule_or_depth,
                    text: l_txt,
                });
            }
            isc_idx += 1;
        }
        let isc_s = p_start + sr.rel_start as usize;
        let isc_e = (p_start + isc_end).max(isc_s);
        let isc_v = shell_lower_view(
            store,
            table,
            aux,
            (Bounds::new(isc_s, isc_e), Bounds::new(isc_s, isc_e)),
            &isc_leaves,
            HoleSlice::NONE,
        );
        let li = isc_spec.semantic.lower_inline?;
        let isc_act = li(&isc_v, isc_st, Vec::new(), None, Attributes::default());
        let mut built_isc = BuiltChild::inline_action(
            isc_st.rule,
            ElemRole::InlineSidecar,
            isc_st,
            Bounds::new(isc_s, isc_e),
            isc_act,
        );
        if let Some(InlineNodeAction::InlineAttrs {
            anchor: ref ia,
            attrs: ref iat,
            ..
        }) = built_isc.inline_action
        {
            built_isc.sidecar = Some(BlockSidecar::Attrs {
                anchor: ia.clone(),
                attrs: iat.clone(),
            });
        }
        Some((built_isc, isc_idx + 1))
    }

    /// Evaluates a block, anchor-line, or block-promoted inline sidecar frame at `enter_idx` on `(p_start, tape, aux)`.
    pub(crate) fn eval_tape_sidecar_at(
        store: &TextStore,
        table: &PhaseTable,
        (p_start, tape, aux): (usize, &[TapeRec], &TapeAux),
        enter_idx: usize,
        allow_anchor_line: bool,
        extra_line_tail: impl FnOnce() -> Vec<BuiltChild>,
    ) -> Option<BlockSidecar> {
        let trec = *tape.get(enter_idx)?;
        if trec.tag != RecTag::ENTER {
            return None;
        }
        let st = aux
            .states
            .get(trec.link as usize)
            .copied()
            .unwrap_or(ElemState {
                rule: RuleId(trec.rule_or_depth),
                ..ElemState::default()
            });
        let spec = table.spec_of(st.rule)?;
        let role = spec.semantic.role;
        let is_anchor_sidecar = allow_anchor_line
            && role == ElemRole::Block
            && spec.block.is_some_and(|b| {
                matches!(
                    (b.peer_kind)(st),
                    super::probe::BlockPeerKind::AnchorLine { .. }
                )
            });
        if role != ElemRole::BlockSidecar
            && !is_anchor_sidecar
            && !(role == ElemRole::InlineSidecar && st.flag != 0)
        {
            return None;
        }
        let mut inner_leaves = Vec::new();
        let mut nested_sidecars = Vec::new();
        let mut sub_d = 0usize;
        let mut scan_idx = enter_idx + 1;
        let mut end_rel = trec.rel_end as usize;
        while let Some(sr) = tape.get(scan_idx) {
            if sr.tag == RecTag::ENTER {
                if sub_d == 0 && role == ElemRole::BlockSidecar {
                    if let Some((built_isc, next_scan)) =
                        Self::lower_inline_sidecar_at(store, table, (p_start, tape, aux), scan_idx)
                    {
                        nested_sidecars.push(built_isc);
                        scan_idx = next_scan;
                        continue;
                    }
                }
                sub_d += 1;
            } else if sr.tag == RecTag::EXIT {
                if sub_d == 0 {
                    end_rel = end_rel.max(sr.rel_end as usize);
                    break;
                }
                sub_d -= 1;
            } else if sub_d == 0 && sr.tag != RecTag::HOST {
                let l_txt = (sr.link != NONE_LINK && sr.tag.as_delimiter().is_none())
                    .then(|| aux.texts.get(sr.link as usize).cloned())
                    .flatten();
                inner_leaves.push(WalkLeaf {
                    bounds: Bounds::new(
                        p_start + sr.rel_start as usize,
                        p_start + sr.rel_end as usize,
                    ),
                    tag: sr.tag,
                    flag: sr.flag,
                    rule_or_depth: sr.rule_or_depth,
                    text: l_txt,
                });
            }
            scan_idx += 1;
        }
        if role == ElemRole::BlockSidecar {
            nested_sidecars.extend(extra_line_tail());
        }
        let cs = p_start + trec.rel_start as usize;
        let ce = (p_start + end_rel).max(cs);
        let cv = shell_lower_view(
            store,
            table,
            aux,
            (Bounds::new(cs, ce), Bounds::new(cs, ce)),
            &inner_leaves,
            HoleSlice::NONE,
        );
        if role == ElemRole::BlockSidecar || is_anchor_sidecar {
            let mut sub_anc: Option<String> = None;
            let mut sub_attrs = Attributes::default();
            for ns in &mut nested_sidecars {
                if let Some(BlockSidecar::Attrs {
                    anchor: na,
                    attrs: nat,
                }) = ns.sidecar.take()
                {
                    if na.is_some() && sub_anc.is_none() {
                        sub_anc = na;
                    }
                    sub_attrs.classes.extend(nat.classes);
                    sub_attrs.records.extend(nat.records);
                }
            }
            let lb = spec.semantic.lower_block?;
            return lb(&cv, st, nested_sidecars, sub_anc, sub_attrs).sidecar;
        }
        let li = spec.semantic.lower_inline?;
        match li(&cv, st, Vec::new(), None, Attributes::default()) {
            InlineNodeAction::InlineAttrs { anchor, attrs, .. } => {
                Some(BlockSidecar::Attrs { anchor, attrs })
            }
            _ => None,
        }
    }

    /// Projects section-splitting tokens (`InlineHooks::splits_section_scope`) and intervening
    /// ink markers across a span of pieces for incremental citation/section diffing (`L2`).
    pub(crate) fn collect_section_tokens<'a, I>(
        store: &TextStore,
        table: &PhaseTable,
        pieces: I,
    ) -> Vec<SectionToken>
    where
        I: IntoIterator<Item = (Bounds, &'a [TapeRec], &'a TapeAux, &'a [Bounds])>,
    {
        use super::probe::{PostTextMode, LONE_DELIM_LEAF};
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
        for (p_bounds, tape, aux, rel_holes) in pieces {
            let p_start = p_bounds.start;
            let p_len = p_bounds.end.saturating_sub(p_start);
            let mut hole_buf = HoleList::new();
            for h in rel_holes {
                hole_buf.push_merged(Bounds::new(p_start + h.start, p_start + h.end));
            }
            let hole_slice = hole_buf.as_slice();
            for trec in tape {
                if trec.tag == RecTag::ENTER {
                    let r_id = RuleId(trec.rule_or_depth);
                    let is_inline = table
                        .spec_of(r_id)
                        .is_some_and(|s| s.semantic.role == ElemRole::Inline);
                    let st = aux
                        .states
                        .get(trec.link as usize)
                        .copied()
                        .unwrap_or(ElemState {
                            rule: r_id,
                            ..ElemState::default()
                        });
                    if let Some(mode) = sec_post_mode(r_id, st) {
                        let txt = aux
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
                    if trec.tag.as_delimiter().is_some() {
                        if !is_sec_rule(RuleId(trec.rule_or_depth)) {
                            has_ink = true;
                        }
                    } else if trec.link != NONE_LINK {
                        has_ink = true;
                    } else if trec.rel_start < trec.rel_end {
                        let clean_fl = trec.flag & !SPLIT_CONT_LEAF;
                        let is_unpaired_delim = (clean_fl & LONE_DELIM_LEAF) != 0;
                        let need_txt = matches!(trec.tag, RecTag::CONTENT | RecTag::LITERAL)
                            || is_unpaired_delim;
                        if need_txt {
                            let rel_s = (trec.rel_start as usize).min(p_len);
                            let rel_e = (trec.rel_end as usize).min(p_len);
                            if rel_s < rel_e {
                                let abs_b = Bounds::new(p_start + rel_s, p_start + rel_e);
                                scratch.clear();
                                let cur = store.cursor_in_with_holes(abs_b, hole_slice);
                                cur.read_into(abs_b, &mut scratch);
                                for &ch_b in &scratch {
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
            }
        }
        out.push((None, has_ink));
        out
    }
}

pub(crate) type SectionToken = (Option<(RuleId, u16, Box<str>)>, bool);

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
    shell_lower_view_clipped(
        (store, table),
        aux,
        (bounds, raw_bounds),
        leaves,
        holes,
        (false, None),
    )
}

pub(crate) fn shell_lower_view_clipped<'a>(
    (store, table): (&'a TextStore, &'a PhaseTable),
    aux: &'a TapeAux,
    (bounds, raw_bounds): (Bounds, Bounds),
    leaves: &'a [WalkLeaf],
    holes: HoleSlice<'a>,
    (omit_text_data, clip_window): (bool, Option<Bounds>),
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
        clip_window,
    }
}

fn make_lower_view<'a>(
    env: &WalkEnv<'a, 'a>,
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
        clip_window: env.clip_window,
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

#[derive(Default)]
pub(crate) struct InlineReadBuf<'a> {
    cur: Option<crate::text::RopeCursor<'a>>,
    raw_buf: Vec<u8>,
    leaf_pool: Vec<Vec<WalkLeaf>>,
    child_pool: Vec<Vec<BuiltChild>>,
}

impl InlineReadBuf<'_> {
    fn stash_leaves(&mut self, mut buf: Vec<WalkLeaf>) {
        if !buf.is_empty() {
            buf.clear();
            self.leaf_pool.push(buf);
        }
    }

    fn stash_children(&mut self, mut buf: Vec<BuiltChild>) {
        if !buf.is_empty() {
            buf.clear();
            self.child_pool.push(buf);
        }
    }
}

fn finish_frame<'a>(
    env: &WalkEnv<'a, '_>,
    frame: OpenFrame<'_>,
    end: usize,
    read_buf: &mut InlineReadBuf<'a>,
) -> BuiltChild {
    finish_frame_windowed(env, frame, end, None, true, read_buf)
}

fn finish_frame_windowed<'a>(
    env: &WalkEnv<'a, '_>,
    mut frame: OpenFrame<'_>,
    end: usize,
    win_clamp: Option<Bounds>,
    closed_in_win: bool,
    read_buf: &mut InlineReadBuf<'a>,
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
        read_buf.stash_leaves(frame.leaves);
        read_buf.stash_children(frame.children);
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
                if c.untrimmed_content_end.unwrap_or(c.raw_bounds.end) == raw_bounds.end {
                    if let Some(InlineNodeAction::InlineAttrs {
                        ref anchor,
                        ref attrs,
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
            read_buf.stash_leaves(frame.leaves);
            let mut built =
                BuiltChild::inline_action(rule, elem_role, state, clamped_bounds, action);
            built.untrimmed_content_end = Some(raw_bounds.end);
            built.bra_delta = bra_delta;
            if state.flag != 0 {
                if let Some(InlineNodeAction::InlineAttrs {
                    ref anchor,
                    ref attrs,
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

        let inner_nodes = assemble_inline_slice_with_buf(
            (env.store, Some(env.table)),
            env.holes,
            &frame.leaves,
            frame.children,
            (frame.host_delim, false, false, env.omit_text_data),
            read_buf,
        );
        let kind = spec_opt.map_or_else(
            || Kind::Text {
                literal: if env.omit_text_data {
                    String::new()
                } else {
                    env.store.slice_str(span)
                },
            },
            |s| (s.semantic.lower)(&view, state, inner_nodes),
        );
        read_buf.stash_leaves(frame.leaves);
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
            read_buf.stash_leaves(frame.leaves);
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
        let inner = assemble_inline_slice_with_buf(
            (env.store, Some(env.table)),
            env.holes,
            &frame.leaves,
            frame.children,
            (frame.host_delim, at_start, at_end, env.omit_text_data),
            read_buf,
        );
        let kind = spec_opt.map_or_else(
            || Kind::Text {
                literal: if env.omit_text_data {
                    String::new()
                } else {
                    env.store.slice_str(cell_span)
                },
            },
            |s| (s.semantic.lower)(&view, state, inner),
        );
        read_buf.stash_leaves(frame.leaves);
        let mut node = Node::new(kind, cell_span);
        attach_attrs_to_node(&mut node, block_anc, block_attrs);
        let mut built = BuiltChild::block_node(rule, state, clamped_bounds, node);
        built.role = elem_role;
        return built;
    }

    let mut frame_children = frame.children;
    let child_nodes: Vec<Node> = frame_children.drain(..).filter_map(|c| c.node).collect();
    read_buf.stash_children(frame_children);
    let kind = spec_opt.map_or_else(
        || Kind::Text {
            literal: if env.omit_text_data {
                String::new()
            } else {
                env.store.slice_str(span)
            },
        },
        |s| (s.semantic.lower)(&view, state, child_nodes),
    );
    read_buf.stash_leaves(frame.leaves);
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
    (host_delim, trim_end, omit_text_data): (Option<u8>, bool, bool),
) -> Vec<Node> {
    assemble_inline_slice(
        store,
        table_opt,
        holes,
        leaves,
        children,
        (host_delim, trim_end, trim_end, omit_text_data),
    )
}

/// Assembles sorted `leaves` and `children` of a (possibly mid-line cut) inline slice into [`Node`]s.
pub(crate) fn assemble_inline_slice(
    store: &TextStore,
    table_opt: Option<&PhaseTable>,
    holes: HoleSlice<'_>,
    leaves: &[WalkLeaf],
    children: Vec<BuiltChild>,
    (host_delim, at_line_start, trim_end, omit_text_data): (Option<u8>, bool, bool, bool),
) -> Vec<Node> {
    let mut read_buf = InlineReadBuf::default();
    assemble_inline_slice_with_buf(
        (store, table_opt),
        holes,
        leaves,
        children,
        (host_delim, at_line_start, trim_end, omit_text_data),
        &mut read_buf,
    )
}

#[allow(clippy::too_many_lines)]
pub(crate) fn assemble_inline_slice_with_buf<'a>(
    (store, table_opt): (&'a TextStore, Option<&PhaseTable>),
    holes: HoleSlice<'_>,
    leaves: &[WalkLeaf],
    mut children: Vec<BuiltChild>,
    (host_delim, at_line_start, trim_end, omit_text_data): (Option<u8>, bool, bool, bool),
    read_buf: &mut InlineReadBuf<'a>,
) -> Vec<Node> {
    let doc_len = store.len_bytes();
    let esc_code = table_opt.and_then(PhaseTable::escape_code);
    let InlineReadBuf {
        cur: read_cur,
        raw_buf,
        child_pool,
        ..
    } = read_buf;
    let cap = children.len() + usize::from(!leaves.is_empty());
    let mut nodes: Vec<Node> = Vec::with_capacity(cap);
    let mut last_node_rule: Option<RuleId> = None;
    let mut last_node_state: Option<ElemState> = None;
    let mut draft: Option<TextDraft> = None;
    let mut line_start = at_line_start;
    let mut hard_due: Option<Kind> = None;
    let mut skip_next_eol = false;
    let need_ws_scan = !omit_text_data
        || trim_end
        || leaves.iter().any(|l| l.tag == RecTag::SPACE && l.flag == 1)
        || children.iter().any(|c| {
            table_opt
                .and_then(|t| t.spec_of(c.rule))
                .is_some_and(|s| s.semantic.coalesce_inline.is_some())
        });

    let mut delim_mask = 0u64;
    let mut delim_mask_all = true;
    if let Some(tbl) = table_opt {
        for sp in tbl.rules_in(Phase::Delimiter) {
            if u32::from(sp.id.0) < 64 {
                delim_mask |= 1u64 << sp.id.0;
            } else {
                delim_mask_all = false;
            }
        }
    }
    let mut settled_mark: Option<(usize, usize)> = None;
    let had_children = !children.is_empty();
    let mut l_iter = leaves.iter().peekable();
    let mut c_iter = children.drain(..).peekable();
    loop {
        let take_leaf = match (l_iter.peek(), c_iter.peek()) {
            (Some(l), Some(c)) => l.bounds.start <= c.raw_bounds.start,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => break,
        };
        if take_leaf {
            let leaf = l_iter.next().expect("peeked");
            if leaf.tag == RecTag::PREFIX {
                continue;
            }
            if let Some((_, mstate)) = leaf.tag.as_delimiter() {
                if mstate == MarkState::Paired {
                    let is_d = if u32::from(leaf.rule_or_depth) < 64 && delim_mask_all {
                        (delim_mask & (1u64 << leaf.rule_or_depth)) != 0
                    } else {
                        leaf.rule_or_depth != 0
                            && table_opt
                                .and_then(|t| t.spec_of(RuleId(leaf.rule_or_depth)))
                                .is_some_and(|s| s.phase == Phase::Delimiter)
                    };
                    if is_d {
                        line_start = false;
                        last_node_rule = None;
                        last_node_state = None;
                        if let Some(ref mut d) = draft {
                            d.tail_spaces = 0;
                            d.all_ws = false;
                            settled_mark = Some((d.len, d.end));
                        }
                    }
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
                        let cut = d.tail_spaces;
                        d.len = d.len.saturating_sub(cut);
                        if !omit_text_data {
                            let keep = d.literal.len().saturating_sub(cut);
                            d.literal.truncate(keep);
                        }
                        if let Some((sl, se)) = settled_mark {
                            if d.len == sl {
                                d.end = se;
                            }
                        }
                        d.tail_spaces = 0;
                    }
                    flush_text_draft(&mut nodes, &mut last_node_rule, &mut draft, holes);
                    settled_mark = None;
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

            if omit_text_data && leaf.text.is_none() && host_delim.is_none() {
                if !need_ws_scan {
                    push_span_to_draft(&mut draft, part_start, part_end, part_end - part_start, 0);
                    continue;
                }
                let cur = match read_cur {
                    Some(ref mut c) if part_start >= c.pos() => c,
                    _ => read_cur.insert(store.cursor_in(Bounds::new(part_start, doc_len))),
                };
                cur.advance_to(part_start);
                let span_bounds = Bounds::new(part_start, part_end);
                let (piece_len, tail_blank) = if let Some(fast_slice) = cur.chunk_slice(span_bounds)
                {
                    let tb = fast_slice
                        .iter()
                        .rev()
                        .take_while(|&&ch_b| matches!(ch_b, b' ' | b'\t'))
                        .count();
                    (fast_slice.len(), tb)
                } else {
                    raw_buf.clear();
                    cur.read_into(span_bounds, raw_buf);
                    let tb = raw_buf
                        .iter()
                        .rev()
                        .take_while(|&&ch_b| matches!(ch_b, b' ' | b'\t'))
                        .count();
                    (raw_buf.len(), tb)
                };
                push_span_to_draft(&mut draft, part_start, part_end, piece_len, tail_blank);
                continue;
            }

            let raw_str: &str = if let Some(ref t) = leaf.text {
                t
            } else {
                let cur = match read_cur {
                    Some(ref mut c) if part_start >= c.pos() => c,
                    _ => read_cur.insert(store.cursor_in(Bounds::new(part_start, doc_len))),
                };
                cur.advance_to(part_start);
                let span_bounds = Bounds::new(part_start, part_end);
                if let Some(fast_str) = cur.chunk_str(span_bounds) {
                    fast_str
                } else if let Some(fast_slice) = cur.chunk_slice(span_bounds) {
                    core::str::from_utf8(fast_slice).unwrap_or("")
                } else {
                    raw_buf.clear();
                    cur.read_into(span_bounds, raw_buf);
                    core::str::from_utf8(raw_buf).unwrap_or("")
                }
            };
            if let (Some(esc), Some(_)) = (esc_code, host_delim) {
                if raw_str.as_bytes().contains(&esc) {
                    let piece = unescape_host_delim(raw_str, esc_code, host_delim);
                    push_to_draft(
                        &mut draft,
                        part_start,
                        part_end,
                        &piece,
                        (true, omit_text_data),
                    );
                } else {
                    push_to_draft(
                        &mut draft,
                        part_start,
                        part_end,
                        raw_str,
                        (true, omit_text_data),
                    );
                }
            } else {
                push_to_draft(
                    &mut draft,
                    part_start,
                    part_end,
                    raw_str,
                    (true, omit_text_data),
                );
            }
        } else {
            let mut child = c_iter.next().expect("peeked");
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
                        (written, omit_text_data),
                    );
                }
                InlineNodeAction::SpaceHardBreak(break_kind) => {
                    line_start = false;
                    push_to_draft(
                        &mut draft,
                        child.raw_bounds.start,
                        child.raw_bounds.end,
                        "",
                        (true, omit_text_data),
                    );
                    hard_due = Some(break_kind);
                }
                InlineNodeAction::EscapeHardBreak(break_kind) => {
                    let next_eol_end = l_iter
                        .peek()
                        .filter(|next_l| {
                            next_l.tag == RecTag::SPACE
                                && next_l.flag == 1
                                && c_iter
                                    .peek()
                                    .is_none_or(|nc| next_l.bounds.start <= nc.raw_bounds.start)
                        })
                        .map(|next_l| next_l.bounds.end);
                    line_start = true;
                    if let Some(ref mut d) = draft {
                        if let Some((sl, se)) = settled_mark {
                            if d.len == sl {
                                d.end = se;
                            }
                        }
                    }
                    flush_text_draft(&mut nodes, &mut last_node_rule, &mut draft, holes);
                    settled_mark = None;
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
                InlineNodeAction::InlineAttrs { anchor, attrs } => {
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
                        let span = leaf_span_around_holes(
                            child.raw_bounds.start,
                            child.raw_bounds.end,
                            holes,
                        );
                        if omit_text_data {
                            if span.start >= span.end {
                                push_span_to_draft(
                                    &mut draft,
                                    child.raw_bounds.start,
                                    child.raw_bounds.end,
                                    0,
                                    0,
                                );
                            } else if !need_ws_scan {
                                push_span_to_draft(
                                    &mut draft,
                                    child.raw_bounds.start,
                                    child.raw_bounds.end,
                                    span.end - span.start,
                                    0,
                                );
                            } else {
                                raw_buf.clear();
                                let cur = match read_cur {
                                    Some(ref mut c) if span.start >= c.pos() => c,
                                    _ => read_cur
                                        .insert(store.cursor_in(Bounds::new(span.start, doc_len))),
                                };
                                cur.advance_to(span.start);
                                cur.read_into(span, raw_buf);
                                let piece_len = raw_buf.len();
                                let tail_blank = raw_buf
                                    .iter()
                                    .rev()
                                    .take_while(|&&ch_b| matches!(ch_b, b' ' | b'\t'))
                                    .count();
                                push_span_to_draft(
                                    &mut draft,
                                    child.raw_bounds.start,
                                    child.raw_bounds.end,
                                    piece_len,
                                    tail_blank,
                                );
                            }
                        } else {
                            let mut after_break = false;
                            let mut prev_cr_end = None;
                            let raw = slice_without_lead_line_ws(
                                store,
                                span,
                                holes,
                                false,
                                &mut after_break,
                                &mut prev_cr_end,
                            );
                            let piece = unescape_host_delim(&raw, esc_code, host_delim);
                            push_to_draft(
                                &mut draft,
                                child.raw_bounds.start,
                                child.raw_bounds.end,
                                &piece,
                                (true, false),
                            );
                        }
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
                    if let Some(ref mut d) = draft {
                        if let Some((sl, se)) = settled_mark {
                            if d.len == sl {
                                d.end = se;
                            }
                        }
                    }
                    flush_text_draft(&mut nodes, &mut last_node_rule, &mut draft, holes);
                    settled_mark = None;
                    nodes.push(final_node);
                    last_node_rule = Some(child.rule);
                    last_node_state = Some(child.state);
                }
            }
        }
    }
    drop(c_iter);
    if had_children {
        child_pool.push(children);
    }

    if trim_end {
        if let Some(d) = &mut draft {
            let cut = d.tail_spaces;
            d.len = d.len.saturating_sub(cut);
            if !omit_text_data {
                d.literal.truncate(d.literal.len().saturating_sub(cut));
            }
            if let Some((sl, se)) = settled_mark {
                if d.len == sl {
                    d.end = se;
                } else {
                    d.end = d.end.saturating_sub(cut.min(d.end.saturating_sub(d.start)));
                }
            } else {
                d.end = d.end.saturating_sub(cut.min(d.end.saturating_sub(d.start)));
            }
            d.tail_spaces = 0;
        }
    }
    flush_text_draft(&mut nodes, &mut last_node_rule, &mut draft, holes);
    nodes
}

fn push_span_to_draft(
    draft: &mut Option<TextDraft>,
    start: usize,
    end: usize,
    piece_len: usize,
    tail_blank: usize,
) {
    let piece_ws = tail_blank == piece_len;
    let d = draft.get_or_insert_with(|| TextDraft {
        start,
        end,
        literal: String::new(),
        len: 0,
        tail_spaces: 0,
        all_ws: true,
    });
    d.end = end;
    d.len += piece_len;
    d.all_ws = d.all_ws && piece_ws;
    d.tail_spaces = if piece_ws {
        d.tail_spaces + tail_blank
    } else {
        tail_blank
    };
}

pub(crate) fn push_to_draft(
    draft: &mut Option<TextDraft>,
    start: usize,
    end: usize,
    literal: &str,
    (written, omit_text_data): (bool, bool),
) {
    let piece_len = literal.len();
    let tail_blank = piece_len - literal.trim_end_matches([' ', '\t']).len();
    let piece_ws = tail_blank == piece_len;
    let d = draft.get_or_insert_with(|| TextDraft {
        start,
        end,
        literal: String::new(),
        len: 0,
        tail_spaces: 0,
        all_ws: true,
    });
    d.end = end;
    d.len += piece_len;
    if !omit_text_data {
        d.literal.push_str(literal);
    }
    d.all_ws = d.all_ws && piece_ws;
    d.tail_spaces = if !written {
        0
    } else if piece_ws {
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
        if d.len > 0 {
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
