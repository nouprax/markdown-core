//! Isolated `L3` directive container (`:::name[label]{attrs} ... :::`) element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{
    ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::probe::{
    attach_attrs_to_node, BlockHooks, BlockPeerKind, BlockProbe, BuiltChild, ByteMask, ContOutcome,
    ElementSpec, FlowKind, InlineNodeAction, LowerView, ProbeOutcome, SemanticHooks,
};
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    is_blank_range, scan_attributes, scan_directive_label_cur, scan_directive_name, scan_indent_at,
    strip_line_end, LinePos,
};

const fn peer_kind(state: ElemState) -> BlockPeerKind {
    BlockPeerKind::FencedBox {
        closed: (state.flag & 1) != 0,
    }
}

fn shell_of(view: &LowerView<'_>, state: ElemState, sealed: bool) -> (Kind, u32, bool) {
    (
        Kind::DirectiveBlock {
            name: view.aux_text(state.aux).unwrap_or("").to_string(),
            label: None,
            content: Vec::new(),
        },
        1,
        sealed,
    )
}

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::DIRECTIVE_CONTAINER,
    name: "directive_container",
    phase: Phase::Container,
    feature: Some(Feature::Directives),
    starts: ByteMask::of(b"\t :"),
    before: &[RuleId::DEFINITION_BODY],
    after: &[],
    requires: &[RuleId::DIRECTIVE_LABEL],
    block: Some(BlockHooks {
        peer_kind,
        shell_of: Some(shell_of),
        retains_tail_blanks: true,
        ..BlockHooks::simple(open, Some(cont))
    }),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_block),
        ..SemanticHooks::block(lower)
    },
};

#[allow(clippy::cast_possible_truncation)]
fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let start_lp = LinePos::new(probe.cursor.pos(), probe.start_col, probe.virt_spaces);
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent >= TAB_SIZE || probe.store.byte_at(nb.pos) != Some(b':') {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 1).min(probe.line_bounds.end),
        });
    }

    let mut cur = probe.store.cursor_in(Bounds::new(nb.pos, line_no_eol));
    let mut colons = 0usize;
    while cur.peek() == Some(b':') {
        colons += 1;
        cur.step(1);
    }
    if colons < 3 {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (cur.pos() + 1).min(probe.line_bounds.end),
        });
    }

    let Some(name_bounds) = scan_directive_name(probe.store, cur.pos(), line_no_eol) else {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (cur.pos() + 1).min(probe.line_bounds.end),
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

    if probe.cursor.pos() < nb.pos {
        probe.emit_leaf(
            Bounds::new(probe.cursor.pos(), nb.pos),
            RecTag::SPACE,
            0,
            RuleId::DIRECTIVE_CONTAINER.0,
        );
    }
    probe.emit_delimiter(
        Bounds::new(nb.pos, name_bounds.start),
        MarkRole::Open,
        MarkState::Unclosed,
        RuleId::DIRECTIVE_CONTAINER,
    );
    probe.emit_leaf(
        name_bounds,
        RecTag::CONTENT,
        0,
        RuleId::DIRECTIVE_CONTAINER.0,
    );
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
    if pos < line_no_eol {
        probe.emit_leaf(
            Bounds::new(pos, line_no_eol),
            RecTag::SPACE,
            0,
            RuleId::DIRECTIVE_CONTAINER.0,
        );
    }
    if line_no_eol < probe.line_bounds.end {
        probe.emit_leaf(
            Bounds::new(line_no_eol, probe.line_bounds.end),
            RecTag::SPACE,
            1,
            0,
        );
    }
    probe.set_out_spaces(0);

    ProbeOutcome::Claim {
        next_pos: probe.line_bounds.end,
        read_to: probe.line_bounds.end,
        state: ElemState {
            rule: RuleId::DIRECTIVE_CONTAINER,
            flag: 0,
            word_a: colons as u32,
            word_b: 0,
            aux: name_slot,
        },
        flow: FlowKind::Container { indent_cols: 0 },
    }
}

