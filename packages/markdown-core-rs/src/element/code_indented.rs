//! Isolated `L3` indented code block (`4+` columns) element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{ElemState, Miss, Phase, RecTag, RuleId, NONE_LINK};
use crate::kernel::probe::{
    BlockHooks, BlockPeerKind, BlockProbe, BuiltChild, ByteMask, ContOutcome, ElementSpec,
    FlowKind, LowerView, ProbeOutcome, SemanticHooks, SliceResume, SliceStepOut,
    INDENTED_CODE_BLANK,
};
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{consume_indent_cols, is_blank_range, strip_line_end, LinePos};

const fn peer_kind(_: ElemState) -> BlockPeerKind {
    BlockPeerKind::RawLines {
        fenced: false,
        closed: true,
        closer_mask: 0,
    }
}

fn shell_of(_view: &LowerView<'_>, _state: ElemState, _sealed: bool) -> (Kind, u32, bool) {
    (
        Kind::CodeBlock {
            info: None,
            language: None,
            literal: String::new(),
            fenced: false,
            closed: true,
        },
        0,
        true,
    )
}

fn piece_literal(
    view: &LowerView<'_>,
    _state: ElemState,
    has_code_after: bool,
) -> Option<(Bounds, String)> {
    let has_ink = view
        .leaves
        .iter()
        .any(|l| l.tag == RecTag::CONTENT && l.flag == 0);
    if !has_code_after && !has_ink {
        return None;
    }
    if view.omit_text_data {
        return Some((view.bounds, String::new()));
    }
    let literal = if has_code_after {
        let mut out = String::new();
        let mut ended = false;
        for leaf in view.leaves {
            if leaf.tag == RecTag::CONTENT {
                if let Some(ref dec) = leaf.text {
                    out.push_str(dec);
                } else {
                    out.push_str(&view.text.slice_str(leaf.bounds));
                }
                ended = false;
            } else if leaf.tag == RecTag::SPACE && (leaf.flag == 1 || leaf.flag == 3) {
                out.push('\n');
                ended = true;
            }
        }
        if !ended && view.at_frame_end {
            out.push('\n');
        }
        out
    } else {
        view.indented_code_literal()
    };
    Some((view.bounds, literal))
}

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::CODE_INDENTED,
    name: "code_indented",
    phase: Phase::FlowLeaf,
    feature: None,
    starts: ByteMask::of(b"\t "),
    before: &[
        RuleId::CALLOUT_HEADER,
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
    requires: &[],
    block: Some(BlockHooks {
        step_slice: Some(step_slice),
        peer_kind,
        shell_of: Some(shell_of),
        piece_literal: Some(piece_literal),
        can_interrupt_prose: false,
        absorbs_tail_blank: true,
        ..BlockHooks::simple(open, Some(cont))
    }),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_block),
        ..SemanticHooks::block(lower)
    },
};

const RAW_FLOW_KIND: FlowKind = FlowKind::RawLeaf {
    concrete: false,
    closer_mask: 0,
};

fn emit_indented_slice(
    probe: &mut BlockProbe<'_, '_>,
    from: usize,
    next_lp: LinePos,
    cut_at: usize,
) {
    if next_lp.virt_spaces > 0 {
        let mut s = " ".repeat(usize::from(next_lp.virt_spaces));
        if next_lp.pos < cut_at {
            s.push_str(&probe.store.slice_str(Bounds::new(next_lp.pos, cut_at)));
        }
        let span_start = next_lp.pos.saturating_sub(1).max(from);
        probe.emit_decoded(
            Bounds::new(span_start, cut_at.max(span_start)),
            s,
            false,
            RuleId::CODE_INDENTED,
        );
    } else if next_lp.pos < cut_at {
        probe.emit_leaf(
            Bounds::new(next_lp.pos, cut_at),
            RecTag::CONTENT,
            0,
            RuleId::CODE_INDENTED.0,
        );
    }
}

fn emit_indented_chunk(
    probe: &mut BlockProbe<'_, '_>,
    from: usize,
    next_lp: LinePos,
    line_no_eol: usize,
    line_end: usize,
    is_blank: bool,
) {
    if next_lp.virt_spaces > 0 {
        let mut s = " ".repeat(usize::from(next_lp.virt_spaces));
        if next_lp.pos < line_no_eol {
            s.push_str(&probe.store.slice_str(Bounds::new(next_lp.pos, line_no_eol)));
        }
        let span_start = next_lp.pos.saturating_sub(1).max(from);
        let slot = probe.push_text(s);
        probe
            .sink
            .events
            .push(crate::kernel::probe::DraftEvent::Leaf {
                bounds: Bounds::new(span_start, line_no_eol.max(span_start)),
                tag: RecTag::CONTENT,
                flag: if is_blank { 2 } else { 0 },
                rule_or_depth: RuleId::CODE_INDENTED.0,
                text_slot: slot,
            });
    } else if next_lp.pos < line_no_eol {
        probe.emit_leaf(
            Bounds::new(next_lp.pos, line_no_eol),
            RecTag::CONTENT,
            if is_blank { 2 } else { 0 },
            RuleId::CODE_INDENTED.0,
        );
    }
    if line_no_eol < line_end {
        probe.emit_leaf(
            Bounds::new(line_no_eol, line_end),
            RecTag::SPACE,
            1,
            RuleId::CODE_INDENTED.0,
        );
    }
}

