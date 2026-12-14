//! Isolated `L3` task list check (`[ ]`, `[x]`, `[?]`, `[-]`) semantic spec.

use crate::ast::{Attributes, Kind, Node, Status};
use crate::contract::{ElemState, Feature, Phase, RuleId};
use crate::kernel::probe::{
    BlockSidecar, BuiltChild, ByteMask, CommandHooks, ElemRole, ElementSpec, LowerView,
    SemanticHooks,
};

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
        role: ElemRole::BlockSidecar,
        lower_block: Some(lower_block),
        command: Some(CommandHooks::PREFIX_ATOM),
        ..SemanticHooks::block(lower)
    },
};

fn lower_block(
    view: &LowerView<'_>,
    state: ElemState,
    _children: Vec<BuiltChild>,
    _block_anc: Option<String>,
    _block_attrs: Attributes,
) -> BuiltChild {
    let status = match state.flag {
        1 => Status::Done,
        2 => Status::Question,
        3 => Status::Cancelled,
        _ => Status::Open,
    };
    BuiltChild::sidecar(
        RuleId::TASK_CHECK,
        ElemRole::BlockSidecar,
        state,
        view.raw_bounds,
        BlockSidecar::TaskStatus(status),
    )
}

fn lower(_view: &LowerView<'_>, _state: ElemState, children: Vec<Node>) -> Kind {
    Kind::ListItem {
        status: None,
        content: children,
    }
}
