//! Isolated `L3` inline directive (`:name[label]{attrs}`) element.

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{
    ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::probe::{
    ByteMask, DraftEvent, ElementSpec, HostSpan, InlineHooks, InlineOutcome, InlineProbe,
    LowerView, SemanticHooks,
};
use crate::util::parts::{scan_attributes, scan_directive_label, unpipe_cell};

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
    inline: Some(InlineHooks { scan, pair: None }),
    semantic: SemanticHooks {
        lower,
        slots: &[],
        spell: None,
        command: None,
    },
};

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
    if cur.peek() != Some(b':') || probe.prev_scalar == Some(':') {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }
    cur.step(1);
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

    let name_start = cur.pos();
    while !is_name_stop(cur.peek()) {
        cur.step(1);
    }
    let name_end = cur.pos();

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

    let store = cur.store();
    let host_end = probe.host_bounds.end;
    let mut scan_pos = name_end;
    let mut label_rel: Option<(Bounds, Bounds)> = None;
    if store.byte_at(scan_pos) == Some(b'[') {
        match scan_directive_label(store, scan_pos, host_end, false) {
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
    if probe.has_feature(Feature::Attributes) && store.byte_at(scan_pos) == Some(b'{') {
        match scan_attributes(store, scan_pos, host_end, false) {
            Ok(pa) => {
                let ab = Bounds::new(scan_pos, pa.end_pos);
                scan_pos = pa.end_pos;
                attrs_abs = Some((ab, pa));
            }
            Err(Miss::Exhausted { .. }) if label_rel.is_none() => {
                return InlineOutcome::Miss(Miss::Exhausted { read_to: host_end });
            }
            Err(_) if label_rel.is_none() => {
                return InlineOutcome::Miss(Miss::Refused {
                    at: (scan_pos + 1).min(host_end),
                });
            }
            Err(_) => {}
        }
    }

    if label_rel.is_none() && attrs_abs.is_none() {
        return InlineOutcome::Miss(Miss::Refused {
            at: (name_end + 1).min(host_end),
        });
    }

    let final_end = scan_pos;
    let raw_name = store.slice_str(Bounds::new(name_start, name_end));
    let name_slot = probe.push_text(unpipe_cell(&raw_name, probe.in_table_cell));

    probe.emit_delimiter(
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
                rule: RuleId::DIRECTIVE_LEAF,
                flag: 2,
                word_a: 0,
                word_b: 0,
                aux: NONE_LINK,
            },
        });
        probe.emit_delimiter(
            Bounds::new(outer.start, inner.start),
            MarkRole::Open,
            MarkState::Paired,
            RuleId::DIRECTIVE_INLINE,
        );
        if inner.start < inner.end {
            probe.sink.events.push(DraftEvent::Host(HostSpan {
                bounds: inner,
                slot: 1,
                in_cell: probe.in_table_cell,
            }));
        }
        probe.emit_delimiter(
            Bounds::new(inner.end, outer.end),
            MarkRole::Close,
            MarkState::Paired,
            RuleId::DIRECTIVE_INLINE,
        );
        probe.sink.events.push(DraftEvent::Exit {
            end: outer.end,
            rule: RuleId::DIRECTIVE_LEAF,
        });
    }

    if let Some((ab, pa)) = attrs_abs {
        let attr_slot = probe.push_attrs(pa.attrs);
        let anc_slot = pa.anchor.map_or(NONE_LINK, |anc| probe.push_text(anc));
        probe.sink.events.push(DraftEvent::Enter {
            start: ab.start,
            state: ElemState {
                rule: RuleId::ATTRIBUTES_INLINE,
                flag: 0,
                word_a: 0,
                word_b: 0,
                aux: (1u32 << 31) | attr_slot,
            },
        });
        probe.sink.events.push(DraftEvent::Leaf {
            bounds: ab,
            tag: RecTag::CONTENT,
            flag: u8::from(anc_slot != NONE_LINK),
            rule_or_depth: RuleId::ATTRIBUTES_INLINE.0,
            text_slot: anc_slot,
        });
        probe.sink.events.push(DraftEvent::Exit {
            end: ab.end,
            rule: RuleId::ATTRIBUTES_INLINE,
        });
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