#[allow(clippy::cast_possible_truncation)]
fn cont(probe: &mut BlockProbe<'_, '_>, mut state: ElemState) -> ContOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let start_lp = LinePos::new(probe.cursor.pos(), probe.start_col, probe.virt_spaces);
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    let need_colons = (state.word_a as usize).max(3);

    if indent < TAB_SIZE && probe.store.byte_at(nb.pos) == Some(b':') {
        let mut cur = probe.store.cursor_in(Bounds::new(nb.pos, line_no_eol));
        let mut colons = 0usize;
        while cur.peek() == Some(b':') {
            colons += 1;
            cur.step(1);
        }
        let fence_end = cur.pos();
        if colons >= need_colons && is_blank_range(probe.store, fence_end, line_no_eol) {
            state.flag |= 1;
            if start_lp.pos < nb.pos {
                probe.emit_leaf(
                    Bounds::new(start_lp.pos, nb.pos),
                    RecTag::SPACE,
                    0,
                    RuleId::DIRECTIVE_CONTAINER.0,
                );
            }
            probe.emit_delimiter(
                Bounds::new(nb.pos, fence_end),
                MarkRole::Close,
                MarkState::Paired,
                RuleId::DIRECTIVE_CONTAINER,
            );
            if fence_end < line_no_eol {
                probe.emit_leaf(
                    Bounds::new(fence_end, line_no_eol),
                    RecTag::SPACE,
                    2,
                    RuleId::DIRECTIVE_CONTAINER.0,
                );
            }
            probe.set_out_spaces(0);
            return ContOutcome::Close {
                next_pos: line_no_eol,
                state,
            };
        }
    }

    probe.set_out_spaces(probe.virt_spaces);
    ContOutcome::Continue {
        next_pos: probe.cursor.pos(),
        state,
    }
}

fn take_directive_label(child: &mut BuiltChild) -> Option<Box<Node>> {
    if child.rule != RuleId::DIRECTIVE_LABEL {
        return None;
    }
    if let Some(n) = child.node.take() {
        return Some(Box::new(n));
    }
    if let Some(InlineNodeAction::Node(n)) = child.inline_action.take() {
        return Some(Box::new(n));
    }
    None
}

fn lower_block(
    view: &LowerView<'_>,
    state: ElemState,
    children: Vec<BuiltChild>,
    block_anc: Option<String>,
    block_attrs: Attributes,
) -> BuiltChild {
    let raw_bounds = view.raw_bounds;
    let lead_start = view.lead_start;
    let doc_len = view.doc_len;
    let name = view.aux_text(state.aux).unwrap_or("").to_string();

    let mut label = None;
    let mut body_children = Vec::with_capacity(children.len());
    for mut c in children {
        if label.is_none() {
            if let Some(lbl) = take_directive_label(&mut c) {
                label = Some(lbl);
                continue;
            }
        }
        body_children.push(c);
    }

    let closed = (state.flag & 1) != 0;
    let mut seq = view.assemble_blocks(&mut body_children, raw_bounds.end.min(doc_len), None);
    let content = core::mem::take(&mut seq.content);
    let end_pos = if closed {
        raw_bounds.end
    } else {
        let ended_on_eol = raw_bounds.end == doc_len
            && raw_bounds.end > lead_start
            && matches!(view.text.byte_at(raw_bounds.end - 1), Some(b'\n' | b'\r'));
        view.stop_at_doc_end(lead_start, raw_bounds.end, ended_on_eol)
    };
    let mut node = Node::new(
        Kind::DirectiveBlock {
            name,
            label,
            content,
        },
        Bounds::new(lead_start, end_pos.max(lead_start)),
    );
    attach_attrs_to_node(&mut node, block_anc, block_attrs);
    BuiltChild::from_block_seq(
        RuleId::DIRECTIVE_CONTAINER,
        state,
        raw_bounds,
        node,
        &seq,
        !closed,
    )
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
        content: children,
    }
}
