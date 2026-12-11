//! Isolated `L3` GFM protocol (`http://`, `https://`, `ftp://`), `www.`, & `Phase::PostText`
//! email (`user@host`, `mailto:`, `xmpp:`) autolink literal elements.

use crate::ast::{Bounds, Destination, Kind, Node};
use crate::contract::{ElemState, Feature, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::inline::is_atext_byte;
use crate::kernel::probe::{
    ByteMask, ElementSpec, InlineHooks, InlineOutcome, InlineProbe, LowerView, PostTextHit,
    SemanticHooks,
};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::AUTOLINK_LITERAL,
    name: "autolink_literal",
    phase: Phase::InlineLexical,
    feature: Some(Feature::AutolinkLiteral),
    starts: ByteMask::of(b"hHfFwW:"),
    before: &[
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
        depends_on_bra_ctx_bytes: ByteMask::of(b"hHfFwW"),
        forms_link: true,
        ..InlineHooks::simple(scan, None)
    }),
    semantic: SemanticHooks::inline(lower),
};

pub const EMAIL_SPEC: ElementSpec = ElementSpec {
    id: RuleId::EMAIL_AUTOLINK,
    name: "email_autolink",
    phase: Phase::PostText,
    feature: Some(Feature::AutolinkLiteral),
    starts: ByteMask::of(b"@"),
    before: &[],
    after: &[],
    requires: &[],
    block: None,
    inline: Some(InlineHooks {
        forms_link: true,
        scan_post_text: Some(scan_email_post_text),
        ..InlineHooks::simple(scan_post_noop, None)
    }),
    semantic: SemanticHooks::inline(lower_email),
};

fn scan_post_noop(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    InlineOutcome::Miss(Miss::Refused {
        at: probe.cursor.pos(),
    })
}

fn valid_www_prev(prev: Option<char>) -> bool {
    matches!(
        prev,
        None | Some(' ' | '\t' | '\n' | '\r' | '*' | '_' | '~' | '(')
    )
}

fn valid_protocol_prev(prev: Option<char>) -> bool {
    !prev.is_some_and(|ch| ch.is_ascii_alphabetic())
}

fn match_ci_prefix(probe: &InlineProbe<'_, '_>, prefix_lower: &[u8]) -> Option<usize> {
    let mut cur = probe.cursor;
    if cur.left() < prefix_lower.len() {
        return None;
    }
    for &want in prefix_lower {
        let seen = cur.peek()?;
        if seen.to_ascii_lowercase() != want {
            return None;
        }
        cur.step(1);
    }
    Some(cur.pos())
}

fn scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let pos = probe.cursor.pos();
    if probe.cursor.peek() == Some(b':') {
        let mut after_cur = probe.cursor;
        after_cur.step(1);
        let after_colon = after_cur.pos();
        let (ok, read_to) = probe
            .ahead
            .scan_colon_email(after_colon, probe.host_bounds.end);
        let reach = read_to.max(after_colon);
        return if ok {
            InlineOutcome::Plain {
                next_pos: after_colon,
                read_to: reach,
            }
        } else {
            InlineOutcome::Miss(Miss::Refused { at: reach })
        };
    }

    if probe.in_label {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }

    let (is_www, domain_from) = if let Some(after_www) = match_ci_prefix(probe, b"www.") {
        if !valid_www_prev(probe.prev_scalar) && !probe.after_note_open {
            return InlineOutcome::Miss(Miss::Refused {
                at: after_www.min(probe.host_bounds.end),
            });
        }
        (true, pos)
    } else if let Some(after_https) = match_ci_prefix(probe, b"https://") {
        if !valid_protocol_prev(probe.prev_scalar) {
            return InlineOutcome::Miss(Miss::Refused {
                at: after_https.min(probe.host_bounds.end),
            });
        }
        (false, after_https)
    } else if let Some(after_http) = match_ci_prefix(probe, b"http://") {
        if !valid_protocol_prev(probe.prev_scalar) {
            return InlineOutcome::Miss(Miss::Refused {
                at: after_http.min(probe.host_bounds.end),
            });
        }
        (false, after_http)
    } else if let Some(after_ftp) = match_ci_prefix(probe, b"ftp://") {
        if !valid_protocol_prev(probe.prev_scalar) {
            return InlineOutcome::Miss(Miss::Refused {
                at: after_ftp.min(probe.host_bounds.end),
            });
        }
        (false, after_ftp)
    } else {
        let read_to = (pos + 8).min(probe.host_bounds.end);
        return InlineOutcome::Miss(Miss::Refused { at: read_to });
    };

    let extent = probe
        .ahead
        .find_url_extent(domain_from, probe.in_bracket, probe.host_bounds.end);
    if !extent.valid || extent.end <= domain_from {
        return InlineOutcome::Miss(Miss::Refused {
            at: extent.read_to.max(domain_from),
        });
    }

    probe.emit_content(Bounds::new(pos, extent.end), false);
    InlineOutcome::Atom {
        next_pos: extent.end,
        read_to: extent.read_to.max(extent.end),
        state: ElemState {
            rule: RuleId::AUTOLINK_LITERAL,
            flag: u16::from(is_www),
            word_a: 0,
            word_b: 0,
            aux: NONE_LINK,
        },
    }
}

