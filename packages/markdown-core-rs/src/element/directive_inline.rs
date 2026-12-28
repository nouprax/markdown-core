//! Isolated `L3` inline directive (`:name[label]{attrs}`) & directive label (`[label]`) elements.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{ElemState, Feature, MarkRole, MarkState, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::probe::{
    attach_attrs_to_node, BuiltChild, ByteMask, DraftEvent, ElemRole, ElementSpec, HostSpan,
    InlineHooks, InlineNodeAction, InlineOutcome, InlineProbe, LowerView, PostTextMode,
    SemanticHooks,
};
use crate::util::parts::{scan_attributes_cur, scan_directive_label_cur};

const fn label_post_text_mode(_: ElemState) -> PostTextMode {
    PostTextMode::Transparent
}

const fn label_inline_attrs(state: ElemState) -> bool {
    state.flag != 0
}

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::DIRECTIVE_INLINE,
    name: "directive_inline",
    phase: Phase::InlineLexical,
    feature: Some(Feature::Directives),
    starts: ByteMask::of(b":"),
    before: &[RuleId::TOPIC_INLINE, RuleId::ATTRIBUTES_INLINE],
    after: &[],
    requires: &[],
    block: None,
    inline: Some(InlineHooks {
        attaches_inline_attrs: label_inline_attrs,
        ..InlineHooks::simple(scan, None)
    }),
    semantic: SemanticHooks {
        role: ElemRole::Inline,
        lower,
        lower_block: None,
        lower_inline: Some(lower_inline),
        extend_folded: None,
        group_blocks: None,
        coalesce_inline: None,
        slots: &[],
        spell: None,
        command: None,
    },
};

pub const LABEL_SPEC: ElementSpec = ElementSpec {
    id: RuleId::DIRECTIVE_LABEL,
    name: "directive_label",
    phase: Phase::InlineLexical,
    feature: Some(Feature::Directives),
    starts: ByteMask::NONE,
    before: &[],
    after: &[],
    requires: &[],
    block: None,
    inline: Some(InlineHooks {
        absorbs_tail_attrs: false,
        post_text_mode: label_post_text_mode,
        ..InlineHooks::simple(scan_label_stub, None)
    }),
    semantic: SemanticHooks::inline(lower_label),
};

fn scan_label_stub(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    InlineOutcome::Miss(Miss::Refused {
        at: probe.cursor.pos(),
    })
}

const fn is_name_stop(byte: Option<u8>) -> bool {
    matches!(
        byte,
        None | Some(b'\t' | b'\n' | b'\r' | b' ' | b'[' | b'{' | b':')
    )
}

