//! Isolated `L3` blank line (`Phase::FlowLeaf`) element.

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{ElemState, Miss, Phase, RecTag, RuleId, NONE_LINK};
use crate::kernel::probe::{
    BlockHooks, BlockPeerKind, BlockProbe, ByteMask, ElemRole, ElementSpec, FlowKind, LowerView,
    ProbeOutcome, SemanticHooks,
};
use crate::util::parts::{is_blank_range, strip_line_end};

const fn peer_kind(_: ElemState) -> BlockPeerKind {
    BlockPeerKind::Vacant
}

const fn canonical_tile_state(state: ElemState) -> ElemState {
    ElemState { word_a: 0, ..state }
}

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::BLANK_LINE,
    name: "blank_line",
    phase: Phase::FlowLeaf,
    feature: None,
    starts: ByteMask::of(b"\t \n\r"),
    before: &[
        RuleId::CODE_INDENTED,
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
        peer_kind,
        canonical_tile_state,
        is_blank_line: true,
        ..BlockHooks::simple(open, None)
    }),
    inline: None,
    semantic: SemanticHooks {
        role: ElemRole::BlankLine,
        ..SemanticHooks::block(lower)
    },
};

#[allow(clippy::cast_possible_truncation)]
fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let from = probe.cursor.pos();
    if !is_blank_range(probe.store, from, probe.line_bounds.end) {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (from + 1).min(probe.line_bounds.end),
        });
    }
    if from < probe.line_bounds.end {
        probe.emit_leaf(
            Bounds::new(from, probe.line_bounds.end),
            RecTag::SPACE,
            1,
            RuleId::BLANK_LINE.0,
        );
    }
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    ProbeOutcome::Claim {
        next_pos: probe.line_bounds.end,
        read_to: probe.line_bounds.end,
        state: ElemState {
            rule: RuleId::BLANK_LINE,
            flag: 0,
            word_a: line_no_eol.saturating_sub(from) as u32,
            word_b: 0,
            aux: NONE_LINK,
        },
        flow: FlowKind::OneLine,
    }
}

fn lower(_view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    Kind::ThematicBreak
}
