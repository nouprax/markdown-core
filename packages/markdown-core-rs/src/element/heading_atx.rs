//! Isolated `L3` ATX heading (`# ... ###### {attrs}`) element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{ElemState, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK};
use crate::kernel::probe::{
    attach_attrs_to_node, BlockHooks, BlockProbe, BuiltChild, ByteMask, CommandHooks, ElementSpec,
    FlowKind, LowerView, ProbeOutcome, SemanticHooks, SliceResume, SliceStepOut,
};
use crate::text::TextStore;
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    scan_indent_at, skip_spaces_tabs, strip_line_end, trim_end_spaces_tabs, LinePos,
};

#[allow(clippy::cast_possible_truncation)]
fn shell_of(_view: &LowerView<'_>, state: ElemState, _sealed: bool) -> (Kind, u32, bool) {
    (
        Kind::Heading {
            level: (state.flag as u8).clamp(1, 6),
            content: Vec::new(),
        },
        0,
        true,
    )
}

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::HEADING_ATX,
    name: "heading_atx",
    phase: Phase::FlowLeaf,
    feature: None,
    starts: ByteMask::of(b"\t #"),
    before: &[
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
    requires: &[],
    block: Some(BlockHooks {
        step_slice: Some(step_slice),
        find_tail_start: Some(find_tail_close_start),
        shell_of: Some(shell_of),
        peels_inline_tail: true,
        ..BlockHooks::simple(open, None)
    }),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_block),
        command: Some(CommandHooks::PREFIX_ATOM),
        ..SemanticHooks::block(lower)
    },
};

fn find_tail_close_start(store: &TextStore, from: usize, end: usize) -> Option<usize> {
    let trim_e = trim_end_spaces_tabs(store, from, end);
    let mut hash_s = trim_e;
    while hash_s > from && store.byte_at(hash_s - 1) == Some(b'#') {
        hash_s -= 1;
    }
    if hash_s < trim_e && hash_s > 0 && matches!(store.byte_at(hash_s - 1), Some(b' ' | b'\t')) {
        return Some(trim_end_spaces_tabs(store, from, hash_s));
    }
    None
}

#[allow(clippy::cast_possible_truncation)]
fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent >= TAB_SIZE || probe.store.byte_at(nb.pos) != Some(b'#') {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 1).min(probe.line_bounds.end),
        });
    }

    let mut cur = probe.store.cursor_in(Bounds::new(nb.pos, line_no_eol));
    let mut level = 0usize;
    while cur.peek() == Some(b'#') && level <= 6 {
        level += 1;
        cur.step(1);
    }
    if !(1..=6).contains(&level) || !matches!(cur.peek(), None | Some(b' ' | b'\t')) {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (cur.pos() + 1).min(probe.line_bounds.end),
        });
    }
    let open_end = cur.pos();

    if from < nb.pos {
        probe.emit_leaf(
            Bounds::new(from, nb.pos),
            RecTag::SPACE,
            0,
            RuleId::HEADING_ATX.0,
        );
    }

    let state = ElemState {
        rule: RuleId::HEADING_ATX,
        flag: level as u16,
        word_a: 0,
        word_b: 0,
        aux: NONE_LINK,
    };

    let after_open = skip_spaces_tabs(probe.store, open_end, line_no_eol);
    if let Some(cut_at) = probe.pick_slice_cut(after_open, line_no_eol, true, RuleId::HEADING_ATX) {
        probe.emit_delimiter(
            Bounds::new(nb.pos, open_end),
            MarkRole::Open,
            MarkState::Paired,
            RuleId::HEADING_ATX,
        );
        probe.emit_linked_host(Bounds::new(after_open, cut_at), 0, None, (false, true));
        return ProbeOutcome::ClaimSlice {
            cut_at,
            read_to: cut_at,
            state,
            flow: FlowKind::OneLine,
            resume: SliceResume::inline(state),
            leaf_kept: Some((state, FlowKind::OneLine)),
            enter_folded: None,
            closed_cells: 0,
            row_fresh: false,
        };
    }

    let peeled = probe.peel_tail_inline_attrs(after_open, line_no_eol, true);
    let mut text_end = peeled.as_ref().map_or_else(
        || trim_end_spaces_tabs(probe.store, after_open, line_no_eol),
        |(te, _)| *te,
    );

    let pre_close_end = text_end;
    let mut close_hash_start = text_end;
    while close_hash_start > after_open && probe.store.byte_at(close_hash_start - 1) == Some(b'#') {
        close_hash_start -= 1;
    }
    let mut close_seq: Option<Bounds> = None;
    if close_hash_start < text_end {
        if close_hash_start == after_open {
            close_seq = Some(Bounds::new(close_hash_start, pre_close_end));
            text_end = after_open;
        } else if matches!(
            probe.store.byte_at(close_hash_start - 1),
            Some(b' ' | b'\t')
        ) {
            close_seq = Some(Bounds::new(close_hash_start, pre_close_end));
            text_end = trim_end_spaces_tabs(probe.store, after_open, close_hash_start);
        }
    }

    probe.emit_delimiter(
        Bounds::new(nb.pos, open_end),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::HEADING_ATX,
    );
    if after_open < text_end {
        probe.emit_host(Bounds::new(after_open, text_end), 0, None);
    }
    if let Some(cs) = close_seq {
        probe.emit_delimiter(cs, MarkRole::Close, MarkState::Paired, RuleId::HEADING_ATX);
    }
    if let Some((_, attr_sink)) = peeled {
        probe.emit_claim_sink(attr_sink, false);
    }

    ProbeOutcome::Claim {
        next_pos: line_no_eol,
        read_to: probe.line_bounds.end,
        state,
        flow: FlowKind::OneLine,
    }
}

