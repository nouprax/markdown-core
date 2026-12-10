//! Iterative `O(N)` `TapeWalker` lowering `(Box<[TapeRec]>, TapeAux)` across `1..=P`
//! pieces into canonical [`Node`]s, definitions, and delimiter tokens (`L2`).
//!
//! Zero recursion on AST or document depth (`check-rust-recursion.mjs`).

use super::probe::{DefLookup, ElemState, LowerView, SpanAhead, EXIT_BEFORE_PIECE};
use super::run::{run_settled_prose_host, BlockExitState, Kernel, KernelPieceOut, SettledProse};
use super::seam::PeerTail;
use super::table::PhaseTable;
use crate::ast::{Attributes, Bounds, Delimiter, Flavor, Kind, Mode, Node, Referent, Status};
use crate::contract::{
    DefKey, DefRecord, Feature, MarkRole, MarkState, OwnerId, RecTag, RuleId, TapeAux, TapeRec,
    EXIT_FOLDED, NONE_LINK,
};
use crate::sum::TreeStats;
use crate::text::TextStore;
use crate::util::parts::{sole_html_comment_body, strip_line_end, unpipe_cell};
use std::collections::BTreeMap;

const TRIM_WS: &[char] = &[' ', '\t', '\n', '\r'];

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

fn extract_block_cuts(store: &TextStore, cuts: &[usize]) -> Vec<usize> {
    let doc_len = store.len_bytes();
    let mut out = Vec::with_capacity(cuts.len().max(2));
    out.push(0);
    for &c in cuts {
        if c > 0 && c < doc_len && out.last().copied() != Some(c) {
            let is_line_cut = store.byte_at(c - 1) == Some(b'\n')
                || (store.byte_at(c - 1) == Some(b'\r') && store.byte_at(c) != Some(b'\n'));
            if is_line_cut {
                out.push(c);
            }
        }
    }
    if (doc_len > 0 || out.len() < 2) && (out.last().copied() != Some(doc_len) || out.len() < 2) {
        out.push(doc_len);
    }
    out
}

/// Parses `store` across arbitrary forced piece boundaries `cuts` (`cuts[0] == 0`,
/// `cuts.last() == Some(&store.len_bytes())`, strictly monotonic UTF-8 char boundaries)
/// through the two-pass block + inline `Kernel` protocol and [`TapeWalker`].
pub fn parse_pieces_with_kernel(
    store: &TextStore,
    cuts: &[usize],
    table: &PhaseTable,
    ahead: Option<SpanAhead<'_>>,
) -> WalkOutput {
    let doc_len = store.len_bytes();
    let default_cuts = [0usize, doc_len];
    let cuts = if cuts.len() < 2 { &default_cuts } else { cuts };

    let block_cuts = extract_block_cuts(store, cuts);
    let block_piece_count = block_cuts.len() - 1;
    let mut kernels: Vec<(OwnerId, Bounds, Kernel<'_>)> = Vec::with_capacity(block_piece_count);
    let mut defs: BTreeMap<DefKey, DefRecord> = BTreeMap::new();
    let mut settled_items: Vec<(usize, OwnerId, SettledProse)> = Vec::new();
    let mut prev_exit = BlockExitState::default();

    for idx in 0..block_piece_count {
        let piece_bounds = Bounds::new(block_cuts[idx], block_cuts[idx + 1]);
        let owner = OwnerId((idx + 1) as u64);
        let mut kernel = Kernel::new(store, table, owner, piece_bounds, DefLookup::none());
        if idx > 0 {
            kernel.resume_from_exit(&prev_exit);
        }
        kernel.step_piece_lines();
        let is_last = idx + 1 == block_piece_count;
        kernel.finish_blocks(is_last);
        for rec in kernel.emitted_defs() {
            defs.entry(rec.key.clone()).or_insert_with(|| rec.clone());
        }
        for sp in kernel.take_settled_cross_prose() {
            settled_items.push((idx, owner, sp));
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
            (ahead, Some(cuts)),
        );
        for (piece_idx, (_, _, kernel)) in kernels[..=*end_idx].iter_mut().enumerate() {
            kernel.emit_settled_prose_slice(sp, inline_out.as_ref(), piece_idx == *end_idx);
        }
    }

    let mut piece_outs: Vec<(OwnerId, Bounds, KernelPieceOut)> =
        Vec::with_capacity(block_piece_count);
    for (owner, bounds, kernel) in kernels {
        let out = kernel.finish_inlines_with_cuts(def_lookup, ahead, Some(cuts));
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

#[derive(Clone, Debug)]
struct LeafItem {
    bounds: Bounds,
    tag: RecTag,
    flag: u8,
    rule_or_depth: u16,
    text: Option<Box<str>>,
}

#[derive(Clone, Copy)]
struct WalkEnv<'a> {
    store: &'a TextStore,
    table: &'a PhaseTable,
    holes: &'a [Bounds],
    doc_len: usize,
}

#[derive(Debug)]
struct CalloutHeadInfo {
    variant: Option<String>,
    collapsed: Option<bool>,
    title: Option<Vec<Node>>,
    anchor: Option<String>,
    attrs: Attributes,
}

#[derive(Debug)]
struct BuiltChild {
    rule: RuleId,
    state: ElemState,
    raw_bounds: Bounds,
    node: Option<Node>,
    aux_text: Option<Box<str>>,
    parsed_attrs: Option<(Option<String>, Attributes)>,
    block_id: Option<(Bounds, String)>,
    task_status: Option<Status>,
    callout_head: Option<Box<CalloutHeadInfo>>,
    item_has_inner_loose: bool,
    item_has_tail_blank: bool,
    item_void_content_cols: Option<usize>,
    def_body_lead_end: Option<usize>,
    tail_blank_end: Option<usize>,
}

#[derive(Debug)]
struct OpenFrame<'a> {
    rule: RuleId,
    state: ElemState,
    frame_aux: &'a TapeAux,
    start: usize,
    in_cell: bool,
    leaves: Vec<LeafItem>,
    children: Vec<BuiltChild>,
    reopened_prior: Option<BuiltChild>,
}

#[derive(Clone, Debug)]
struct TextDraft {
    start: usize,
    end: usize,
    literal: String,
    tail_spaces: usize,
}

impl TapeWalker {
    /// Lowers `1..=P` piece tapes into a `Kind::Document` root [`Node`] and flat [`WalkToken`] list.
    pub fn lower_document(
        store: &TextStore,
        table: &PhaseTable,
        pieces: &[(Bounds, &[TapeRec], &TapeAux)],
    ) -> (Node, Vec<WalkToken>) {
        let doc_len = store.len_bytes();
        let mut holes: Vec<Bounds> = Vec::new();
        let mut tokens: Vec<WalkToken> = Vec::new();

        // Pass 1 over tape records: collect container prefix holes and delimiter tokens.
        for &(piece_bounds, records, _aux) in pieces {
            let base = piece_bounds.start;
            for rec in records {
                let tag = rec.tag;
                if tag == RecTag::PREFIX {
                    let b = Bounds::new(base + rec.rel_start as usize, base + rec.rel_end as usize);
                    if b.start < b.end {
                        if let Some(last) = holes.last_mut() {
                            if b.start <= last.end {
                                last.end = last.end.max(b.end);
                                continue;
                            }
                        }
                        holes.push(b);
                    }
                } else if let Some((role, mstate)) = tag.as_delimiter() {
                    let b = Bounds::new(base + rec.rel_start as usize, base + rec.rel_end as usize);
                    tokens.push(WalkToken {
                        bounds: b,
                        rule: RuleId(rec.rule_or_depth),
                        role,
                        state: mstate,
                    });
                }
            }
        }

        // Pass 2: iterative explicit-stack frame evaluation across all pieces.
        let env = WalkEnv {
            store,
            table,
            holes: &holes,
            doc_len,
        };
        let mut stack: Vec<OpenFrame<'_>> = Vec::new();
        let mut root_children: Vec<BuiltChild> = Vec::new();
        let mut root_leaves: Vec<LeafItem> = Vec::new();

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
                    let parent_in_cell = stack.last().is_some_and(|f| f.in_cell);
                    let in_cell = parent_in_cell || state.rule == RuleId::TABLE_CELL;
                    stack.push(OpenFrame {
                        rule: state.rule,
                        state,
                        frame_aux: aux,
                        start: base + rec.rel_start as usize,
                        in_cell,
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
                            let col_count = prior_built.state.word_a as usize;
                            if let Some(ref mut p_node) = prior_built.node {
                                if let Kind::Table {
                                    ref mut content, ..
                                } = p_node.kind
                                {
                                    for row_c in frame.children {
                                        if row_c.rule == RuleId::TABLE_ROW {
                                            if let Some(row_node) = row_c.node {
                                                content.push(pad_and_trim_row_node(
                                                    row_node, col_count,
                                                ));
                                            }
                                        }
                                    }
                                }
                                p_node.span.end = end.max(p_node.span.start);
                            }
                            prior_built.raw_bounds.end = end.max(prior_built.raw_bounds.end);
                            if let Some(parent) = stack.last_mut() {
                                parent.children.push(prior_built);
                            } else {
                                root_children.push(prior_built);
                            }
                        } else {
                            if is_folded {
                                if let Some(&folded_state) = aux.states.get(rec.link as usize) {
                                    frame.rule = folded_state.rule;
                                    frame.state = folded_state;
                                }
                            }
                            let parent_rule = stack.last().map(|p| p.rule);
                            let built = finish_frame(&env, frame, end, parent_rule);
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
                let text = if rec.link == NONE_LINK || tag.as_delimiter().is_some() {
                    None
                } else {
                    aux.texts.get(rec.link as usize).cloned()
                };
                let leaf = LeafItem {
                    bounds,
                    tag,
                    flag: rec.flag,
                    rule_or_depth: rec.rule_or_depth,
                    text,
                };
                if let Some(top) = stack.last_mut() {
                    top.leaves.push(leaf);
                } else {
                    root_leaves.push(leaf);
                }
                idx += 1;
            }
        }

        // Close any frames left open at document end.
        while let Some(frame) = stack.pop() {
            let parent_rule = stack.last().map(|p| p.rule);
            let built = finish_frame(&env, frame, doc_len, parent_rule);
            if let Some(parent) = stack.last_mut() {
                parent.children.push(built);
            } else {
                root_children.push(built);
            }
        }

        let _ = root_leaves;
        let seq =
            assemble_block_sequence(store, &holes, doc_len, doc_len, &mut root_children, None);
        let doc_span_end = strip_line_end(store, Bounds::new(0, doc_len));
        let root = Node::new(
            Kind::Document {
                metadata: seq.metadata,
                content: seq.content,
            },
            Bounds::new(0, doc_span_end),
        );
        (root, tokens)
    }
}

fn leaf_span(start: usize, end: usize, holes: &[Bounds]) -> Bounds {
    let end = end.max(start);
    let mut from = start;
    let first = holes.partition_point(|hole| hole.end <= from);
    for hole in &holes[first..] {
        if hole.start > from {
            break;
        }
        from = hole.end.min(end);
    }
    Bounds::new(from, end)
}

fn skip_spaces_tabs_in(store: &TextStore, mut at: usize, end: usize) -> usize {
    while at < end && matches!(store.byte_at(at), Some(b' ' | b'\t')) {
        at += 1;
    }
    at
}

fn trim_end_ws_in(store: &TextStore, start: usize, mut end: usize) -> usize {
    while end > start && matches!(store.byte_at(end - 1), Some(b' ' | b'\t')) {
        end -= 1;
    }
    end
}

fn stop_at_doc_end(
    store: &TextStore,
    start: usize,
    end: usize,
    doc_len: usize,
    holes: &[Bounds],
    ended_on_eol: bool,
) -> usize {
    if ended_on_eol && end == doc_len && end > start {
        if end >= 2
            && store.byte_at(end - 2) == Some(b'\r')
            && store.byte_at(end - 1) == Some(b'\n')
        {
            return (end - 2).max(start);
        }
        if matches!(store.byte_at(end - 1), Some(b'\n' | b'\r')) {
            return (end - 1).max(start);
        }
    }
    if ended_on_eol {
        let hole_idx = holes.partition_point(|h| h.end <= end);
        if let Some(h) = holes.get(hole_idx) {
            if h.start <= end && h.end > end {
                return h.end;
            }
        }
    }
    end.max(start)
}

fn extract_attrs_bundle(
    aux: &TapeAux,
    state: ElemState,
    leaves: &[LeafItem],
) -> (Option<String>, Attributes) {
    let attr_idx = (state.aux & 0x7FFF_FFFF) as usize;
    let attrs = aux.attrs.get(attr_idx).cloned().unwrap_or_default();
    let mut anchor = leaves
        .iter()
        .find_map(|l| l.text.as_deref().map(ToString::to_string));
    if anchor.as_deref() == Some("") {
        anchor = None;
    }
    (anchor, attrs)
}

fn attach_attrs_to_node(node: &mut Node, anchor: Option<String>, attrs: Attributes) {
    if let Some(anc) = anchor {
        if anc.is_empty() {
            node.anchor = None;
        } else {
            node.anchor = Some(anc);
        }
    }
    node.attributes.classes.extend(attrs.classes);
    node.attributes.records.extend(attrs.records);
}

fn content_bounds_of_leaves(leaves: &[LeafItem], fallback: Bounds) -> Bounds {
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

fn bracket_label_bounds(leaves: &[LeafItem], holes: &[Bounds], fallback: Bounds) -> Bounds {
    let mut open_end: Option<usize> = None;
    for l in leaves {
        if open_end.is_none() {
            if l.tag == RecTag::delimiter(MarkRole::Open, MarkState::Paired) {
                open_end = Some(l.bounds.end);
            }
        } else if matches!(
            l.tag.as_delimiter(),
            Some((MarkRole::Inner | MarkRole::Close, MarkState::Paired))
        ) {
            let start = open_end.unwrap_or(fallback.start);
            return leaf_span(start, l.bounds.start.max(start), holes);
        }
    }
    content_bounds_of_leaves(leaves, fallback)
}

fn make_lower_view<'a>(
    store: &'a TextStore,
    table: &PhaseTable,
    aux: &'a TapeAux,
    bounds: Bounds,
    leaves: &[LeafItem],
    in_table_cell: bool,
) -> LowerView<'a> {
    LowerView {
        text: store,
        bounds,
        content_bounds: content_bounds_of_leaves(leaves, bounds),
        aux,
        features: table.features_mask(),
        in_table_cell,
        at_doc_end: true,
    }
}

