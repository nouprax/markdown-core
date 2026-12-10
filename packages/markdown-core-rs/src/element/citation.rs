//! Isolated `L3` Pandoc citation key (`@key`, `-@key`, `@{braced}`) & Stage-C post-text email element.

use crate::ast::{Bounds, Destination, Kind, Mode, Node, Referent};
use crate::contract::{ElemState, Feature, MarkRole, MarkState, Miss, Phase, RuleId};
use crate::kernel::inline::{RAW_CLOSE_HTML_CDATA, RAW_CLOSE_HTML_COMMENT, RAW_CLOSE_HTML_PI};
use crate::kernel::probe::{
    ByteMask, ElementSpec, InlineHooks, InlineOutcome, InlineProbe, LowerView, SemanticHooks,
    SlotSpec,
};
use crate::text::RopeCursor;
use crate::util::classes::{classes, LETTER, NUMBER};
use crate::util::constant::HTML_CDATA_PREFIX;
use crate::util::parts::{match_autolink_kind, scan_attributes, scan_html_tag_alone};

pub const INLINE_SPEC: ElementSpec = ElementSpec {
    id: RuleId::CITATION_INLINE,
    name: "citation_inline",
    phase: Phase::InlineLexical,
    feature: Some(Feature::Citations),
    starts: ByteMask::of(b"-@"),
    before: &[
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
        slots: &[SlotSpec::one(7, b"@"), SlotSpec::enclosed(7, b"@{", b"}")],
        spell: None,
        command: None,
    },
};

pub const POST_TEXT_SPEC: ElementSpec = ElementSpec {
    id: RuleId::TEXT_POST,
    name: "text_post_resolve",
    phase: Phase::PostText,
    feature: None,
    starts: ByteMask::of(b"@#:"),
    before: &[],
    after: &[],
    requires: &[],
    block: None,
    inline: None,
    semantic: SemanticHooks {
        lower: lower_email_autolink,
        slots: &[],
        spell: None,
        command: None,
    },
};

pub fn is_cite_key_char(ch: Option<char>) -> bool {
    ch.is_some_and(|c| c == '_' || (classes(c) & (LETTER | NUMBER)) != 0)
}