fn scan_email_post_text(_features: u64, bytes: &[u8], out: &mut Vec<PostTextHit>) {
    let mut at = 0usize;
    let mut floor = 0usize;

    while at < bytes.len() {
        if bytes[at] == b'@' {
            let mut user_start = at;
            while user_start > floor && is_atext_byte(bytes[user_start - 1]) {
                user_start -= 1;
            }
            if user_start < at {
                let (full_start, proto_flag) = scan_email_proto(bytes, floor, user_start);
                if let Some(end) = scan_email_domain(bytes, at + 1, proto_flag == 2) {
                    let addr_str = core::str::from_utf8(&bytes[full_start..end]).unwrap_or("");
                    let dest = if proto_flag == 0 {
                        format!("mailto:{addr_str}")
                    } else {
                        addr_str.to_string()
                    };
                    out.push(PostTextHit {
                        decoded_bounds: Bounds::new(full_start, end),
                        flag: proto_flag,
                        aux_text: Some(dest.into_boxed_str()),
                    });
                    at = end;
                    floor = end;
                    continue;
                }
            }
        }
        at += 1;
    }
}

fn scan_email_proto(bytes: &[u8], floor: usize, user_start: usize) -> (usize, u16) {
    if user_start > floor && bytes[user_start - 1] == b':' {
        let mut p = user_start - 1;
        while p > floor && bytes[p - 1].is_ascii_alphanumeric() {
            p -= 1;
        }
        let scheme = &bytes[p..user_start - 1];
        if scheme == b"xmpp" {
            return (p, 2);
        }
        if scheme == b"mailto" {
            return (p, 1);
        }
    }
    (user_start, 0)
}

fn scan_email_domain(bytes: &[u8], start: usize, is_xmpp: bool) -> Option<usize> {
    let mut idx = start;
    let mut has_dot = false;
    while idx < bytes.len() {
        match bytes[idx] {
            b'-' | b'_' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => {}
            b'/' if is_xmpp => {}
            b'.' if idx + 1 < bytes.len() && bytes[idx + 1].is_ascii_alphanumeric() => {
                has_dot = true;
            }
            _ => break,
        }
        idx += 1;
    }
    if idx > start
        && has_dot
        && matches!(bytes[idx - 1], b'.' | b'A'..=b'Z' | b'a'..=b'z')
        && bytes.get(idx) != Some(&b'@')
    {
        Some(idx)
    } else {
        None
    }
}

fn lower(view: &LowerView<'_>, state: ElemState, _children: Vec<Node>) -> Kind {
    let literal = view.unescape_host(&view.raw_str());
    let dest = if state.flag == 1 {
        format!("http://{literal}")
    } else {
        literal.clone()
    };
    Kind::Link {
        dest: Destination::Url(dest),
        title: None,
        content: vec![Node::new(Kind::Text { literal }, view.bounds)],
    }
}

fn lower_email(view: &LowerView<'_>, state: ElemState, children: Vec<Node>) -> Kind {
    let dest = view.aux_text(state.aux).unwrap_or("").to_string();
    Kind::Link {
        dest: Destination::Url(dest),
        title: None,
        content: children,
    }
}
