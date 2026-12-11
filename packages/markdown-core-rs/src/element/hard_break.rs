//! Isolated `L3` hard line break (`\` + line ending and `  ` + line ending) elements.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{ElemState, MarkRole, MarkState, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::probe::{
    BuiltChild, ByteMask, ElemRole, ElementSpec, InlineHooks, InlineNodeAction, InlineOutcome,
    InlineProbe, LowerView, SemanticHooks,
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
    inline: Some(InlineHooks {
        is_word_break: true,
        ..InlineHooks::simple(scan, None)
    }),
    semantic: SemanticHooks {
        role: ElemRole::Inline,
        lower,
        lower_block: None,
        lower_inline: Some(lower_escape_inline),
        extend_folded: None,
        group_blocks: None,
        coalesce_inline: None,
        slots: &[],
        spell: None,
        command: None,
    },
};

pub const SPACE_SPEC: ElementSpec = ElementSpec {
    id: RuleId::HARD_BREAK_SPACE,
    name: "hard_break_space",
    phase: Phase::InlineLexical,
    feature: None,
    starts: ByteMask::NONE,
    before: &[],
    after: &[],
    requires: &[],
    block: None,
    inline: Some(InlineHooks {
        is_tail_space_break: true,
        ..InlineHooks::simple(scan_space_stub, None)
    }),
    semantic: SemanticHooks {
        role: ElemRole::Inline,
        lower,
        lower_block: None,
        lower_inline: Some(lower_space_inline),
        extend_folded: None,
        group_blocks: None,
        coalesce_inline: None,
        slots: &[],
        spell: None,
        command: None,
    },
};

fn scan_space_stub(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    InlineOutcome::Miss(Miss::Refused {
        at: probe.cursor.pos(),
    })
}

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

    let slash_end = (pos + 1).min(probe.host_bounds.end);
    let end = (pos + len).min(probe.host_bounds.end);
    probe.emit_delimiter(
        Bounds::new(pos, slash_end),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::HARD_BREAK_ESCAPE,
    );
    if slash_end < end {
        probe.sink.push_leaf(
            Bounds::new(slash_end, end),
            crate::contract::RecTag::SPACE,
            1,
            RuleId::HARD_BREAK_ESCAPE.0,
        );
    }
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

fn lower_escape_inline(
    _view: &LowerView<'_>,
    _state: ElemState,
    _children: Vec<BuiltChild>,
    _block_anc: Option<String>,
    _block_attrs: Attributes,
) -> InlineNodeAction {
    InlineNodeAction::EscapeHardBreak(Kind::LineBreak)
}

fn lower_space_inline(
    _view: &LowerView<'_>,
    _state: ElemState,
    _children: Vec<BuiltChild>,
    _block_anc: Option<String>,
    _block_attrs: Attributes,
) -> InlineNodeAction {
    InlineNodeAction::SpaceHardBreak(Kind::LineBreak)
}

fn lower(_view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    Kind::LineBreak
}
