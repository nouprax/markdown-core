//! Isolated `L3` `CommonMark` HTML block (`1..=7`, plus HTML-comment lowering) element.

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{ElemState, Miss, Phase, RecTag, RuleId, NONE_LINK};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, ByteMask, ContOutcome, ElementSpec, FlowKind, LowerView, ProbeOutcome,
    SemanticHooks,
};
use crate::text::CloserMask;
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    html_flow_closes_on_line, is_blank_range, scan_html_flow_open, scan_indent_at, strip_line_end,
    HtmlFlowKind, LinePos,
};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::HTML_FLOW,
    name: "html_flow",
    phase: Phase::FlowLeaf,
    feature: None,
    starts: ByteMask::of(b"\t <"),
    before: &[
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
        open,
        cont: Some(cont),
    }),
    inline: None,
    semantic: SemanticHooks {
        lower,
        slots: &[],
        spell: None,
        command: None,
    },
};

fn emit_html_line(
    probe: &mut BlockProbe<'_, '_>,
    from: usize,
    virt_spaces: u8,
    line_no_eol: usize,
    emit_eol_to: Option<usize>,
) {
    if virt_spaces > 0 {
        let mut s = " ".repeat(usize::from(virt_spaces));
        if from < line_no_eol {
            s.push_str(&probe.store.slice_str(Bounds::new(from, line_no_eol)));
        }
        let span_start = from.saturating_sub(1);
        probe.emit_decoded(
            Bounds::new(span_start, line_no_eol.max(span_start)),
            s,
            false,
            RuleId::HTML_FLOW,
        );
    } else if from < line_no_eol {
        probe.emit_leaf(
            Bounds::new(from, line_no_eol),
            RecTag::CONTENT,
            0,
            RuleId::HTML_FLOW.0,
        );
    }
    if let Some(line_end) = emit_eol_to {
        if line_no_eol < line_end {
            probe.emit_leaf(
                Bounds::new(line_no_eol, line_end),
                RecTag::SPACE,
                3,
                RuleId::HTML_FLOW.0,
            );
        }
    }
}

fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent >= TAB_SIZE {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 1).min(probe.line_bounds.end),
        });
    }

    let Some((kind, closed_on_open)) =
        scan_html_flow_open(probe.store, nb.pos, line_no_eol, probe.prose_open)
    else {
        return ProbeOutcome::Miss(Miss::Refused { at: line_no_eol });
    };

    if closed_on_open {
        emit_html_line(probe, from, probe.virt_spaces, line_no_eol, None);
        return ProbeOutcome::Claim {
            next_pos: line_no_eol,
            read_to: probe.line_bounds.end,
            state: ElemState {
                rule: RuleId::HTML_FLOW,
                flag: 1,
                word_a: u32::from(kind.code()),
                word_b: 0,
                aux: NONE_LINK,
            },
            flow: FlowKind::OneLine,
        };
    }

    emit_html_line(
        probe,
        from,
        probe.virt_spaces,
        line_no_eol,
        Some(probe.line_bounds.end),
    );
    let closer_mask = match kind {
        HtmlFlowKind::BasicTag | HtmlFlowKind::CompleteTag => CloserMask::BLANK_LINE,
        HtmlFlowKind::RawTag => CloserMask::HTML_RAW_TAG_END,
        HtmlFlowKind::Comment => CloserMask::HTML_COMMENT_END,
        HtmlFlowKind::Instruction => CloserMask::HTML_PI_END,
        HtmlFlowKind::Declaration => CloserMask::HTML_DECL_END,
        HtmlFlowKind::Cdata => CloserMask::HTML_CDATA_END,
    };

    ProbeOutcome::Claim {
        next_pos: probe.line_bounds.end,
        read_to: probe.line_bounds.end,
        state: ElemState {
            rule: RuleId::HTML_FLOW,
            flag: 0,
            word_a: u32::from(kind.code()),
            word_b: 0,
            aux: NONE_LINK,
        },
        flow: FlowKind::RawLeaf {
            concrete: true,
            closer_mask,
        },
    }
}

#[allow(clippy::cast_possible_truncation)]
fn cont(probe: &mut BlockProbe<'_, '_>, mut state: ElemState) -> ContOutcome {
    state.flag &= !(1 << 3);
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    let Some(kind) = HtmlFlowKind::from_code(state.word_a as u8) else {
        return ContOutcome::End { read_to: from };
    };

    if kind.closes_on_blank() && is_blank_range(probe.store, from, line_no_eol) {
        return ContOutcome::End {
            read_to: probe.line_bounds.end,
        };
    }

    if html_flow_closes_on_line(probe.store, from, line_no_eol, kind) {
        state.flag |= 1;
        emit_html_line(probe, from, probe.virt_spaces, line_no_eol, None);
        return ContOutcome::Close {
            next_pos: line_no_eol,
            state,
        };
    }

    emit_html_line(
        probe,
        from,
        probe.virt_spaces,
        line_no_eol,
        Some(probe.line_bounds.end),
    );
    if probe.virt_spaces == 0 && from == line_no_eol && line_no_eol == probe.line_bounds.end {
        state.flag |= 1 << 3;
    }
    ContOutcome::Continue {
        next_pos: probe.line_bounds.end,
        state,
    }
}

fn lower(_view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    Kind::HtmlBlock {
        literal: String::new(),
    }
}
