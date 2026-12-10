//! Isolated `L3` hard break escape (`\` + line ending) element.

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{ElemState, MarkRole, MarkState, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::probe::{
    ByteMask, ElementSpec, InlineHooks, InlineOutcome, InlineProbe, LowerView, SemanticHooks,
};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::HARD_BREAK_ESCAPE,
    name: "hard_break_escape",
    phase: Phase::InlineLexical,
    feature: None,
    starts: ByteMask::of(b"\\"),
    before: &[
        RuleId::CHAR_ESCAPE,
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
    let len = if next == b'\n' {
        2
    } else if next == b'\r' {
        if cur.peek_rel(2) == Some(b'\n') {
            3
        } else {
            2
        }
    } else {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 2).min(probe.host_bounds.end),
        });
    };

    let end = (pos + len).min(probe.host_bounds.end);
    probe.emit_delimiter(
        Bounds::new(pos, end),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::HARD_BREAK_ESCAPE,
    );
    InlineOutcome::Atom {
        next_pos: end,
        read_to: end,
        state: ElemState {
            rule: RuleId::HARD_BREAK_ESCAPE,
            flag: 0,
            word_a: 0,
            word_b: 0,
            aux: NONE_LINK,
        },
    }
}

fn lower(_view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    Kind::LineBreak
}
