//! Isolated `L3` prose fallback paragraph element (`Phase::FlowLeaf`).

use crate::ast::{Kind, Node};
use crate::contract::{ElemState, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, ByteMask, ElementSpec, FlowKind, LowerView, ProbeOutcome, SemanticHooks,
};
use crate::util::parts::is_blank_range;

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::PARAGRAPH,
    name: "paragraph",
    phase: Phase::FlowLeaf,
    feature: None,
    starts: ByteMask::ALL,
    before: &[],
    after: &[],
    requires: &[],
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
    if is_blank_range(probe.store, from, probe.line_bounds.end) {
        return ProbeOutcome::Miss(Miss::Refused {
            at: probe.line_bounds.end,
        });
    }
    ProbeOutcome::Claim {
        next_pos: probe.line_bounds.end,
        read_to: probe.line_bounds.end,
        state: ElemState {
            rule: RuleId::PARAGRAPH,
            flag: 0,
            word_a: 0,
            word_b: 0,
            aux: NONE_LINK,
        },
        flow: FlowKind::Prose,
    }
}

fn lower(_view: &LowerView<'_>, _state: ElemState, children: Vec<Node>) -> Kind {
    Kind::Paragraph { content: children }
}
