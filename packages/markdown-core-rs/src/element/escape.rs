//! Isolated `L3` ASCII punctuation character escape (`\` + punctuation) element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{ElemState, MarkRole, MarkState, Miss, Phase, RuleId, TapeAux, NONE_LINK};
use crate::kernel::probe::{
    BuiltChild, ByteMask, ElemRole, ElementSpec, InlineHooks, InlineNodeAction, InlineOutcome,
    InlineProbe, LowerView, PostTextMode, SemanticHooks,
};
use crate::text::TextStore;

const fn escape_post_text_mode(_: ElemState) -> PostTextMode {
    PostTextMode::DecodedInline
}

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
    inline: Some(InlineHooks {
        is_escape_prefix: true,
        post_text_mode: escape_post_text_mode,
        decode_for_post_text: Some(decode_for_post_text),
        veto_cut_at: Some(veto_escape_cut),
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

const fn veto_escape_cut(
    _store: &TextStore,
    _span: (usize, usize, usize),
    (prev2, prev1, _byte): (u8, u8, u8),
) -> bool {
    prev1 == b'\\' || (prev2 == b'\\' && matches!(prev1, b' ' | b'\t'))
}

fn scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let mut cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() != Some(b'\\') {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }
    cur.step(1);
    let slash_end = cur.pos();
    probe.note_opened(slash_end);

    let Some(next) = cur.peek() else {
        return InlineOutcome::Miss(Miss::Exhausted {
            read_to: probe.host_bounds.end,
        });
    };
    if !next.is_ascii_punctuation() {
        return InlineOutcome::Miss(Miss::Refused {
            at: (slash_end + 1).min(probe.host_bounds.end),
        });
    }

    cur.step(1);
    let end = cur.pos();
    let mut read_to = end;
    let mut suppressed_for_host = false;
    if let Some(delim) = probe.host_delim {
        if next == b'\\' {
            read_to = (end + 1).min(probe.host_bounds.end);
            if cur.peek() == Some(delim) {
                suppressed_for_host = true;
            }
        }
    }

    probe.emit_lone_delimiter(
        Bounds::new(pos, slash_end),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::CHAR_ESCAPE,
    );
    probe.emit_leaf(
        Bounds::new(slash_end, end),
        crate::contract::RecTag::LITERAL,
        0,
        RuleId::CHAR_ESCAPE.0,
    );

    InlineOutcome::Atom {
        next_pos: end,
        read_to,
        state: ElemState {
            rule: RuleId::CHAR_ESCAPE,
            flag: u16::from(suppressed_for_host) | (u16::from(next) << 8),
            word_a: 0,
            word_b: 0,
            aux: NONE_LINK,
        },
    }
}

#[allow(clippy::cast_possible_truncation)]
fn decode_for_post_text(
    _store: &TextStore,
    _aux: &TapeAux,
    state: ElemState,
    _bounds: Bounds,
    out: &mut Vec<u8>,
) {
    if (state.flag & 1) == 0 {
        out.push((state.flag >> 8) as u8);
    }
}

#[allow(clippy::cast_possible_truncation)]
fn lower_inline(
    _view: &LowerView<'_>,
    state: ElemState,
    _children: Vec<BuiltChild>,
    _block_anc: Option<String>,
    _block_attrs: Attributes,
) -> InlineNodeAction {
    let literal = if (state.flag & 1) != 0 {
        String::new()
    } else {
        char::from((state.flag >> 8) as u8).to_string()
    };
    InlineNodeAction::AppendText {
        literal,
        written: false,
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
