//! Isolated `L3` GFM protocol (`http://`, `https://`, `ftp://`), `www.`, & `Phase::PostText`
//! email (`user@host`, `mailto:`, `xmpp:`) autolink literal elements.

use crate::ast::{Bounds, Destination, Kind, Node};
use crate::contract::{ElemState, Feature, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::inline::is_atext_byte;
use crate::kernel::probe::{
    ByteMask, ElementSpec, InlineHooks, InlineOutcome, InlineProbe, LowerView, PostTextHit,
    SemanticHooks,
};

use crate::text::TextStore;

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
        veto_cut_at: Some(veto_url_prefix_cut),
        piece_filter_bytes: ByteMask::of(b".:"),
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
        is_cross_seam_post_text: true,
        scan_post_text: Some(scan_email_post_text),
        ..InlineHooks::simple(scan_post_noop, None)
    }),
    semantic: SemanticHooks::inline(lower_email),
};

fn veto_url_prefix_cut(
    store: &TextStore,
    (from, line_no_eol, pos): (usize, usize, usize),
    (_prev2, prev1, byte): (u8, u8, u8),
) -> bool {
    const PREV_MASK: ByteMask = ByteMask::of(b"hHfFwWtTpPsS");
    const NEXT_MASK: ByteMask = ByteMask::of(b"wWtTpPsS.:");
    if !PREV_MASK.has(prev1) || !NEXT_MASK.has(byte) {
        return false;
    }
    let lo = pos.saturating_sub(5).max(from);
    let hi = (pos + 5).min(line_no_eol);
    if hi <= lo {
        return false;
    }
    let mut win = [0u8; 10];
    let mut len = 0usize;
    let mut chunks = store.raw_chunks(lo, hi);
    while let Some(ch) = chunks.next_bytes() {
        for &b in ch {
            win[len] = b.to_ascii_lowercase();
            len += 1;
        }
    }
    let rel_pos = pos - lo;
    for pat in [b"www.".as_slice(), b"http:", b"https:", b"ftp:"] {
        if len >= pat.len() {
            for s in 0..=(len - pat.len()) {
                let e = s + pat.len();
                if s < rel_pos && rel_pos < e && &win[s..e] == pat {
                    return true;
                }
            }
        }
    }
    false
}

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

fn match_ci_prefix(probe: &InlineProbe<'_, '_>, prefix_lower: &[u8]) -> Result<usize, usize> {
    let mut cur = probe.cursor;
    for &want in prefix_lower {
        let Some(seen) = cur.peek() else {
            return Err(cur.pos());
        };
        if seen.to_ascii_lowercase() != want {
            return Err((cur.pos() + 1).min(probe.host_bounds.end));
        }
        cur.step(1);
    }
    Ok(cur.pos())
}

fn scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let pos = probe.cursor.pos();
    let Some(head_b) = probe.cursor.peek() else {
        return InlineOutcome::Miss(Miss::Refused { at: pos });
    };
    if head_b == b':' {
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

    let (is_www, domain_from) = match head_b.to_ascii_lowercase() {
        b'w' => match match_ci_prefix(probe, b"www.") {
            Ok(after_www) => {
                if !valid_www_prev(probe.prev_scalar) && !probe.after_note_open {
                    return InlineOutcome::Miss(Miss::Refused {
                        at: after_www.min(probe.host_bounds.end),
                    });
                }
                (true, pos)
            }
            Err(read_to) => return InlineOutcome::Miss(Miss::Refused { at: read_to }),
        },
        b'f' => match match_ci_prefix(probe, b"ftp://") {
            Ok(after_ftp) => {
                if !valid_protocol_prev(probe.prev_scalar) {
                    return InlineOutcome::Miss(Miss::Refused {
                        at: after_ftp.min(probe.host_bounds.end),
                    });
                }
                (false, after_ftp)
            }
            Err(read_to) => return InlineOutcome::Miss(Miss::Refused { at: read_to }),
        },
        b'h' => match (
            match_ci_prefix(probe, b"https://"),
            match_ci_prefix(probe, b"http://"),
        ) {
            (Ok(after_https), _) => {
                if !valid_protocol_prev(probe.prev_scalar) {
                    return InlineOutcome::Miss(Miss::Refused {
                        at: after_https.min(probe.host_bounds.end),
                    });
                }
                (false, after_https)
            }
            (_, Ok(after_http)) => {
                if !valid_protocol_prev(probe.prev_scalar) {
                    return InlineOutcome::Miss(Miss::Refused {
                        at: after_http.min(probe.host_bounds.end),
                    });
                }
                (false, after_http)
            }
            (Err(err_a), Err(err_b)) => {
                return InlineOutcome::Miss(Miss::Refused {
                    at: err_a.max(err_b),
                });
            }
        },
        _ => {
            return InlineOutcome::Miss(Miss::Refused {
                at: (pos + 1).min(probe.host_bounds.end),
            });
        }
    };

    if probe.in_label() {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }

    let in_bra = probe.in_bracket();
    let extent = probe
        .ahead
        .find_url_extent(domain_from, in_bra, probe.host_bounds.end);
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
    let full_literal = if view.whole_in_window {
        view.unescape_host(&view.raw_str())
    } else {
        view.unescape_host(&view.text.slice_str(view.actual_bounds))
    };
    let dest = if state.flag == 1 {
        format!("http://{full_literal}")
    } else {
        full_literal.clone()
    };
    let content = if view.bounds.start < view.bounds.end {
        let part_literal = if view.whole_in_window {
            full_literal
        } else {
            view.unescape_host(&view.raw_str())
        };
        vec![Node::new(
            Kind::Text {
                literal: part_literal,
            },
            view.bounds,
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

fn lower_email(view: &LowerView<'_>, state: ElemState, children: Vec<Node>) -> Kind {
    let dest = view.aux_text(state.aux).unwrap_or("").to_string();
    Kind::Link {
        dest: Destination::Url(dest),
        title: None,
        content: children,
    }
}