#[allow(clippy::too_many_lines)]
fn finish_frame(
    env: &WalkEnv<'_>,
    mut frame: OpenFrame<'_>,
    end: usize,
    parent_rule: Option<RuleId>,
) -> BuiltChild {
    let store = env.store;
    let table = env.table;
    let holes = env.holes;
    let aux = frame.frame_aux;
    let raw_bounds = Bounds::new(frame.start, end.max(frame.start));
    let rule = frame.rule;
    let state = frame.state;

    // 1. Metadata / sidecar helper frames (`ATTRIBUTES_INLINE`, `BLOCK_IDENTIFIER`, `TASK_CHECK`, `CALLOUT_HEADER`, `BLANK_LINE`).
    if rule == RuleId::ATTRIBUTES_INLINE {
        let held_attrs = extract_attrs_bundle(aux, state, &frame.leaves);
        return BuiltChild {
            rule,
            state,
            raw_bounds,
            node: None,
            aux_text: None,
            parsed_attrs: Some(held_attrs),
            block_id: None,
            task_status: None,
            callout_head: None,
            item_has_inner_loose: false,
            item_has_tail_blank: false,
            item_void_content_cols: None,
            def_body_lead_end: None,
            tail_blank_end: None,
        };
    }

    if rule == RuleId::BLOCK_IDENTIFIER {
        let id_str = aux
            .texts
            .get(state.aux as usize)
            .map(ToString::to_string)
            .or_else(|| {
                frame
                    .leaves
                    .iter()
                    .find_map(|l| l.text.as_deref().map(ToString::to_string))
            })
            .unwrap_or_default();
        let tok_bounds = frame
            .leaves
            .iter()
            .filter(|l| l.tag != RecTag::SPACE && l.tag != RecTag::PREFIX)
            .fold(None::<Bounds>, |acc, l| match acc {
                Some(b) => Some(Bounds::new(
                    b.start.min(l.bounds.start),
                    b.end.max(l.bounds.end),
                )),
                None => Some(l.bounds),
            })
            .unwrap_or(raw_bounds);
        return BuiltChild {
            rule,
            state,
            raw_bounds,
            node: None,
            aux_text: None,
            parsed_attrs: None,
            block_id: Some((tok_bounds, id_str)),
            task_status: None,
            callout_head: None,
            item_has_inner_loose: false,
            item_has_tail_blank: false,
            item_void_content_cols: None,
            def_body_lead_end: None,
            tail_blank_end: None,
        };
    }

    if rule == RuleId::TASK_CHECK {
        let status = match state.flag {
            1 => Some(Status::Done),
            2 => Some(Status::Question),
            3 => Some(Status::Cancelled),
            _ => Some(Status::Open),
        };
        return BuiltChild {
            rule,
            state,
            raw_bounds,
            node: None,
            aux_text: None,
            parsed_attrs: None,
            block_id: None,
            task_status: status,
            callout_head: None,
            item_has_inner_loose: false,
            item_has_tail_blank: false,
            item_void_content_cols: None,
            def_body_lead_end: None,
            tail_blank_end: None,
        };
    }

    if rule == RuleId::BLANK_LINE {
        return BuiltChild {
            rule,
            state,
            raw_bounds,
            node: None,
            aux_text: None,
            parsed_attrs: None,
            block_id: None,
            task_status: None,
            callout_head: None,
            item_has_inner_loose: false,
            item_has_tail_blank: false,
            item_void_content_cols: None,
            def_body_lead_end: None,
            tail_blank_end: None,
        };
    }

    if rule == RuleId::CALLOUT_HEADER {
        let mut h_anc = None;
        let mut h_attrs = Attributes::default();
        let head_trim_end =
            trim_end_ws_in(store, raw_bounds.start, strip_line_end(store, raw_bounds));
        frame.children.retain(|c| {
            if c.raw_bounds.end >= head_trim_end {
                if let Some((ref anc, ref at)) = c.parsed_attrs {
                    if let Some(a) = anc.clone() {
                        h_anc = Some(a);
                    }
                    h_attrs.classes.extend(at.classes.clone());
                    h_attrs.records.extend(at.records.clone());
                    return false;
                }
            }
            true
        });
        let has_title = (state.flag & 4) != 0;
        let title_nodes = if has_title {
            let title_leaves: Vec<LeafItem> = frame
                .leaves
                .into_iter()
                .filter(|l| {
                    !(l.tag == RecTag::LITERAL && l.rule_or_depth == RuleId::CALLOUT_HEADER.0)
                })
                .collect();
            assemble_inline_content(store, holes, &title_leaves, frame.children, false, true)
        } else {
            Vec::new()
        };
        let variant = aux.texts.get(state.aux as usize).map(ToString::to_string);
        let collapsed = match state.flag & 0x3 {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        };
        let title = (!title_nodes.is_empty()).then_some(title_nodes);
        return BuiltChild {
            rule,
            state,
            raw_bounds,
            node: None,
            aux_text: None,
            parsed_attrs: None,
            block_id: None,
            task_status: None,
            callout_head: Some(Box::new(CalloutHeadInfo {
                variant,
                collapsed,
                title,
                anchor: h_anc,
                attrs: h_attrs,
            })),
            item_has_inner_loose: false,
            item_has_tail_blank: false,
            item_void_content_cols: None,
            def_body_lead_end: None,
            tail_blank_end: None,
        };
    }

    // 2. Inline constructs inside an inline host.
    if is_inline_construct(rule, state) {
        return finish_inline_frame(store, table, aux, holes, frame, raw_bounds);
    }

    // 3. Block constructs.
    finish_block_frame(env, aux, frame, raw_bounds, parent_rule)
}

fn is_inline_construct(rule: RuleId, state: ElemState) -> bool {
    if rule == RuleId::DIRECTIVE_LEAF && state.flag == 2 {
        return true;
    }
    matches!(
        rule,
        RuleId::HARD_BREAK_SPACE
            | RuleId::HARD_BREAK_ESCAPE
            | RuleId::CHAR_ESCAPE
            | RuleId::CHAR_REFERENCE
            | RuleId::CODE_INLINE
            | RuleId::FORMULA_ESCAPE
            | RuleId::FORMULA_INLINE
            | RuleId::AUTOLINK
            | RuleId::HTML_INLINE
            | RuleId::COMMENT_INLINE
            | RuleId::AUTOLINK_LITERAL
            | RuleId::EMAIL_AUTOLINK
            | RuleId::CROSS_LINK
            | RuleId::CITATION_INLINE
            | RuleId::DIRECTIVE_INLINE
            | RuleId::TOPIC_INLINE
            | RuleId::INLINE_NOTE_START
            | RuleId::FOOTNOTE_CALL_START
            | RuleId::IMAGE_START
            | RuleId::LINK_START
            | RuleId::LABEL_END
            | RuleId::SPAN_PAIR
            | RuleId::ATTENTION
            | RuleId::TEXT_POST
    )
}

