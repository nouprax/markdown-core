//! Isolated `L3` URI & email autolink (`<https://...>` / `<user@host>`) element.

use crate::ast::{Bounds, Destination, Kind, Node};
use crate::contract::{ElemState, MarkRole, MarkState, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::probe::{
    ByteMask, ElementSpec, InlineHooks, InlineOutcome, InlineProbe, LowerView, SemanticHooks,
};
use crate::util::constant::{AUTOLINK_DOMAIN_SIZE_MAX, AUTOLINK_SCHEME_SIZE_MAX};
use crate::util::parts::decode_refs_str;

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
    inline: Some(InlineHooks {
        forms_link: true,
        attaches_inline_attrs: crate::kernel::probe::accepts_inline_attrs,
        ..InlineHooks::simple(scan, None)
    }),
    semantic: SemanticHooks::inline(lower),
};

const fn is_email_atext(byte: u8) -> bool {
    matches!(
        byte,
        b'!'
            | b'#'..=b'\''
            | b'*'
            | b'+'
            | b'-'..=b'9'
            | b'='
            | b'?'
            | b'A'..=b'Z'
            | b'^'..=b'~'
    )
}

fn finish_email_tail(
    cur: &mut crate::text::RopeCursor<'_>,
    host_end: usize,
) -> Result<usize, Miss> {
    loop {
        let Some(first) = cur.peek() else {
            return Err(Miss::Exhausted { read_to: host_end });
        };
        if !first.is_ascii_alphanumeric() {
            return Err(Miss::Refused {
                at: (cur.pos() + 1).min(host_end),
            });
        }
        cur.step(1);
        let mut size = 1usize;
        let mut last_was_dash = false;
        loop {
            let Some(b) = cur.peek() else {
                return Err(Miss::Exhausted { read_to: host_end });
            };
            if !last_was_dash && b == b'.' {
                cur.step(1);
                break;
            }
            if !last_was_dash && b == b'>' {
                return Ok(cur.pos());
            }
            if (b.is_ascii_alphanumeric() || b == b'-') && size < AUTOLINK_DOMAIN_SIZE_MAX {
                size += 1;
                last_was_dash = b == b'-';
                cur.step(1);
            } else {
                return Err(Miss::Refused {
                    at: (cur.pos() + 1).min(host_end),
                });
            }
        }
    }
}

fn scan_autolink_inner(
    cur: &mut crate::text::RopeCursor<'_>,
    host_end: usize,
) -> Result<(usize, bool), Miss> {
    let Some(first) = cur.peek() else {
        return Err(Miss::Exhausted { read_to: host_end });
    };
    if first == b'@' {
        return Err(Miss::Refused {
            at: (cur.pos() + 1).min(host_end),
        });
    }
    if first.is_ascii_alphabetic() {
        cur.step(1);
        let mut scheme_len = 1usize;
        loop {
            let Some(b) = cur.peek() else {
                return Err(Miss::Exhausted { read_to: host_end });
            };
            if b == b':' && scheme_len >= 2 {
                cur.step(1);
                loop {
                    let Some(ub) = cur.peek() else {
                        return Err(Miss::Exhausted { read_to: host_end });
                    };
                    if ub == b'>' {
                        return Ok((cur.pos(), false));
                    }
                    if ub <= 0x1F || matches!(ub, b' ' | b'<' | 0x7F) {
                        return Err(Miss::Refused {
                            at: (cur.pos() + 1).min(host_end),
                        });
                    }
                    cur.step(1);
                }
            }
            if (b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
                && scheme_len < AUTOLINK_SCHEME_SIZE_MAX
            {
                scheme_len += 1;
                cur.step(1);
            } else {
                break;
            }
        }
    } else if is_email_atext(first) {
        cur.step(1);
    } else {
        return Err(Miss::Refused {
            at: (cur.pos() + 1).min(host_end),
        });
    }

    loop {
        let Some(b) = cur.peek() else {
            return Err(Miss::Exhausted { read_to: host_end });
        };
        if b == b'@' {
            cur.step(1);
            let close_pos = finish_email_tail(cur, host_end)?;
            return Ok((close_pos, true));
        }
        if is_email_atext(b) {
            cur.step(1);
        } else {
            return Err(Miss::Refused {
                at: (cur.pos() + 1).min(host_end),
            });
        }
    }
}

fn scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let mut cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() != Some(b'<') {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }

    cur.step(1);
    let inner_start = cur.pos();
    probe.note_opened(inner_start);

    let (stop_pos, is_email) = match scan_autolink_inner(&mut cur, probe.host_bounds.end) {
        Ok(found) => found,
        Err(miss) => return InlineOutcome::Miss(miss),
    };

    cur.step(1);
    let close_end = cur.pos();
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
