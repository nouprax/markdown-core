//! Isolated `L3` HTML5 / numeric / hex character reference (`&amp;`, `&#123;`, `&#x1F;`) element.

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{ElemState, MarkRole, MarkState, Miss, Phase, RuleId};
use crate::kernel::probe::{
    ByteMask, ElementSpec, InlineHooks, InlineOutcome, InlineProbe, LowerView, SemanticHooks,
};
use crate::util::character_reference::decode_at;

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::CHAR_REFERENCE,
    name: "character_reference",
    phase: Phase::InlineLexical,
    feature: None,
    starts: ByteMask::of(b"&"),
    before: &[
        RuleId::CODE_INLINE,
        RuleId::AUTOLINK,
        RuleId::HTML_INLINE,
        RuleId::AUTOLINK_LITERAL,
        RuleId::FORMULA_INLINE,
        RuleId::COMMENT_INLINE,
        RuleId::CROSS_LINK,
        RuleId::CITATION_INLINE,
        RuleId::DIRECTIVE_INLINE,
        RuleId::TOPIC_INLINE,
        RuleId::ATTRIBUTES_INLINE,
    ],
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

const MAX_REF_WINDOW: usize = 40;

fn scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let mut cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() != Some(b'&') {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }

    let mut buf = [0u8; MAX_REF_WINDOW];
    let mut len = 0usize;
    let mut saw_semi = false;
    while len < MAX_REF_WINDOW {
        let Some(b) = cur.peek() else {
            break;
        };
        if len > 0 && !b.is_ascii_alphanumeric() && !(len == 1 && b == b'#') && b != b';' {
            return InlineOutcome::Miss(Miss::Refused {
                at: (cur.pos() + 1).min(probe.host_bounds.end),
            });
        }
        buf[len] = b;
        len += 1;
        cur.step(1);
        if b == b';' {
            saw_semi = true;
            break;
        }
    }

    if !saw_semi {
        if cur.at_end() && len < MAX_REF_WINDOW {
            return InlineOutcome::Miss(Miss::Exhausted {
                read_to: probe.host_bounds.end,
            });
        }
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + len + 1).min(probe.host_bounds.end),
        });
    }

    let Ok(window) = core::str::from_utf8(&buf[..len]) else {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + len).min(probe.host_bounds.end),
        });
    };
    let Some((decoded, taken)) = decode_at(window, 0) else {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + len).min(probe.host_bounds.end),
        });
    };

    let end = pos + taken;
    let text_slot = probe.push_text(decoded);
    probe.emit_delimiter(
        Bounds::new(pos, pos + 1),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::CHAR_REFERENCE,
    );
    if pos + 1 < end - 1 {
        probe.emit_content(Bounds::new(pos + 1, end - 1), false);
    }
    probe.emit_delimiter(
        Bounds::new(end - 1, end),
        MarkRole::Close,
        MarkState::Paired,
        RuleId::CHAR_REFERENCE,
    );

    InlineOutcome::Atom {
        next_pos: end,
        read_to: end,
        state: ElemState {
            rule: RuleId::CHAR_REFERENCE,
            flag: 0,
            word_a: 0,
            word_b: 0,
            aux: text_slot,
        },
    }
}

fn lower(view: &LowerView<'_>, state: ElemState, _children: Vec<Node>) -> Kind {
    Kind::Text {
        literal: view.aux_text(state.aux).unwrap_or("").to_string(),
    }
}
