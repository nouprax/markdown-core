//! Isolated `L3` thematic break (`***`, `---`, `___`) element.

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{ElemState, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, ByteMask, CommandHooks, ElementSpec, FlowKind, LowerView, ProbeOutcome,
    SemanticHooks,
};
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    is_thematic_break_line, scan_indent_at, strip_line_end, trim_end_spaces_tabs, LinePos,
};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::THEMATIC_BREAK,
    name: "thematic_break",
    phase: Phase::FlowLeaf,
    feature: None,
    starts: ByteMask::of(b"\t *_-"),
    before: &[
        RuleId::DIRECTIVE_LEAF,
        RuleId::COMMENT_FLOW,
        RuleId::BLOCK_IDENTIFIER,
        RuleId::DEFINITION_TERM,
        RuleId::TABLE,
        RuleId::PARAGRAPH,
    ],
    after: &[],
    requires: &[],
    block: Some(BlockHooks { open, cont: None }),
    inline: None,
    semantic: SemanticHooks {
        lower,
        slots: &[],
        spell: None,
        command: Some(CommandHooks::PREFIX_ATOM),
    },
};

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
    let Some((marker, _)) = is_thematic_break_line(probe.store, nb.pos, line_no_eol) else {
        return ProbeOutcome::Miss(Miss::Refused { at: line_no_eol });
    };
    let seq_end = trim_end_spaces_tabs(probe.store, nb.pos, line_no_eol);
    if from < nb.pos {
        probe.emit_leaf(
            Bounds::new(from, nb.pos),
            RecTag::SPACE,
            0,
            RuleId::THEMATIC_BREAK.0,
        );
    }
    probe.emit_delimiter(
        Bounds::new(nb.pos, seq_end),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::THEMATIC_BREAK,
    );

    ProbeOutcome::Claim {
        next_pos: line_no_eol,
        read_to: probe.line_bounds.end,
        state: ElemState {
            rule: RuleId::THEMATIC_BREAK,
            flag: u16::from(marker),
            word_a: 0,
            word_b: 0,
            aux: NONE_LINK,
        },
        flow: FlowKind::OneLine,
    }
}

fn lower(_view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    Kind::ThematicBreak
}