#[allow(clippy::too_many_lines)]
fn finish_inline_frame(
    store: &TextStore,
    table: &PhaseTable,
    aux: &TapeAux,
    holes: &[Bounds],
    mut frame: OpenFrame<'_>,
    raw_bounds: Bounds,
) -> BuiltChild {
    let rule = frame.rule;
    let state = frame.state;
    let span = leaf_span(raw_bounds.start, raw_bounds.end, holes);

    if matches!(
        rule,
        RuleId::CHAR_ESCAPE
            | RuleId::CHAR_REFERENCE
            | RuleId::HARD_BREAK_SPACE
            | RuleId::HARD_BREAK_ESCAPE
    ) {
        let aux_text = if rule == RuleId::CHAR_REFERENCE && state.aux != NONE_LINK {
            aux.texts
                .get(state.aux as usize)
                .cloned()
                .or_else(|| frame.leaves.iter().find_map(|l| l.text.clone()))
        } else {
            frame.leaves.iter().find_map(|l| l.text.clone())
        };
        return BuiltChild {
            rule,
            state,
            raw_bounds,
            node: None,
            aux_text,
            parsed_attrs: None,
            block_id: None,
            task_status: None,
            callout_head: None,
            item_has_inner_loose: false,
            item_has_tail_blank: false,
            item_void_content_cols: None,
            def_body_lead_end: None,
            tail_blank_end: None,
        };
    }

    let mut attached_anc: Option<String> = None;
    let mut attached_attrs = Attributes::default();
    frame.children.retain(|c| {
        if !(rule == RuleId::DIRECTIVE_LEAF && state.flag == 2)
            && c.raw_bounds.end == raw_bounds.end
        {
            if let Some((ref anc, ref at)) = c.parsed_attrs {
                if let Some(a) = anc.clone() {
                    attached_anc = Some(a);
                }
                attached_attrs.classes.extend(at.classes.clone());
                attached_attrs.records.extend(at.records.clone());
                return false;
            }
        }
        true
    });

    if rule == RuleId::DIRECTIVE_LEAF && state.flag == 2 {
        let content = assemble_inline_content(
            store,
            holes,
            &frame.leaves,
            frame.children,
            frame.in_cell,
            false,
        );
        let node = Node::new(Kind::DirectiveLabel { content }, span);
        return simple_built_node(rule, state, raw_bounds, node);
    }

    if rule == RuleId::CITATION_INLINE && (state.flag == 5 || (state.flag & 0xFF) == 6) {
        let is_tail = (state.flag & 0xFF) == 6;
        let citations = build_citation_sections(
            store,
            holes,
            &frame.leaves,
            frame.children,
            frame.in_cell,
            is_tail,
            (raw_bounds.start + 1).min(raw_bounds.end),
        );
        let node = Node::new(Kind::Cite { citations }, span);
        return simple_built_node(rule, state, raw_bounds, node);
    }

    if rule == RuleId::CODE_INLINE {
        let literal = build_code_span_literal(store, holes, &frame.leaves, frame.in_cell);
        let node = Node::new(Kind::Code { literal }, span);
        return simple_built_node(rule, state, raw_bounds, node);
    }

    if rule == RuleId::HTML_INLINE {
        let is_comment = (state.flag & 1) != 0 && table.has_feature(Feature::Comments);
        let literal = build_raw_inline_literal(store, holes, &frame.leaves, false, is_comment);
        let kind = if is_comment {
            Kind::Comment { literal }
        } else {
            Kind::Html { literal }
        };
        let node = Node::new(kind, span);
        return simple_built_node(rule, state, raw_bounds, node);
    }

    if rule == RuleId::COMMENT_INLINE {
        let literal = build_raw_inline_literal(store, holes, &frame.leaves, frame.in_cell, true);
        let node = Node::new(Kind::Comment { literal }, span);
        return simple_built_node(rule, state, raw_bounds, node);
    }

    if matches!(rule, RuleId::FORMULA_INLINE | RuleId::FORMULA_ESCAPE) {
        let node =
            build_inline_formula_node(store, holes, state, &frame.leaves, frame.in_cell, span);
        return simple_built_node(rule, state, raw_bounds, node);
    }

    let inner_nodes = if rule == RuleId::DIRECTIVE_INLINE {
        frame.children.into_iter().filter_map(|c| c.node).collect()
    } else {
        assemble_inline_content(
            store,
            holes,
            &frame.leaves,
            frame.children,
            frame.in_cell,
            false,
        )
    };

    let mut view = make_lower_view(store, table, aux, span, &frame.leaves, frame.in_cell);
    let lower_rule = if matches!(
        rule,
        RuleId::SPAN_PAIR
            | RuleId::LINK_START
            | RuleId::IMAGE_START
            | RuleId::FOOTNOTE_CALL_START
            | RuleId::INLINE_NOTE_START
    ) {
        view.content_bounds = bracket_label_bounds(&frame.leaves, holes, span);
        RuleId::LABEL_END
    } else if rule == RuleId::EMAIL_AUTOLINK {
        RuleId::TEXT_POST
    } else {
        rule
    };
    let kind = table
        .spec_of(lower_rule)
        .or_else(|| table.spec_of(rule))
        .map_or_else(
            || Kind::Text {
                literal: store.slice_str(span),
            },
            |spec| (spec.semantic.lower)(&view, state, inner_nodes),
        );
    let mut node = Node::new(kind, span);
    attach_attrs_to_node(&mut node, attached_anc, attached_attrs);
    simple_built_node(rule, state, raw_bounds, node)
}

fn simple_built_node(rule: RuleId, state: ElemState, raw_bounds: Bounds, node: Node) -> BuiltChild {
    BuiltChild {
        rule,
        state,
        raw_bounds,
        node: Some(node),
        aux_text: None,
        parsed_attrs: None,
        block_id: None,
        task_status: None,
        callout_head: None,
        item_has_inner_loose: false,
        item_has_tail_blank: false,
        item_void_content_cols: None,
        def_body_lead_end: None,
        tail_blank_end: None,
    }
}

fn build_code_span_literal(
    store: &TextStore,
    holes: &[Bounds],
    leaves: &[LeafItem],
    in_cell: bool,
) -> String {
    let mut raw = String::new();
    let mut after_break = false;
    for leaf in leaves {
        if leaf.tag == RecTag::CONTENT || leaf.tag == RecTag::LITERAL {
            let text = slice_without_lead_line_ws_in_raw(
                store,
                leaf.bounds,
                holes,
                true,
                &mut after_break,
            );
            raw.push_str(&unpipe_cell(&text, in_cell));
        }
    }
    if raw.len() >= 2
        && raw.starts_with(' ')
        && raw.ends_with(' ')
        && raw.bytes().any(|b| b != b' ')
    {
        raw.remove(0);
        raw.pop();
    }
    raw
}

fn build_raw_inline_literal(
    store: &TextStore,
    holes: &[Bounds],
    leaves: &[LeafItem],
    in_cell: bool,
    strip_delims: bool,
) -> String {
    let mut raw = String::new();
    let mut after_break = false;
    for leaf in leaves {
        let include = if strip_delims {
            leaf.tag == RecTag::CONTENT || leaf.tag == RecTag::LITERAL
        } else {
            leaf.tag != RecTag::PREFIX && leaf.tag != RecTag::SPACE
        };
        if include {
            let text = slice_without_lead_line_ws_in_raw(
                store,
                leaf.bounds,
                holes,
                false,
                &mut after_break,
            );
            raw.push_str(&unpipe_cell(&text, in_cell));
        }
    }
    raw
}

fn build_inline_formula_node(
    store: &TextStore,
    holes: &[Bounds],
    state: ElemState,
    leaves: &[LeafItem],
    in_cell: bool,
    span: Bounds,
) -> Node {
    use crate::ast::{formula_whole, Placement};
    let mut raw_content = String::new();
    let mut after_break = false;
    for leaf in leaves {
        if leaf.tag == RecTag::CONTENT || leaf.tag == RecTag::LITERAL {
            let text = slice_without_lead_line_ws_in_raw(
                store,
                leaf.bounds,
                holes,
                false,
                &mut after_break,
            );
            raw_content.push_str(&unpipe_cell(&text, in_cell));
        }
    }
    let mode = match state.flag {
        0 => Placement::Embedded,
        4 => {
            if raw_content.len() > 1 && raw_content.starts_with('`') && raw_content.ends_with('`') {
                raw_content = raw_content[1..raw_content.len() - 1].to_string();
            }
            Placement::Embedded
        }
        1 => Placement::Standalone,
        2 => {
            raw_content = raw_content.replace("\\)", ")");
            Placement::Embedded
        }
        _ => {
            raw_content = raw_content.replace("\\]", "]");
            Placement::Standalone
        }
    };
    formula_whole(&mut raw_content);
    Node::new(
        Kind::Formula {
            mode,
            literal: raw_content,
        },
        span,
    )
}

/// Strips container holes (and leading line spaces/tabs after `\n` inside multi-line prose raw spans,
/// per `CommonMark` §4.8) and normalizes `\r\n` / `\r` to `' '` (`as_code_space = true`) or `'\n'`.
fn slice_without_lead_line_ws_in_raw(
    store: &TextStore,
    bounds: Bounds,
    holes: &[Bounds],
    as_code_space: bool,
    after_break: &mut bool,
) -> String {
    if bounds.start >= bounds.end {
        return String::new();
    }
    let mut out = String::with_capacity(bounds.end - bounds.start);
    let mut pos = bounds.start;
    let mut hole_idx = holes.partition_point(|h| h.end <= pos);

    while pos < bounds.end {
        while let Some(h) = holes.get(hole_idx) {
            if h.end <= pos {
                hole_idx += 1;
            } else {
                break;
            }
        }
        if let Some(h) = holes.get(hole_idx) {
            if h.start <= pos && pos < h.end {
                pos = h.end.min(bounds.end);
                continue;
            }
        }
        let Some(b) = store.byte_at(pos) else {
            break;
        };
        if *after_break && matches!(b, b' ' | b'\t') {
            pos += 1;
            continue;
        }
        *after_break = false;
        if b == b'\r' {
            if pos + 1 < bounds.end && store.byte_at(pos + 1) == Some(b'\n') {
                pos += 2;
            } else {
                pos += 1;
            }
            out.push(if as_code_space { ' ' } else { '\n' });
            *after_break = true;
            continue;
        }
        if b == b'\n' {
            pos += 1;
            out.push(if as_code_space { ' ' } else { '\n' });
            *after_break = true;
            continue;
        }
        let ch = store
            .cursor_in(Bounds::new(pos, bounds.end))
            .peek_char()
            .unwrap_or(b as char);
        out.push(ch);
        pos += ch.len_utf8();
    }
    out
}

