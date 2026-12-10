//! Isolated `L3` inline trailing attributes (`{#id .class k="v"}`) element.

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{
    ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::probe::{
    ByteMask, DraftEvent, ElementSpec, InlineHooks, InlineOutcome, InlineProbe, LowerView,
    SemanticHooks,
};
use crate::text::TextStore;
use crate::util::parts::scan_attributes;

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
    inline: Some(InlineHooks { scan, pair: None }),
    semantic: SemanticHooks {
        lower,
        slots: &[],
        spell: None,
        command: None,
    },
};

fn scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let mut cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() != Some(b'{') {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }

    // Inline attributes attach immediately after an eligible inline construct
    // (`RAW_INLINE`, `AUTOLINK`, `CROSS_LINK`, `LINK_START`, `IMAGE_START`);
    // `{...}` after plain prose, HTML tags, or unclosed delimiters stays literal text.
    if !matches!(
        probe.prev_atom,
        Some(
            RuleId::CODE_INLINE
                | RuleId::AUTOLINK
                | RuleId::CROSS_LINK
                | RuleId::LINK_START
                | RuleId::IMAGE_START
        )
    ) {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }

    let mut raw = Vec::new();
    while let Some(b) = cur.peek() {
        raw.push(b);
        cur.step(1);
    }
    let raw_str = String::from_utf8(raw).unwrap_or_default();
    let temp = TextStore::from_text(&raw_str);
    let parsed = match scan_attributes(&temp, 0, raw_str.len(), false) {
        Ok(pa) => pa,
        Err(Miss::Exhausted { .. }) => {
            return InlineOutcome::Miss(Miss::Exhausted {
                read_to: probe.host_bounds.end,
            });
        }
        Err(Miss::Refused { at }) => {
            return InlineOutcome::Miss(Miss::Refused {
                at: (pos + at + 1).min(probe.host_bounds.end),
            });
        }
    };

    let end = pos + parsed.end_pos;
    let attr_slot = probe.push_attrs(parsed.attrs);
    let anc_slot = parsed.anchor.map_or(NONE_LINK, |anc| probe.push_text(anc));

    probe.emit_delimiter(
        Bounds::new(pos, (pos + 1).min(end)),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::ATTRIBUTES_INLINE,
    );
    let inner_start = (pos + 1).min(end);
    let inner_end = end.saturating_sub(1).max(inner_start);
    probe.sink.events.push(DraftEvent::Leaf {
        bounds: Bounds::new(inner_start, inner_end),
        tag: RecTag::CONTENT,
        flag: u8::from(anc_slot != NONE_LINK),
        rule_or_depth: RuleId::ATTRIBUTES_INLINE.0,
        text_slot: anc_slot,
    });
    if inner_end < end {
        probe.emit_delimiter(
            Bounds::new(inner_end, end),
            MarkRole::Close,
            MarkState::Paired,
            RuleId::ATTRIBUTES_INLINE,
        );
    }

    InlineOutcome::Atom {
        next_pos: end,
        read_to: end,
        state: ElemState {
            rule: RuleId::ATTRIBUTES_INLINE,
            flag: 1,
            word_a: 0,
            word_b: 0,
            aux: (1u32 << 31) | attr_slot,
        },
    }
}

fn lower(view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    // Fallback if an `ATTRIBUTES_INLINE` atom was preceded by `)` or `]` that did not form an
    // eligible inline node (`Code`, `Autolink`, `CrossLink`, `CrossEmbed`, `Link`, `Embed`, `Span`, `Directive`)!
    Kind::Text {
        literal: view.raw_str(),
    }
}