const fn is_bare_joiner(byte: u8) -> bool {
    matches!(
        byte,
        b':' | b'.' | b'#' | b'$' | b'%' | b'&' | b'-' | b'+' | b'?' | b'<' | b'>' | b'~' | b'/'
    )
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum OpaqueInBrace {
    Unmatched,
    Matched(usize),
    RefusedAt(usize),
}

fn extend_with_inline_attrs(probe: &InlineProbe<'_, '_>, end: usize) -> usize {
    let store = probe.cursor.store();
    if probe.has_feature(Feature::Attributes)
        && end < probe.host_bounds.end
        && store.byte_at(end) == Some(b'{')
    {
        if let Ok(parsed) = scan_attributes(store, end, probe.host_bounds.end, false) {
            return parsed.end_pos;
        }
    }
    end
}

fn finish_opaque_span(cur: RopeCursor<'_>, end: usize) -> OpaqueInBrace {
    let mut check = cur;
    while check.pos() < end {
        if matches!(check.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            return OpaqueInBrace::RefusedAt(check.pos() + 1);
        }
        check.step(1);
    }
    OpaqueInBrace::Matched(end)
}

fn probe_opaque_code_in_brace(
    probe: &InlineProbe<'_, '_>,
    mut cur: RopeCursor<'_>,
    prev_code: u8,
) -> OpaqueInBrace {
    if prev_code == b'`' {
        return OpaqueInBrace::Unmatched;
    }
    let start = cur.pos();
    let base = cur;
    while cur.peek() == Some(b'`') {
        cur.step(1);
    }
    let open_end = cur.pos();
    let ticks = open_end - start;
    if ticks == 0 {
        return OpaqueInBrace::Unmatched;
    }
    let Some(close) = probe
        .ahead
        .find_tick_run(open_end, ticks, probe.host_bounds.end)
    else {
        return OpaqueInBrace::Unmatched;
    };
    let full_end = extend_with_inline_attrs(probe, close.end);
    finish_opaque_span(base, full_end)
}

fn probe_autolink_in_brace(probe: &InlineProbe<'_, '_>, cur: RopeCursor<'_>) -> Option<usize> {
    let start = cur.pos();
    let inner_start = start + 1;
    let (stop_pos, stop_byte) = probe
        .ahead
        .find_autolink_stop(inner_start, probe.host_bounds.end)?;
    if stop_byte != b'>' {
        return None;
    }
    let mut raw = Vec::with_capacity(stop_pos - inner_start);
    let mut scan_cur = cur;
    scan_cur.advance_to(inner_start);
    while scan_cur.pos() < stop_pos {
        if let Some(b) = scan_cur.peek() {
            raw.push(b);
        }
        scan_cur.step(1);
    }
    match_autolink_kind(&raw)?;
    Some(extend_with_inline_attrs(probe, stop_pos + 1))
}

fn probe_opaque_chevron_in_brace(
    probe: &InlineProbe<'_, '_>,
    cur: RopeCursor<'_>,
) -> OpaqueInBrace {
    let start = cur.pos();
    if cur.peek() != Some(b'<') {
        return OpaqueInBrace::Unmatched;
    }
    let Some(second) = cur.peek_rel(1) else {
        return OpaqueInBrace::Unmatched;
    };
    let html_end_opt = if second == b'?' {
        probe
            .ahead
            .find_raw_close(start + 2, RAW_CLOSE_HTML_PI, probe.host_bounds.end)
            .map(|b| b.end)
    } else if second == b'!' {
        match cur.peek_rel(2) {
            Some(b'-') if cur.peek_rel(3) == Some(b'-') => {
                if cur.peek_rel(4) == Some(b'>') {
                    Some(start + 5)
                } else if cur.peek_rel(4) == Some(b'-') && cur.peek_rel(5) == Some(b'>') {
                    Some(start + 6)
                } else {
                    probe
                        .ahead
                        .find_raw_close(start + 4, RAW_CLOSE_HTML_COMMENT, probe.host_bounds.end)
                        .map(|b| b.end)
                }
            }
            Some(c) if c.is_ascii_alphabetic() => {
                let mut d = cur;
                d.step(3);
                let mut found = None;
                while let Some(b) = d.peek() {
                    d.step(1);
                    if b == b'>' {
                        found = Some(d.pos());
                        break;
                    }
                }
                found
            }
            Some(b'[') => {
                let mut d = cur;
                d.step(3);
                let mut ok = true;
                for &exp in &HTML_CDATA_PREFIX {
                    if d.peek() == Some(exp) {
                        d.step(1);
                    } else {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    probe
                        .ahead
                        .find_raw_close(d.pos(), RAW_CLOSE_HTML_CDATA, probe.host_bounds.end)
                        .map(|b| b.end)
                } else {
                    None
                }
            }
            _ => None,
        }
    } else {
        scan_html_tag_alone(cur.store(), start, probe.host_bounds.end).ok()
    };

    let Some(end) = html_end_opt.or_else(|| probe_autolink_in_brace(probe, cur)) else {
        return OpaqueInBrace::Unmatched;
    };
    finish_opaque_span(cur, end)
}

fn scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let mut cur = probe.cursor;
    let pos = cur.pos();
    if is_cite_key_char(probe.prev_scalar) {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }

    let suppress = cur.peek() == Some(b'-');
    let marker_end = if suppress {
        if cur.peek_rel(1) != Some(b'@') {
            let miss = if cur.left() < 2 {
                Miss::Exhausted {
                    read_to: probe.host_bounds.end,
                }
            } else {
                Miss::Refused {
                    at: (pos + 2).min(probe.host_bounds.end),
                }
            };
            return InlineOutcome::Miss(miss);
        }
        pos + 2
    } else if cur.peek() == Some(b'@') {
        pos + 1
    } else {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    };

    cur.advance_to(marker_end);
    // 1. Braced key: `@{...}`
    if cur.peek() == Some(b'{') {
        cur.step(1);
        let key_start = cur.pos();
        let mut depth = 0usize;
        let mut slash_run = 0usize;
        let mut prev_byte = b'{';
        while let Some(b) = cur.peek() {
            let at = cur.pos();
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                return InlineOutcome::Miss(Miss::Refused { at: at + 1 });
            }
            if b == b'}' && prev_byte == b'{' {
                return InlineOutcome::Miss(Miss::Refused { at: at + 1 });
            }
            if b == b'}' && depth == 0 {
                let key_end = at;
                let close_end = at + 1;
                let key_str = extract_cursor_str(probe.cursor, key_start, key_end);
                let key_slot = probe.push_text(key_str);
                probe.emit_delimiter(
                    Bounds::new(pos, key_start),
                    MarkRole::Open,
                    MarkState::Paired,
                    RuleId::CITATION_INLINE,
                );
                probe.emit_content(Bounds::new(key_start, key_end), false);
                probe.emit_delimiter(
                    Bounds::new(key_end, close_end),
                    MarkRole::Close,
                    MarkState::Paired,
                    RuleId::CITATION_INLINE,
                );
                return InlineOutcome::Atom {
                    next_pos: close_end,
                    read_to: close_end,
                    state: ElemState {
                        rule: RuleId::CITATION_INLINE,
                        flag: u16::from(suppress) | 2,
                        word_a: 0,
                        word_b: 0,
                        aux: key_slot,
                    },
                };
            }
            if slash_run.is_multiple_of(2) {
                if b == b'`' {
                    match probe_opaque_code_in_brace(probe, cur, prev_byte) {
                        OpaqueInBrace::Matched(op_end) => {
                            cur.advance_to(op_end);
                            slash_run = 0;
                            prev_byte = b'`';
                            continue;
                        }
                        OpaqueInBrace::RefusedAt(err_at) => {
                            return InlineOutcome::Miss(Miss::Refused {
                                at: err_at.min(probe.host_bounds.end),
                            });
                        }
                        OpaqueInBrace::Unmatched => {
                            while cur.peek() == Some(b'`') {
                                cur.step(1);
                            }
                            slash_run = 0;
                            prev_byte = b'`';
                            continue;
                        }
                    }
                } else if b == b'<' {
                    match probe_opaque_chevron_in_brace(probe, cur) {
                        OpaqueInBrace::Matched(op_end) => {
                            cur.advance_to(op_end);
                            slash_run = 0;
                            prev_byte = b'>';
                            continue;
                        }
                        OpaqueInBrace::RefusedAt(err_at) => {
                            return InlineOutcome::Miss(Miss::Refused {
                                at: err_at.min(probe.host_bounds.end),
                            });
                        }
                        OpaqueInBrace::Unmatched => {}
                    }
                }
            }
            if b == b'{' {
                depth += 1;
            } else if b == b'}' {
                depth -= 1;
            }
            if b == b'\\' {
                slash_run += 1;
            } else {
                slash_run = 0;
            }
            prev_byte = b;
            cur.step(1);
        }
        return InlineOutcome::Miss(Miss::Exhausted {
            read_to: probe.host_bounds.end,
        });
    }

    // 2. Bare key: `key_char *key_char *(joiner 1*key_char)`
    let key_start = cur.pos();
    let Some(first_ch) = cur.peek_char() else {
        return InlineOutcome::Miss(Miss::Exhausted {
            read_to: probe.host_bounds.end,
        });
    };
    if !is_cite_key_char(Some(first_ch)) {
        return InlineOutcome::Miss(Miss::Refused {
            at: (key_start + first_ch.len_utf8()).min(probe.host_bounds.end),
        });
    }
    cur.step(first_ch.len_utf8());
    let mut key_end = cur.pos();
    let mut max_read = key_end;

    loop {
        if let Some(ch) = cur.peek_char() {
            if is_cite_key_char(Some(ch)) {
                cur.step(ch.len_utf8());
                key_end = cur.pos();
                max_read = max_read.max(key_end);
                continue;
            }
            if ch.is_ascii() && is_bare_joiner(ch as u8) {
                let mut look = cur;
                look.step(1);
                max_read = max_read.max(look.pos());
                if let Some(after_sep) = look.peek_char() {
                    max_read = max_read.max(look.pos() + after_sep.len_utf8());
                    if is_cite_key_char(Some(after_sep)) {
                        look.step(after_sep.len_utf8());
                        cur = look;
                        key_end = cur.pos();
                        continue;
                    }
                }
            } else {
                max_read = max_read.max(cur.pos() + ch.len_utf8());
            }
        }
        break;
    }

    let key_str = extract_cursor_str(probe.cursor, key_start, key_end);
    let key_slot = probe.push_text(key_str);
    probe.emit_delimiter(
        Bounds::new(pos, key_start),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::CITATION_INLINE,
    );
    probe.emit_content(Bounds::new(key_start, key_end), false);

    InlineOutcome::Atom {
        next_pos: key_end,
        read_to: max_read.min(probe.host_bounds.end),
        state: ElemState {
            rule: RuleId::CITATION_INLINE,
            flag: u16::from(suppress),
            word_a: 0,
            word_b: 0,
            aux: key_slot,
        },
    }
}

