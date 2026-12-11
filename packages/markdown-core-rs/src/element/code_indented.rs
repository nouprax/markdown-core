//! Isolated `L3` indented code block (`4+` columns) element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{ElemState, Miss, Phase, RecTag, RuleId, NONE_LINK};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, BuiltChild, ByteMask, ContOutcome, ElementSpec, FlowKind, LowerView,
    ProbeOutcome, SemanticHooks,
};
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{consume_indent_cols, is_blank_range, strip_line_end, LinePos};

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
    block: Some(BlockHooks::simple(open, Some(cont))),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_block),
        ..SemanticHooks::block(lower)
    },
};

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
        probe.emit_decoded(
            Bounds::new(span_start, line_no_eol.max(span_start)),
            s,
            false,
            RuleId::CODE_INDENTED,
        );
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
        state: ElemState {
            rule: RuleId::CODE_INDENTED,
            flag: 0,
            word_a: first_code_byte as u32,
            word_b: line_no_eol as u32,
            aux: NONE_LINK,
        },
        flow: FlowKind::RawLeaf {
            concrete: false,
            closer_mask: 0,
        },
    }
}

#[allow(clippy::cast_possible_truncation)]
fn cont(probe: &mut BlockProbe<'_, '_>, mut state: ElemState) -> ContOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);

    if is_blank_range(probe.store, from, line_no_eol) {
        let (_, next_lp) = consume_indent_cols(probe.store, line_no_eol, start_lp, 0, TAB_SIZE)
            .unwrap_or((0, start_lp));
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
    emit_indented_chunk(
        probe,
        from,
        next_lp,
        line_no_eol,
        probe.line_bounds.end,
        false,
    );
    state.word_b = line_no_eol as u32;
    ContOutcome::Continue {
        next_pos: probe.line_bounds.end,
        state,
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
    let first_code_start = (state.word_a as usize)
        .max(raw_bounds.start)
        .min(raw_bounds.end);
    let code_end = if raw_bounds.end == doc_len {
        strip_line_end(view.text, raw_bounds)
    } else {
        raw_bounds.end
    }
    .max(first_code_start);
    let code_no_eol = (state.word_b as usize)
        .max(raw_bounds.start)
        .min(raw_bounds.end);
    let code_line_end = view.text.next_line_end(code_no_eol).min(doc_len);
    let code_tail_blank = if code_line_end < doc_len && raw_bounds.end >= code_line_end {
        Some(strip_line_end(
            view.text,
            Bounds::new(code_line_end, raw_bounds.end),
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
    built.item_has_tail_blank = code_tail_blank.is_some();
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
