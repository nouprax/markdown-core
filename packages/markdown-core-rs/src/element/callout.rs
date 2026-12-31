//! Isolated `L3` callout header (`> [!NOTE]+ Title {attrs}`) element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId};
use crate::kernel::probe::{
    BlockHooks, BlockPeerKind, BlockProbe, BlockSidecar, BuiltChild, ByteMask, ElemRole,
    ElementSpec, FlowKind, LowerView, ProbeOutcome, SemanticHooks, SliceResume, SliceStepOut,
};
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{skip_spaces_tabs, strip_line_end, trim_end_spaces_tabs};

const fn peer_kind(_: ElemState) -> BlockPeerKind {
    BlockPeerKind::Header
}

fn shell_of(view: &LowerView<'_>, state: ElemState, _sealed: bool) -> (Kind, u32, bool) {
    let variant = view.aux_text(state.aux).map(str::to_string);
    let collapsed = match state.flag & 0x3 {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    };
    (
        Kind::Callout {
            variant,
            collapsed,
            title: None,
            content: Vec::new(),
        },
        1,
        true,
    )
}

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::CALLOUT_HEADER,
    name: "callout_header",
    phase: Phase::FlowLeaf,
    feature: Some(Feature::Callouts),
    starts: ByteMask::of(b"\t ["),
    before: &[
        RuleId::FORMULA_FLOW,
        RuleId::RAW_FLOW,
        RuleId::HTML_FLOW,
        RuleId::HEADING_ATX,
        RuleId::HEADING_SETEXT,
        RuleId::THEMATIC_BREAK,
        RuleId::DIRECTIVE_LEAF,
        RuleId::COMMENT_FLOW,
        RuleId::BLOCK_IDENTIFIER,
        RuleId::DEFINITION_TERM,
        RuleId::TABLE,
        RuleId::PARAGRAPH,
    ],
    after: &[],
    requires: &[RuleId::BLOCK_QUOTE],
    block: Some(BlockHooks {
        step_slice: Some(step_slice),
        peer_kind,
        shell_of: Some(shell_of),
        can_interrupt_prose: false,
        peels_inline_tail: true,
        ..BlockHooks::simple(open, None)
    }),
    inline: None,
    semantic: SemanticHooks {
        role: ElemRole::BlockSidecar,
        lower_block: Some(lower_block),
        ..SemanticHooks::block(lower)
    },
};

const fn is_variant_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let from = probe.cursor.pos();
    if !probe.pierced
        || probe
            .containers
            .last()
            .is_none_or(|c| c.rule != RuleId::BLOCK_QUOTE)
    {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (from + 1).min(probe.line_bounds.end),
        });
    }

    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let mut pos = from;
    let mut spaces = usize::from(probe.virt_spaces);
    while pos < line_no_eol && spaces < TAB_SIZE && probe.store.byte_at(pos) == Some(b' ') {
        spaces += 1;
        pos += 1;
    }
    if spaces >= TAB_SIZE
        || pos + 3 > line_no_eol
        || probe.store.byte_at(pos) != Some(b'[')
        || probe.store.byte_at(pos + 1) != Some(b'!')
    {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (pos + 2).min(probe.line_bounds.end),
        });
    }

    let open_pos = pos;
    let var_start = pos + 2;
    let mut var_end = var_start;
    while var_end < line_no_eol && probe.store.byte_at(var_end).is_some_and(is_variant_byte) {
        var_end += 1;
    }
    if var_end == var_start || probe.store.byte_at(var_end) != Some(b']') {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (var_end + 1).min(probe.line_bounds.end),
        });
    }
    let close_ket_end = var_end + 1;
    pos = close_ket_end;

    let mut fold_code = 0u16;
    if let Some(fold @ (b'+' | b'-')) = probe.store.byte_at(pos) {
        fold_code = if fold == b'+' { 1 } else { 2 };
        pos += 1;
    }
    let marker_end = pos;

    if pos < line_no_eol && !matches!(probe.store.byte_at(pos), Some(b' ' | b'\t')) {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.line_bounds.end),
        });
    }

    let variant_str = probe.store.slice_str(Bounds::new(var_start, var_end));
    let var_slot = probe.push_text(variant_str);

    if from < open_pos {
        probe.emit_leaf(
            Bounds::new(from, open_pos),
            RecTag::SPACE,
            0,
            RuleId::CALLOUT_HEADER.0,
        );
    }
    probe.emit_delimiter(
        Bounds::new(open_pos, var_start),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::CALLOUT_HEADER,
    );
    probe.emit_leaf(
        Bounds::new(var_start, var_end),
        RecTag::CONTENT,
        0,
        RuleId::CALLOUT_HEADER.0,
    );
    probe.emit_delimiter(
        Bounds::new(var_end, close_ket_end),
        MarkRole::Close,
        MarkState::Paired,
        RuleId::CALLOUT_HEADER,
    );
    if close_ket_end < marker_end {
        probe.emit_delimiter(
            Bounds::new(close_ket_end, marker_end),
            MarkRole::Open,
            MarkState::Paired,
            RuleId::CALLOUT_HEADER,
        );
    }

    let title_start = skip_spaces_tabs(probe.store, marker_end, line_no_eol);
    if let Some(cut_at) =
        probe.pick_slice_cut(title_start, line_no_eol, true, RuleId::CALLOUT_HEADER)
    {
        let state = ElemState {
            rule: RuleId::CALLOUT_HEADER,
            flag: fold_code | (1 << 2),
            word_a: 0,
            word_b: 0,
            aux: var_slot,
        };
        probe.emit_linked_host(Bounds::new(title_start, cut_at), 0, None, (false, true));
        return ProbeOutcome::ClaimSlice {
            cut_at,
            read_to: cut_at,
            state,
            flow: FlowKind::ContainerHeader,
            resume: SliceResume::inline(state),
            leaf_kept: Some((state, FlowKind::ContainerHeader)),
            enter_folded: None,
            closed_cells: 0,
            row_fresh: false,
        };
    }

    let peeled = probe.peel_tail_inline_attrs(title_start, line_no_eol, true);
    let host_end = peeled.as_ref().map_or(line_no_eol, |(te, _)| *te);
    let trimmed_end = trim_end_spaces_tabs(probe.store, title_start, host_end);

    let has_title = title_start < trimmed_end;
    if has_title {
        probe.emit_host(Bounds::new(title_start, host_end), 0, None);
    }
    if let Some((_, attr_sink)) = peeled {
        probe.emit_claim_sink(attr_sink, false);
    }

    ProbeOutcome::Claim {
        next_pos: line_no_eol,
        read_to: probe.line_bounds.end,
        state: ElemState {
            rule: RuleId::CALLOUT_HEADER,
            flag: fold_code | (u16::from(has_title) << 2),
            word_a: 0,
            word_b: 0,
            aux: var_slot,
        },
        flow: FlowKind::ContainerHeader,
    }
}

