//! Isolated `L3` wiki/cross link & cross embed (`[[path#anchor|label]]`, `![[img.png|100x200]]`) element.

use crate::ast::{Attributes, Bounds, Destination, Kind, Node};
use crate::contract::{ElemState, Feature, MarkRole, MarkState, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::probe::{
    attach_attrs_to_node, BuiltChild, ByteMask, ElemRole, ElementSpec, InlineHooks,
    InlineNodeAction, InlineOutcome, InlineProbe, LowerView, SemanticHooks, SlotSpec,
};
use crate::util::parts::{extract_label_dimensions, unpipe_cell, PipeMode};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::CROSS_LINK,
    name: "cross_link",
    phase: Phase::InlineLexical,
    feature: Some(Feature::CrossLinks),
    starts: ByteMask::of(b"!["),
    before: &[
        RuleId::CITATION_INLINE,
        RuleId::DIRECTIVE_INLINE,
        RuleId::TOPIC_INLINE,
        RuleId::ATTRIBUTES_INLINE,
    ],
    after: &[],
    requires: &[],
    block: None,
    inline: Some(InlineHooks {
        forms_link: true,
        attaches_inline_attrs: crate::kernel::probe::accepts_inline_attrs,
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
        slots: &[
            SlotSpec::enclosed(0, b"[[", b"]]"),
            SlotSpec::enclosed(0, b"![[", b"]]"),
        ],
        spell: None,
        command: None,
    },
};

#[derive(Clone, Copy, Eq, PartialEq)]
enum DestPart {
    Bare,
    Filled,
    Hash,
}

#[allow(clippy::cast_possible_truncation)]
fn scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let mut cur = probe.cursor;
    let pos = cur.pos();
    let is_embed = cur.peek() == Some(b'!');
    if is_embed {
        if cur.peek_rel(1) != Some(b'[') || cur.peek_rel(2) != Some(b'[') {
            let miss = if cur.left() < 3 && (cur.left() < 2 || cur.peek_rel(1) == Some(b'[')) {
                Miss::Exhausted {
                    read_to: probe.host_bounds.end,
                }
            } else {
                Miss::Refused {
                    at: (pos + 3).min(probe.host_bounds.end),
                }
            };
            return InlineOutcome::Miss(miss);
        }
        cur.step(3);
    } else {
        if cur.peek() != Some(b'[') || cur.peek_rel(1) != Some(b'[') {
            let miss = if cur.left() < 2 {
                Miss::Exhausted {
                    read_to: probe.host_bounds.end,
                }
            } else {
                Miss::Refused {
                    at: (pos + 2).min(probe.host_bounds.end),
                }
            };
            return InlineOutcome::Miss(miss);
        }
        cur.step(2);
    }

    let dest_start = cur.pos();
    probe.note_opened(dest_start);
    let mut part = DestPart::Bare;
    let mut sep_bounds: Option<Bounds> = None;
    let dest_end;

    loop {
        let Some(b) = cur.peek() else {
            return InlineOutcome::Miss(Miss::Exhausted {
                read_to: probe.host_bounds.end,
            });
        };
        let at = cur.pos();
        match b {
            b'\r' | b'\n' | b'[' => {
                return InlineOutcome::Miss(Miss::Refused { at: at + 1 });
            }
            b']' => {
                if part != DestPart::Filled {
                    return InlineOutcome::Miss(Miss::Refused { at: at + 1 });
                }
                if cur.peek_rel(1) != Some(b']') {
                    let miss = if cur.left() < 2 {
                        Miss::Exhausted {
                            read_to: probe.host_bounds.end,
                        }
                    } else {
                        Miss::Refused { at: at + 2 }
                    };
                    return InlineOutcome::Miss(miss);
                }
                dest_end = at;
                break;
            }
            b'|' => {
                if part != DestPart::Filled {
                    return InlineOutcome::Miss(Miss::Refused { at: at + 1 });
                }
                dest_end = at;
                cur.step(1);
                sep_bounds = Some(Bounds::new(at, cur.pos()));
                break;
            }
            b'\\' => {
                let sep_len = if cur.peek_rel(1) == Some(b'|') {
                    Some(2)
                } else if probe.in_table_cell
                    && cur.peek_rel(1) == Some(b'\\')
                    && cur.peek_rel(2) == Some(b'|')
                {
                    Some(3)
                } else {
                    None
                };
                if let Some(slen) = sep_len {
                    if part != DestPart::Filled {
                        return InlineOutcome::Miss(Miss::Refused { at: at + slen });
                    }
                    dest_end = at;
                    cur.step(slen);
                    sep_bounds = Some(Bounds::new(at, cur.pos()));
                    break;
                }
                part = DestPart::Filled;
                cur.step(1);
            }
            b'#' => {
                if part == DestPart::Hash {
                    return InlineOutcome::Miss(Miss::Refused { at: at + 1 });
                }
                part = DestPart::Hash;
                cur.step(1);
            }
            _ => {
                part = DestPart::Filled;
                cur.step(1);
            }
        }
    }

    let mut label_bounds: Option<Bounds> = None;
    let close_start;
    if let Some(sb) = sep_bounds {
        let l_start = sb.end;
        loop {
            let Some(b) = cur.peek() else {
                return InlineOutcome::Miss(Miss::Exhausted {
                    read_to: probe.host_bounds.end,
                });
            };
            let at = cur.pos();
            match b {
                b'\r' | b'\n' | b'[' => {
                    return InlineOutcome::Miss(Miss::Refused { at: at + 1 });
                }
                b']' => {
                    if cur.peek_rel(1) != Some(b']') {
                        let miss = if cur.left() < 2 {
                            Miss::Exhausted {
                                read_to: probe.host_bounds.end,
                            }
                        } else {
                            Miss::Refused { at: at + 2 }
                        };
                        return InlineOutcome::Miss(miss);
                    }
                    close_start = at;
                    label_bounds = Some(Bounds::new(l_start, at));
                    break;
                }
                _ => cur.step(1),
            }
        }
    } else {
        close_start = dest_end;
    }

    cur.step(2);
    let close_end = cur.pos();
    probe.emit_delimiter(
        Bounds::new(pos, dest_start),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::CROSS_LINK,
    );
    probe.emit_content(Bounds::new(dest_start, dest_end), false);
    if let Some(sb) = sep_bounds {
        probe.emit_delimiter(sb, MarkRole::Inner, MarkState::Paired, RuleId::CROSS_LINK);
    }
    if let Some(lb) = label_bounds {
        if lb.start < lb.end {
            probe.emit_content(lb, false);
        }
    }
    probe.emit_delimiter(
        Bounds::new(close_start, close_end),
        MarkRole::Close,
        MarkState::Paired,
        RuleId::CROSS_LINK,
    );

    let rel_dest_end = (dest_end - pos) as u32;
    let rel_label_start = sep_bounds.map_or(u32::MAX, |sb| (sb.end - pos) as u32);

    InlineOutcome::Atom {
        next_pos: close_end,
        read_to: close_end,
        state: ElemState {
            rule: RuleId::CROSS_LINK,
            flag: u16::from(is_embed),
            word_a: rel_dest_end,
            word_b: rel_label_start,
            aux: NONE_LINK,
        },
    }
}

