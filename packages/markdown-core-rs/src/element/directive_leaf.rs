//! Isolated `L3` leaf directive (`::name[label]{attrs}`) element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{
    ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::probe::{
    attach_attrs_to_node, BlockHooks, BlockProbe, BuiltChild, ByteMask, ElementSpec, FlowKind,
    InlineNodeAction, LowerView, ProbeOutcome, SemanticHooks,
};
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    is_blank_range, scan_attributes, scan_directive_label_cur, scan_directive_name, scan_indent_at,
    strip_line_end, LinePos,
};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::DIRECTIVE_LEAF,
    name: "directive_leaf",
    phase: Phase::FlowLeaf,
    feature: Some(Feature::Directives),
    starts: ByteMask::of(b"\t :"),
    before: &[
        RuleId::COMMENT_FLOW,
        RuleId::BLOCK_IDENTIFIER,
        RuleId::DEFINITION_TERM,
        RuleId::TABLE,
        RuleId::PARAGRAPH,
    ],
    after: &[],
    requires: &[RuleId::DIRECTIVE_LABEL],
    block: Some(BlockHooks::simple(open, None)),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_block),
        ..SemanticHooks::block(lower)
    },
};

fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent >= TAB_SIZE
        || probe.store.byte_at(nb.pos) != Some(b':')
        || probe.store.byte_at(nb.pos + 1) != Some(b':')
        || probe.store.byte_at(nb.pos + 2) == Some(b':')
    {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 3).min(probe.line_bounds.end),
        });
    }

    let Some(name_bounds) = scan_directive_name(probe.store, nb.pos + 2, line_no_eol) else {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 3).min(probe.line_bounds.end),
        });
    };
    let mut pos = name_bounds.end;

    let mut label_pair: Option<(Bounds, Bounds)> = None;
    if probe.store.byte_at(pos) == Some(b'[') {
        let lbl_cur = probe.store.cursor_in(Bounds::new(pos, line_no_eol));
        match scan_directive_label_cur(&lbl_cur, pos, line_no_eol, true) {
            Ok(pair) => {
                pos = pair.0.end;
                label_pair = Some(pair);
            }
            Err(_) => {
                return ProbeOutcome::Miss(Miss::Refused { at: line_no_eol });
            }
        }
    }

    let mut parsed_attrs = None;
    if probe.has_feature(Feature::Attributes)
        && probe.has_rule(RuleId::ATTRIBUTES_INLINE)
        && probe.store.byte_at(pos) == Some(b'{')
    {
        match scan_attributes(probe.store, pos, line_no_eol, true) {
            Ok(pa) => {
                let ab = Bounds::new(pos, pa.end_pos);
                pos = pa.end_pos;
                parsed_attrs = Some((ab, pa));
            }
            Err(_) => {
                return ProbeOutcome::Miss(Miss::Refused { at: line_no_eol });
            }
        }
    }

    if !is_blank_range(probe.store, pos, line_no_eol) {
        return ProbeOutcome::Miss(Miss::Refused { at: line_no_eol });
    }

    let name_str = probe.store.slice_str(name_bounds);
    let name_slot = probe.push_text(name_str);

    if from < nb.pos {
        probe.emit_leaf(
            Bounds::new(from, nb.pos),
            RecTag::SPACE,
            0,
            RuleId::DIRECTIVE_LEAF.0,
        );
    }
    probe.emit_delimiter(
        Bounds::new(nb.pos, name_bounds.start),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::DIRECTIVE_LEAF,
    );
    probe.emit_leaf(name_bounds, RecTag::CONTENT, 0, RuleId::DIRECTIVE_LEAF.0);

    if let Some((outer, inner)) = label_pair {
        probe.emit_enter(
            outer.start,
            ElemState {
                rule: RuleId::DIRECTIVE_LABEL,
                flag: 0,
                word_a: 0,
                word_b: 0,
                aux: NONE_LINK,
            },
        );
        probe.emit_delimiter(
            Bounds::new(outer.start, inner.start),
            MarkRole::Open,
            MarkState::Paired,
            RuleId::DIRECTIVE_LABEL,
        );
        if inner.start < inner.end {
            probe.emit_host(inner, 1, None);
        }
        probe.emit_delimiter(
            Bounds::new(inner.end, outer.end),
            MarkRole::Close,
            MarkState::Paired,
            RuleId::DIRECTIVE_LABEL,
        );
        probe.emit_exit(outer.end, RuleId::DIRECTIVE_LABEL);
    }

    if let Some((ab, pa)) = parsed_attrs {
        probe
            .sink
            .push_parsed_attrs_frame(RuleId::ATTRIBUTES_INLINE, 1, ab, pa);
    }

    ProbeOutcome::Claim {
        next_pos: line_no_eol,
        read_to: probe.line_bounds.end,
        state: ElemState {
            rule: RuleId::DIRECTIVE_LEAF,
            flag: 0,
            word_a: 0,
            word_b: 0,
            aux: name_slot,
        },
        flow: FlowKind::OneLine,
    }
}

fn lower_block(
    view: &LowerView<'_>,
    state: ElemState,
    children: Vec<BuiltChild>,
    block_anc: Option<String>,
    block_attrs: Attributes,
) -> BuiltChild {
    let name = view.aux_text(state.aux).unwrap_or("").to_string();
    let mut label = None;
    for mut c in children {
        if c.rule == RuleId::DIRECTIVE_LABEL {
            if let Some(n) = c.node.take() {
                label = Some(Box::new(n));
                break;
            }
            if let Some(InlineNodeAction::Node(n)) = c.inline_action.take() {
                label = Some(Box::new(n));
                break;
            }
        }
    }
    let mut node = Node::new(
        Kind::DirectiveBlock {
            name,
            label,
            content: Vec::new(),
        },
        view.leaf_span(view.lead_start, view.raw_bounds.end),
    );
    attach_attrs_to_node(&mut node, block_anc, block_attrs);
    BuiltChild::block_node(RuleId::DIRECTIVE_LEAF, state, view.raw_bounds, node)
}

fn lower(view: &LowerView<'_>, state: ElemState, mut children: Vec<Node>) -> Kind {
    let name = view.aux_text(state.aux).unwrap_or("").to_string();
    let label = if children
        .first()
        .is_some_and(|first| matches!(first.kind, Kind::DirectiveLabel { .. }))
    {
        Some(Box::new(children.remove(0)))
    } else {
        None
    };
    Kind::DirectiveBlock {
        name,
        label,
        content: Vec::new(),
    }
}