fn step_slice(probe: &mut BlockProbe<'_, '_>, resume: SliceResume) -> SliceStepOut {
    let state = resume.state.unwrap_or(ElemState {
        rule: RuleId::CALLOUT_HEADER,
        flag: 1 << 2,
        ..ElemState::default()
    });
    let from = probe.cursor.pos();
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    if let Some(cut_at) = probe.pick_slice_cut(from, line_no_eol, true, RuleId::CALLOUT_HEADER) {
        probe.emit_linked_host(Bounds::new(from, cut_at), 0, None, (true, true));
        return SliceStepOut {
            slice_end: cut_at,
            read_to: cut_at,
            resume: SliceResume::inline(state),
            leaf_after: Some((state, FlowKind::ContainerHeader)),
            enter_frame: None,
            exit_frame: None,
            exit_sub_frame: None,
            record_peer: None,
            is_header: true,
            check_prose_after: false,
            closed_cells: 0,
            row_fresh: false,
        };
    }

    let peeled = probe.peel_tail_inline_attrs(from, line_no_eol, true);
    let host_end = peeled.as_ref().map_or_else(
        || trim_end_spaces_tabs(probe.store, from, line_no_eol),
        |(te, _)| *te,
    );
    probe.emit_linked_host(
        Bounds::new(from, host_end.max(from)),
        0,
        None,
        (true, false),
    );
    if let Some((_, attr_sink)) = peeled {
        probe.emit_claim_sink(attr_sink, false);
    }

    SliceStepOut {
        slice_end: probe.line_bounds.end,
        read_to: probe.line_bounds.end,
        resume: SliceResume::LINE_START,
        leaf_after: None,
        enter_frame: None,
        exit_frame: Some((line_no_eol, state, false)),
        exit_sub_frame: None,
        record_peer: Some(state),
        is_header: true,
        check_prose_after: false,
        closed_cells: 0,
        row_fresh: false,
    }
}

fn lower_block(
    view: &LowerView<'_>,
    state: ElemState,
    children: Vec<BuiltChild>,
    block_anc: Option<String>,
    block_attrs: Attributes,
) -> BuiltChild {
    let has_title = (state.flag & 4) != 0;
    let title_nodes = if has_title {
        let title_leaves: Vec<_> = view
            .leaves
            .iter()
            .filter(|l| !(l.tag == RecTag::CONTENT && l.rule_or_depth == RuleId::CALLOUT_HEADER.0))
            .cloned()
            .collect();
        view.assemble_inline_slice_from(&title_leaves, children)
    } else {
        Vec::new()
    };
    let variant = view.aux_text(state.aux).map(str::to_string);
    let collapsed = match state.flag & 0x3 {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    };
    let title = (!title_nodes.is_empty()).then_some(title_nodes);
    BuiltChild::sidecar(
        RuleId::CALLOUT_HEADER,
        ElemRole::BlockSidecar,
        state,
        view.raw_bounds,
        BlockSidecar::ContainerHeader {
            variant,
            collapsed,
            title,
            anchor: block_anc,
            attrs: block_attrs,
        },
    )
}

fn lower(view: &LowerView<'_>, state: ElemState, children: Vec<Node>) -> Kind {
    let variant = view.aux_text(state.aux).map(str::to_string);
    let collapsed = match state.flag & 0x3 {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    };
    let has_title = (state.flag & (1 << 2)) != 0;
    Kind::Callout {
        variant,
        collapsed,
        title: has_title.then_some(children),
        content: Vec::new(),
    }
}