fn step_slice(probe: &mut BlockProbe<'_, '_>, resume: SliceResume) -> SliceStepOut {
    let state = resume.state.unwrap_or(ElemState {
        rule: RuleId::HEADING_ATX,
        flag: 1,
        ..ElemState::default()
    });
    let from = probe.cursor.pos();
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    if let Some(cut_at) = probe.pick_slice_cut(from, line_no_eol, true, RuleId::HEADING_ATX) {
        probe.emit_linked_host(Bounds::new(from, cut_at), 0, None, (true, true));
        return SliceStepOut {
            slice_end: cut_at,
            read_to: cut_at,
            resume: SliceResume::inline(state),
            leaf_after: Some((state, FlowKind::OneLine)),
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

    let peeled = probe.peel_tail_inline_attrs(from, line_no_eol, true);
    let mut text_end = peeled.as_ref().map_or_else(
        || trim_end_spaces_tabs(probe.store, from, line_no_eol),
        |(te, _)| *te,
    );
    let pre_close_end = text_end;
    let mut close_hash_start = text_end;
    while close_hash_start > from && probe.store.byte_at(close_hash_start - 1) == Some(b'#') {
        close_hash_start -= 1;
    }
    let mut close_seq: Option<Bounds> = None;
    if close_hash_start < text_end
        && close_hash_start > 0
        && matches!(
            probe.store.byte_at(close_hash_start - 1),
            Some(b' ' | b'\t')
        )
    {
        close_seq = Some(Bounds::new(close_hash_start, pre_close_end));
        text_end = trim_end_spaces_tabs(probe.store, from, close_hash_start);
    }

    probe.emit_linked_host(
        Bounds::new(from, text_end.max(from)),
        0,
        None,
        (true, false),
    );
    if let Some(cs) = close_seq {
        probe.emit_delimiter(cs, MarkRole::Close, MarkState::Paired, RuleId::HEADING_ATX);
    }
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
        is_header: false,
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
    let content = view.assemble_inlines(children, true);
    let level = u8::try_from(state.flag).unwrap_or(1).clamp(1, 6);
    let span = view.leaf_span(view.lead_start, view.raw_bounds.end);
    let mut node = Node::new(Kind::Heading { level, content }, span);
    attach_attrs_to_node(&mut node, block_anc, block_attrs);
    BuiltChild::block_node(RuleId::HEADING_ATX, state, view.raw_bounds, node)
}

#[allow(clippy::cast_possible_truncation)]
fn lower(_view: &LowerView<'_>, state: ElemState, children: Vec<Node>) -> Kind {
    Kind::Heading {
        level: (state.flag as u8).clamp(1, 6),
        content: children,
    }
}
