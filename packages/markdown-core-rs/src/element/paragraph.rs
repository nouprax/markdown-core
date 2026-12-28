//! Isolated `L3` prose fallback paragraph element (`Phase::FlowLeaf`).

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{ElemState, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::probe::{
    attach_attrs_to_node, BlockGroupEnv, BlockHooks, BlockPeerKind, BlockProbe, BlockSeqState,
    BlockSidecar, BuiltChild, ByteMask, ElementSpec, FlowKind, LowerView, ProbeOutcome,
    SemanticHooks, SliceResume, SliceStepOut,
};
use crate::util::parts::{is_blank_range, strip_line_end};

const fn peer_kind(_: ElemState) -> BlockPeerKind {
    BlockPeerKind::ProseLines { closed: false }
}

fn shell_of(_view: &LowerView<'_>, _state: ElemState, _sealed: bool) -> (Kind, u32, bool) {
    (
        Kind::Paragraph {
            content: Vec::new(),
        },
        0,
        true,
    )
}

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::PARAGRAPH,
    name: "paragraph",
    phase: Phase::FlowLeaf,
    feature: None,
    starts: ByteMask::ALL,
    before: &[],
    after: &[],
    requires: &[],
    block: Some(BlockHooks {
        step_slice: Some(step_slice),
        peer_kind,
        shell_of: Some(shell_of),
        can_interrupt_prose: false,
        is_prose_fallback: true,
        ..BlockHooks::simple(open, None)
    }),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_block),
        group_blocks: Some(group_blocks),
        ..SemanticHooks::block(lower)
    },
};

fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let from = probe.cursor.pos();
    if is_blank_range(probe.store, from, probe.line_bounds.end) {
        return ProbeOutcome::Miss(Miss::Refused {
            at: probe.line_bounds.end,
        });
    }
    let state = ElemState {
        rule: RuleId::PARAGRAPH,
        flag: 0,
        word_a: 0,
        word_b: 0,
        aux: NONE_LINK,
    };
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    if let Some(cut_at) = probe.pick_slice_cut(from, line_no_eol, true, RuleId::PARAGRAPH) {
        probe.emit_linked_host(
            Bounds::new(from, cut_at),
            0,
            None,
            (probe.prior_prose_started, true),
        );
        return ProbeOutcome::ClaimSlice {
            cut_at,
            read_to: cut_at,
            state,
            flow: FlowKind::Prose,
            resume: SliceResume::inline(state),
            leaf_kept: Some((state, FlowKind::Prose)),
            enter_folded: None,
            closed_cells: 0,
            row_fresh: false,
        };
    }
    ProbeOutcome::Claim {
        next_pos: probe.line_bounds.end,
        read_to: probe.line_bounds.end,
        state,
        flow: FlowKind::Prose,
    }
}

fn step_slice(probe: &mut BlockProbe<'_, '_>, resume: SliceResume) -> SliceStepOut {
    let state = resume.state.unwrap_or(ElemState {
        rule: RuleId::PARAGRAPH,
        ..ElemState::default()
    });
    let from = probe.cursor.pos();
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    if let Some(cut_at) = probe.pick_slice_cut(from, line_no_eol, true, RuleId::PARAGRAPH) {
        probe.emit_linked_host(Bounds::new(from, cut_at), 0, None, (true, true));
        return SliceStepOut {
            slice_end: cut_at,
            read_to: cut_at,
            resume: SliceResume::inline(state),
            leaf_after: Some((state, FlowKind::Prose)),
            enter_frame: None,
            exit_frame: None,
            exit_sub_frame: None,
            record_peer: None,
            is_header: false,
            check_prose_after: false,
            closed_cells: 0,
            row_fresh: false,
        };
    }

    SliceStepOut {
        slice_end: probe.line_bounds.end,
        read_to: probe.line_bounds.end,
        resume: SliceResume::LINE_START,
        leaf_after: Some((state, FlowKind::Prose)),
        enter_frame: None,
        exit_frame: None,
        exit_sub_frame: None,
        record_peer: None,
        is_header: false,
        check_prose_after: true,
        closed_cells: 0,
        row_fresh: false,
    }
}

fn lower_block(
    view: &LowerView<'_>,
    state: ElemState,
    mut children: Vec<BuiltChild>,
    block_anc: Option<String>,
    block_attrs: Attributes,
) -> BuiltChild {
    let mut tail_id: Option<(Bounds, String)> = None;
    children.retain(|c| {
        if let Some(BlockSidecar::BlockId {
            ref id,
            token_bounds,
        }) = c.sidecar
        {
            tail_id = Some((token_bounds, id.clone()));
            false
        } else {
            true
        }
    });

    let mut content = view.assemble_inlines(children, true);
    let mut para_anchor = None;
    let mut peeled_id = None;
    if let Some((id_bounds, id_val)) = tail_id {
        peeled_id = Some((id_bounds, id_val.clone()));
        if content.is_empty() {
            let raw_tok = format!("#{id_val}#");
            content.push(Node::new(
                Kind::Text { literal: raw_tok },
                view.leaf_span(id_bounds.start, id_bounds.end),
            ));
        } else {
            para_anchor = Some(id_val);
        }
    }

    let span = view.leaf_span(view.lead_start, view.raw_bounds.end);
    let mut node = Node::new(Kind::Paragraph { content }, span);
    node.anchor = para_anchor;
    attach_attrs_to_node(&mut node, block_anc, block_attrs);

    let mut built = BuiltChild::block_node(RuleId::PARAGRAPH, state, view.raw_bounds, node);
    built.peeled_block_id = peeled_id;
    built
}

fn group_blocks(
    _env: &BlockGroupEnv<'_>,
    children: &mut [BuiltChild],
    idx: usize,
    state: &mut BlockSeqState<'_>,
) -> Option<usize> {
    if children[idx].rule != RuleId::PARAGRAPH || state.saw_first_non_blank {
        return None;
    }
    let matched_id = match (&state.item_first_line_hook, &children[idx].peeled_block_id) {
        (Some((open_line_end, _)), Some((id_bounds, id_val)))
            if id_bounds.start < *open_line_end =>
        {
            Some(id_val.clone())
        }
        _ => None,
    };
    let (Some(id_val), Some((_, ref mut item_anc))) = (matched_id, &mut state.item_first_line_hook)
    else {
        return None;
    };

    state.saw_first_non_blank = true;
    **item_anc = Some(id_val);
    if let Some(mut p_node) = children[idx].node.take() {
        if state.seen_blank_after_open {
            state.inner_loose = true;
        }
        if p_node.anchor.is_none() {
            if let Kind::Paragraph { ref mut content } = p_node.kind {
                content.clear();
            }
        }
        p_node.anchor = None;
        state.last_untrimmed_end = Some(p_node.span.end);
        state.out.push(p_node);
        let end_has_blank = children[idx].has_tail_blank;
        if end_has_blank {
            state.seen_blank_after_open = true;
        }
        state.tail_blank = end_has_blank;
        state.last_blank_no_eol = children[idx].tail_blank_end;
        state.out_had_tail_blank = false;
        state.can_extend_blank_tail = true;
        state.out_absorbs_tail_blank = false;
        state.out_accepts_block_id = false;
        return Some(idx + 1);
    }
    None
}

fn lower(_view: &LowerView<'_>, _state: ElemState, children: Vec<Node>) -> Kind {
    Kind::Paragraph { content: children }
}
