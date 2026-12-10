//! Isolated `L3` task list check (`[ ]`, `[x]`, `[?]`, `[-]`) semantic spec.

use crate::ast::{Kind, Node};
use crate::contract::{ElemState, Feature, Phase, RuleId};
use crate::kernel::probe::{ByteMask, CommandHooks, ElementSpec, LowerView, SemanticHooks};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::TASK_CHECK,
    name: "task_check",
    phase: Phase::Container,
    feature: Some(Feature::TaskList),
    starts: ByteMask::NONE,
    before: &[],
    after: &[],
    requires: &[RuleId::LIST_ITEM],
    block: None,
    inline: None,
    semantic: SemanticHooks {
        lower,
        slots: &[],
        spell: None,
        command: Some(CommandHooks::PREFIX_ATOM),
    },
};

fn lower(_view: &LowerView<'_>, _state: ElemState, children: Vec<Node>) -> Kind {
    Kind::ListItem {
        status: None,
        content: children,
    }
}
