//! Isolated `L3` HTML5 / numeric / hex character reference (`&amp;`, `&#123;`, `&#x1F;`) element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{ElemState, MarkRole, MarkState, Miss, Phase, RuleId, TapeAux};
use crate::kernel::probe::{
    BuiltChild, ByteMask, ElemRole, ElementSpec, InlineHooks, InlineNodeAction, InlineOutcome,
    InlineProbe, LowerView, PostTextMode, SemanticHooks,
};
use crate::text::TextStore;
use crate::util::character_reference::decode_at;

const fn char_ref_post_text_mode(_: ElemState) -> PostTextMode {
    PostTextMode::DecodedInline
}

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
    inline: Some(InlineHooks {
        post_text_mode: char_ref_post_text_mode,
        decode_for_post_text: Some(decode_for_post_text),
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

const MAX_REF_WINDOW: usize = 40;

fn scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let mut cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() != Some(b'&') {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }

    cur.step(1);
    let amp_end = cur.pos();
    probe.note_opened(amp_end);

    let mut buf = [0u8; MAX_REF_WINDOW];
    buf[0] = b'&';
    let mut len = 1usize;
    let mut num_bounds: Option<Bounds> = None;
    let mut hex_bounds: Option<Bounds> = None;
    let mut max_len = 31usize;
    let mut is_num = false;
    let mut is_hex = false;

    if cur.peek() == Some(b'#') {
        is_num = true;
        max_len = 7;
        let h_start = cur.pos();
        cur.step(1);
        num_bounds = Some(Bounds::new(h_start, cur.pos()));
        buf[len] = b'#';
        len += 1;
        if let Some(xb @ (b'x' | b'X')) = cur.peek() {
            is_hex = true;
            max_len = 6;
            let x_start = cur.pos();
            cur.step(1);
            hex_bounds = Some(Bounds::new(x_start, cur.pos()));
            buf[len] = xb;
            len += 1;
        }
    }

    let val_start = cur.pos();
    let mut val_count = 0usize;
    let mut semi_bounds: Option<Bounds> = None;
    while len < MAX_REF_WINDOW {
        let Some(b) = cur.peek() else {
            return InlineOutcome::Miss(Miss::Exhausted {
                read_to: probe.host_bounds.end,
            });
        };
        if b == b';' && val_count > 0 {
            let s_start = cur.pos();
            cur.step(1);
            semi_bounds = Some(Bounds::new(s_start, cur.pos()));
            buf[len] = b';';
            len += 1;
            break;
        }
        let ok = val_count < max_len
            && if is_hex {
                b.is_ascii_hexdigit()
            } else if is_num {
                b.is_ascii_digit()
            } else {
                b.is_ascii_alphanumeric()
            };
        if !ok {
            return InlineOutcome::Miss(Miss::Refused {
                at: (cur.pos() + 1).min(probe.host_bounds.end),
            });
        }
        buf[len] = b;
        len += 1;
        val_count += 1;
        cur.step(1);
    }

    let Some(sb) = semi_bounds else {
        return InlineOutcome::Miss(Miss::Refused {
            at: (cur.pos() + 1).min(probe.host_bounds.end),
        });
    };

    let Ok(window) = core::str::from_utf8(&buf[..len]) else {
        return InlineOutcome::Miss(Miss::Refused {
            at: sb.end.min(probe.host_bounds.end),
        });
    };
    let Some((decoded, taken)) = decode_at(window, 0) else {
        return InlineOutcome::Miss(Miss::Refused {
            at: sb.end.min(probe.host_bounds.end),
        });
    };
    if taken != len {
        return InlineOutcome::Miss(Miss::Refused {
            at: sb.end.min(probe.host_bounds.end),
        });
    }

    let end = sb.end;
    let text_slot = probe.push_text(decoded);
    probe.emit_delimiter(
        Bounds::new(pos, amp_end),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::CHAR_REFERENCE,
    );
    if let Some(nb) = num_bounds {
        probe.emit_delimiter(
            nb,
            MarkRole::Inner,
            MarkState::Paired,
            RuleId::CHAR_REFERENCE,
        );
    }
    if let Some(xb) = hex_bounds {
        probe.emit_delimiter(
            xb,
            MarkRole::Inner,
            MarkState::Paired,
            RuleId::CHAR_REFERENCE,
        );
    }
    if val_start < sb.start {
        probe.emit_content(Bounds::new(val_start, sb.start), false);
    }
    probe.emit_delimiter(
        sb,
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

fn decode_for_post_text(
    _store: &TextStore,
    aux: &TapeAux,
    state: ElemState,
    _bounds: Bounds,
    out: &mut Vec<u8>,
) {
    if let Some(decoded) = aux.texts.get(state.aux as usize) {
        out.extend_from_slice(decoded.as_bytes());
    }
}

fn lower_inline(
    view: &LowerView<'_>,
    state: ElemState,
    _children: Vec<BuiltChild>,
    _block_anc: Option<String>,
    _block_attrs: Attributes,
) -> InlineNodeAction {
    InlineNodeAction::AppendText {
        literal: view.aux_text(state.aux).unwrap_or("").to_string(),
        written: false,
    }
}

fn lower(view: &LowerView<'_>, state: ElemState, _children: Vec<Node>) -> Kind {
    Kind::Text {
        literal: view.aux_text(state.aux).unwrap_or("").to_string(),
    }
}
