//! Isolated `L3` Setext heading underline (`===` / `---`) element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{ElemState, MarkRole, MarkState, Miss, Phase, RecTag, RuleId};
use crate::kernel::probe::{
    attach_attrs_to_node, BlockHooks, BlockProbe, BuiltChild, ByteMask, ElementSpec, FlowKind,
    LowerView, ProbeOutcome, SemanticHooks,
};
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{is_blank_range, scan_indent_at, strip_line_end, LinePos};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::HEADING_SETEXT,
    name: "heading_setext",
    phase: Phase::FlowLeaf,
    feature: None,
    starts: ByteMask::of(b"\t -="),
    before: &[
        RuleId::THEMATIC_BREAK,
        RuleId::DIRECTIVE_LEAF,
        RuleId::COMMENT_FLOW,
        RuleId::BLOCK_IDENTIFIER,
        RuleId::DEFINITION_TERM,
        RuleId::TABLE,
        RuleId::PARAGRAPH,
    ],
    after: &[],
    requires: &[RuleId::PARAGRAPH],
    block: Some(BlockHooks::simple(open, None)),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_block),
        ..SemanticHooks::block(lower)
    },
};

fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let from = probe.cursor.pos();
    let Some(prior) = probe.prior_peer else {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (from + 1).min(probe.line_bounds.end),
        });
    };
    if !probe.prose_open || !probe.prior_is_prose_fallback() {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (from + 1).min(probe.line_bounds.end),
        });
    }

    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent >= TAB_SIZE {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 1).min(probe.line_bounds.end),
        });
    }
    let Some(marker @ (b'=' | b'-')) = probe.store.byte_at(nb.pos) else {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 1).min(probe.line_bounds.end),
        });
    };

    let mut cur = probe.store.cursor_in(Bounds::new(nb.pos, line_no_eol));
    while cur.peek() == Some(marker) {
        cur.step(1);
    }
    let seq_end = cur.pos();
    if !is_blank_range(probe.store, seq_end, line_no_eol) {
        return ProbeOutcome::Miss(Miss::Refused { at: line_no_eol });
    }

    // Content of definitions alone has no paragraph to underline: the line
    // continues that content as prose (CommonMark §4.3, §4.7).
    let def_lines = probe.count_front_prose_defs();
    if def_lines >= probe.prose_lines.len() {
        return ProbeOutcome::Claim {
            next_pos: probe.line_bounds.end,
            read_to: probe.line_bounds.end,
            state: ElemState {
                rule: RuleId::PARAGRAPH,
                ..ElemState::default()
            },
            flow: FlowKind::Prose,
        };
    }

    let prose_end = probe.peel_prior_prose_tail_attrs(def_lines);

    if from < nb.pos {
        probe.emit_leaf(
            Bounds::new(from, nb.pos),
            RecTag::SPACE,
            0,
            RuleId::HEADING_SETEXT.0,
        );
    }
    probe.emit_delimiter(
        Bounds::new(nb.pos, seq_end),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::HEADING_SETEXT,
    );

    let level: u16 = if marker == b'=' { 1 } else { 2 };
    ProbeOutcome::FoldPrior {
        next_pos: line_no_eol,
        read_to: probe.line_bounds.end,
        updated_prior: ElemState {
            rule: RuleId::HEADING_SETEXT,
            flag: level,
            ..prior
        },
        close_prior: true,
        prose_end,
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
    let level = u8::try_from(state.flag).unwrap_or(1).clamp(1, 2);
    let span = view.leaf_span(view.lead_start, view.raw_bounds.end);
    let mut node = Node::new(Kind::Heading { level, content }, span);
    attach_attrs_to_node(&mut node, block_anc, block_attrs);
    BuiltChild::block_node(RuleId::HEADING_SETEXT, state, view.raw_bounds, node)
}

#[allow(clippy::cast_possible_truncation)]
fn lower(_view: &LowerView<'_>, state: ElemState, children: Vec<Node>) -> Kind {
    Kind::Heading {
        level: (state.flag as u8).clamp(1, 2),
        content: children,
    }
}