#[allow(clippy::cast_possible_truncation)]
fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    if probe.prose_open
        || probe.indent_cols < TAB_SIZE
        || is_blank_range(probe.store, from, line_no_eol)
    {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (from + 4).min(probe.line_bounds.end),
        });
    }
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);
    let Some((_, next_lp)) =
        consume_indent_cols(probe.store, line_no_eol, start_lp, TAB_SIZE, TAB_SIZE)
    else {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (from + 4).min(probe.line_bounds.end),
        });
    };
    let first_code_byte = if next_lp.virt_spaces > 0 {
        next_lp.pos.saturating_sub(1).max(from)
    } else {
        next_lp.pos
    };
    if from < first_code_byte {
        probe.emit_leaf(
            Bounds::new(from, first_code_byte),
            RecTag::SPACE,
            0,
            RuleId::CODE_INDENTED.0,
        );
    }
    let state = ElemState {
        rule: RuleId::CODE_INDENTED,
        flag: 0,
        word_a: (first_code_byte - from) as u32,
        word_b: 0,
        aux: NONE_LINK,
    };
    if let Some(cut_at) =
        probe.pick_slice_cut(first_code_byte, line_no_eol, false, RuleId::CODE_INDENTED)
    {
        emit_indented_slice(probe, from, next_lp, cut_at);
        return ProbeOutcome::ClaimSlice {
            cut_at,
            read_to: cut_at,
            state,
            flow: RAW_FLOW_KIND,
            resume: SliceResume::raw_line(state),
            leaf_kept: Some((state, RAW_FLOW_KIND)),
            enter_folded: None,
            closed_cells: 0,
            row_fresh: false,
        };
    }
    emit_indented_chunk(
        probe,
        from,
        next_lp,
        line_no_eol,
        probe.line_bounds.end,
        false,
    );

    ProbeOutcome::Claim {
        next_pos: probe.line_bounds.end,
        read_to: probe.line_bounds.end,
        state,
        flow: RAW_FLOW_KIND,
    }
}

#[allow(clippy::cast_possible_truncation)]
fn cont(probe: &mut BlockProbe<'_, '_>, state: ElemState) -> ContOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);

    if is_blank_range(probe.store, from, line_no_eol) {
        let (cols, next_lp) = consume_indent_cols(probe.store, line_no_eol, start_lp, 0, TAB_SIZE)
            .unwrap_or((0, start_lp));
        let space_mark = if cols >= TAB_SIZE {
            INDENTED_CODE_BLANK
        } else {
            0
        };
        let cut = if next_lp.virt_spaces > 0 {
            next_lp.pos.saturating_sub(1).max(from)
        } else {
            next_lp.pos
        };
        if from < cut {
            probe.emit_leaf(
                Bounds::new(from, cut),
                RecTag::SPACE,
                space_mark,
                RuleId::CODE_INDENTED.0,
            );
        }
        emit_indented_chunk(
            probe,
            from,
            next_lp,
            line_no_eol,
            probe.line_bounds.end,
            true,
        );
        return ContOutcome::Continue {
            next_pos: probe.line_bounds.end,
            state,
        };
    }

    if probe.indent_cols < TAB_SIZE {
        return ContOutcome::End {
            read_to: (from + 4).min(probe.line_bounds.end),
        };
    }
    let Some((_, next_lp)) =
        consume_indent_cols(probe.store, line_no_eol, start_lp, TAB_SIZE, TAB_SIZE)
    else {
        return ContOutcome::End {
            read_to: (from + 4).min(probe.line_bounds.end),
        };
    };
    let cut = if next_lp.virt_spaces > 0 {
        next_lp.pos.saturating_sub(1).max(from)
    } else {
        next_lp.pos
    };
    if from < cut {
        probe.emit_leaf(
            Bounds::new(from, cut),
            RecTag::SPACE,
            0,
            RuleId::CODE_INDENTED.0,
        );
    }
    if let Some(cut_at) = probe.pick_slice_cut(cut, line_no_eol, false, RuleId::CODE_INDENTED) {
        emit_indented_slice(probe, from, next_lp, cut_at);
        return ContOutcome::ContinueSlice {
            cut_at,
            read_to: cut_at,
            state,
            resume: SliceResume::raw_line(state),
            leaf_kept: Some((state, RAW_FLOW_KIND)),
            closed_cells: 0,
            row_fresh: false,
        };
    }
    emit_indented_chunk(
        probe,
        from,
        next_lp,
        line_no_eol,
        probe.line_bounds.end,
        false,
    );
    ContOutcome::Continue {
        next_pos: probe.line_bounds.end,
        state,
    }
}

