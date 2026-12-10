//! Isolated `L3` URI & email autolink (`<https://...>` / `<user@host>`) element.

use crate::ast::{Bounds, Destination, Kind, Node};
use crate::contract::{ElemState, MarkRole, MarkState, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::probe::{
    ByteMask, ElementSpec, InlineHooks, InlineOutcome, InlineProbe, LowerView, SemanticHooks,
};
use crate::util::parts::{decode_refs_str, match_autolink_kind};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::AUTOLINK,
    name: "autolink",
    phase: Phase::InlineLexical,
    feature: None,
    starts: ByteMask::of(b"<"),
    before: &[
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
    let mut cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() != Some(b'<') {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }

    let inner_start = pos + 1;
    let Some((stop_pos, stop_byte)) = probe
        .ahead
        .find_autolink_stop(inner_start, probe.host_bounds.end)
    else {
        return InlineOutcome::Miss(Miss::Exhausted {
            read_to: probe.host_bounds.end,
        });
    };
    if stop_byte != b'>' {
        return InlineOutcome::Miss(Miss::Refused {
            at: (stop_pos + 1).min(probe.host_bounds.end),
        });
    }

    let len = stop_pos - inner_start;
    let mut raw = Vec::with_capacity(len);
    cur.advance_to(inner_start);
    while cur.pos() < stop_pos {
        if let Some(b) = cur.peek() {
            raw.push(b);
        }
        cur.step(1);
    }

    let Some(is_email) = match_autolink_kind(&raw) else {
        return InlineOutcome::Miss(Miss::Refused { at: stop_pos + 1 });
    };

    let close_end = stop_pos + 1;
    probe.emit_delimiter(
        Bounds::new(pos, inner_start),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::AUTOLINK,
    );
    if inner_start < stop_pos {
        probe.emit_content(Bounds::new(inner_start, stop_pos), false);
    }
    probe.emit_delimiter(
        Bounds::new(stop_pos, close_end),
        MarkRole::Close,
        MarkState::Paired,
        RuleId::AUTOLINK,
    );

    InlineOutcome::Atom {
        next_pos: close_end,
        read_to: close_end,
        state: ElemState {
            rule: RuleId::AUTOLINK,
            flag: u16::from(is_email),
            word_a: 0,
            word_b: 0,
            aux: NONE_LINK,
        },
    }
}

fn lower(view: &LowerView<'_>, state: ElemState, _children: Vec<Node>) -> Kind {
    let raw_inner = view.content_str();
    let decoded = decode_refs_str(&raw_inner);
    let dest = if state.flag == 1 {
        format!("mailto:{decoded}")
    } else {
        decoded.clone()
    };
    let content = if view.content_bounds.start < view.content_bounds.end {
        vec![Node::new(
            Kind::Text { literal: decoded },
            view.content_bounds,
        )]
    } else {
        Vec::new()
    };
    Kind::Link {
        dest: Destination::Url(dest),
        title: None,
        content,
    }
}