#[allow(clippy::too_many_lines)]
fn build_citation_sections(
    store: &TextStore,
    holes: &[Bounds],
    leaves: &[LeafItem],
    children: Vec<BuiltChild>,
    in_cell: bool,
    is_tail: bool,
    tail_open_end: usize,
) -> Vec<Node> {
    let mut sec_leaves: Vec<Vec<LeafItem>> = vec![Vec::new()];
    let mut sec_children: Vec<Vec<BuiltChild>> = vec![Vec::new()];
    let mut sec_child_at_top: Vec<Vec<bool>> = vec![Vec::new()];

    let mut leaf_iter = leaves
        .iter()
        .filter(|l| {
            !matches!(l.tag.as_delimiter(), Some((_, MarkState::Paired))) && l.tag != RecTag::PREFIX
        })
        .cloned()
        .peekable();
    let mut child_iter = children.into_iter().peekable();
    let mut bra_depth = 0usize;

    loop {
        let take_leaf = match (leaf_iter.peek(), child_iter.peek()) {
            (Some(l), Some(c)) => l.bounds.start <= c.raw_bounds.start,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => break,
        };
        if take_leaf {
            let leaf = leaf_iter.next().expect("peeked");
            if let Some((role, _)) = leaf.tag.as_delimiter() {
                if matches!(
                    RuleId(leaf.rule_or_depth),
                    RuleId::LINK_START
                        | RuleId::IMAGE_START
                        | RuleId::FOOTNOTE_CALL_START
                        | RuleId::INLINE_NOTE_START
                        | RuleId::LABEL_END
                ) {
                    match role {
                        MarkRole::Open => bra_depth += 1,
                        MarkRole::Close => bra_depth = bra_depth.saturating_sub(1),
                        MarkRole::Inner => {}
                    }
                }
            }
            if bra_depth == 0 && leaf.tag == RecTag::CONTENT && leaf.text.is_none() {
                let mut part_start = leaf.bounds.start;
                let mut p = part_start;
                while p < leaf.bounds.end {
                    if store.byte_at(p) == Some(b';') {
                        if part_start < p {
                            if let Some(cur_l) = sec_leaves.last_mut() {
                                cur_l.push(LeafItem {
                                    bounds: Bounds::new(part_start, p),
                                    ..leaf.clone()
                                });
                            }
                        }
                        sec_leaves.push(Vec::new());
                        sec_children.push(Vec::new());
                        sec_child_at_top.push(Vec::new());
                        part_start = p + 1;
                    }
                    p += 1;
                }
                if part_start < leaf.bounds.end {
                    if let Some(cur_l) = sec_leaves.last_mut() {
                        cur_l.push(LeafItem {
                            bounds: Bounds::new(part_start, leaf.bounds.end),
                            ..leaf
                        });
                    }
                }
            } else if let Some(cur_l) = sec_leaves.last_mut() {
                cur_l.push(leaf);
            }
        } else {
            let child = child_iter.next().expect("peeked");
            if let (Some(cur_c), Some(cur_top)) =
                (sec_children.last_mut(), sec_child_at_top.last_mut())
            {
                cur_c.push(child);
                cur_top.push(bra_depth == 0);
            }
        }
    }

    let mut citations = Vec::with_capacity(sec_leaves.len());
    for (sec_idx, ((mut s_leaves, s_children), s_at_top)) in sec_leaves
        .into_iter()
        .zip(sec_children)
        .zip(sec_child_at_top)
        .enumerate()
    {
        let key_pos = s_children.iter().enumerate().position(|(i, c)| {
            s_at_top[i] && c.rule == RuleId::CITATION_INLINE && (c.state.flag & 0xFF) < 5
        });
        if is_tail && sec_idx == 0 && key_pos.is_none() {
            trim_citation_part_bounds(store, &mut s_leaves, &s_children);
            let suffix =
                assemble_inline_content(store, holes, &s_leaves, s_children, in_cell, false);
            let span = match (suffix.first(), suffix.last()) {
                (Some(f), Some(l)) => Bounds::new(f.span.start, l.span.end),
                _ => leaf_span(tail_open_end, tail_open_end, holes),
            };
            citations.push(Node::new(
                Kind::Citation {
                    referent: Referent::Bib {
                        key: String::new(),
                        mode: Mode::AuthorInText,
                    },
                    prefix: Vec::new(),
                    suffix,
                },
                span,
            ));
            continue;
        }

        let Some(k_idx) = key_pos else {
            continue;
        };
        let mut all_c = s_children;
        let after_c = all_c.split_off(k_idx + 1);
        let key_child = all_c.pop().expect("key child");
        let before_c = all_c;

        let key_bounds = key_child.raw_bounds;
        let (key_name, key_suppress) = match key_child.node.as_ref().map(|n| &n.kind) {
            Some(Kind::Cite { citations }) if !citations.is_empty() => match &citations[0].kind {
                Kind::Citation {
                    referent: Referent::Bib { key, mode },
                    ..
                } => (key.clone(), *mode == Mode::SuppressAuthor),
                _ => (String::new(), false),
            },
            _ => (String::new(), false),
        };

        let mut before_l = Vec::new();
        let mut after_l = Vec::new();
        for l in s_leaves {
            if l.bounds.end <= key_bounds.start {
                before_l.push(l);
            } else if l.bounds.start >= key_bounds.end {
                after_l.push(l);
            }
        }
        trim_citation_part_bounds(store, &mut before_l, &before_c);
        trim_citation_part_bounds(store, &mut after_l, &after_c);

        let prefix = assemble_inline_content(store, holes, &before_l, before_c, in_cell, false);
        let suffix = assemble_inline_content(store, holes, &after_l, after_c, in_cell, false);

        let key_span = leaf_span(key_bounds.start, key_bounds.end, holes);
        let span_start = prefix
            .first()
            .map_or(key_span.start, |n| n.span.start.min(key_span.start));
        let span_end = suffix
            .last()
            .map_or(key_span.end, |n| n.span.end.max(key_span.end));
        let mode = if key_suppress {
            Mode::SuppressAuthor
        } else {
            Mode::Normal
        };
        citations.push(Node::new(
            Kind::Citation {
                referent: Referent::Bib {
                    key: key_name,
                    mode,
                },
                prefix,
                suffix,
            },
            Bounds::new(span_start, span_end.max(span_start)),
        ));
    }
    citations
}

fn has_odd_backslashes_before(store: &TextStore, pos: usize, floor: usize) -> bool {
    let mut q = pos;
    while q > floor && store.byte_at(q - 1) == Some(b'\\') {
        q -= 1;
    }
    !(pos - q).is_multiple_of(2)
}

fn trim_citation_part_bounds(
    store: &TextStore,
    leaves: &mut Vec<LeafItem>,
    children: &[BuiltChild],
) {
    let leaf_floor = leaves.first().map_or(usize::MAX, |l| l.bounds.start);
    let child_floor = children.first().map_or(usize::MAX, |c| c.raw_bounds.start);
    let part_floor = leaf_floor.min(child_floor);

    while let Some(first) = leaves.first_mut() {
        if children
            .first()
            .is_some_and(|c| c.raw_bounds.start <= first.bounds.start)
        {
            break;
        }
        if first.text.is_some() || !matches!(first.tag, RecTag::CONTENT | RecTag::SPACE) {
            break;
        }
        let mut p = first.bounds.start;
        while p < first.bounds.end && matches!(store.byte_at(p), Some(b' ' | b'\t' | b'\r' | b'\n'))
        {
            if store.byte_at(p) == Some(b' ') && has_odd_backslashes_before(store, p, part_floor) {
                break;
            }
            p += 1;
        }
        if p >= first.bounds.end {
            leaves.remove(0);
        } else {
            first.bounds.start = p;
            break;
        }
    }
    while let Some(last) = leaves.last_mut() {
        if children
            .last()
            .is_some_and(|c| c.raw_bounds.end >= last.bounds.end)
        {
            break;
        }
        if last.text.is_some() || !matches!(last.tag, RecTag::CONTENT | RecTag::SPACE) {
            break;
        }
        let mut p = last.bounds.end;
        while p > last.bounds.start
            && matches!(store.byte_at(p - 1), Some(b' ' | b'\t' | b'\r' | b'\n'))
        {
            if store.byte_at(p - 1) == Some(b' ')
                && has_odd_backslashes_before(store, p - 1, part_floor)
            {
                break;
            }
            p -= 1;
        }
        if p <= last.bounds.start {
            leaves.pop();
        } else {
            last.bounds.end = p;
            break;
        }
    }
}

