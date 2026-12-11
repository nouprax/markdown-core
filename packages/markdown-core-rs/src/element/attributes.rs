//! Isolated `L3` inline & block-tail attributes (`{#id .class k="v"}`) element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{ElemState, Feature, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::probe::{
    BuiltChild, ByteMask, ClaimSink, ElemRole, ElementSpec, InlineHooks, InlineNodeAction,
    InlineOutcome, InlineProbe, LowerView, SemanticHooks,
};
use crate::text::TextStore;
use crate::util::parts::{scan_attributes, scan_attributes_cur, trim_end_spaces_tabs, ParsedAttrs};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::ATTRIBUTES_INLINE,
    name: "attributes_inline",
    phase: Phase::InlineLexical,
    feature: Some(Feature::Attributes),
    starts: ByteMask::of(b"{"),
    before: &[],
    after: &[],
    requires: &[],
    block: None,
    inline: Some(InlineHooks {
        peel_line_tail: Some(peel_line_tail),
        ..InlineHooks::simple(scan, None)
    }),
    semantic: SemanticHooks {
        role: ElemRole::InlineSidecar,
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

fn peel_line_tail_attributes(
    store: &TextStore,
    content_start: usize,
    line_end_no_eol: usize,
) -> Option<(usize, usize, ParsedAttrs)> {
    let trimmed_end = trim_end_spaces_tabs(store, content_start, line_end_no_eol);
    if trimmed_end <= content_start || store.byte_at(trimmed_end - 1) != Some(b'}') {
        return None;
    }
    let mut cur = store.cursor_in(Bounds::new(content_start, trimmed_end));
    while let Some(b) = cur.peek() {
        let pos = cur.pos();
        if b == b'\\' && cur.peek_rel(1).is_some_and(|n| n.is_ascii_punctuation()) {
            cur.step(2);
            continue;
        }
        if b == b'{' {
            if let Ok(parsed) = scan_attributes(store, pos, trimmed_end, true) {
                if parsed.end_pos == trimmed_end {
                    let text_end = trim_end_spaces_tabs(store, content_start, pos);
                    return Some((text_end, pos, parsed));
                }
            }
        }
        cur.step(1);
    }
    None
}

fn peel_line_tail(
    store: &TextStore,
    content_start: usize,
    line_end_no_eol: usize,
    sink: &mut ClaimSink,
) -> Option<(usize, Bounds)> {
    let (trimmed_end, brace_pos, parsed) =
        peel_line_tail_attributes(store, content_start, line_end_no_eol)?;
    let attr_bounds = Bounds::new(brace_pos, parsed.end_pos);
    sink.push_parsed_attrs_frame(RuleId::ATTRIBUTES_INLINE, 1, attr_bounds, parsed);
    Some((trimmed_end, attr_bounds))
}

fn scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() != Some(b'{') {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }

    // Inline attributes attach only immediately after an inline element declaring
    // `InlineHooks::attaches_inline_attrs`.
    if !probe.prev_attaches_attrs {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }
    probe.note_opened((pos + 1).min(probe.host_bounds.end));

    let parsed = match scan_attributes_cur(&cur, pos, probe.host_bounds.end, false) {
        Ok(pa) => pa,
        Err(Miss::Exhausted { .. }) => {
            return InlineOutcome::Miss(Miss::Exhausted {
                read_to: probe.host_bounds.end,
            });
        }
        Err(Miss::Refused { at }) => {
            return InlineOutcome::Miss(Miss::Refused {
                at: (at + 1).min(probe.host_bounds.end),
            });
        }
    };

    let end = parsed.end_pos;
    let attr_slot = probe.push_attrs(parsed.attrs);
    let anc_slot = parsed.anchor.map_or(NONE_LINK, |anc| probe.push_text(anc));
    probe.sink.push_parsed_attrs_leaves(
        RuleId::ATTRIBUTES_INLINE,
        Bounds::new(pos, end),
        &parsed.inner_marks,
        anc_slot,
    );

    InlineOutcome::Atom {
        next_pos: end,
        read_to: end,
        state: ElemState {
            rule: RuleId::ATTRIBUTES_INLINE,
            flag: 0,
            word_a: 0,
            word_b: 0,
            aux: (1u32 << 31) | attr_slot,
        },
    }
}

fn lower_inline(
    view: &LowerView<'_>,
    state: ElemState,
    _children: Vec<BuiltChild>,
    _block_anc: Option<String>,
    _block_attrs: Attributes,
) -> InlineNodeAction {
    let attrs = if (state.aux & (1u32 << 31)) != 0 {
        view.aux_attrs(state.aux & 0x7FFF_FFFF)
            .cloned()
            .unwrap_or_default()
    } else {
        Attributes::default()
    };
    let anchor = view.leaves.iter().find_map(|leaf| {
        (leaf.flag == 1)
            .then(|| leaf.text.as_deref().map(str::to_string))
            .flatten()
    });
    InlineNodeAction::InlineAttrs {
        anchor,
        attrs,
        fallback_literal: view.raw_inline_literal(false, false, false),
    }
}

fn lower(view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    Kind::Text {
        literal: view.raw_inline_literal(false, false, false),
    }
}
