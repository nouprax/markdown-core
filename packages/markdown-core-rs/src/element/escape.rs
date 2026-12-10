//! Isolated `L3` ASCII punctuation character escape (`\` + punctuation) element.

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{ElemState, MarkRole, MarkState, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::probe::{
    ByteMask, ElementSpec, InlineHooks, InlineOutcome, InlineProbe, LowerView, SemanticHooks,
};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::CHAR_ESCAPE,
    name: "character_escape",
    phase: Phase::InlineLexical,
    feature: None,
    starts: ByteMask::of(b"\\"),
    before: &[
        RuleId::CHAR_REFERENCE,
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

fn scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() != Some(b'\\') {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }
    let Some(next) = cur.peek_rel(1) else {
        return InlineOutcome::Miss(Miss::Exhausted {
            read_to: probe.host_bounds.end,
        });
    };
    if !next.is_ascii_punctuation() {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 2).min(probe.host_bounds.end),
        });
    }

    let end = pos + 2;
    let mut read_to = end;
    let mut suppressed_for_pipe = false;
    if probe.in_table_cell && next == b'\\' {
        read_to = (pos + 3).min(probe.host_bounds.end);
        if cur.peek_rel(2) == Some(b'|') {
            suppressed_for_pipe = true;
        }
    }

    probe.emit_delimiter(
        Bounds::new(pos, pos + 1),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::CHAR_ESCAPE,
    );
    probe.emit_content(Bounds::new(pos + 1, end), false);

    InlineOutcome::Atom {
        next_pos: end,
        read_to,
        state: ElemState {
            rule: RuleId::CHAR_ESCAPE,
            flag: u16::from(suppressed_for_pipe) | (u16::from(next) << 8),
            word_a: 0,
            word_b: 0,
            aux: NONE_LINK,
        },
    }
}

#[allow(clippy::cast_possible_truncation)]
fn lower(_view: &LowerView<'_>, state: ElemState, _children: Vec<Node>) -> Kind {
    if (state.flag & 1) != 0 {
        return Kind::Text {
            literal: String::new(),
        };
    }
    let ch = char::from((state.flag >> 8) as u8);
    Kind::Text {
        literal: ch.to_string(),
    }
}