fn step_slice(probe: &mut BlockProbe<'_, '_>, resume: SliceResume) -> SliceStepOut {
    let state = resume.state.unwrap_or(ElemState {
        rule: RuleId::CODE_INDENTED,
        ..ElemState::default()
    });
    let from = probe.cursor.pos();
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    if let Some(cut_at) = probe.pick_slice_cut(from, line_no_eol, false, RuleId::CODE_INDENTED) {
        if from < cut_at {
            probe.emit_leaf(
                Bounds::new(from, cut_at),
                RecTag::CONTENT,
                0,
                RuleId::CODE_INDENTED.0,
            );
        }
        return SliceStepOut {
            slice_end: cut_at,
            read_to: cut_at,
            resume: SliceResume::raw_line(state),
            leaf_after: Some((state, RAW_FLOW_KIND)),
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
    if from < line_no_eol {
        probe.emit_leaf(
            Bounds::new(from, line_no_eol),
            RecTag::CONTENT,
            0,
            RuleId::CODE_INDENTED.0,
        );
    }
    if line_no_eol < probe.line_bounds.end {
        probe.emit_leaf(
            Bounds::new(line_no_eol, probe.line_bounds.end),
            RecTag::SPACE,
            1,
            RuleId::CODE_INDENTED.0,
        );
    }
    SliceStepOut {
        slice_end: probe.line_bounds.end,
        read_to: probe.line_bounds.end,
        resume: SliceResume::LINE_START,
        leaf_after: Some((state, RAW_FLOW_KIND)),
        enter_frame: None,
        exit_frame: None,
        exit_sub_frame: None,
        record_peer: None,
        is_header: false,
        check_prose_after: false,
        closed_cells: 0,
        row_fresh: false,
    }
}

fn lower_block(
    view: &LowerView<'_>,
    state: ElemState,
    _children: Vec<BuiltChild>,
    _block_anc: Option<String>,
    _block_attrs: Attributes,
) -> BuiltChild {
    let raw_bounds = view.raw_bounds;
    let doc_len = view.doc_len;
    let literal = view.indented_code_literal();
    let first_code_start = (raw_bounds.start + state.word_a as usize).min(raw_bounds.end);
    let code_end = if raw_bounds.end == doc_len {
        strip_line_end(view.text, raw_bounds)
    } else {
        raw_bounds.end
    }
    .max(first_code_start);
    let code_no_eol = view
        .leaves
        .iter()
        .rev()
        .find(|l| l.tag == RecTag::CONTENT && l.flag == 0)
        .map_or(first_code_start, |l| l.bounds.end)
        .max(raw_bounds.start)
        .min(raw_bounds.end);
    let committed_no_eol = view
        .leaves
        .iter()
        .rev()
        .find(|l| {
            l.tag == RecTag::CONTENT
                || (l.tag == RecTag::SPACE && (l.flag & INDENTED_CODE_BLANK) != 0)
        })
        .map_or(first_code_start, |l| l.bounds.end)
        .max(raw_bounds.start)
        .min(raw_bounds.end);
    let committed_line_end = view.text.next_line_end(committed_no_eol).min(doc_len);
    let last_leaf_end = view
        .leaves
        .last()
        .map_or(raw_bounds.end, |l| l.bounds.end.max(raw_bounds.end));
    let code_tail_blank = if committed_line_end < doc_len && last_leaf_end > committed_line_end {
        Some(strip_line_end(
            view.text,
            Bounds::new(committed_line_end, last_leaf_end),
        ))
    } else {
        None
    };
    let span = view.leaf_span(first_code_start, code_end);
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
    let mut built = BuiltChild::block_node(RuleId::CODE_INDENTED, state, raw_bounds, node);
    built.absorbs_tail_blank = true;
    built.untrimmed_content_end = Some(code_no_eol.max(span.start));
    built.has_tail_blank = code_tail_blank.is_some();
    built.tail_blank_end = code_tail_blank;
    built
}

fn lower(_view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    Kind::CodeBlock {
        info: None,
        language: None,
        literal: String::new(),
        fenced: false,
        closed: true,
    }
}
