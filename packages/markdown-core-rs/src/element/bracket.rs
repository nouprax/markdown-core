//! Isolated `L3` bracket openers (`^[`, `[^`, `![`, `[`) & unified `]` (`LABEL_END`) closer element.

use crate::ast::{note_end, Bounds, Destination, Kind, Mode, Node, Note, Referent};
use crate::contract::{
    DefKey, ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::pair::{BRA_GROUP_FOOTNOTE, BRA_GROUP_IMAGE, BRA_GROUP_LINK, BRA_GROUP_NOTE};
use crate::kernel::probe::{
    ByteMask, CommandHooks, DraftEvent, ElementSpec, InlineHooks, InlineOutcome, InlineProbe,
    LowerView, PairCheck, PairToken, PairVerdict, SemanticHooks, SlotSpec,
};
use crate::text::TextStore;
use crate::util::classes::normalize_label;
use crate::util::constant::LINK_REFERENCE_SIZE_MAX;
use crate::util::parts::{
    extract_label_dimensions, scan_attributes, scan_destination, scan_link_label, scan_title,
    PipeMode,
};

pub const INLINE_NOTE_SPEC: ElementSpec = ElementSpec {
    id: RuleId::INLINE_NOTE_START,
    name: "inline_note_start",
    phase: Phase::Bracket,
    feature: Some(Feature::InlineNotes),
    starts: ByteMask::of(b"^"),
    before: &[
        RuleId::FOOTNOTE_CALL_START,
        RuleId::IMAGE_START,
        RuleId::LINK_START,
        RuleId::LABEL_END,
    ],
    after: &[],
    requires: &[RuleId::LABEL_END],
    block: None,
    inline: Some(InlineHooks {
        scan: scan_inline_note_open,
        pair: None,
    }),
    semantic: SemanticHooks {
        lower: lower_bracket,
        slots: &[SlotSpec::enclosed(8, b"^[", b"]")],
        spell: None,
        command: Some(CommandHooks::paired("^[", "]")),
    },
};

pub const FOOTNOTE_CALL_SPEC: ElementSpec = ElementSpec {
    id: RuleId::FOOTNOTE_CALL_START,
    name: "footnote_call_start",
    phase: Phase::Bracket,
    feature: Some(Feature::Footnotes),
    starts: ByteMask::of(b"["),
    before: &[RuleId::IMAGE_START, RuleId::LINK_START, RuleId::LABEL_END],
    after: &[],
    requires: &[RuleId::LABEL_END],
    block: None,
    inline: Some(InlineHooks {
        scan: scan_footnote_call_open,
        pair: None,
    }),
    semantic: SemanticHooks {
        lower: lower_bracket,
        slots: &[SlotSpec::enclosed(3, b"[^", b"]")],
        spell: None,
        command: None,
    },
};

pub const IMAGE_START_SPEC: ElementSpec = ElementSpec {
    id: RuleId::IMAGE_START,
    name: "image_start",
    phase: Phase::Bracket,
    feature: None,
    starts: ByteMask::of(b"!"),
    before: &[RuleId::LINK_START, RuleId::LABEL_END],
    after: &[],
    requires: &[RuleId::LABEL_END],
    block: None,
    inline: Some(InlineHooks {
        scan: scan_image_open,
        pair: None,
    }),
    semantic: SemanticHooks {
        lower: lower_bracket,
        slots: &[
            SlotSpec::enclosed(0, b"![", b"]("),
            SlotSpec::enclosed(2, b"![", b"]["),
        ],
        spell: None,
        command: Some(CommandHooks::paired("![", "]()")),
    },
};

pub const LINK_START_SPEC: ElementSpec = ElementSpec {
    id: RuleId::LINK_START,
    name: "link_start",
    phase: Phase::Bracket,
    feature: None,
    starts: ByteMask::of(b"["),
    before: &[RuleId::LABEL_END],
    after: &[],
    requires: &[RuleId::LABEL_END],
    block: None,
    inline: Some(InlineHooks {
        scan: scan_link_open,
        pair: None,
    }),
    semantic: SemanticHooks {
        lower: lower_bracket,
        slots: &[
            SlotSpec::enclosed(0, b"[", b"]("),
            SlotSpec::enclosed(2, b"[", b"]["),
        ],
        spell: None,
        command: Some(CommandHooks::paired("[", "]()")),
    },
};

pub const LABEL_END_SPEC: ElementSpec = ElementSpec {
    id: RuleId::LABEL_END,
    name: "label_end",
    phase: Phase::Bracket,
    feature: None,
    starts: ByteMask::of(b"]"),
    before: &[],
    after: &[],
    requires: &[],
    block: None,
    inline: Some(InlineHooks {
        scan: scan_label_end,
        pair: Some(pair_label_end),
    }),
    semantic: SemanticHooks {
        lower: lower_bracket,
        slots: &[],
        spell: None,
        command: None,
    },
};

pub const SPAN_PAIR_SPEC: ElementSpec = ElementSpec {
    id: RuleId::SPAN_PAIR,
    name: "span_pair",
    phase: Phase::Bracket,
    feature: Some(Feature::Spans),
    starts: ByteMask::NONE,
    before: &[],
    after: &[],
    requires: &[RuleId::LABEL_END],
    block: None,
    inline: None,
    semantic: SemanticHooks {
        lower: lower_bracket,
        slots: &[],
        spell: None,
        command: Some(CommandHooks::paired("[", "]{}")),
    },
};

fn scan_inline_note_open(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() == Some(b'^') && cur.peek_rel(1) == Some(b'[') {
        return InlineOutcome::Candidate {
            next_pos: pos + 2,
            read_to: pos + 2,
            token: PairToken {
                rule: RuleId::INLINE_NOTE_START,
                group: BRA_GROUP_NOTE,
                can_open: true,
                can_close: false,
                run_len: 2,
                flag: 0,
            },
        };
    }
    let miss = if cur.left() < 2 {
        Miss::Exhausted {
            read_to: probe.host_bounds.end,
        }
    } else {
        Miss::Refused {
            at: (pos + 2).min(probe.host_bounds.end),
        }
    };
    InlineOutcome::Miss(miss)
}

fn scan_footnote_call_open(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() == Some(b'[') && cur.peek_rel(1) == Some(b'^') {
        // `[^[` (`InlineNotes` inside `[`) leaves `[` as a normal `LINK_START` so `^[` opens the inline note!
        if probe.has_feature(Feature::InlineNotes) && cur.peek_rel(2) == Some(b'[') {
            return InlineOutcome::Miss(Miss::Refused {
                at: (pos + 3).min(probe.host_bounds.end),
            });
        }
        return InlineOutcome::Candidate {
            next_pos: pos + 2,
            read_to: (pos + 3).min(probe.host_bounds.end),
            token: PairToken {
                rule: RuleId::FOOTNOTE_CALL_START,
                group: BRA_GROUP_FOOTNOTE,
                can_open: true,
                can_close: false,
                run_len: 2,
                flag: 0,
            },
        };
    }
    let miss = if cur.left() < 2 {
        Miss::Exhausted {
            read_to: probe.host_bounds.end,
        }
    } else {
        Miss::Refused {
            at: (pos + 2).min(probe.host_bounds.end),
        }
    };
    InlineOutcome::Miss(miss)
}

fn scan_image_open(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() == Some(b'!') && cur.peek_rel(1) == Some(b'[') {
        // `![^` when `Footnotes` is enabled leaves `!` as plain text so `[^` opens a footnote call!
        if probe.has_feature(Feature::Footnotes)
            && cur.peek_rel(2) == Some(b'^')
            && !(probe.has_feature(Feature::InlineNotes) && cur.peek_rel(3) == Some(b'['))
        {
            return InlineOutcome::Miss(Miss::Refused {
                at: (pos + 3).min(probe.host_bounds.end),
            });
        }
        return InlineOutcome::Candidate {
            next_pos: pos + 2,
            read_to: (pos + 3).min(probe.host_bounds.end),
            token: PairToken {
                rule: RuleId::IMAGE_START,
                group: BRA_GROUP_IMAGE,
                can_open: true,
                can_close: false,
                run_len: 2,
                flag: 0,
            },
        };
    }
    let miss = if cur.left() < 2 {
        Miss::Exhausted {
            read_to: probe.host_bounds.end,
        }
    } else {
        Miss::Refused {
            at: (pos + 2).min(probe.host_bounds.end),
        }
    };
    InlineOutcome::Miss(miss)
}

fn scan_link_open(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() == Some(b'[') {
        return InlineOutcome::Candidate {
            next_pos: pos + 1,
            read_to: pos + 1,
            token: PairToken {
                rule: RuleId::LINK_START,
                group: BRA_GROUP_LINK,
                can_open: true,
                can_close: false,
                run_len: 1,
                flag: 0,
            },
        };
    }
    InlineOutcome::Miss(Miss::Refused {
        at: (pos + 1).min(probe.host_bounds.end),
    })
}

fn scan_label_end(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() == Some(b']') {
        return InlineOutcome::Candidate {
            next_pos: pos + 1,
            read_to: pos + 1,
            token: PairToken {
                rule: RuleId::LABEL_END,
                group: 0,
                can_open: false,
                can_close: true,
                run_len: 1,
                flag: 0,
            },
        };
    }
    InlineOutcome::Miss(Miss::Refused {
        at: (pos + 1).min(probe.host_bounds.end),
    })
}

fn read_after_ket_window(check: &PairCheck<'_, '_>, max_bytes: usize) -> String {
    let mut cur = check.cursor;
    let mut raw = Vec::new();
    while raw.len() < max_bytes {
        let Some(b) = cur.peek() else {
            break;
        };
        raw.push(b);
        cur.step(1);
    }
    String::from_utf8(raw).unwrap_or_default()
}

fn read_range_from_host(check: &PairCheck<'_, '_>, bounds: Bounds) -> Vec<u8> {
    if bounds.start >= bounds.end {
        return Vec::new();
    }
    let mut raw = Vec::with_capacity(bounds.end - bounds.start);
    let store = check.cursor.store();
    let mut pos = bounds.start;
    while pos < bounds.end {
        if let Some(b) = store.byte_at(pos) {
            raw.push(b);
        }
        pos += 1;
    }
    raw
}

/// Scans `( [ws] [dest] [ws [title]] [ws] )` starting at byte 0 of `after_str` (`after_str` starts with `'('`).
fn parse_resource_suffix(after_str: &str) -> Result<(String, Option<String>, usize), usize> {
    let temp = TextStore::from_text(after_str);
    let limit = after_str.len();
    if temp.byte_at(0) != Some(b'(') {
        return Err(1);
    }
    let mut pos = skip_inline_ws_one_blank_check(&temp, 1, limit)?;
    if temp.byte_at(pos) == Some(b')') {
        return Ok((String::new(), None, pos + 1));
    }

    let (dest, after_dest) = match scan_destination(&temp, pos, limit, true, true) {
        Ok(pair) => pair,
        Err(Miss::Exhausted { read_to }) => return Err(read_to),
        Err(Miss::Refused { at }) => return Err(at + 1),
    };
    pos = after_dest;
    let ws_pos = skip_inline_ws_one_blank_check(&temp, pos, limit)?;
    if temp.byte_at(ws_pos) == Some(b')') {
        return Ok((dest, None, ws_pos + 1));
    }
    if ws_pos == pos {
        return Err((ws_pos + 1).min(limit));
    }

    let (title, after_title) = match scan_title(&temp, ws_pos, limit, false) {
        Ok(pair) => pair,
        Err(Miss::Exhausted { read_to }) => return Err(read_to),
        Err(Miss::Refused { at }) => return Err(at + 1),
    };
    let close_ws = skip_inline_ws_one_blank_check(&temp, after_title, limit)?;
    if temp.byte_at(close_ws) == Some(b')') {
        Ok((dest, Some(title), close_ws + 1))
    } else {
        Err((close_ws + 1).min(limit))
    }
}

fn skip_inline_ws_one_blank_check(
    store: &TextStore,
    mut pos: usize,
    limit: usize,
) -> Result<usize, usize> {
    let mut after_eol = false;
    while pos < limit {
        match store.byte_at(pos) {
            Some(b' ' | b'\t') => pos += 1,
            Some(b'\r' | b'\n') => {
                if after_eol {
                    return Err(pos + 1);
                }
                if store.byte_at(pos) == Some(b'\r') && store.byte_at(pos + 1) == Some(b'\n') {
                    pos += 2;
                } else {
                    pos += 1;
                }
                after_eol = true;
            }
            _ => {
                after_eol = false;
                let _ = after_eol;
                break;
            }
        }
    }
    Ok(pos)
}

/// Evaluates `[inner_bytes]` for Pandoc citation group (`[@a; @b]`) and citation tail (`@a [p. 4]`)
/// eligibility, skipping nested `[...]` brackets, backtick code spans, HTML/autolinks, and `\` escapes.
fn scan_bracket_cite_shape(inner: &[u8]) -> (bool, bool, bool, bool) {
    let mut has_semi = false;
    let mut first_has_key = false;
    let mut mid_has_key = true;
    let mut cur_sec_has_key = false;
    let mut seen_semi = false;
    let mut has_non_blank = false;
    let mut depth = 0usize;
    let mut idx = 0usize;

    while idx < inner.len() {
        let b = inner[idx];
        if !matches!(b, b' ' | b'\t') {
            has_non_blank = true;
        }
        if b == b'\\' {
            idx += 1;
            if idx < inner.len() && !matches!(inner[idx], b'\r' | b'\n') {
                has_non_blank = true;
                idx += 1;
            }
            continue;
        }
        if b == b'`' {
            let start_t = idx;
            while idx < inner.len() && inner[idx] == b'`' {
                idx += 1;
            }
            let ticks = idx - start_t;
            let mut probe_idx = idx;
            while probe_idx < inner.len() {
                if inner[probe_idx] == b'`' {
                    let cs = probe_idx;
                    while probe_idx < inner.len() && inner[probe_idx] == b'`' {
                        probe_idx += 1;
                    }
                    if probe_idx - cs == ticks {
                        idx = probe_idx;
                        break;
                    }
                } else {
                    probe_idx += 1;
                }
            }
            continue;
        }
        if b == b'[' {
            depth += 1;
            idx += 1;
            continue;
        }
        if b == b']' {
            depth = depth.saturating_sub(1);
            idx += 1;
            continue;
        }
        if depth == 0 && b == b';' {
            if seen_semi {
                mid_has_key = mid_has_key && cur_sec_has_key;
            } else {
                first_has_key = cur_sec_has_key;
                seen_semi = true;
            }
            has_semi = true;
            cur_sec_has_key = false;
            idx += 1;
            continue;
        }
        if depth == 0 && matches!(b, b'@' | b'-') {
            let prev_ch = if idx == 0 {
                None
            } else {
                core::str::from_utf8(&inner[..idx])
                    .ok()
                    .and_then(|s| s.chars().next_back())
            };
            let prev_is_key = prev_ch.is_some_and(|c| {
                c == '_'
                    || (crate::util::classes::classes(c)
                        & (crate::util::classes::LETTER | crate::util::classes::NUMBER))
                        != 0
            });
            if !prev_is_key {
                let at_idx = if b == b'-' {
                    if inner.get(idx + 1) == Some(&b'@') {
                        Some(idx + 1)
                    } else {
                        None
                    }
                } else {
                    Some(idx)
                };
                if let Some(at_pos) = at_idx {
                    if let Some(&after_at) = inner.get(at_pos + 1) {
                        if after_at == b'{' {
                            // Check braced key `@{...}` with no whitespace and non-empty body
                            let mut p = at_pos + 2;
                            let mut bdepth = 0usize;
                            let mut closed_at = None;
                            while p < inner.len() {
                                if matches!(inner[p], b' ' | b'\t' | b'\r' | b'\n') {
                                    break;
                                }
                                if inner[p] == b'}' && p == at_pos + 2 {
                                    break;
                                }
                                if inner[p] == b'}' && bdepth == 0 {
                                    closed_at = Some(p + 1);
                                    break;
                                }
                                if inner[p] == b'{' {
                                    bdepth += 1;
                                } else if inner[p] == b'}' {
                                    bdepth -= 1;
                                }
                                p += 1;
                            }
                            if let Some(next_p) = closed_at {
                                cur_sec_has_key = true;
                                idx = next_p;
                                continue;
                            }
                        } else if let Ok(tail_s) = core::str::from_utf8(&inner[at_pos + 1..]) {
                            if let Some(ch) = tail_s.chars().next() {
                                if ch == '_'
                                    || (crate::util::classes::classes(ch)
                                        & (crate::util::classes::LETTER
                                            | crate::util::classes::NUMBER))
                                        != 0
                                {
                                    cur_sec_has_key = true;
                                    idx = at_pos + 1 + ch.len_utf8();
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
        }
        idx += 1;
    }

    if !seen_semi {
        first_has_key = cur_sec_has_key;
    }
    let last_has_key = cur_sec_has_key;

    let is_group = first_has_key && mid_has_key && (!has_semi || last_has_key);
    let is_tail = !has_semi || (mid_has_key && last_has_key);
    (has_non_blank, is_group, is_tail, first_has_key)
}

fn check_prior_author_key(check: &PairCheck<'_, '_>, bra_start: usize) -> bool {
    // Checks whether an unsuppressed `@key` / `@{key}` ends right before `bra_start`,
    // separated only by `' ' | '\t'` and at most ONE line break (`citation::author`).
    let host_start = check.host_bounds.start;
    if bra_start <= host_start + 1 {
        return false;
    }
    let store = check.cursor.store();
    let mut pos = bra_start;
    let mut saw_eol = false;
    while pos > host_start {
        match store.byte_at(pos - 1) {
            Some(b' ' | b'\t') => pos -= 1,
            Some(b'\n') if !saw_eol => {
                saw_eol = true;
                pos -= 1;
                if pos > host_start && store.byte_at(pos - 1) == Some(b'\r') {
                    pos -= 1;
                }
            }
            Some(b'\r') if !saw_eol => {
                saw_eol = true;
                pos -= 1;
            }
            _ => break,
        }
    }
    if pos <= host_start + 1 {
        return false;
    }
    // Check braced `@{...}` ending at `pos` or bare `@key` ending at `pos`!
    let prefix_bytes = read_range_from_host(check, Bounds::new(host_start, pos));
    let Ok(prefix_str) = core::str::from_utf8(&prefix_bytes) else {
        return false;
    };
    if prefix_str.ends_with('}') {
        // Scan backwards for matching `@{` with zero whitespace inside!
        let bytes = prefix_str.as_bytes();
        let mut idx = bytes.len() - 1;
        let mut depth = 0usize;
        while idx > 0 {
            idx -= 1;
            if matches!(bytes[idx], b' ' | b'\t' | b'\r' | b'\n') {
                return false;
            }
            if bytes[idx] == b'}' {
                depth += 1;
            } else if bytes[idx] == b'{' {
                if depth == 0 {
                    if idx == 0 || bytes[idx - 1] != b'@' || idx + 1 >= bytes.len() - 1 {
                        return false;
                    }
                    let at_idx = idx - 1;
                    if at_idx > 0 && bytes[at_idx - 1] == b'-' {
                        let prev_before_dash = prefix_str[..at_idx - 1].chars().next_back();
                        let prev_key = prev_before_dash.is_some_and(|c| {
                            c == '_'
                                || (crate::util::classes::classes(c)
                                    & (crate::util::classes::LETTER | crate::util::classes::NUMBER))
                                    != 0
                        });
                        if !prev_key {
                            return false; // `-@{key}` suppresses author -> cannot take a tail!
                        }
                    }
                    let prev_ch = prefix_str[..at_idx].chars().next_back();
                    let prev_key = prev_ch.is_some_and(|c| {
                        c == '_'
                            || (crate::util::classes::classes(c)
                                & (crate::util::classes::LETTER | crate::util::classes::NUMBER))
                                != 0
                    });
                    return !prev_key;
                }
                depth -= 1;
            }
        }
        return false;
    }

    // Bare key ending at `pos`: last char must be `key_char`!
    let Some(last_ch) = prefix_str.chars().next_back() else {
        return false;
    };
    let is_kc = |c: char| {
        c == '_'
            || (crate::util::classes::classes(c)
                & (crate::util::classes::LETTER | crate::util::classes::NUMBER))
                != 0
    };
    if !is_kc(last_ch) {
        return false;
    }
    // Walk backwards through `key_char` and valid joiners to find `@`.
    let mut byte_idx = prefix_str.len();
    while byte_idx > 0 {
        let Some(ch) = prefix_str[..byte_idx].chars().next_back() else {
            break;
        };
        if is_kc(ch) {
            byte_idx -= ch.len_utf8();
            continue;
        }
        if ch.is_ascii()
            && matches!(
                ch as u8,
                b':' | b'.'
                    | b'#'
                    | b'$'
                    | b'%'
                    | b'&'
                    | b'-'
                    | b'+'
                    | b'?'
                    | b'<'
                    | b'>'
                    | b'~'
                    | b'/'
            )
            && byte_idx > 1
        {
            if let Some(before_sep) = prefix_str[..byte_idx - 1].chars().next_back() {
                if is_kc(before_sep) {
                    byte_idx -= 1 + before_sep.len_utf8();
                    continue;
                }
            }
        }
        if ch == '@' {
            let at_idx = byte_idx - 1;
            // Ensure `@` is NOT preceded by `-` (unless `-` was preceded by `key_char`, in which case neither opened!) or `key_char` or escaped `\@`!
            let mut slashes = 0usize;
            let mut s = at_idx;
            while s > 0 && prefix_str.as_bytes()[s - 1] == b'\\' {
                slashes += 1;
                s -= 1;
            }
            if slashes % 2 == 1 {
                return false;
            }
            if at_idx > 0 && prefix_str.as_bytes()[at_idx - 1] == b'-' {
                return false;
            }
            let prev_ch = prefix_str[..at_idx].chars().next_back();
            return !prev_ch.is_some_and(is_kc);
        }
        break;
    }
    false
}

/// `state.flag` modes for paired brackets:
/// - `0`: `Link` / `Embed` with inline `(dest "title")` resource (`aux = dest_slot`, `flag & (1<<8)` = `has_title` at `aux + 1`)
/// - `1`: `Link` / `Embed` with `[ref]` / `[]` / shortcut reference (`aux = norm_ref_slot`)
/// - `2`: `FootnoteCall` (`[^id]` -> `Cite > Citation(Footnote(Label(norm)))`, `aux = norm_slot`)
/// - `3`: `InlineNote` (`^[...]` -> `Cite > Citation(Footnote(Inline(...)))`)
/// - `4`: `Span` (`[...]{attrs}` -> `Span`)
/// - `5`: `CiteGroup` (`[@a; @b]`)
/// - `6`: `CiteTail` (`@a [p. 4]`; `flag >> 8`: fallback `0 = Data, 1 = Group, 2 = Link` with `aux = fallback_link_norm_slot`)
#[allow(clippy::too_many_lines)]
fn pair_label_end(
    check: &mut PairCheck<'_, '_>,
    open: PairToken,
    _close: PairToken,
) -> PairVerdict {
    let Some(open_bounds) = check.open_bounds else {
        return PairVerdict::Pass;
    };
    let close_end = check.close_bounds.end;
    let inner_bounds = Bounds::new(open_bounds.end, check.close_bounds.start);
    let inner_bytes = read_range_from_host(check, inner_bounds);
    let (has_non_blank, is_cite_group, is_cite_tail, first_has_key) =
        scan_bracket_cite_shape(&inner_bytes);

    // 1. `INLINE_NOTE_START` (`^[...]`): takes NO suffix (even `{attrs}` after `]` does NOT turn `^[a]{.b}` into `Span`!)
    //    and requires at least one non-blank byte (`has_non_blank`).
    if open.rule == RuleId::INLINE_NOTE_START {
        if !has_non_blank {
            return PairVerdict::Pass;
        }
        return PairVerdict::Paired {
            state: ElemState {
                rule: RuleId::INLINE_NOTE_START,
                flag: 3,
                word_a: 0,
                word_b: 0,
                aux: NONE_LINK,
            },
            open_take: 2,
            close_take: 1,
            suffix_end: None,
            read_to: close_end,
        };
    }

    let next_byte = check.cursor.peek();

    // 2. `Feature::Spans`: `[text]{attrs}` (and `![text]{attrs}` leaving `!` as text via `open_take = 1`,
    //    and `[^text]{attrs}` taking `[^` via `open_take = 2`!).
    if check.has_feature(Feature::Spans) && next_byte == Some(b'{') {
        let after_str = read_after_ket_window(check, check.host_bounds.end - close_end);
        let temp = TextStore::from_text(&after_str);
        if let Ok(parsed) = scan_attributes(&temp, 0, after_str.len(), false) {
            let suffix_end = close_end + parsed.end_pos;
            let ab = Bounds::new(close_end, suffix_end);
            let attr_slot = check.sink.push_attrs(parsed.attrs);
            let anc_slot = parsed
                .anchor
                .map_or(NONE_LINK, |anc| check.sink.push_text(anc));
            check.sink.events.push(DraftEvent::Enter {
                start: ab.start,
                state: ElemState {
                    rule: RuleId::ATTRIBUTES_INLINE,
                    flag: 0,
                    word_a: 0,
                    word_b: 0,
                    aux: (1u32 << 31) | attr_slot,
                },
            });
            check.sink.events.push(DraftEvent::Leaf {
                bounds: ab,
                tag: RecTag::CONTENT,
                flag: u8::from(anc_slot != NONE_LINK),
                rule_or_depth: RuleId::ATTRIBUTES_INLINE.0,
                text_slot: anc_slot,
            });
            check.sink.events.push(DraftEvent::Exit {
                end: ab.end,
                rule: RuleId::ATTRIBUTES_INLINE,
            });
            let open_take =
                if matches!(open.rule, RuleId::IMAGE_START | RuleId::FOOTNOTE_CALL_START) {
                    1
                } else {
                    open.run_len
                };
            return PairVerdict::Paired {
                state: ElemState {
                    rule: RuleId::SPAN_PAIR,
                    flag: 4,
                    word_a: 0,
                    word_b: 0,
                    aux: NONE_LINK,
                },
                open_take,
                close_take: 1,
                suffix_end: Some(suffix_end),
                read_to: suffix_end,
            };
        }
    }

    let inactive = check.has_inner_link
        && matches!(open.rule, RuleId::LINK_START | RuleId::FOOTNOTE_CALL_START);
    if inactive && open.rule != RuleId::LINK_START {
        return PairVerdict::Pass;
    }

    // Compute normalized label of `[inner_bytes]` if within `LINK_REFERENCE_SIZE_MAX` scalars (999)
    // and contains no unescaped `[` or `]`!
    let scalar_count = inner_bytes.iter().filter(|&&b| (b & 0xC0) != 0x80).count();
    let label_valid = has_non_blank && scalar_count <= LINK_REFERENCE_SIZE_MAX && {
        // Strip leading continuation-line spaces/tabs before normalizing!
        true
    };
    let mut norm_id = label_valid.then(|| {
        let raw_s = String::from_utf8_lossy(&inner_bytes);
        normalize_multiline_label(&raw_s)
    });

    let mut effective_rule = open.rule;
    let mut effective_open_take = open.run_len;
    let mut max_read = (close_end + 1).min(check.host_bounds.end);
    let mut probed_unresolved: Option<DefKey> = None;

    // 3. `FOOTNOTE_CALL_START` (`[^id]`)
    if !inactive && open.rule == RuleId::FOOTNOTE_CALL_START {
        if let Some(ref id) = norm_id {
            if check.defs.has_footnote(id) {
                // Unless followed by a valid `(resource)` or `[full_ref]`, forms `FootnoteCall`!
                let mut overridden_as_link = false;
                if matches!(next_byte, Some(b'(' | b'[')) {
                    let after_str = read_after_ket_window(check, check.host_bounds.end - close_end);
                    if next_byte == Some(b'(') {
                        if let Ok((dest, title, used)) = parse_resource_suffix(&after_str) {
                            return emit_resource_verdict(
                                check,
                                RuleId::LINK_START,
                                1,
                                close_end,
                                used,
                                dest,
                                title,
                            );
                        }
                    } else if let Some((ref_norm, used, read_len)) =
                        parse_full_or_collapsed_ref(&after_str, &format!("^{id}"))
                    {
                        max_read = max_read.max(close_end + read_len);
                        if check.defs.has_link_ref(&ref_norm) {
                            return emit_ref_verdict(
                                check,
                                RuleId::LINK_START,
                                1,
                                close_end,
                                used,
                                max_read,
                                ref_norm,
                            );
                        }
                        overridden_as_link = false;
                    }
                }
                if !overridden_as_link {
                    let id_slot = check.sink.push_text(id.clone());
                    return PairVerdict::Paired {
                        state: ElemState {
                            rule: RuleId::FOOTNOTE_CALL_START,
                            flag: 2,
                            word_a: 0,
                            word_b: 0,
                            aux: id_slot,
                        },
                        open_take: 2,
                        close_take: 1,
                        suffix_end: None,
                        read_to: max_read,
                    };
                }
            } else {
                probed_unresolved = Some(DefKey::Footnote(id.clone()));
            }
        }
        // Fallback to normal link with caret label `^` + `norm_id`!
        effective_rule = RuleId::LINK_START;
        effective_open_take = 1;
        norm_id = norm_id.map(|id| format!("^{id}"));
    }

    // 4. Inline resource `(dest "title")` or Full `[label]` / Collapsed `[]` reference (when `!inactive`)
    let mut tail_allowed = !matches!(next_byte, Some(b'(' | b'['));
    let mut has_ref_tail_label = false;
    let mut unresolved_ref_end = close_end;
    if !inactive {
        if next_byte == Some(b'(') {
            let after_str = read_after_ket_window(check, check.host_bounds.end - close_end);
            match parse_resource_suffix(&after_str) {
                Ok((dest, title, used)) => {
                    if let Some(ref missed_def) = probed_unresolved {
                        check.sink.push_unresolved_def(
                            missed_def.clone(),
                            Bounds::new(open_bounds.start, close_end),
                        );
                    }
                    return emit_resource_verdict(
                        check,
                        effective_rule,
                        effective_open_take,
                        close_end,
                        used,
                        dest,
                        title,
                    );
                }
                Err(read_len) => {
                    max_read = max_read.max((close_end + read_len).min(check.host_bounds.end));
                    tail_allowed = false;
                }
            }
        } else if next_byte == Some(b'[') {
            let after_str = read_after_ket_window(check, check.host_bounds.end - close_end);
            if after_str.starts_with("[]") {
                max_read = max_read.max(close_end + 2);
                has_ref_tail_label = true;
                tail_allowed = false;
                if let Some(ref own_id) = norm_id {
                    if check.defs.has_link_ref(own_id) {
                        if let Some(ref missed_def) = probed_unresolved {
                            check.sink.push_unresolved_def(
                                missed_def.clone(),
                                Bounds::new(open_bounds.start, close_end),
                            );
                        }
                        return emit_ref_verdict(
                            check,
                            effective_rule,
                            effective_open_take,
                            close_end,
                            2,
                            max_read,
                            own_id.clone(),
                        );
                    }
                    probed_unresolved = Some(DefKey::LinkRef(own_id.clone()));
                    unresolved_ref_end = close_end + 2;
                }
            } else {
                let temp = TextStore::from_text(&after_str);
                match scan_link_label(&temp, 0, after_str.len(), true) {
                    Ok((outer, inner)) => {
                        let used = outer.end;
                        max_read = max_read.max(close_end + used);
                        has_ref_tail_label = true;
                        tail_allowed = false;
                        let raw_ref = &after_str[inner.start..inner.end];
                        let ref_norm = normalize_multiline_label(raw_ref);
                        if check.defs.has_link_ref(&ref_norm) {
                            if let Some(ref missed_def) = probed_unresolved {
                                check.sink.push_unresolved_def(
                                    missed_def.clone(),
                                    Bounds::new(open_bounds.start, close_end),
                                );
                            }
                            return emit_ref_verdict(
                                check,
                                effective_rule,
                                effective_open_take,
                                close_end,
                                used,
                                max_read,
                                ref_norm,
                            );
                        }
                        probed_unresolved = Some(DefKey::LinkRef(ref_norm));
                        unresolved_ref_end = close_end + used;
                    }
                    Err(Miss::Exhausted { read_to }) => {
                        max_read = max_read.max((close_end + read_to).min(check.host_bounds.end));
                        tail_allowed = false;
                    }
                    Err(Miss::Refused { at }) => {
                        max_read = max_read.max((close_end + at + 1).min(check.host_bounds.end));
                        tail_allowed = false;
                    }
                }
            }
        }
    }

    let shortcut_defined = if inactive || has_ref_tail_label {
        false
    } else if let Some(ref own_id) = norm_id {
        if check.defs.has_link_ref(own_id) {
            true
        } else {
            if probed_unresolved.is_none() {
                probed_unresolved = Some(DefKey::LinkRef(own_id.clone()));
            }
            false
        }
    } else {
        false
    };

    // 5. Pandoc citation tail (`@author [p. 4]`) & citation group (`[@a; @b]` or `![@a]`)
    if check.has_feature(Feature::Citations)
        && matches!(open.rule, RuleId::LINK_START | RuleId::IMAGE_START)
    {
        if open.rule == RuleId::IMAGE_START {
            if is_cite_group {
                if let Some(missed_def) = probed_unresolved {
                    check.sink.push_unresolved_def(
                        missed_def,
                        Bounds::new(open_bounds.start, unresolved_ref_end),
                    );
                }
                return PairVerdict::Paired {
                    state: ElemState {
                        rule: RuleId::CITATION_INLINE,
                        flag: 5,
                        word_a: 0,
                        word_b: 0,
                        aux: NONE_LINK,
                    },
                    open_take: 1,
                    close_take: 1,
                    suffix_end: None,
                    read_to: max_read,
                };
            }
        } else {
            let starts_with_caret = inner_bytes.first() == Some(&b'^');
            if tail_allowed
                && is_cite_tail
                && !starts_with_caret
                && check_prior_author_key(check, open_bounds.start)
            {
                let (fb_code, fb_slot) = if shortcut_defined {
                    let s = check.sink.push_text(norm_id.clone().unwrap_or_default());
                    (2u16, s)
                } else if is_cite_group {
                    (1u16, NONE_LINK)
                } else {
                    (0u16, NONE_LINK)
                };
                let is_suffix_tail = u16::from(!first_has_key);
                if let Some(missed_def) = probed_unresolved {
                    check.sink.push_unresolved_def(
                        missed_def,
                        Bounds::new(open_bounds.start, unresolved_ref_end),
                    );
                }
                return PairVerdict::Paired {
                    state: ElemState {
                        rule: RuleId::CITATION_INLINE,
                        flag: 6 | (fb_code << 8) | (is_suffix_tail << 10),
                        word_a: 0,
                        word_b: 0,
                        aux: fb_slot,
                    },
                    open_take: 1,
                    close_take: 1,
                    suffix_end: None,
                    read_to: max_read,
                };
            }
            if is_cite_group {
                if let Some(missed_def) = probed_unresolved {
                    check.sink.push_unresolved_def(
                        missed_def,
                        Bounds::new(open_bounds.start, unresolved_ref_end),
                    );
                }
                return PairVerdict::Paired {
                    state: ElemState {
                        rule: RuleId::CITATION_INLINE,
                        flag: 5,
                        word_a: 0,
                        word_b: 0,
                        aux: NONE_LINK,
                    },
                    open_take: 1,
                    close_take: 1,
                    suffix_end: None,
                    read_to: max_read,
                };
            }
        }
    }

    // 6. Shortcut reference `[label]`!
    if shortcut_defined {
        if let Some(missed_def) = probed_unresolved {
            check.sink.push_unresolved_def(
                missed_def,
                Bounds::new(open_bounds.start, unresolved_ref_end),
            );
        }
        let ref_slot = check.sink.push_text(norm_id.unwrap_or_default());
        return PairVerdict::Paired {
            state: ElemState {
                rule: effective_rule,
                flag: 1,
                word_a: 0,
                word_b: 0,
                aux: ref_slot,
            },
            open_take: effective_open_take,
            close_take: 1,
            suffix_end: None,
            read_to: max_read,
        };
    }

    if let Some(probed_def) = probed_unresolved {
        return PairVerdict::Unresolved {
            probed_def,
            label_bounds: Bounds::new(open_bounds.start, unresolved_ref_end),
            read_to: max_read,
        };
    }

    PairVerdict::Pass
}

fn normalize_multiline_label(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    let mut first = true;
    for part in raw.split('\n') {
        let p = part.strip_suffix('\r').unwrap_or(part);
        if first {
            cleaned.push_str(p);
            first = false;
        } else {
            cleaned.push(' ');
            cleaned.push_str(p.trim_start_matches([' ', '\t']));
        }
    }
    normalize_label(&cleaned)
}

fn parse_full_or_collapsed_ref(
    after_str: &str,
    default_id: &str,
) -> Option<(String, usize, usize)> {
    if after_str.starts_with("[]") {
        return Some((default_id.to_string(), 2, 2));
    }
    let temp = TextStore::from_text(after_str);
    let (outer, inner) = scan_link_label(&temp, 0, after_str.len(), true).ok()?;
    let norm = normalize_multiline_label(&after_str[inner.start..inner.end]);
    Some((norm, outer.end, outer.end))
}

fn emit_resource_verdict(
    check: &mut PairCheck<'_, '_>,
    rule: RuleId,
    open_take: usize,
    close_end: usize,
    used: usize,
    dest: String,
    title: Option<String>,
) -> PairVerdict {
    let suffix_end = close_end + used;
    let base_slot = check.sink.push_text(dest);
    let has_title = if let Some(t) = title {
        let _ = check.sink.push_text(t);
        true
    } else {
        false
    };
    check.sink.events.push(DraftEvent::Leaf {
        bounds: Bounds::new(close_end, close_end + 1),
        tag: RecTag::delimiter(MarkRole::Inner, MarkState::Paired),
        flag: 0,
        rule_or_depth: rule.0,
        text_slot: NONE_LINK,
    });
    if close_end + 1 < suffix_end - 1 {
        check.sink.events.push(DraftEvent::Leaf {
            bounds: Bounds::new(close_end + 1, suffix_end - 1),
            tag: RecTag::LITERAL,
            flag: 0,
            rule_or_depth: rule.0,
            text_slot: NONE_LINK,
        });
    }
    check.sink.events.push(DraftEvent::Leaf {
        bounds: Bounds::new(suffix_end - 1, suffix_end),
        tag: RecTag::delimiter(MarkRole::Close, MarkState::Paired),
        flag: 0,
        rule_or_depth: rule.0,
        text_slot: NONE_LINK,
    });

    PairVerdict::Paired {
        state: ElemState {
            rule,
            flag: u16::from(has_title) << 8,
            word_a: 0,
            word_b: 0,
            aux: base_slot,
        },
        open_take,
        close_take: 1,
        suffix_end: Some(suffix_end),
        read_to: suffix_end,
    }
}

fn emit_ref_verdict(
    check: &mut PairCheck<'_, '_>,
    rule: RuleId,
    open_take: usize,
    close_end: usize,
    used: usize,
    read_to: usize,
    ref_norm: String,
) -> PairVerdict {
    let suffix_end = close_end + used;
    let ref_slot = check.sink.push_text(ref_norm);
    check.sink.events.push(DraftEvent::Leaf {
        bounds: Bounds::new(close_end, close_end + 1),
        tag: RecTag::delimiter(MarkRole::Inner, MarkState::Paired),
        flag: 0,
        rule_or_depth: rule.0,
        text_slot: NONE_LINK,
    });
    if close_end + 1 < suffix_end - 1 {
        check.sink.events.push(DraftEvent::Leaf {
            bounds: Bounds::new(close_end + 1, suffix_end - 1),
            tag: RecTag::LITERAL,
            flag: 0,
            rule_or_depth: rule.0,
            text_slot: NONE_LINK,
        });
    }
    check.sink.events.push(DraftEvent::Leaf {
        bounds: Bounds::new(suffix_end - 1, suffix_end),
        tag: RecTag::delimiter(MarkRole::Close, MarkState::Paired),
        flag: 0,
        rule_or_depth: rule.0,
        text_slot: NONE_LINK,
    });

    PairVerdict::Paired {
        state: ElemState {
            rule,
            flag: 1,
            word_a: 0,
            word_b: 0,
            aux: ref_slot,
        },
        open_take,
        close_take: 1,
        suffix_end: Some(suffix_end),
        read_to,
    }
}

fn peel_embed_alt_dimensions(
    view: &LowerView<'_>,
    content: &mut Vec<Node>,
) -> Option<crate::ast::Dimensions> {
    let inner = view.content_bounds;
    if inner.start >= inner.end {
        return None;
    }
    let raw_label = view.text.slice_str(inner);
    let mode = if view.in_table_cell {
        PipeMode::Cell
    } else {
        PipeMode::Image
    };
    let (rest, sep_width, dims) = extract_label_dimensions(&raw_label, mode)?;
    if rest.is_empty() && content.len() > 1 {
        return None;
    }
    let cut = inner.start + rest.len();
    let last = content.last_mut()?;
    let (from, to) = (last.start(), last.end());
    let Kind::Text { literal } = &mut last.kind else {
        return None;
    };
    if !(from <= cut && to == inner.end) {
        return None;
    }
    let take_size = inner.end - cut - sep_width.saturating_sub(1);
    if take_size >= literal.len() {
        content.pop();
    } else {
        literal.truncate(literal.len() - take_size);
        last.span.end = cut;
    }
    Some(dims)
}

fn lower_bracket(view: &LowerView<'_>, state: ElemState, mut children: Vec<Node>) -> Kind {
    let mode = state.flag & 0xFF;
    match mode {
        // `Span` (`[text]{attrs}`)
        4 => Kind::Span { content: children },
        // `InlineNote` (`^[text]`)
        3 => {
            let inner = view.content_bounds;
            let cit_end = if inner.start < inner.end {
                note_end(|at| view.text.byte_at(at), inner.start, inner.end)
            } else {
                view.bounds.end
            };
            let cit_span = if inner.start < inner.end {
                Bounds::new(inner.start, cit_end)
            } else {
                view.bounds
            };
            let note = Node::new(
                Kind::Footnote {
                    label: None,
                    content: children,
                },
                view.bounds,
            );
            let citation = Node::new(
                Kind::Citation {
                    referent: Referent::Footnote(Note::Inline(Box::new(note))),
                    prefix: Vec::new(),
                    suffix: Vec::new(),
                },
                cit_span,
            );
            Kind::Cite {
                citations: vec![citation],
            }
        }
        // `FootnoteCall` (`[^id]`)
        2 => {
            let label = view.aux_text(state.aux).unwrap_or("").to_string();
            let cit_start = (view.bounds.start + 1).min(view.bounds.end.saturating_sub(1));
            let cit_end = view.bounds.end.saturating_sub(1).max(cit_start);
            let citation = Node::new(
                Kind::Citation {
                    referent: Referent::Footnote(Note::Label(label)),
                    prefix: Vec::new(),
                    suffix: Vec::new(),
                },
                Bounds::new(cit_start, cit_end),
            );
            Kind::Cite {
                citations: vec![citation],
            }
        }
        // `CiteGroup` (`5`) or `CiteTail` (`6`) — restructured in `TapeWalker`, fallback safe `Cite`
        5 | 6 => {
            for c in &mut children {
                if let Kind::Citation {
                    referent:
                        Referent::Bib {
                            mode: m @ Mode::AuthorInText,
                            ..
                        },
                    ..
                } = &mut c.kind
                {
                    *m = Mode::Normal;
                }
            }
            Kind::Cite {
                citations: children,
            }
        }
        // `Reference` (`1`) or `Resource` (`0`) `Link` / `Embed`
        _ => {
            let is_embed = state.rule == RuleId::IMAGE_START;
            let dimensions = if is_embed {
                peel_embed_alt_dimensions(view, &mut children)
            } else {
                None
            };
            let (dest, title) = if mode == 1 {
                let ref_label = view.aux_text(state.aux).unwrap_or("").to_string();
                (Destination::Reference(ref_label), None)
            } else {
                let url = view.aux_text(state.aux).unwrap_or("").to_string();
                let has_title = (state.flag & (1 << 8)) != 0;
                let t = has_title
                    .then(|| view.aux_text(state.aux.wrapping_add(1)).map(str::to_string))
                    .flatten();
                (Destination::Url(url), t)
            };
            if is_embed {
                Kind::Embed {
                    dest,
                    title,
                    dimensions,
                    content: children,
                }
            } else {
                Kind::Link {
                    dest,
                    title,
                    content: children,
                }
            }
        }
    }
}