fn extract_cursor_str(mut cur: RopeCursor<'_>, start: usize, end: usize) -> String {
    cur.advance_to(start);
    let mut raw = Vec::with_capacity(end.saturating_sub(start));
    while cur.pos() < end {
        if let Some(b) = cur.peek() {
            raw.push(b);
        }
        cur.step(1);
    }
    String::from_utf8(raw).unwrap_or_default()
}

fn lower(view: &LowerView<'_>, state: ElemState, _children: Vec<Node>) -> Kind {
    let key = view.aux_text(state.aux).unwrap_or("").to_string();
    let suppress = (state.flag & 1) != 0;
    let mode = if suppress {
        Mode::SuppressAuthor
    } else {
        Mode::AuthorInText
    };
    let citation = Node::new(
        Kind::Citation {
            referent: Referent::Bib { key, mode },
            prefix: Vec::new(),
            suffix: Vec::new(),
        },
        view.bounds,
    );
    Kind::Cite {
        citations: vec![citation],
    }
}

fn lower_email_autolink(view: &LowerView<'_>, state: ElemState, children: Vec<Node>) -> Kind {
    let dest = view.aux_text(state.aux).unwrap_or("").to_string();
    Kind::Link {
        dest: Destination::Url(dest),
        title: None,
        content: children,
    }
}
