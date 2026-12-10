//! Isolated `L3` Setext heading underline (`===` / `---`) element.

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{ElemState, MarkRole, MarkState, Miss, Phase, RecTag, RuleId};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, ByteMask, ElementSpec, LowerView, ProbeOutcome, SemanticHooks,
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
    block: Some(BlockHooks { open, cont: None }),
    inline: None,
    semantic: SemanticHooks {
        lower,
        slots: &[],
        spell: None,
        command: None,
    },
};

fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let from = probe.cursor.pos();
    let Some(prior) = probe.prior_peer else {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (from + 1).min(probe.line_bounds.end),
        });
    };
    if !probe.prose_open || prior.rule != RuleId::PARAGRAPH {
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
        MarkRole::Close,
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
    }
}

#[allow(clippy::cast_possible_truncation)]
fn lower(_view: &LowerView<'_>, state: ElemState, children: Vec<Node>) -> Kind {
    Kind::Heading {
        level: (state.flag as u8).clamp(1, 2),
        content: children,
    }
}