/// Merges sorted `leaves` and `children` of an inline host or container into canonical inline [`Node`]s.
#[allow(clippy::too_many_lines)]
fn assemble_inline_content(
    store: &TextStore,
    holes: &[Bounds],
    leaves: &[LeafItem],
    children: Vec<BuiltChild>,
    in_cell: bool,
    trim_end: bool,
) -> Vec<Node> {
    enum Step {
        Leaf(LeafItem),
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

    let mut nodes: Vec<Node> = Vec::new();
    let mut last_node_rule: Option<RuleId> = None;
    let mut draft: Option<TextDraft> = None;
    let mut line_start = trim_end;
    let mut hard_due = false;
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
                if leaf.tag == RecTag::LITERAL
                    && matches!(
                        RuleId(leaf.rule_or_depth),
                        RuleId::LINK_START | RuleId::IMAGE_START
                    )
                    && store.byte_at(leaf.bounds.start) != Some(b'!')
                {
                    continue;
                }

                // Line break (`RecTag::SPACE` with `flag == 1`); structural padding (`flag != 1`) is skipped.
                if leaf.tag == RecTag::SPACE {
                    if leaf.flag != 1 {
                        continue;
                    }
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
                    let kind = if hard_due {
                        Kind::LineBreak
                    } else {
                        Kind::SoftBreak
                    };
                    hard_due = false;
                    nodes.push(Node::new(
                        kind,
                        leaf_span(leaf.bounds.start, leaf.bounds.end, holes),
                    ));
                    last_node_rule = None;
                    continue;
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

                let raw_piece = match &leaf.text {
                    Some(t) => t.to_string(),
                    None => store.slice_str(Bounds::new(part_start, part_end)),
                };
                let piece = unpipe_cell(&raw_piece, in_cell);
                push_to_draft(&mut draft, part_start, part_end, &piece, true);
            }
            Step::Child(child) => {
                if child.rule == RuleId::CHAR_ESCAPE {
                    line_start = false;
                    let raw = store.slice_str(child.raw_bounds);
                    let is_cell_pipe_slash = in_cell
                        && raw == "\\\\"
                        && store.byte_at(child.raw_bounds.end) == Some(b'|');
                    let lit = if is_cell_pipe_slash {
                        ""
                    } else if raw.len() > 1 {
                        &raw[1..]
                    } else {
                        ""
                    };
                    push_to_draft(
                        &mut draft,
                        child.raw_bounds.start,
                        child.raw_bounds.end,
                        lit,
                        false,
                    );
                    continue;
                }

                if child.rule == RuleId::CHAR_REFERENCE {
                    line_start = false;
                    let decoded = child.aux_text.as_deref().unwrap_or("");
                    push_to_draft(
                        &mut draft,
                        child.raw_bounds.start,
                        child.raw_bounds.end,
                        decoded,
                        false,
                    );
                    continue;
                }

                if child.rule == RuleId::HARD_BREAK_SPACE {
                    line_start = false;
                    push_to_draft(
                        &mut draft,
                        child.raw_bounds.start,
                        child.raw_bounds.end,
                        "",
                        true,
                    );
                    hard_due = true;
                    continue;
                }

                if child.rule == RuleId::HARD_BREAK_ESCAPE {
                    line_start = true;
                    flush_text_draft(&mut nodes, &mut last_node_rule, &mut draft, holes);
                    let mut break_end = child.raw_bounds.end;
                    if let Some(eol_end) = next_eol_end {
                        break_end = eol_end;
                        skip_next_eol = true;
                    }
                    nodes.push(Node::new(
                        Kind::LineBreak,
                        leaf_span(child.raw_bounds.start, break_end, holes),
                    ));
                    last_node_rule = None;
                    continue;
                }

                if let Some((ref anc, ref at)) = child.parsed_attrs {
                    let can_attach = draft.is_none()
                        && matches!(
                            last_node_rule,
                            Some(
                                RuleId::CODE_INLINE
                                    | RuleId::AUTOLINK
                                    | RuleId::CROSS_LINK
                                    | RuleId::LINK_START
                                    | RuleId::IMAGE_START
                            )
                        )
                        && nodes
                            .last()
                            .is_some_and(|n| n.span.end == child.raw_bounds.start);
                    if can_attach {
                        if let Some(prev) = nodes.last_mut() {
                            attach_attrs_to_node(prev, anc.clone(), at.clone());
                            prev.span.end = child.raw_bounds.end.max(prev.span.end);
                        }
                    } else {
                        line_start = false;
                        let raw_s = store.slice_str(child.raw_bounds);
                        let piece = unpipe_cell(&raw_s, in_cell);
                        push_to_draft(
                            &mut draft,
                            child.raw_bounds.start,
                            child.raw_bounds.end,
                            &piece,
                            true,
                        );
                    }
                    continue;
                }

                if child.rule == RuleId::CITATION_INLINE && (child.state.flag & 0xFF) == 6 {
                    if draft
                        .as_ref()
                        .is_some_and(|d| d.literal.trim_matches([' ', '\t']).is_empty())
                    {
                        draft = None;
                    } else {
                        flush_text_draft(&mut nodes, &mut last_node_rule, &mut draft, holes);
                    }
                    let has_soft_break_after_cite = draft.is_none()
                        && nodes.len() >= 2
                        && matches!(nodes.last().map(|n| &n.kind), Some(Kind::SoftBreak))
                        && matches!(
                            &nodes[nodes.len() - 2].kind,
                            Kind::Cite { citations } if !citations.is_empty()
                        );
                    let tail_has_cites = child.node.as_ref().is_some_and(
                        |tn| matches!(&tn.kind, Kind::Cite { citations } if !citations.is_empty()),
                    );
                    if has_soft_break_after_cite && tail_has_cites {
                        let _ = nodes.pop();
                    }
                    let can_fuse_cite = tail_has_cites
                        && nodes.last().is_some_and(|p| {
                            matches!(&p.kind, Kind::Cite { citations } if !citations.is_empty())
                        });
                    if can_fuse_cite {
                        if let (Some(prev), Some(mut tail_node)) =
                            (nodes.last_mut(), child.node.take())
                        {
                            let tail_span_end = tail_node.span.end;
                            if let (
                                Kind::Cite {
                                    citations: prev_cites,
                                },
                                Kind::Cite {
                                    citations: tail_cites_mut,
                                },
                            ) = (&mut prev.kind, &mut tail_node.kind)
                            {
                                let mut tail_cites = core::mem::take(tail_cites_mut);
                                let is_void_tail_suffix = matches!(
                                    &tail_cites[0].kind,
                                    Kind::Citation {
                                        referent: Referent::Bib {
                                            key,
                                            mode: Mode::AuthorInText,
                                        },
                                        ..
                                    } if key.is_empty()
                                );
                                if is_void_tail_suffix {
                                    let mut first_tail = tail_cites.remove(0);
                                    let auth_cite = &mut prev_cites[0];
                                    auth_cite.span.end =
                                        auth_cite.span.end.max(first_tail.span.end);
                                    if let (
                                        Kind::Citation {
                                            suffix: auth_suf, ..
                                        },
                                        Kind::Citation { suffix, .. },
                                    ) = (&mut auth_cite.kind, &mut first_tail.kind)
                                    {
                                        *auth_suf = core::mem::take(suffix);
                                    }
                                }
                                prev_cites.extend(tail_cites);
                                prev.span.end = tail_span_end.max(prev.span.end);
                                line_start = false;
                                last_node_rule = Some(RuleId::CITATION_INLINE);
                                continue;
                            }
                        }
                    }
                }

                line_start = false;
                flush_text_draft(&mut nodes, &mut last_node_rule, &mut draft, holes);
                if let Some(node) = child.node.take() {
                    nodes.push(node);
                    last_node_rule = Some(child.rule);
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

fn push_to_draft(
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

fn flush_text_draft(
    nodes: &mut Vec<Node>,
    last_rule: &mut Option<RuleId>,
    draft: &mut Option<TextDraft>,
    holes: &[Bounds],
) {
    if let Some(d) = draft.take() {
        if !d.literal.is_empty() {
            nodes.push(Node::new(
                Kind::Text { literal: d.literal },
                leaf_span(d.start, d.end, holes),
            ));
            *last_rule = None;
        }
    }
}

#[allow(clippy::too_many_lines)]
fn finish_block_frame(
    env: &WalkEnv<'_>,
    aux: &TapeAux,
    mut frame: OpenFrame<'_>,
    raw_bounds: Bounds,
    parent_rule: Option<RuleId>,
) -> BuiltChild {
    let store = env.store;
    let table = env.table;
    let holes = env.holes;
    let doc_len = env.doc_len;
    let rule = frame.rule;
    let state = frame.state;
    let lead_start = skip_spaces_tabs_in(store, raw_bounds.start, raw_bounds.end);

    let mut block_anc: Option<String> = None;
    let mut block_attrs = Attributes::default();
    if matches!(
        rule,
        RuleId::RAW_FLOW
            | RuleId::DIRECTIVE_LEAF
            | RuleId::DIRECTIVE_CONTAINER
            | RuleId::REFERENCE_DEF
    ) {
        frame.children.retain(|c| {
            if let Some((ref anc, ref at)) = c.parsed_attrs {
                if let Some(a) = anc.clone() {
                    block_anc = Some(a);
                }
                block_attrs.classes.extend(at.classes.clone());
                block_attrs.records.extend(at.records.clone());
                false
            } else {
                true
            }
        });
    } else if rule == RuleId::HEADING_ATX {
        let head_no_eol = strip_line_end(store, raw_bounds);
        let head_trim_end = trim_end_ws_in(store, raw_bounds.start, head_no_eol);
        frame.children.retain(|c| {
            if c.raw_bounds.end >= head_trim_end {
                if let Some((ref anc, ref at)) = c.parsed_attrs {
                    if let Some(a) = anc.clone() {
                        block_anc = Some(a);
                    }
                    block_attrs.classes.extend(at.classes.clone());
                    block_attrs.records.extend(at.records.clone());
                    return false;
                }
            }
            true
        });
    } else if rule == RuleId::HEADING_SETEXT {
        // Setext heading's peeled `{attrs}` sits at the end of the line BEFORE the underline!
        let underline_line_start = frame
            .leaves
            .iter()
            .rev()
            .find(|l| l.tag.as_delimiter().is_some())
            .map_or(raw_bounds.end, |l| {
                let mut p = l.bounds.start;
                while p > raw_bounds.start && !matches!(store.byte_at(p - 1), Some(b'\n' | b'\r')) {
                    p -= 1;
                }
                p
            });
        let prose_no_eol =
            strip_line_end(store, Bounds::new(raw_bounds.start, underline_line_start));
        let prose_trim_end = trim_end_ws_in(store, raw_bounds.start, prose_no_eol);
        frame.children.retain(|c| {
            if c.raw_bounds.end >= prose_trim_end && c.raw_bounds.end <= underline_line_start {
                if let Some((ref anc, ref at)) = c.parsed_attrs {
                    if let Some(a) = anc.clone() {
                        block_anc = Some(a);
                    }
                    block_attrs.classes.extend(at.classes.clone());
                    block_attrs.records.extend(at.records.clone());
                    return false;
                }
            }
            true
        });
    }

    match rule {
        RuleId::FRONTMATTER => {
            let view = make_lower_view(store, table, aux, raw_bounds, &frame.leaves, false);
            let kind = table.spec_of(rule).map_or_else(
                || Kind::ThematicBreak,
                |s| (s.semantic.lower)(&view, state, Vec::new()),
            );
            let node = Node::new(kind, Bounds::new(raw_bounds.start, raw_bounds.end));
            simple_built_node(rule, state, raw_bounds, node)
        }
        RuleId::THEMATIC_BREAK => {
            let span = leaf_span(lead_start, raw_bounds.end, holes);
            let node = Node::new(Kind::ThematicBreak, span);
            simple_built_node(rule, state, raw_bounds, node)
        }
        RuleId::REFERENCE_DEF => {
            let view = make_lower_view(store, table, aux, raw_bounds, &frame.leaves, false);
            let kind = table.spec_of(rule).map_or_else(
                || Kind::ThematicBreak,
                |s| (s.semantic.lower)(&view, state, Vec::new()),
            );
            let mut node = Node::new(kind, leaf_span(lead_start, raw_bounds.end, holes));
            attach_attrs_to_node(&mut node, block_anc, block_attrs);
            simple_built_node(rule, state, raw_bounds, node)
        }
        RuleId::HEADING_ATX | RuleId::HEADING_SETEXT => {
            let content =
                assemble_inline_content(store, holes, &frame.leaves, frame.children, false, true);
            let level = u8::try_from(state.flag).unwrap_or(1).clamp(1, 6);
            let mut node = Node::new(
                Kind::Heading { level, content },
                leaf_span(lead_start, raw_bounds.end, holes),
            );
            attach_attrs_to_node(&mut node, block_anc, block_attrs);
            simple_built_node(rule, state, raw_bounds, node)
        }
        RuleId::PARAGRAPH => {
            let mut tail_id: Option<(Bounds, String)> = None;
            frame.children.retain(|c| {
                if let Some(ref bid) = c.block_id {
                    tail_id = Some(bid.clone());
                    false
                } else {
                    true
                }
            });
            let mut content =
                assemble_inline_content(store, holes, &frame.leaves, frame.children, false, true);
            let mut para_anchor = None;
            let mut item_claim_id: Option<(Bounds, String)> = None;
            if let Some((id_bounds, id_val)) = tail_id {
                if parent_rule == Some(RuleId::LIST_ITEM) {
                    item_claim_id = Some((id_bounds, id_val.clone()));
                }
                if content.is_empty() {
                    let raw_tok = format!("#{id_val}#");
                    content.push(Node::new(
                        Kind::Text { literal: raw_tok },
                        leaf_span(id_bounds.start, id_bounds.end, holes),
                    ));
                } else {
                    para_anchor = Some(id_val);
                }
            }
            let span = leaf_span(
                skip_spaces_tabs_in(store, raw_bounds.start, raw_bounds.end),
                raw_bounds.end,
                holes,
            );
            let mut node = Node::new(Kind::Paragraph { content }, span);
            node.anchor = para_anchor;
            attach_attrs_to_node(&mut node, block_anc, block_attrs);
            let mut built = simple_built_node(rule, state, raw_bounds, node);
            built.block_id = item_claim_id;
            built
        }
        RuleId::DEFINITION_TERM => {
            let content =
                assemble_inline_content(store, holes, &frame.leaves, frame.children, false, true);
            let span = leaf_span(lead_start, raw_bounds.end, holes);
            let mut node = Node::new(Kind::Paragraph { content }, span);
            attach_attrs_to_node(&mut node, block_anc, block_attrs);
            simple_built_node(rule, state, raw_bounds, node)
        }
        RuleId::CODE_INDENTED => {
            let literal = build_indented_code_literal(store, &frame.leaves);
            let first_code_start = (state.word_a as usize)
                .max(raw_bounds.start)
                .min(raw_bounds.end);
            let code_end = if raw_bounds.end == doc_len {
                strip_line_end(store, raw_bounds)
            } else {
                raw_bounds.end
            }
            .max(first_code_start);
            let code_no_eol = (state.word_b as usize)
                .max(raw_bounds.start)
                .min(raw_bounds.end);
            let code_line_end = store.next_line_end(code_no_eol).min(doc_len);
            let code_tail_blank = if code_line_end < doc_len && raw_bounds.end >= code_line_end {
                Some(strip_line_end(
                    store,
                    Bounds::new(code_line_end, raw_bounds.end),
                ))
            } else {
                None
            };
            let span = leaf_span(first_code_start, code_end, holes);
            let node = Node::new(
                Kind::CodeBlock {
                    info: None,
                    language: None,
                    literal,
                    fenced: false,
                    closed: true,
                },
                span,
            );
            let mut built = simple_built_node(rule, state, raw_bounds, node);
            built.item_has_tail_blank = code_tail_blank.is_some();
            built.tail_blank_end = code_tail_blank;
            built
        }
        RuleId::RAW_FLOW => {
            let closed = (state.flag & 1) != 0;
            let is_formula = (state.flag & 4) != 0 && table.has_feature(Feature::Formulas);
            let has_vacant_eof_line = !closed && (state.flag & (1 << 3)) != 0;
            let literal = build_fenced_block_literal(store, &frame.leaves, has_vacant_eof_line);
            let stop_end = if closed {
                raw_bounds.end
            } else {
                let ended_on_eol = frame.leaves.last().is_some_and(|l| {
                    l.tag == RecTag::SPACE
                        && (l.flag == 1 || l.flag == 3)
                        && l.bounds.end == raw_bounds.end
                });
                stop_at_doc_end(
                    store,
                    lead_start,
                    raw_bounds.end,
                    doc_len,
                    holes,
                    ended_on_eol,
                )
            };
            let span = leaf_span(lead_start, stop_end, holes);
            if is_formula {
                let node = Node::new(
                    Kind::FormulaBlock {
                        literal: literal.trim_matches(TRIM_WS).to_string(),
                    },
                    span,
                );
                return simple_built_node(rule, state, raw_bounds, node);
            }
            let info = (state.aux != NONE_LINK)
                .then(|| aux.texts.get(state.aux as usize).map(ToString::to_string))
                .flatten();
            let language = info.as_deref().and_then(|inf| {
                inf.trim_start_matches([' ', '\t'])
                    .split([' ', '\t'])
                    .next()
                    .filter(|w| !w.is_empty())
                    .map(ToString::to_string)
            });
            let mut node = Node::new(
                Kind::CodeBlock {
                    info,
                    language,
                    literal,
                    fenced: true,
                    closed,
                },
                span,
            );
            attach_attrs_to_node(&mut node, block_anc, block_attrs);
            simple_built_node(rule, state, raw_bounds, node)
        }
        RuleId::FORMULA_FLOW => {
            let closed = (state.flag & 1) != 0;
            let literal = build_fenced_block_literal(store, &frame.leaves, false);
            let stop_end = if closed {
                raw_bounds.end
            } else {
                let ended_on_eol = frame.leaves.last().is_some_and(|l| {
                    l.tag == RecTag::SPACE
                        && (l.flag == 1 || l.flag == 3)
                        && l.bounds.end == raw_bounds.end
                });
                stop_at_doc_end(
                    store,
                    lead_start,
                    raw_bounds.end,
                    doc_len,
                    holes,
                    ended_on_eol,
                )
            };
            let span = leaf_span(lead_start, stop_end, holes);
            let node = Node::new(
                Kind::FormulaBlock {
                    literal: literal.trim_matches(TRIM_WS).to_string(),
                },
                span,
            );
            simple_built_node(rule, state, raw_bounds, node)
        }
        RuleId::COMMENT_FLOW => {
            let literal = build_fenced_block_literal(store, &frame.leaves, false);
            let span = leaf_span(lead_start, raw_bounds.end, holes);
            let node = Node::new(Kind::Comment { literal }, span);
            simple_built_node(rule, state, raw_bounds, node)
        }
        RuleId::HTML_FLOW => {
            let closed_on_line = (state.flag & 1) != 0;
            let has_vacant_eof_line = !closed_on_line && (state.flag & (1 << 3)) != 0;
            let literal = build_html_flow_literal(
                store,
                &frame.leaves,
                closed_on_line,
                has_vacant_eof_line,
                raw_bounds.end,
            );
            let ended_on_eol = !closed_on_line
                && frame.leaves.last().is_some_and(|l| {
                    l.tag == RecTag::SPACE && l.flag == 3 && l.bounds.end == raw_bounds.end
                });
            let stop_end = stop_at_doc_end(
                store,
                lead_start,
                raw_bounds.end,
                doc_len,
                holes,
                ended_on_eol,
            );
            let span = leaf_span(lead_start, stop_end, holes);
            let kind = if table.has_feature(Feature::Comments) {
                if let Some(body_b) = sole_html_comment_body(&literal) {
                    Kind::Comment {
                        literal: literal[body_b.start..body_b.end].to_string(),
                    }
                } else {
                    Kind::HtmlBlock { literal }
                }
            } else {
                Kind::HtmlBlock { literal }
            };
            let node = Node::new(kind, span);
            simple_built_node(rule, state, raw_bounds, node)
        }
        RuleId::DIRECTIVE_LEAF => {
            let name = aux
                .texts
                .get(state.aux as usize)
                .map_or_else(String::new, ToString::to_string);
            let label = frame
                .children
                .into_iter()
                .find_map(|c| {
                    c.node
                        .filter(|n| matches!(n.kind, Kind::DirectiveLabel { .. }))
                })
                .map(Box::new);
            let mut node = Node::new(
                Kind::DirectiveBlock {
                    name,
                    label,
                    content: Vec::new(),
                },
                leaf_span(lead_start, raw_bounds.end, holes),
            );
            attach_attrs_to_node(&mut node, block_anc, block_attrs);
            simple_built_node(rule, state, raw_bounds, node)
        }
        RuleId::DIRECTIVE_CONTAINER => {
            let name = aux
                .texts
                .get(state.aux as usize)
                .map_or_else(String::new, ToString::to_string);
            let mut label = None;
            let mut body_children = Vec::with_capacity(frame.children.len());
            for c in frame.children {
                if label.is_none()
                    && c.node
                        .as_ref()
                        .is_some_and(|n| matches!(n.kind, Kind::DirectiveLabel { .. }))
                {
                    label = c.node.map(Box::new);
                } else {
                    body_children.push(c);
                }
            }
            let closed = (state.flag & 1) != 0;
            let seq = assemble_block_sequence(
                store,
                holes,
                doc_len,
                raw_bounds.end.min(doc_len),
                &mut body_children,
                None,
            );
            let content = seq.content;
            let end_pos = if closed {
                raw_bounds.end
            } else {
                let ended_on_eol = raw_bounds.end == doc_len
                    && raw_bounds.end > lead_start
                    && matches!(store.byte_at(raw_bounds.end - 1), Some(b'\n' | b'\r'));
                stop_at_doc_end(
                    store,
                    lead_start,
                    raw_bounds.end,
                    doc_len,
                    holes,
                    ended_on_eol,
                )
            };
            let mut node = Node::new(
                Kind::DirectiveBlock {
                    name,
                    label,
                    content,
                },
                Bounds::new(lead_start, end_pos.max(lead_start)),
            );
            attach_attrs_to_node(&mut node, block_anc, block_attrs);
            simple_built_node(rule, state, raw_bounds, node)
        }
        RuleId::BLOCK_QUOTE => {
            let mut variant = None;
            let mut collapsed = None;
            let mut title = None;
            let mut head_anc = None;
            let mut head_attrs = Attributes::default();
            let mut body_children = Vec::with_capacity(frame.children.len());
            for c in frame.children {
                if let Some(info) = c.callout_head {
                    variant = info.variant;
                    collapsed = info.collapsed;
                    title = info.title;
                    head_anc = info.anchor;
                    head_attrs = info.attrs;
                } else {
                    body_children.push(c);
                }
            }
            let seq = assemble_block_sequence(
                store,
                holes,
                doc_len,
                raw_bounds.end.min(doc_len),
                &mut body_children,
                None,
            );
            let content = seq.content;
            let mut quote_end = raw_bounds.end;
            if quote_end > lead_start && quote_end == doc_len {
                if quote_end >= 2
                    && store.byte_at(quote_end - 2) == Some(b'\r')
                    && store.byte_at(quote_end - 1) == Some(b'\n')
                {
                    quote_end -= 2;
                } else if matches!(store.byte_at(quote_end - 1), Some(b'\n' | b'\r')) {
                    quote_end -= 1;
                }
            }
            let last_hole_in_quote = holes
                .iter()
                .rev()
                .find(|h| h.start >= raw_bounds.start && h.end <= raw_bounds.end);
            if let Some(lh) = last_hole_in_quote {
                let lh_line_end = store.next_line_end(lh.start).min(doc_len);
                let lh_no_eol = strip_line_end(store, Bounds::new(lh.start, lh_line_end));
                let is_vacant_quote_tail = content.last().is_none_or(|n| n.span.end <= lh.start)
                    && skip_spaces_tabs_in(store, lh.end, lh_no_eol) == lh_no_eol;
                if is_vacant_quote_tail && lh_line_end == raw_bounds.end {
                    quote_end = lh_no_eol;
                }
            }
            if let Some(last_child) = content.last() {
                quote_end = quote_end.max(last_child.span.end);
            }
            let mut node = Node::new(
                Kind::Callout {
                    variant,
                    collapsed,
                    title,
                    content,
                },
                Bounds::new(lead_start, quote_end.max(lead_start)),
            );
            attach_attrs_to_node(&mut node, head_anc, head_attrs);
            attach_attrs_to_node(&mut node, block_anc, block_attrs);
            simple_built_node(rule, state, raw_bounds, node)
        }
        RuleId::FOOTNOTE_DEF => {
            let label = (state.aux != NONE_LINK)
                .then(|| aux.texts.get(state.aux as usize).map(ToString::to_string))
                .flatten();
            let seq = assemble_block_sequence(
                store,
                holes,
                doc_len,
                raw_bounds.end.min(doc_len),
                &mut frame.children,
                None,
            );
            let content = seq.content;
            let last_blank_no_eol = seq.tail_blank_end;
            let base_end = match (content.last(), last_blank_no_eol) {
                (_, Some(bno)) => bno,
                (Some(last_n), None) => last_n.span.end,
                (None, None) => strip_line_end(store, raw_bounds),
            };
            let fn_end = base_end;
            let node = Node::new(
                Kind::Footnote { label, content },
                Bounds::new(lead_start, fn_end.max(lead_start)),
            );
            let mut built = simple_built_node(rule, state, raw_bounds, node);
            built.tail_blank_end = last_blank_no_eol;
            built
        }
        RuleId::LIST_ITEM => {
            let open_line_end = store.next_line_end(raw_bounds.start).min(doc_len);
            let mut status = match (state.flag >> 1) & 0x7 {
                1 => Some(crate::ast::Status::Open),
                2 => Some(crate::ast::Status::Done),
                3 => Some(crate::ast::Status::Question),
                4 => Some(crate::ast::Status::Cancelled),
                _ => None,
            };
            let mut body_children = Vec::with_capacity(frame.children.len());
            for c in frame.children {
                if c.rule == RuleId::TASK_CHECK && status.is_none() {
                    status = c.task_status;
                } else {
                    body_children.push(c);
                }
            }

            let mut item_anchor: Option<String> = None;
            let seq = assemble_block_sequence(
                store,
                holes,
                doc_len,
                raw_bounds.end.min(doc_len),
                &mut body_children,
                Some((open_line_end, &mut item_anchor)),
            );
            let content = seq.content;
            let inner_loose = seq.has_inner_loose;
            let tail_blank = seq.has_tail_blank;
            let last_blank_no_eol = seq.tail_blank_end;

            let item_end = if content.is_empty() {
                strip_line_end(
                    store,
                    Bounds::new(lead_start, open_line_end.min(raw_bounds.end)),
                )
            } else {
                let last_c = content.last().map_or(lead_start, Node::end);
                last_blank_no_eol.map_or(last_c, |b| b.max(last_c))
            };
            let void_cols = content.is_empty().then_some(state.word_a as usize);
            let mut node = Node::new(
                Kind::ListItem { status, content },
                Bounds::new(lead_start, item_end.max(lead_start)),
            );
            node.anchor = item_anchor;
            let mut built = simple_built_node(rule, state, raw_bounds, node);
            built.item_has_inner_loose = inner_loose;
            built.item_has_tail_blank = tail_blank;
            built.item_void_content_cols = void_cols;
            built.tail_blank_end = last_blank_no_eol;
            built
        }
        RuleId::DEFINITION_BODY => {
            let mut popped_blank_end: Option<usize> = None;
            while frame
                .children
                .last()
                .is_some_and(|c| c.rule == RuleId::BLANK_LINE)
            {
                if let Some(popped) = frame.children.pop() {
                    if popped_blank_end.is_none() {
                        popped_blank_end = Some(strip_line_end(store, popped.raw_bounds));
                    }
                }
            }
            if let Some(last_child) = frame.children.last_mut() {
                if last_child.rule == RuleId::CODE_INDENTED {
                    let code_no_eol = last_child.state.word_b as usize;
                    let code_line_end = store.next_line_end(code_no_eol).min(doc_len);
                    if code_line_end < doc_len && last_child.raw_bounds.end >= code_line_end {
                        if popped_blank_end.is_none() {
                            popped_blank_end = Some(strip_line_end(
                                store,
                                Bounds::new(code_line_end, last_child.raw_bounds.end),
                            ));
                        }
                        if let Some(ref mut c_node) = last_child.node {
                            c_node.span.end = code_no_eol.max(c_node.span.start);
                        }
                    }
                } else {
                    if popped_blank_end.is_none() {
                        popped_blank_end = last_child.tail_blank_end;
                    }
                    if last_child.rule == RuleId::FOOTNOTE_DEF
                        && last_child.tail_blank_end.is_some()
                    {
                        if let Some(ref mut fn_node) = last_child.node {
                            if let Kind::Footnote { ref content, .. } = fn_node.kind {
                                let trimmed_fn_end = content.last().map_or_else(
                                    || {
                                        let first_eol =
                                            store.next_line_end(fn_node.span.start).min(doc_len);
                                        strip_line_end(
                                            store,
                                            Bounds::new(fn_node.span.start, first_eol),
                                        )
                                    },
                                    Node::end,
                                );
                                fn_node.span.end = trimmed_fn_end.max(fn_node.span.start);
                            }
                        }
                    }
                }
            }
            let open_line_end = store.next_line_end(raw_bounds.start).min(doc_len);
            let open_no_eol = strip_line_end(store, Bounds::new(raw_bounds.start, open_line_end));
            let colon_at = skip_spaces_tabs_in(store, raw_bounds.start, open_no_eol);
            let after_colon_ws = if store.byte_at(colon_at) == Some(b':') {
                skip_spaces_tabs_in(store, colon_at + 1, open_no_eol)
            } else {
                colon_at
            };
            let seq = assemble_block_sequence(
                store,
                holes,
                doc_len,
                raw_bounds.end.min(doc_len),
                &mut frame.children,
                None,
            );
            let content = seq.content;
            let body_end = content
                .last()
                .map_or(after_colon_ws, |n| n.span.end.max(after_colon_ws));
            let holder = Node::new(
                Kind::Callout {
                    variant: None,
                    collapsed: None,
                    title: None,
                    content,
                },
                Bounds::new(lead_start, body_end.max(lead_start)),
            );
            let mut built = simple_built_node(rule, state, raw_bounds, holder);
            built.def_body_lead_end = Some(body_end);
            built.item_has_tail_blank = popped_blank_end.is_some();
            built.tail_blank_end = popped_blank_end;
            built
        }
        RuleId::TABLE => {
            let col_count = state.word_a as usize;
            let mut row_nodes: Vec<Node> = Vec::with_capacity(frame.children.len());
            for row_c in frame.children {
                if row_c.rule == RuleId::TABLE_ROW {
                    if let Some(row_node) = row_c.node {
                        row_nodes.push(pad_and_trim_row_node(row_node, col_count));
                    }
                }
            }
            let view = make_lower_view(store, table, aux, raw_bounds, &frame.leaves, false);
            let kind = match table.spec_of(rule) {
                Some(s) => (s.semantic.lower)(&view, state, row_nodes),
                None => Kind::Table {
                    columns: Vec::new(),
                    head: Vec::new(),
                    content: row_nodes,
                },
            };
            let node = Node::new(
                kind,
                Bounds::new(lead_start, raw_bounds.end.max(lead_start)),
            );
            simple_built_node(rule, state, raw_bounds, node)
        }
        RuleId::TABLE_ROW => {
            let cells: Vec<Node> = frame.children.into_iter().filter_map(|c| c.node).collect();
            let span = leaf_span(lead_start, raw_bounds.end, holes);
            let node = Node::new(Kind::TableRow { cells }, span);
            simple_built_node(rule, state, raw_bounds, node)
        }
        RuleId::TABLE_CELL => {
            let content =
                assemble_inline_content(store, holes, &frame.leaves, frame.children, true, true);
            let mut span = leaf_span(raw_bounds.start, raw_bounds.end, holes);
            if span.start == span.end
                && span.end < doc_len
                && !matches!(store.byte_at(span.end), Some(b'\r' | b'\n'))
            {
                span.end += 1;
            }
            let node = Node::new(Kind::TableCell { content }, span);
            simple_built_node(rule, state, raw_bounds, node)
        }
        _ => {
            let view = make_lower_view(store, table, aux, raw_bounds, &frame.leaves, frame.in_cell);
            let child_nodes: Vec<Node> =
                frame.children.into_iter().filter_map(|c| c.node).collect();
            let kind = match table.spec_of(rule) {
                Some(s) => (s.semantic.lower)(&view, state, child_nodes),
                None => Kind::Paragraph {
                    content: child_nodes,
                },
            };
            let mut node = Node::new(kind, leaf_span(lead_start, raw_bounds.end, holes));
            attach_attrs_to_node(&mut node, block_anc, block_attrs);
            simple_built_node(rule, state, raw_bounds, node)
        }
    }
}

fn pad_and_trim_row_node(mut row_node: Node, col_count: usize) -> Node {
    let row_span = row_node.span;
    let mut cells = match &mut row_node.kind {
        Kind::TableRow { cells } => core::mem::take(cells),
        _ => Vec::new(),
    };
    cells.truncate(col_count);
    let pad_end = row_span.end;
    let pad_start = pad_end.saturating_sub(1).max(row_span.start);
    while cells.len() < col_count {
        cells.push(Node::new(
            Kind::TableCell {
                content: Vec::new(),
            },
            Bounds::new(pad_start, pad_end),
        ));
    }
    Node::new(Kind::TableRow { cells }, row_span)
}

fn build_indented_code_literal(store: &TextStore, leaves: &[LeafItem]) -> String {
    let mut literal = String::new();
    let mut ended = false;
    for leaf in leaves {
        if leaf.tag == RecTag::CONTENT {
            if let Some(ref dec) = leaf.text {
                literal.push_str(dec);
            } else {
                literal.push_str(&store.slice_str(leaf.bounds));
            }
            ended = false;
        } else if leaf.tag == RecTag::SPACE && (leaf.flag == 1 || leaf.flag == 3) {
            literal.push('\n');
            ended = true;
        }
    }
    if !ended {
        literal.push('\n');
    }
    while literal.ends_with('\n') {
        let body = &literal[..literal.len() - 1];
        let line_start = body.rfind('\n').map_or(0, |at| at + 1);
        if !body.is_empty()
            && body[line_start..]
                .bytes()
                .all(|b| matches!(b, b' ' | b'\t'))
        {
            literal.truncate(line_start);
        } else {
            break;
        }
    }
    literal
}

fn build_fenced_block_literal(
    store: &TextStore,
    leaves: &[LeafItem],
    has_vacant_eof_line: bool,
) -> String {
    let mut literal = String::new();
    let mut line_open = false;
    for leaf in leaves {
        if leaf.tag == RecTag::CONTENT {
            if let Some(ref dec) = leaf.text {
                literal.push_str(dec);
            } else {
                literal.push_str(&store.slice_str(leaf.bounds));
            }
            line_open = true;
        } else if leaf.tag == RecTag::SPACE && leaf.flag == 3 {
            literal.push('\n');
            line_open = false;
        }
    }
    if line_open || has_vacant_eof_line {
        literal.push('\n');
    }
    literal
}

fn build_html_flow_literal(
    store: &TextStore,
    leaves: &[LeafItem],
    closed_on_line: bool,
    has_vacant_eof_line: bool,
    raw_end: usize,
) -> String {
    let mut literal = String::new();
    let mut line_open = false;
    for leaf in leaves {
        if leaf.tag == RecTag::CONTENT {
            if let Some(ref dec) = leaf.text {
                literal.push_str(dec);
            } else {
                literal.push_str(&store.slice_str(leaf.bounds));
            }
            line_open = true;
        } else if leaf.tag == RecTag::SPACE && leaf.flag == 3 {
            literal.push('\n');
            line_open = false;
        }
    }
    if line_open || has_vacant_eof_line || (closed_on_line && raw_end > 0 && literal.is_empty()) {
        literal.push('\n');
    }
    literal
}

struct BlockSeqOut {
    metadata: Option<Box<Node>>,
    content: Vec<Node>,
    has_inner_loose: bool,
    has_tail_blank: bool,
    tail_blank_end: Option<usize>,
}

#[allow(clippy::too_many_lines)]
fn assemble_block_sequence(
    store: &TextStore,
    holes: &[Bounds],
    doc_len: usize,
    seq_limit: usize,
    children: &mut [BuiltChild],
    mut item_first_line_hook: Option<(usize, &mut Option<String>)>,
) -> BlockSeqOut {
    let item_open_line_end = item_first_line_hook.as_ref().map_or(0, |(ole, _)| *ole);
    let mut metadata: Option<Box<Node>> = None;
    let mut out: Vec<Node> = Vec::new();
    let mut out_had_tail_blank = false;
    let mut can_extend_blank_tail = false;
    let mut seen_blank_after_open = false;
    let mut inner_loose = false;
    let mut tail_blank = false;
    let mut last_blank_no_eol: Option<usize> = None;
    let mut idx = 0usize;
    let mut saw_first_non_blank = false;

    while idx < children.len() {
        let cur_rule = children[idx].rule;

        if cur_rule == RuleId::BLANK_LINE {
            let blank_no_eol = strip_line_end(store, children[idx].raw_bounds);
            if can_extend_blank_tail {
                if let Some(prev) = out.last_mut() {
                    let extends_prev = matches!(
                        prev.kind,
                        Kind::ThematicBreak
                            | Kind::CodeBlock { fenced: false, .. }
                            | Kind::List { .. }
                    );
                    if extends_prev {
                        prev.span.end = prev.span.end.max(blank_no_eol);
                    }
                }
            }
            if children[idx].raw_bounds.start >= item_open_line_end {
                seen_blank_after_open = true;
                tail_blank = true;
            }
            last_blank_no_eol = Some(blank_no_eol);
            out_had_tail_blank = true;
            idx += 1;
            continue;
        }

        if cur_rule == RuleId::FRONTMATTER && metadata.is_none() && out.is_empty() {
            if let Some(node) = children[idx].node.take() {
                metadata = Some(Box::new(node));
            }
            tail_blank = false;
            last_blank_no_eol = None;
            out_had_tail_blank = false;
            can_extend_blank_tail = false;
            idx += 1;
            continue;
        }

        if cur_rule == RuleId::BLOCK_IDENTIFIER {
            if seen_blank_after_open {
                inner_loose = true;
            }
            let (tok_bounds, id_val) = children[idx]
                .block_id
                .take()
                .unwrap_or((children[idx].raw_bounds, String::new()));
            let line_raw_end = children[idx].raw_bounds.end;
            if !saw_first_non_blank {
                saw_first_non_blank = true;
                if let Some((open_line_end, ref mut item_anc)) = item_first_line_hook {
                    if tok_bounds.start < open_line_end {
                        **item_anc = Some(id_val);
                        out.push(Node::new(
                            Kind::Paragraph {
                                content: Vec::new(),
                            },
                            leaf_span(tok_bounds.start, line_raw_end, holes),
                        ));
                        tail_blank = false;
                        last_blank_no_eol = None;
                        out_had_tail_blank = false;
                        can_extend_blank_tail = true;
                        idx += 1;
                        continue;
                    }
                }
            }
            let can_name_prev = (out_had_tail_blank || blank_line_before(store, tok_bounds.start))
                && out.last().is_some_and(|prev| {
                    prev.anchor.is_none()
                        && matches!(
                            prev.kind,
                            Kind::List { .. } | Kind::Callout { .. } | Kind::Table { .. }
                        )
                });
            if can_name_prev {
                if let Some(prev) = out.last_mut() {
                    prev.anchor = Some(id_val);
                    prev.span.end = tok_bounds.end.max(prev.span.start);
                }
                can_extend_blank_tail = false;
            } else {
                let raw_tok = format!("#{id_val}#");
                let tok_span = leaf_span(tok_bounds.start, tok_bounds.end, holes);
                out.push(Node::new(
                    Kind::Paragraph {
                        content: vec![Node::new(Kind::Text { literal: raw_tok }, tok_span)],
                    },
                    leaf_span(tok_bounds.start, line_raw_end, holes),
                ));
                can_extend_blank_tail = true;
            }
            tail_blank = false;
            last_blank_no_eol = None;
            out_had_tail_blank = false;
            idx += 1;
            continue;
        }

        if !saw_first_non_blank {
            saw_first_non_blank = true;
            if cur_rule == RuleId::PARAGRAPH {
                let matched_id = match (&item_first_line_hook, &children[idx].block_id) {
                    (Some((open_line_end, _)), Some((id_bounds, id_val)))
                        if id_bounds.start < *open_line_end =>
                    {
                        Some(id_val.clone())
                    }
                    _ => None,
                };
                if let (Some(id_val), Some((_, ref mut item_anc))) =
                    (matched_id, &mut item_first_line_hook)
                {
                    **item_anc = Some(id_val);
                    if let Some(mut p_node) = children[idx].node.take() {
                        if seen_blank_after_open {
                            inner_loose = true;
                        }
                        if p_node.anchor.is_none() {
                            if let Kind::Paragraph { ref mut content } = p_node.kind {
                                content.clear();
                            }
                        }
                        p_node.anchor = None;
                        out.push(p_node);
                        let end_has_blank = children[idx].item_has_tail_blank;
                        if end_has_blank {
                            seen_blank_after_open = true;
                        }
                        tail_blank = end_has_blank;
                        last_blank_no_eol = children[idx].tail_blank_end;
                        out_had_tail_blank = false;
                        can_extend_blank_tail = true;
                        idx += 1;
                        continue;
                    }
                }
            }
        }

        if cur_rule == RuleId::DEFINITION_TERM {
            let mut definitions: Vec<Node> = Vec::new();
            let mut scan = idx;
            while scan < children.len() && children[scan].rule == RuleId::DEFINITION_TERM {
                let term_idx = scan;
                let mut probe_b = term_idx + 1;
                let mut compact = true;
                while probe_b < children.len() && children[probe_b].rule == RuleId::BLANK_LINE {
                    compact = false;
                    probe_b += 1;
                }
                if probe_b >= children.len() || children[probe_b].rule != RuleId::DEFINITION_BODY {
                    break;
                }
                let (term_start, mut def_end, term_inlines) =
                    if let Some(mut term_node) = children[term_idx].node.take() {
                        let ts = term_node.start();
                        let te = term_node.end();
                        let ti = match &mut term_node.kind {
                            Kind::Paragraph { content } => core::mem::take(content),
                            _ => Vec::new(),
                        };
                        (ts, te, ti)
                    } else {
                        (
                            children[term_idx].raw_bounds.start,
                            children[term_idx].raw_bounds.end,
                            Vec::new(),
                        )
                    };
                let mut bodies: Vec<Vec<Node>> = Vec::new();
                while probe_b < children.len() {
                    if children[probe_b].rule == RuleId::BLANK_LINE {
                        let mut after_blanks = probe_b;
                        while after_blanks < children.len()
                            && children[after_blanks].rule == RuleId::BLANK_LINE
                        {
                            after_blanks += 1;
                        }
                        if after_blanks < children.len()
                            && children[after_blanks].rule == RuleId::DEFINITION_BODY
                        {
                            probe_b = after_blanks;
                        } else {
                            break;
                        }
                    }
                    if children[probe_b].rule != RuleId::DEFINITION_BODY {
                        break;
                    }
                    let body_blocks = if let Some(mut body_node) = children[probe_b].node.take() {
                        match &mut body_node.kind {
                            Kind::Callout { content, .. } => core::mem::take(content),
                            _ => Vec::new(),
                        }
                    } else {
                        Vec::new()
                    };
                    if let Some(b_end) = children[probe_b].def_body_lead_end {
                        def_end = def_end.max(b_end);
                    }
                    bodies.push(body_blocks);
                    probe_b += 1;
                }
                definitions.push(Node::new(
                    Kind::Definition {
                        term: term_inlines,
                        bodies,
                        compact,
                    },
                    Bounds::new(term_start, def_end.max(term_start)),
                ));
                scan = probe_b;
                let mut next_term = scan;
                while next_term < children.len() && children[next_term].rule == RuleId::BLANK_LINE {
                    next_term += 1;
                }
                if next_term < children.len() && children[next_term].rule == RuleId::DEFINITION_TERM
                {
                    let mut check_body = next_term + 1;
                    while check_body < children.len()
                        && children[check_body].rule == RuleId::BLANK_LINE
                    {
                        check_body += 1;
                    }
                    if check_body < children.len()
                        && children[check_body].rule == RuleId::DEFINITION_BODY
                    {
                        scan = next_term;
                        continue;
                    }
                }
                break;
            }

            if !definitions.is_empty() {
                if seen_blank_after_open {
                    inner_loose = true;
                }
                let dl_start = definitions.first().map_or(0, Node::start);
                let dl_end = definitions.last().map_or(dl_start, Node::end);
                out.push(Node::new(
                    Kind::DefinitionList { definitions },
                    Bounds::new(dl_start, dl_end.max(dl_start)),
                ));
                tail_blank = false;
                last_blank_no_eol = children[scan - 1].tail_blank_end;
                out_had_tail_blank = false;
                can_extend_blank_tail = true;
                idx = scan;
                continue;
            }
        }

        if cur_rule == RuleId::LIST_ITEM {
            if seen_blank_after_open {
                inner_loose = true;
            }
            let marker = (children[idx].state.flag >> 8) as u8;
            let first_state = children[idx].state;
            let mut items: Vec<Node> = Vec::new();
            let mut loose = false;
            let mut scan = idx;
            let mut blank_between = false;
            let mut last_item_was_void = false;

            while scan < children.len() {
                if children[scan].rule == RuleId::BLANK_LINE {
                    let mut look = scan;
                    while look < children.len() && children[look].rule == RuleId::BLANK_LINE {
                        look += 1;
                    }
                    if look < children.len()
                        && children[look].rule == RuleId::LIST_ITEM
                        && ((children[look].state.flag >> 8) as u8) == marker
                    {
                        blank_between = true;
                        let last_b_no_eol = strip_line_end(store, children[look - 1].raw_bounds);
                        if !last_item_was_void {
                            if let Some(prev_item) = items.last_mut() {
                                prev_item.span.end = prev_item.span.end.max(last_b_no_eol);
                            }
                        }
                        scan = look;
                        continue;
                    }
                    break;
                }
                if children[scan].rule != RuleId::LIST_ITEM
                    || ((children[scan].state.flag >> 8) as u8) != marker
                {
                    break;
                }
                if blank_between {
                    loose = true;
                    blank_between = false;
                }
                if children[scan].item_has_inner_loose {
                    loose = true;
                }
                let has_tail_blank = children[scan].item_has_tail_blank;
                let void_cols_opt = children[scan].item_void_content_cols;
                last_item_was_void = void_cols_opt.is_some();
                if let Some(mut item_node) = children[scan].node.take() {
                    if let Some(need_cols) = void_cols_opt {
                        let void_limit = seq_limit.max(item_node.span.end).min(doc_len);
                        if let Some(vt_end) = compute_vacant_item_void_tail(
                            store,
                            item_node.span.end,
                            void_limit,
                            need_cols,
                        ) {
                            item_node.span.end = item_node.span.end.max(vt_end);
                        }
                    }
                    items.push(item_node);
                }
                scan += 1;
                if has_tail_blank {
                    let mut look = scan;
                    while look < children.len() && children[look].rule == RuleId::BLANK_LINE {
                        look += 1;
                    }
                    if look < children.len()
                        && children[look].rule == RuleId::LIST_ITEM
                        && ((children[look].state.flag >> 8) as u8) == marker
                    {
                        loose = true;
                    }
                }
            }

            let (flavor, start_val, delim) = if matches!(marker, b'.' | b')') {
                (
                    Flavor::Ordered,
                    Some(u64::from(first_state.word_b)),
                    Some(if marker == b')' {
                        Delimiter::Parenthesis
                    } else {
                        Delimiter::Period
                    }),
                )
            } else {
                (Flavor::Bullet, None, None)
            };
            let list_start = items
                .first()
                .map_or(children[idx].raw_bounds.start, Node::start);
            let list_end = items.last().map_or(list_start, Node::end);
            out.push(Node::new(
                Kind::List {
                    flavor,
                    start: start_val,
                    delimiter: delim,
                    tight: !loose,
                    items,
                },
                Bounds::new(list_start, list_end.max(list_start)),
            ));
            let end_has_blank = children[scan - 1].item_has_tail_blank;
            if end_has_blank {
                seen_blank_after_open = true;
            }
            tail_blank = end_has_blank;
            last_blank_no_eol = children[scan - 1].tail_blank_end;
            out_had_tail_blank = false;
            can_extend_blank_tail = true;
            idx = scan;
            continue;
        }

        if seen_blank_after_open {
            inner_loose = true;
        }
        if let Some(node) = children[idx].node.take() {
            out.push(node);
            can_extend_blank_tail = true;
        }
        let end_has_blank = children[idx].item_has_tail_blank;
        if end_has_blank {
            seen_blank_after_open = true;
        }
        tail_blank = end_has_blank;
        last_blank_no_eol = children[idx].tail_blank_end;
        out_had_tail_blank = false;
        idx += 1;
    }

    BlockSeqOut {
        metadata,
        content: out,
        has_inner_loose: inner_loose,
        has_tail_blank: tail_blank,
        tail_blank_end: last_blank_no_eol,
    }
}

fn blank_line_before(store: &TextStore, at: usize) -> bool {
    let mut index = at;
    let mut quotes = 0usize;
    while index > 0 && !matches!(store.byte_at(index - 1), Some(b'\n' | b'\r')) {
        index -= 1;
        if store.byte_at(index) == Some(b'>') {
            quotes += 1;
        }
    }
    if index == 0 {
        return false;
    }
    index -= 1;
    if index > 0 && store.byte_at(index) == Some(b'\n') && store.byte_at(index - 1) == Some(b'\r') {
        index -= 1;
    }
    while index > 0 && !matches!(store.byte_at(index - 1), Some(b'\n' | b'\r')) {
        index -= 1;
        match store.byte_at(index) {
            Some(b' ' | b'\t' | b'\r') => {}
            Some(b'>') if quotes > 0 => quotes -= 1,
            _ => return false,
        }
    }
    true
}

fn compute_vacant_item_void_tail(
    store: &TextStore,
    item_first_no_eol: usize,
    doc_len: usize,
    need_cols: usize,
) -> Option<usize> {
    let mut pos = store.next_line_end(item_first_no_eol).min(doc_len);
    if pos <= item_first_no_eol || pos >= doc_len {
        return None;
    }
    let mut found = None;
    while pos < doc_len {
        let next_end = store.next_line_end(pos).min(doc_len);
        let no_eol = strip_line_end(store, Bounds::new(pos, next_end));
        if skip_spaces_tabs_in(store, pos, no_eol) != no_eol {
            break;
        }
        if no_eol > pos {
            let (cols, _) = super::run::scan_indent(store.cursor_in(Bounds::new(pos, no_eol)), 1);
            if found.is_none() && cols < need_cols {
                break;
            }
            if cols >= need_cols || found.is_some() {
                found = Some(no_eol);
            }
        } else if found.is_some() {
            found = Some(pos);
        } else {
            break;
        }
        if next_end <= pos {
            break;
        }
        pos = next_end;
    }
    found
}