#[allow(clippy::cast_possible_truncation)]
fn scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let mut cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() != Some(b':') || probe.prev_scalar == Some(':') || cur.peek_rel(1) == Some(b':') {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }
    cur.step(1);
    let name_start = cur.pos();
    probe.note_partial(name_start);
    if is_name_stop(cur.peek()) {
        let miss = if cur.at_end() {
            Miss::Exhausted {
                read_to: probe.host_bounds.end,
            }
        } else {
            Miss::Refused {
                at: (cur.pos() + 1).min(probe.host_bounds.end),
            }
        };
        return InlineOutcome::Miss(miss);
    }

    while !is_name_stop(cur.peek()) {
        cur.step(1);
    }
    let name_end = cur.pos();
    // With a name after `:`, the `:` opener is whole (`directive_text::name_after`).
    probe.note_opened(name_start);

    let next = cur.peek();
    if !matches!(next, Some(b'[' | b'{')) {
        let miss = if cur.at_end() {
            Miss::Exhausted {
                read_to: probe.host_bounds.end,
            }
        } else {
            Miss::Refused {
                at: (cur.pos() + 1).min(probe.host_bounds.end),
            }
        };
        return InlineOutcome::Miss(miss);
    }

    let host_end = probe.host_bounds.end;
    let mut scan_pos = name_end;
    let mut label_rel: Option<(Bounds, Bounds)> = None;
    if next == Some(b'[') {
        match scan_directive_label_cur(&cur, scan_pos, host_end, false) {
            Ok((outer, inner)) => {
                scan_pos = outer.end;
                label_rel = Some((outer, inner));
            }
            Err(Miss::Exhausted { .. }) => {
                return InlineOutcome::Miss(Miss::Exhausted { read_to: host_end });
            }
            Err(Miss::Refused { at }) => {
                return InlineOutcome::Miss(Miss::Refused {
                    at: (at + 1).min(host_end),
                });
            }
        }
    }

    let mut attrs_abs = None;
    if label_rel.is_none() && probe.has_feature(Feature::Attributes) && next == Some(b'{') {
        match scan_attributes_cur(&cur, scan_pos, host_end, false) {
            Ok(pa) => {
                let ab = Bounds::new(scan_pos, pa.end_pos);
                scan_pos = pa.end_pos;
                attrs_abs = Some((ab, pa));
            }
            Err(Miss::Exhausted { .. }) => {
                return InlineOutcome::Miss(Miss::Exhausted { read_to: host_end });
            }
            Err(Miss::Refused { at }) => {
                return InlineOutcome::Miss(Miss::Refused {
                    at: (at + 1).min(host_end),
                });
            }
        }
    }

    if label_rel.is_none() && attrs_abs.is_none() {
        return InlineOutcome::Miss(Miss::Refused {
            at: (name_end + 1).min(host_end),
        });
    }

    let final_end = scan_pos;
    let raw_name = cur.slice_str(Bounds::new(name_start, name_end));
    let name_slot = probe.push_text(probe.unescape_host(&raw_name));

    probe.emit_lone_delimiter(
        Bounds::new(pos, name_start),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::DIRECTIVE_INLINE,
    );
    probe.emit_content(Bounds::new(name_start, name_end), false);

    let mut rel_label_inner_start = u32::MAX;
    let mut rel_label_inner_end = 0u32;
    if let Some((outer, inner)) = label_rel {
        rel_label_inner_start = (inner.start - pos) as u32;
        rel_label_inner_end = (inner.end - pos) as u32;
        probe.sink.events.push(DraftEvent::Enter {
            start: outer.start,
            state: ElemState {
                rule: RuleId::DIRECTIVE_LABEL,
                flag: 0,
                word_a: 0,
                word_b: 0,
                aux: NONE_LINK,
            },
        });
        probe.emit_delimiter(
            Bounds::new(outer.start, inner.start),
            MarkRole::Open,
            MarkState::Paired,
            RuleId::DIRECTIVE_LABEL,
        );
        if inner.start < inner.end {
            probe.sink.events.push(DraftEvent::Host(HostSpan {
                bounds: inner,
                slot: 1,
                host_delim: probe.host_delim,
                links: None,
            }));
        }
        probe.emit_delimiter(
            Bounds::new(inner.end, outer.end),
            MarkRole::Close,
            MarkState::Paired,
            RuleId::DIRECTIVE_LABEL,
        );
        probe.sink.events.push(DraftEvent::Exit {
            end: outer.end,
            rule: RuleId::DIRECTIVE_LABEL,
        });
    }

    if let Some((ab, pa)) = attrs_abs {
        probe
            .sink
            .push_parsed_attrs_frame(RuleId::ATTRIBUTES_INLINE, 0, ab, pa);
    }

    InlineOutcome::Atom {
        next_pos: final_end,
        read_to: (final_end + 1).min(probe.host_bounds.end),
        state: ElemState {
            rule: RuleId::DIRECTIVE_INLINE,
            flag: u16::from(label_rel.is_some()),
            word_a: rel_label_inner_start,
            word_b: rel_label_inner_end,
            aux: name_slot,
        },
    }
}

fn lower_label(_view: &LowerView<'_>, _state: ElemState, children: Vec<Node>) -> Kind {
    Kind::DirectiveLabel { content: children }
}

fn lower_inline(
    view: &LowerView<'_>,
    state: ElemState,
    children: Vec<BuiltChild>,
    block_anc: Option<String>,
    block_attrs: Attributes,
) -> InlineNodeAction {
    let name = view.aux_text(state.aux).unwrap_or("").to_string();
    let mut label = None;
    for mut c in children {
        if c.rule == RuleId::DIRECTIVE_LABEL {
            if let Some(InlineNodeAction::Node(n)) = c.inline_action.take() {
                label = Some(Box::new(n));
                break;
            }
            if let Some(n) = c.node.take() {
                label = Some(Box::new(n));
                break;
            }
        }
    }
    let mut node = Node::new(Kind::Directive { name, label }, view.bounds);
    attach_attrs_to_node(&mut node, block_anc, block_attrs);
    InlineNodeAction::Node(node)
}

fn lower(view: &LowerView<'_>, state: ElemState, mut children: Vec<Node>) -> Kind {
    let name = view.aux_text(state.aux).unwrap_or("").to_string();
    let label = if children
        .first()
        .is_some_and(|n| matches!(n.kind, Kind::DirectiveLabel { .. }))
    {
        Some(Box::new(children.remove(0)))
    } else {
        None
    };
    Kind::Directive { name, label }
}