fn lower_inline(
    view: &LowerView<'_>,
    state: ElemState,
    _children: Vec<BuiltChild>,
    block_anc: Option<String>,
    block_attrs: Attributes,
) -> InlineNodeAction {
    let mut node = Node::new(lower(view, state, Vec::new()), view.bounds);
    attach_attrs_to_node(&mut node, block_anc, block_attrs);
    InlineNodeAction::Node(node)
}

fn lower(view: &LowerView<'_>, state: ElemState, _children: Vec<Node>) -> Kind {
    let is_embed = (state.flag & 1) != 0;
    let open_len = if is_embed { 3 } else { 2 };
    let dest_start = (view.bounds.start + open_len).min(view.bounds.end);
    let dest_end = (view.bounds.start + state.word_a as usize)
        .max(dest_start)
        .min(view.bounds.end);
    let written = view.text.slice_str(Bounds::new(dest_start, dest_end));

    let dest = match written.find('#') {
        Some(hash) => {
            let anc = &written[hash + 1..];
            let block_id = anc.strip_prefix('^').filter(|s| {
                !s.is_empty()
                    && s.bytes()
                        .all(|code| code.is_ascii_alphanumeric() || code == b'-')
            });
            Destination::Cross {
                path: written[..hash].to_string(),
                anchor: Some(block_id.unwrap_or(anc).to_string()),
            }
        }
        None => Destination::Cross {
            path: written,
            anchor: None,
        },
    };

    let mut label = if state.word_b == u32::MAX {
        None
    } else {
        let l_start = (view.bounds.start + state.word_b as usize).min(view.bounds.end);
        let l_end = view.bounds.end.saturating_sub(2).max(l_start);
        let raw_label = view.text.slice_str(Bounds::new(l_start, l_end));
        if is_embed {
            Some(raw_label)
        } else {
            Some(unpipe_cell(&raw_label, view.in_table_cell))
        }
    };

    if !is_embed {
        return Kind::CrossLink { dest, label };
    }

    let mut dimensions = None;
    if let Some(ref text) = label {
        if let Some((rest, _, dims)) = extract_label_dimensions(text, PipeMode::Cross) {
            dimensions = Some(dims);
            label = Some(rest.to_string());
        }
    }
    Kind::CrossEmbed {
        dest,
        label,
        dimensions,
    }
}
