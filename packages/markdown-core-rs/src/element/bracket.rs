//! Isolated `L3` bracket openers (`^[`, `[^`, `![`, `[`) & unified `]` (`LABEL_END`) closer element.

use crate::ast::{note_end, Attributes, Bounds, Destination, Kind, Mode, Node, Note, Referent};
use crate::contract::{
    DefKey, ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::inline::{ESC_MODE_QUOTE_DOUBLE, ESC_MODE_QUOTE_ONE};
use crate::kernel::pair::{
    BRA_GROUP_FOOTNOTE, BRA_GROUP_IMAGE, BRA_GROUP_LINK, BRA_GROUP_NOTE, PAIR_AFTER_FUSABLE_ATOM,
    PAIR_WALLS_LABEL,
};
use crate::kernel::probe::{
    attach_attrs_to_node, BuiltChild, ByteMask, CommandHooks, DraftEvent, ElemRole, ElementSpec,
    InlineHooks, InlineNodeAction, InlineOutcome, InlineProbe, LowerView, PairCheck, PairToken,
    PairVerdict, PostTextMode, SemanticHooks, SlotSpec, SpanAhead, UnresolvedRefHooks,
};
use crate::text::RopeCursor;
use crate::util::classes::{normalize_label, shortest_label};
use crate::util::constant::LINK_REFERENCE_SIZE_MAX;
use crate::util::parts::{
    decode_escaped_str, extract_label_dimensions, scan_attributes_cur, scan_destination_cur,
    scan_link_label_cur, scan_str_delims_cur, scan_title_cur, PipeMode,
};

const fn transparent_post_text_mode(_: ElemState) -> PostTextMode {
    PostTextMode::Transparent
}

const fn link_post_text_mode(state: ElemState) -> PostTextMode {
    if (state.flag & 0xFF) == 4 {
        PostTextMode::Transparent
    } else {
        PostTextMode::OpaqueAfterInner
    }
}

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
        is_word_break: true,
        post_text_mode: transparent_post_text_mode,
        ..InlineHooks::simple(scan_inline_note_open, None)
    }),
    semantic: SemanticHooks {
        role: ElemRole::Inline,
        lower: lower_bracket,
        lower_block: None,
        lower_inline: Some(lower_bracket_inline),
        extend_folded: None,
        group_blocks: None,
        coalesce_inline: None,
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
        is_word_break: true,
        unpaired_prefix_len: 1,
        ..InlineHooks::simple(scan_footnote_call_open, None)
    }),
    semantic: SemanticHooks {
        role: ElemRole::Inline,
        lower: lower_bracket,
        lower_block: None,
        lower_inline: Some(lower_bracket_inline),
        extend_folded: None,
        group_blocks: None,
        coalesce_inline: None,
        slots: &[SlotSpec::enclosed(3, b"[^", b"]")],
        spell: None,
        command: None,
    },
};

fn bracket_ref_def(state: ElemState, texts: &[Box<str>]) -> Option<DefKey> {
    if (state.flag & 0xFF) == 1 && state.aux != NONE_LINK {
        texts
            .get(state.aux as usize)
            .map(|s| DefKey::LinkRef(s.to_string()))
    } else {
        None
    }
}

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
        attaches_inline_attrs: crate::kernel::probe::accepts_inline_attrs,
        post_text_mode: link_post_text_mode,
        ref_def_of_state: Some(bracket_ref_def),
        ..InlineHooks::simple(scan_image_open, None)
    }),
    semantic: SemanticHooks {
        role: ElemRole::Inline,
        lower: lower_bracket,
        lower_block: None,
        lower_inline: Some(lower_bracket_inline),
        extend_folded: None,
        group_blocks: None,
        coalesce_inline: None,
        slots: &[
            SlotSpec::enclosed(0, b"![", b"]("),
            SlotSpec::enclosed(2, b"![", b"]["),
        ],
        spell: None,
        command: Some(CommandHooks::paired("![", "]()")),
    },
};

const fn veto_bracket_cut(
    _store: &crate::text::TextStore,
    _span: (usize, usize, usize),
    (_prev2, prev1, byte): (u8, u8, u8),
) -> bool {
    (matches!(prev1, b' ' | b'\t') && byte == b'[')
        || matches!((prev1, byte), (b'!' | b'^', b'[') | (b'[', b'^'))
}

fn definable_label(text: &str, skip_indent: bool, allow_blank: bool) -> bool {
    let (mut escaped, mut count, mut blank) = (false, 0, true);
    let (mut line, mut lead, mut before) = (None, false, '\0');
    for c in text.chars() {
        if !escaped && matches!(c, '[' | ']') {
            return false;
        }
        match c {
            '\n' if before == '\r' => {}
            '\n' | '\r' if line == Some(true) => return false,
            '\n' | '\r' => {
                (line, lead) = (Some(true), true);
                count += usize::from(!skip_indent);
            }
            ' ' | '\t' if lead => {}
            ' ' | '\t' => count += 1,
            _ => {
                (line, lead, blank) = (Some(false), false, false);
                count += 1;
            }
        }
        before = c;
        escaped = !escaped && c == '\\';
        if count > LINK_REFERENCE_SIZE_MAX {
            return false;
        }
    }
    (allow_blank || !blank) && !escaped
}

fn format_ref_label(text: &str, skip_indent: bool, caret: bool) -> Option<String> {
    if !definable_label(text, skip_indent, caret) {
        return None;
    }
    let norm = normalize_label(text);
    if !caret {
        return Some(norm);
    }
    (shortest_label(&norm) < LINK_REFERENCE_SIZE_MAX).then(|| format!("^{norm}"))
}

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
        forms_link: true,
        attaches_inline_attrs: crate::kernel::probe::accepts_inline_attrs,
        veto_cut_at: Some(veto_bracket_cut),
        ref_def_of_state: Some(bracket_ref_def),
        unresolved_ref: Some(UnresolvedRefHooks {
            open_code: b'[',
            close_code: b']',
            escape_code: b'\\',
            max_chars: LINK_REFERENCE_SIZE_MAX,
            format_ref_label,
        }),
        ..InlineHooks::simple(scan_link_open, None)
    }),
    semantic: SemanticHooks {
        role: ElemRole::Inline,
        lower: lower_bracket,
        lower_block: None,
        lower_inline: Some(lower_bracket_inline),
        extend_folded: None,
        group_blocks: None,
        coalesce_inline: None,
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
    inline: Some(InlineHooks::simple(scan_label_end, Some(pair_label_end))),
    semantic: SemanticHooks {
        role: ElemRole::Inline,
        lower: lower_bracket,
        lower_block: None,
        lower_inline: Some(lower_bracket_inline),
        extend_folded: None,
        group_blocks: None,
        coalesce_inline: None,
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
    inline: Some(InlineHooks {
        post_text_mode: transparent_post_text_mode,
        ..InlineHooks::simple(scan_span_stub, None)
    }),
    semantic: SemanticHooks {
        role: ElemRole::Inline,
        lower: lower_bracket,
        lower_block: None,
        lower_inline: Some(lower_bracket_inline),
        extend_folded: None,
        group_blocks: None,
        coalesce_inline: None,
        slots: &[],
        spell: None,
        command: Some(CommandHooks::paired("[", "]{}")),
    },
};

fn scan_span_stub(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    InlineOutcome::Miss(Miss::Refused {
        at: probe.cursor.pos(),
    })
}

fn scan_inline_note_open(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let mut cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() == Some(b'^') && cur.peek_rel(1) == Some(b'[') {
        cur.step(2);
        let end = cur.pos();
        return InlineOutcome::Candidate {
            next_pos: end,
            read_to: end,
            token: PairToken {
                rule: RuleId::INLINE_NOTE_START,
                group: BRA_GROUP_NOTE,
                can_open: true,
                can_close: false,
                run_len: 2,
                flag: PAIR_WALLS_LABEL,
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
    let mut cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() == Some(b'[') && cur.peek_rel(1) == Some(b'^') {
        if cur.peek_rel(2) == Some(b'[') {
            return InlineOutcome::Miss(Miss::Refused {
                at: (pos + 3).min(probe.host_bounds.end),
            });
        }
        cur.step(2);
        let end = cur.pos();
        return InlineOutcome::Candidate {
            next_pos: end,
            read_to: (end + 1).min(probe.host_bounds.end),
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
    let mut cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() == Some(b'!') {
        probe.note_partial((pos + 1).min(probe.host_bounds.end));
        if cur.peek_rel(1) == Some(b'[') {
            if cur.peek_rel(2) == Some(b'^') {
                return InlineOutcome::Miss(Miss::Refused {
                    at: (pos + 3).min(probe.host_bounds.end),
                });
            }
            cur.step(2);
            let end = cur.pos();
            let read_to = (end + 1).min(probe.host_bounds.end);
            return InlineOutcome::Candidate {
                next_pos: end,
                read_to,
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
    let mut cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() == Some(b'[') {
        cur.step(1);
        let end = cur.pos();
        return InlineOutcome::Candidate {
            next_pos: end,
            read_to: end,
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
    let mut cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() == Some(b']') {
        cur.step(1);
        let end = cur.pos();
        return InlineOutcome::Candidate {
            next_pos: end,
            read_to: end,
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

fn extract_norm_label_cur(
    open_cur: &RopeCursor<'_>,
    bounds: Bounds,
    for_footnote: bool,
) -> (Option<String>, bool, usize) {
    if bounds.start >= bounds.end {
        return (for_footnote.then(String::new), false, bounds.start);
    }
    let mut cur = open_cur.with_bounds(bounds);
    let mut cleaned = Vec::with_capacity((bounds.end - bounds.start).min(256));
    let mut scalars = 0usize;
    let mut has_ink = false;
    let mut after_eol = false;
    let mut escaped = false;
    let mut has_open_bra = false;
    while let Some(b) = cur.peek() {
        if after_eol {
            if matches!(b, b' ' | b'\t') {
                cur.step(1);
                continue;
            }
            after_eol = false;
        }
        if matches!(b, b'\r' | b'\n') {
            if b == b'\r' && cur.peek_rel(1) == Some(b'\n') {
                cur.step(2);
            } else {
                cur.step(1);
            }
            scalars += 1;
            if scalars > LINK_REFERENCE_SIZE_MAX {
                return (None, has_open_bra, cur.pos());
            }
            cleaned.push(b' ');
            after_eol = true;
            escaped = false;
            continue;
        }
        if !escaped {
            if b == b']' {
                cur.step(1);
                return (None, has_open_bra, cur.pos());
            }
            if b == b'[' {
                if !for_footnote {
                    cur.step(1);
                    return (None, true, cur.pos());
                }
                has_open_bra = true;
            }
        }
        if !matches!(b, b' ' | b'\t') {
            has_ink = true;
        }
        cur.step(1);
        if (b & 0xC0) != 0x80 {
            scalars += 1;
            if scalars > LINK_REFERENCE_SIZE_MAX {
                return (None, has_open_bra, cur.pos());
            }
        }
        cleaned.push(b);
        escaped = !escaped && b == b'\\';
    }
    let read_to = cur.pos();
    if !has_ink {
        return (for_footnote.then(String::new), has_open_bra, read_to);
    }
    let norm = normalize_label(&String::from_utf8_lossy(&cleaned));
    (
        (for_footnote || !norm.is_empty()).then_some(norm),
        has_open_bra,
        read_to,
    )
}

struct ParsedResource {
    dest: Option<String>,
    dest_bounds: Option<Bounds>,
    dest_bracketed: bool,
    title: Option<(Option<String>, Bounds)>,
    end_pos: usize,
    read_to: usize,
}

struct ResourceFail {
    exhausted: bool,
    read_to: usize,
    quotes: Vec<usize>,
}

fn skip_inline_ws_cur(base_cur: &RopeCursor<'_>, pos: usize, limit: usize) -> Result<usize, usize> {
    let mut after_eol = false;
    let mut cur = base_cur.with_bounds(Bounds::new(pos, limit));
    while let Some(b) = cur.peek() {
        let at = cur.pos();
        match b {
            b' ' | b'\t' => cur.step(1),
            b'\r' | b'\n' => {
                if after_eol {
                    return Err(at + 1);
                }
                if b == b'\r' && cur.peek_rel(1) == Some(b'\n') {
                    cur.step(2);
                } else {
                    cur.step(1);
                }
                after_eol = true;
            }
            _ => return Ok(at),
        }
    }
    Ok(cur.pos())
}

#[allow(clippy::too_many_lines)]
fn parse_resource_suffix_cur(
    base_cur: &RopeCursor<'_>,
    ahead: SpanAhead<'_>,
    start: usize,
    limit: usize,
) -> Result<ParsedResource, ResourceFail> {
    let mut open_cur = base_cur.with_bounds(Bounds::new(start, limit));
    if open_cur.peek() != Some(b'(') {
        return Err(ResourceFail {
            exhausted: false,
            read_to: (start + 1).min(limit),
            quotes: Vec::new(),
        });
    }
    open_cur.step(1);
    let after_open = open_cur.pos();
    let pos = match skip_inline_ws_cur(base_cur, after_open, limit) {
        Ok(p) => p,
        Err(err_at) => {
            return Err(ResourceFail {
                exhausted: false,
                read_to: err_at.min(limit),
                quotes: Vec::new(),
            });
        }
    };
    let mut pcur = base_cur.with_bounds(Bounds::new(pos, limit));
    if pcur.peek() == Some(b')') {
        pcur.step(1);
        let end_p = pcur.pos();
        return Ok(ParsedResource {
            dest: Some(String::new()),
            dest_bounds: None,
            dest_bracketed: false,
            title: None,
            end_pos: end_p,
            read_to: end_p,
        });
    }
    if pcur.at_end() {
        return Err(ResourceFail {
            exhausted: true,
            read_to: limit,
            quotes: Vec::new(),
        });
    }

    let dest_bracketed = pcur.peek() == Some(b'<');
    let mut quotes = Vec::new();
    let (dest, after_dest) = if dest_bracketed {
        match scan_destination_cur(base_cur, pos, limit, true) {
            Ok((d, end_d)) => (Some(d), end_d),
            Err(Miss::Exhausted { read_to }) => {
                return Err(ResourceFail {
                    exhausted: true,
                    read_to: read_to.min(limit),
                    quotes,
                });
            }
            Err(Miss::Refused { at }) => {
                return Err(ResourceFail {
                    exhausted: false,
                    read_to: (at + 1).min(limit),
                    quotes,
                });
            }
        }
    } else {
        match ahead.find_raw_dest_stop(pos, false, limit) {
            Ok(end_d) => (None, end_d),
            Err(Miss::Exhausted { read_to }) => {
                return Err(ResourceFail {
                    exhausted: true,
                    read_to: read_to.min(limit),
                    quotes,
                });
            }
            Err(Miss::Refused { at }) => {
                return Err(ResourceFail {
                    exhausted: false,
                    read_to: at.min(limit),
                    quotes,
                });
            }
        }
    };
    let dest_bounds = (pos < after_dest).then_some(Bounds::new(pos, after_dest));

    let ws_pos = match skip_inline_ws_cur(base_cur, after_dest, limit) {
        Ok(p) => p,
        Err(err_at) => {
            return Err(ResourceFail {
                exhausted: false,
                read_to: err_at.min(limit),
                quotes,
            });
        }
    };
    let mut wcur = base_cur.with_bounds(Bounds::new(ws_pos, limit));
    if wcur.peek() == Some(b')') {
        wcur.step(1);
        let end_p = wcur.pos();
        return Ok(ParsedResource {
            dest,
            dest_bounds,
            dest_bracketed,
            title: None,
            end_pos: end_p,
            read_to: end_p,
        });
    }
    if wcur.at_end() {
        return Err(ResourceFail {
            exhausted: true,
            read_to: limit,
            quotes,
        });
    }
    if ws_pos == after_dest {
        return Err(ResourceFail {
            exhausted: false,
            read_to: (ws_pos + 1).min(limit),
            quotes,
        });
    }

    let open_title_byte = wcur.peek();
    let has_title_opener = matches!(open_title_byte, Some(b'"' | b'\'' | b'('));
    let mut one_line_unclosed = false;
    let fast_one_line_title = match open_title_byte {
        Some(q @ (b'"' | b'\'')) => {
            let esc_mode = if q == b'"' {
                ESC_MODE_QUOTE_DOUBLE
            } else {
                ESC_MODE_QUOTE_ONE
            };
            let mut after_open_q = wcur;
            after_open_q.step(1);
            let line_end_at_ws = base_cur.store().line_end_from(ws_pos);
            let found = ahead.find_esc_close(after_open_q.pos(), esc_mode, false, limit);
            if found.is_none()
                && line_end_at_ws >= limit
                && (ahead.has_esc_or_amp(Bounds::new(after_open_q.pos(), limit)) == Some(false)
                    || !base_cur
                        .store()
                        .has_quote_in(Bounds::new(after_open_q.pos(), limit)))
            {
                one_line_unclosed = true;
            }
            found.filter(|cb| line_end_at_ws >= cb.end)
        }
        _ => None,
    };

    if one_line_unclosed {
        quotes.push(ws_pos);
        return Err(ResourceFail {
            exhausted: true,
            read_to: limit,
            quotes,
        });
    }

    let (title, after_title, close_quote_pos, title_read_to, title_exhausted) =
        if let Some(cb) = fast_one_line_title {
            quotes.push(ws_pos);
            if cb.start > ws_pos {
                quotes.push(cb.start);
            }
            (None, cb.end, cb.start, cb.end, false)
        } else {
            let parsed_title = match scan_title_cur(base_cur, ws_pos, limit, false) {
                Ok(parsed) => parsed,
                Err(Miss::Exhausted { read_to }) => {
                    if has_title_opener {
                        quotes.push(ws_pos);
                    }
                    return Err(ResourceFail {
                        exhausted: true,
                        read_to: read_to.min(limit),
                        quotes,
                    });
                }
                Err(Miss::Refused { at }) => {
                    if has_title_opener {
                        quotes.push(ws_pos);
                    }
                    return Err(ResourceFail {
                        exhausted: false,
                        read_to: (at + 1).min(limit),
                        quotes,
                    });
                }
            };
            quotes.push(ws_pos);
            let cq_pos = base_cur
                .prev_pos_before(ws_pos, parsed_title.end_pos)
                .map_or(ws_pos, |(p, _)| p);
            if !parsed_title.exhausted && cq_pos > ws_pos {
                quotes.push(cq_pos);
            }
            (
                Some(parsed_title.value),
                parsed_title.end_pos,
                cq_pos,
                parsed_title.read_to,
                parsed_title.exhausted,
            )
        };
    let _ = close_quote_pos;

    let close_ws = match skip_inline_ws_cur(base_cur, after_title, limit) {
        Ok(p) => p,
        Err(err_at) => {
            return Err(ResourceFail {
                exhausted: title_exhausted,
                read_to: err_at.max(title_read_to).min(limit),
                quotes,
            });
        }
    };
    let mut ccur = base_cur.with_bounds(Bounds::new(close_ws, limit));
    if ccur.peek() == Some(b')') {
        ccur.step(1);
        let end_p = ccur.pos();
        Ok(ParsedResource {
            dest,
            dest_bounds,
            dest_bracketed,
            title: Some((title, Bounds::new(ws_pos, after_title))),
            end_pos: end_p,
            read_to: end_p.max(title_read_to),
        })
    } else if ccur.at_end() || title_exhausted {
        Err(ResourceFail {
            exhausted: true,
            read_to: limit,
            quotes,
        })
    } else {
        Err(ResourceFail {
            exhausted: false,
            read_to: (close_ws + 1).max(title_read_to).min(limit),
            quotes,
        })
    }
}

#[inline]
#[allow(clippy::cast_possible_truncation)]
fn label_rel_meta(
    open_bounds: Bounds,
    open_take: usize,
    close_start: usize,
    suffix_end: usize,
) -> (u16, u32) {
    let open_len = open_bounds.end.saturating_sub(open_bounds.start);
    let take = if open_take == 0 || open_take > open_len {
        open_len
    } else {
        open_take
    };
    let open_two_bit = u16::from(take >= 2) << 12;
    let suffix_len = suffix_end.saturating_sub(close_start) as u32;
    (open_two_bit, suffix_len)
}

#[allow(clippy::too_many_lines)]
fn pair_label_end(
    check: &mut PairCheck<'_, '_>,
    open: PairToken,
    _close: PairToken,
) -> PairVerdict {
    let Some(open_bounds) = check.open_bounds else {
        return PairVerdict::Pass;
    };
    let base_cur = check.cursor;
    let host_end = check.host_bounds.end;
    let close_start = check.close_bounds.start;
    let close_end = check.close_bounds.end;
    let inner_bounds = Bounds::new(open_bounds.end, close_start);

    // 1. `INLINE_NOTE_START` (`^[...]`): takes NO suffix and requires at least one non-blank byte.
    if open.rule == RuleId::INLINE_NOTE_START {
        if !check.inner_span.has_non_space_tab {
            return PairVerdict::Pass;
        }
        let (open_bit, suffix_len) = label_rel_meta(open_bounds, 2, close_start, close_end);
        return PairVerdict::Paired {
            state: ElemState {
                rule: RuleId::INLINE_NOTE_START,
                flag: 3 | open_bit,
                word_a: suffix_len,
                word_b: 0,
                aux: NONE_LINK,
            },
            open_take: 2,
            close_take: 1,
            suffix_end: None,
            read_to: close_end,
            forms_link: false,
            lone_close: false,
        };
    }

    let next_byte = check.cursor.peek();
    let mut suffix_unclosed: Option<(usize, Vec<usize>)> = None;
    let mut suffix_literal_marks: Vec<usize> = Vec::new();
    let mut max_read = (close_end + 1).min(host_end);

    // 2. `Feature::Spans`: `[text]{attrs}`
    if check.has_feature(Feature::Spans)
        && check.has_feature(Feature::Attributes)
        && next_byte == Some(b'{')
    {
        let open_take = if matches!(open.rule, RuleId::IMAGE_START | RuleId::FOOTNOTE_CALL_START) {
            1
        } else {
            open.run_len
        };
        let mut need_full_attr_scan = true;
        if let Some(ahead_res) = check.ahead.find_attr_close(close_end + 1, host_end) {
            match ahead_res {
                Ok((suffix_end, false, has_anchor)) => {
                    let (open_bit, suffix_len) =
                        label_rel_meta(open_bounds, open_take, close_start, suffix_end);
                    let ab = Bounds::new(close_end, suffix_end);
                    check.sink.events.push(DraftEvent::Enter {
                        start: ab.start,
                        state: ElemState {
                            rule: RuleId::ATTRIBUTES_INLINE,
                            flag: 0,
                            word_a: u32::from(has_anchor),
                            word_b: 0,
                            aux: NONE_LINK,
                        },
                    });
                    check.sink.push_parsed_attrs_leaves(
                        RuleId::ATTRIBUTES_INLINE,
                        ab,
                        &[],
                        NONE_LINK,
                    );
                    check.sink.events.push(DraftEvent::Exit {
                        end: ab.end,
                        rule: RuleId::ATTRIBUTES_INLINE,
                    });
                    return PairVerdict::Paired {
                        state: ElemState {
                            rule: RuleId::SPAN_PAIR,
                            flag: 4 | open_bit,
                            word_a: suffix_len,
                            word_b: 0,
                            aux: NONE_LINK,
                        },
                        open_take,
                        close_take: 1,
                        suffix_end: Some(suffix_end),
                        read_to: suffix_end,
                        forms_link: false,
                        lone_close: false,
                    };
                }
                Ok((_suffix_end, true, _)) => {}
                Err(Miss::Exhausted { read_to }) => {
                    max_read = max_read.max(read_to.min(host_end));
                    suffix_unclosed = Some((1, Vec::new()));
                    need_full_attr_scan = false;
                }
                Err(Miss::Refused { at }) => {
                    max_read = max_read.max((at + 1).min(host_end));
                    need_full_attr_scan = false;
                }
            }
        }
        if need_full_attr_scan {
            match scan_attributes_cur(&base_cur, close_end, host_end, false) {
                Ok(parsed) => {
                    let suffix_end = parsed.end_pos;
                    let (open_bit, suffix_len) =
                        label_rel_meta(open_bounds, open_take, close_start, suffix_end);
                    let ab = Bounds::new(close_end, suffix_end);
                    check
                        .sink
                        .push_parsed_attrs_frame(RuleId::ATTRIBUTES_INLINE, 0, ab, parsed);
                    return PairVerdict::Paired {
                        state: ElemState {
                            rule: RuleId::SPAN_PAIR,
                            flag: 4 | open_bit,
                            word_a: suffix_len,
                            word_b: 0,
                            aux: NONE_LINK,
                        },
                        open_take,
                        close_take: 1,
                        suffix_end: Some(suffix_end),
                        read_to: suffix_end,
                        forms_link: false,
                        lone_close: false,
                    };
                }
                Err(Miss::Exhausted { read_to }) => {
                    max_read = max_read.max(read_to.min(host_end));
                    suffix_unclosed = Some((1, Vec::new()));
                }
                Err(Miss::Refused { at }) => {
                    max_read = max_read.max((at + 1).min(host_end));
                }
            }
        }
    }

    let inactive = check.has_inner_link
        && matches!(open.rule, RuleId::LINK_START | RuleId::FOOTNOTE_CALL_START);
    if inactive && open.rule != RuleId::LINK_START {
        if let Some((extra, quotes)) = suffix_unclosed {
            return PairVerdict::UnclosedSuffix {
                extra_close_len: extra,
                quote_marks: quotes,
                read_to: max_read.max(host_end),
            };
        }
        if max_read > close_end {
            return PairVerdict::Unresolved {
                probed_def: None,
                literal_marks: Vec::new(),
                read_to: max_read,
            };
        }
        return PairVerdict::Pass;
    }

    let mut effective_rule = open.rule;
    let mut effective_open_take = open.run_len;
    let mut probed_unresolved: Option<DefKey> = None;

    // Fast path for active `[...](dest "title")` / `![...](dest "title")`
    let mut resource_failed = false;
    if !inactive && open.rule != RuleId::FOOTNOTE_CALL_START && next_byte == Some(b'(') {
        match parse_resource_suffix_cur(&base_cur, check.ahead, close_end, host_end) {
            Ok(res) => {
                return emit_resource_verdict(
                    check,
                    open_bounds,
                    effective_rule,
                    effective_open_take,
                    close_end,
                    res,
                );
            }
            Err(fail) => {
                max_read = max_read.max(fail.read_to);
                resource_failed = true;
                if fail.exhausted {
                    suffix_unclosed = Some((1, fail.quotes));
                } else {
                    suffix_literal_marks.push(close_end);
                    suffix_literal_marks.extend(fail.quotes);
                }
            }
        }
    }

    let mut loaded_norm: Option<Option<String>> = None;

    // 3. `FOOTNOTE_CALL_START` (`[^id]`)
    let mut resource_exhausted_paren = false;
    if resource_failed && suffix_unclosed.is_some() && next_byte == Some(b'(') {
        resource_exhausted_paren = true;
    }
    let mut open_paren_after_close = base_cur.with_bounds(Bounds::new(close_end, host_end));
    open_paren_after_close.step(1);
    let paren_end = open_paren_after_close.pos();

    if !inactive && open.rule == RuleId::FOOTNOTE_CALL_START {
        let (fn_norm, has_open_bra, open_read_to) =
            extract_norm_label_cur(&check.open_cursor, inner_bounds, true);
        check.sink.note_open_read(open_read_to);
        if let Some(id) = fn_norm.as_ref().filter(|s| !s.is_empty()) {
            if check.check_footnote(id) {
                if matches!(next_byte, Some(b'(' | b'[')) {
                    if next_byte == Some(b'(') {
                        match parse_resource_suffix_cur(&base_cur, check.ahead, close_end, host_end)
                        {
                            Ok(res) => {
                                return emit_resource_verdict(
                                    check,
                                    open_bounds,
                                    RuleId::LINK_START,
                                    1,
                                    close_end,
                                    res,
                                );
                            }
                            Err(fail) => {
                                max_read = max_read.max(fail.read_to);
                                if fail.exhausted {
                                    check.sink.push_post_mark(
                                        Bounds::new(close_end, paren_end),
                                        RecTag::delimiter(MarkRole::Open, MarkState::Unclosed),
                                        RuleId(0),
                                    );
                                }
                            }
                        }
                    } else {
                        match scan_link_label_cur(&base_cur, close_end, host_end, true) {
                            Ok((outer_b, inner_b)) => {
                                max_read = max_read.max(outer_b.end);
                                let raw_ref = base_cur.slice_str(inner_b);
                                let ref_norm = normalize_multiline_label(&raw_ref);
                                if check.check_link_ref(&ref_norm) {
                                    return emit_ref_verdict(
                                        check,
                                        (open_bounds, RuleId::LINK_START, 1),
                                        outer_b,
                                        Some(inner_b),
                                        max_read,
                                        ref_norm,
                                    );
                                }
                            }
                            Err(Miss::Exhausted { read_to }) => {
                                max_read = max_read.max(read_to.min(host_end));
                            }
                            Err(Miss::Refused { at }) => {
                                max_read = max_read.max((at + 1).min(host_end));
                            }
                        }
                    }
                }
                let id_slot = check.sink.push_text(id.clone());
                let (open_bit, suffix_len) = label_rel_meta(open_bounds, 2, close_start, close_end);
                return PairVerdict::Paired {
                    state: ElemState {
                        rule: RuleId::FOOTNOTE_CALL_START,
                        flag: 2 | open_bit,
                        word_a: suffix_len,
                        word_b: 0,
                        aux: id_slot,
                    },
                    open_take: 2,
                    close_take: 1,
                    suffix_end: None,
                    read_to: max_read,
                    forms_link: false,
                    lone_close: false,
                };
            }
            probed_unresolved = Some(DefKey::Footnote(id.clone()));
        }
        effective_rule = RuleId::LINK_START;
        effective_open_take = 1;
        loaded_norm = Some(if has_open_bra {
            None
        } else {
            fn_norm.map(|id| format!("^{id}"))
        });
    }

    // 4. Inline resource `(dest "title")` or Full `[label]` / Collapsed `[]` / Shortcut `[label]`
    //    reference order (`full -> collapsed -> shortcut` when `]` is followed by `[`).
    let mut tail_allowed = !matches!(next_byte, Some(b'(' | b'['));
    let mut has_ref_tail_label = false;
    let mut unresolved_ref_end = close_end;
    let mut cached_own_defined: Option<bool> = None;
    let mut check_own_defined = |chk: &mut PairCheck<'_, '_>,
                                 norm_slot: &mut Option<Option<String>>,
                                 probed_unres: &mut Option<DefKey>|
     -> bool {
        if let Some(val) = cached_own_defined {
            return val;
        }
        if inactive {
            cached_own_defined = Some(false);
            return false;
        }
        let own_opt = norm_slot.get_or_insert_with(|| {
            let (norm_val, _, open_read_to) =
                extract_norm_label_cur(&chk.open_cursor, inner_bounds, false);
            chk.sink.note_open_read(open_read_to);
            norm_val
        });
        let defined = own_opt
            .as_deref()
            .is_some_and(|own_id| chk.check_link_ref(own_id));
        if !defined {
            if let Some(ref own_id) = own_opt {
                if probed_unres.is_none() {
                    *probed_unres = Some(DefKey::LinkRef(own_id.clone()));
                }
            }
        }
        cached_own_defined = Some(defined);
        defined
    };

    if !inactive {
        if next_byte == Some(b'(') {
            if resource_failed {
                tail_allowed = false;
            } else {
                match parse_resource_suffix_cur(&base_cur, check.ahead, close_end, host_end) {
                    Ok(res) => {
                        if let Some(ref missed_def) = probed_unresolved {
                            check.sink.push_unresolved_def(
                                missed_def.clone(),
                                Bounds::new(open_bounds.start, close_end),
                            );
                        }
                        return emit_resource_verdict(
                            check,
                            open_bounds,
                            effective_rule,
                            effective_open_take,
                            close_end,
                            res,
                        );
                    }
                    Err(fail) => {
                        max_read = max_read.max(fail.read_to);
                        tail_allowed = false;
                        if fail.exhausted {
                            resource_exhausted_paren = true;
                            suffix_unclosed = Some((1, fail.quotes));
                        } else {
                            suffix_literal_marks.push(close_end);
                            suffix_literal_marks.extend(fail.quotes);
                        }
                    }
                }
            }
        } else if next_byte == Some(b'[') {
            let mut rcur = base_cur.with_bounds(Bounds::new(close_end, host_end));
            rcur.step(1);
            if rcur.peek() == Some(b']') {
                rcur.step(1);
                let ref_end = rcur.pos();
                max_read = max_read.max(ref_end);
                has_ref_tail_label = true;
                tail_allowed = false;
                let own_defined =
                    check_own_defined(check, &mut loaded_norm, &mut probed_unresolved);
                if let Some(Some(ref own_id)) = loaded_norm {
                    if own_defined {
                        if let Some(ref missed_def) = probed_unresolved {
                            check.sink.push_unresolved_def(
                                missed_def.clone(),
                                Bounds::new(open_bounds.start, close_end),
                            );
                        }
                        return emit_ref_verdict(
                            check,
                            (open_bounds, effective_rule, effective_open_take),
                            Bounds::new(close_end, ref_end),
                            None,
                            max_read,
                            own_id.clone(),
                        );
                    }
                    probed_unresolved = Some(DefKey::LinkRef(own_id.clone()));
                    unresolved_ref_end = ref_end;
                }
            } else {
                match scan_link_label_cur(&base_cur, close_end, host_end, true) {
                    Ok((outer, inner)) => {
                        max_read = max_read.max(outer.end);
                        has_ref_tail_label = true;
                        tail_allowed = false;
                        let raw_ref = base_cur.slice_str(inner);
                        let ref_norm = normalize_multiline_label(&raw_ref);
                        if check.check_link_ref(&ref_norm) {
                            if let Some(ref missed_def) = probed_unresolved {
                                check.sink.push_unresolved_def(
                                    missed_def.clone(),
                                    Bounds::new(open_bounds.start, close_end),
                                );
                            }
                            return emit_ref_verdict(
                                check,
                                (open_bounds, effective_rule, effective_open_take),
                                outer,
                                Some(inner),
                                max_read,
                                ref_norm,
                            );
                        }
                        probed_unresolved = Some(DefKey::LinkRef(ref_norm));
                        unresolved_ref_end = outer.end;
                        let can_be_cite_group = check.has_feature(Feature::Citations)
                            && matches!(open.rule, RuleId::LINK_START | RuleId::IMAGE_START)
                            && check.inner_span.cite.is_cite_group();
                        if can_be_cite_group
                            && check_own_defined(check, &mut loaded_norm, &mut probed_unresolved)
                        {
                            return PairVerdict::Unresolved {
                                probed_def: probed_unresolved.map(|def| {
                                    (def, Bounds::new(open_bounds.start, unresolved_ref_end))
                                }),
                                literal_marks: suffix_literal_marks,
                                read_to: max_read,
                            };
                        }
                    }
                    Err(miss) => {
                        let own_defined =
                            check_own_defined(check, &mut loaded_norm, &mut probed_unresolved);
                        match miss {
                            Miss::Exhausted { read_to } => {
                                max_read = max_read.max(read_to.min(host_end));
                                if !own_defined {
                                    suffix_unclosed = Some((0, Vec::new()));
                                }
                            }
                            Miss::Refused { at } => {
                                max_read = max_read.max((at + 1).min(host_end));
                            }
                        }
                        tail_allowed = false;
                        if own_defined {
                            if let Some(missed_def) = probed_unresolved {
                                check.sink.push_unresolved_def(
                                    missed_def,
                                    Bounds::new(open_bounds.start, unresolved_ref_end),
                                );
                            }
                            let ref_slot = check
                                .sink
                                .push_text(loaded_norm.flatten().unwrap_or_default());
                            let (open_bit, suffix_len) = label_rel_meta(
                                open_bounds,
                                effective_open_take,
                                close_start,
                                close_end,
                            );
                            return PairVerdict::Paired {
                                state: ElemState {
                                    rule: effective_rule,
                                    flag: 1 | open_bit,
                                    word_a: suffix_len,
                                    word_b: 0,
                                    aux: ref_slot,
                                },
                                open_take: effective_open_take,
                                close_take: 1,
                                suffix_end: None,
                                read_to: max_read,
                                forms_link: effective_rule == RuleId::LINK_START,
                                lone_close: false,
                            };
                        }
                    }
                }
            }
        }
    }

    let shortcut_defined =
        !has_ref_tail_label && check_own_defined(check, &mut loaded_norm, &mut probed_unresolved);

    // 5. Pandoc citation tail (`@author [p. 4]`) & citation group (`[@a; @b]` or `![@a]`)
    if check.has_feature(Feature::Citations)
        && matches!(open.rule, RuleId::LINK_START | RuleId::IMAGE_START)
    {
        let cite = check.inner_span.cite;
        let is_cite_group = cite.is_cite_group();
        let is_cite_tail = cite.is_cite_tail();
        let first_has_key = cite.first_has_key;
        let (_, cite_suffix_len) = label_rel_meta(open_bounds, 1, close_start, close_end);
        if open.rule == RuleId::IMAGE_START {
            if is_cite_group {
                if resource_exhausted_paren {
                    check.sink.push_post_mark(
                        Bounds::new(close_end, paren_end),
                        RecTag::delimiter(MarkRole::Open, MarkState::Unclosed),
                        RuleId(0),
                    );
                }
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
                        word_a: cite_suffix_len,
                        word_b: 0,
                        aux: NONE_LINK,
                    },
                    open_take: 1,
                    close_take: 1,
                    suffix_end: None,
                    read_to: max_read,
                    forms_link: false,
                    lone_close: false,
                };
            }
        } else {
            let starts_with_caret = base_cur.with_bounds(inner_bounds).peek() == Some(b'^');
            if tail_allowed
                && is_cite_tail
                && !starts_with_caret
                && (open.flag & PAIR_AFTER_FUSABLE_ATOM) != 0
            {
                let (fb_code, fb_slot) = if shortcut_defined {
                    let s = check
                        .sink
                        .push_text(loaded_norm.clone().flatten().unwrap_or_default());
                    (2u16, s)
                } else if is_cite_group {
                    (1u16, NONE_LINK)
                } else {
                    (0u16, NONE_LINK)
                };
                let is_suffix_tail = !first_has_key;
                if let Some(missed_def) = probed_unresolved {
                    check.sink.push_unresolved_def(
                        missed_def,
                        Bounds::new(open_bounds.start, unresolved_ref_end),
                    );
                }
                return PairVerdict::Paired {
                    state: ElemState {
                        rule: RuleId::CITATION_INLINE,
                        flag: 6 | (fb_code << 8) | (u16::from(is_suffix_tail) << 10),
                        word_a: cite_suffix_len,
                        word_b: 0,
                        aux: fb_slot,
                    },
                    open_take: 1,
                    close_take: 1,
                    suffix_end: None,
                    read_to: max_read,
                    forms_link: false,
                    lone_close: is_suffix_tail,
                };
            }
            if is_cite_group {
                if resource_exhausted_paren {
                    check.sink.push_post_mark(
                        Bounds::new(close_end, paren_end),
                        RecTag::delimiter(MarkRole::Open, MarkState::Unclosed),
                        RuleId(0),
                    );
                }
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
                        word_a: cite_suffix_len,
                        word_b: 0,
                        aux: NONE_LINK,
                    },
                    open_take: 1,
                    close_take: 1,
                    suffix_end: None,
                    read_to: max_read,
                    forms_link: false,
                    lone_close: false,
                };
            }
        }
    }

    // 6. Shortcut reference `[label]`
    if shortcut_defined {
        if resource_exhausted_paren {
            check.sink.push_post_mark(
                Bounds::new(close_end, paren_end),
                RecTag::delimiter(MarkRole::Open, MarkState::Unclosed),
                RuleId(0),
            );
        }
        if let Some(missed_def) = probed_unresolved {
            check.sink.push_unresolved_def(
                missed_def,
                Bounds::new(open_bounds.start, unresolved_ref_end),
            );
        }
        let ref_slot = check
            .sink
            .push_text(loaded_norm.flatten().unwrap_or_default());
        let (open_bit, suffix_len) =
            label_rel_meta(open_bounds, effective_open_take, close_start, close_end);
        return PairVerdict::Paired {
            state: ElemState {
                rule: effective_rule,
                flag: 1 | open_bit,
                word_a: suffix_len,
                word_b: 0,
                aux: ref_slot,
            },
            open_take: effective_open_take,
            close_take: 1,
            suffix_end: None,
            read_to: max_read,
            forms_link: effective_rule == RuleId::LINK_START,
            lone_close: false,
        };
    }

    if let Some((extra_close_len, quote_marks)) = suffix_unclosed {
        if let Some(probed_def) = probed_unresolved {
            check.sink.push_unresolved_def(
                probed_def,
                Bounds::new(open_bounds.start, unresolved_ref_end),
            );
        }
        return PairVerdict::UnclosedSuffix {
            extra_close_len,
            quote_marks,
            read_to: max_read,
        };
    }

    if probed_unresolved.is_some() || !suffix_literal_marks.is_empty() || max_read > close_end {
        return PairVerdict::Unresolved {
            probed_def: probed_unresolved
                .map(|def| (def, Bounds::new(open_bounds.start, unresolved_ref_end))),
            literal_marks: suffix_literal_marks,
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

#[allow(clippy::too_many_lines, clippy::cast_possible_truncation)]
fn emit_resource_verdict(
    check: &mut PairCheck<'_, '_>,
    open_bounds: Bounds,
    rule: RuleId,
    open_take: usize,
    close_end: usize,
    res: ParsedResource,
) -> PairVerdict {
    let suffix_end = res.end_pos;
    let close_start = check.close_bounds.start;
    let (open_bit, suffix_len) = label_rel_meta(open_bounds, open_take, close_start, suffix_end);
    let base_cur = check.cursor;
    let allow_esc = check.has_rule(RuleId::CHAR_ESCAPE);
    let allow_ref = check.has_rule(RuleId::CHAR_REFERENCE);

    let mut open_paren_cur = base_cur.with_bounds(Bounds::new(close_end, suffix_end));
    open_paren_cur.step(1);
    let after_open_paren = open_paren_cur.pos();
    let close_paren_start = base_cur
        .prev_pos_before(close_end, suffix_end)
        .map_or_else(|| suffix_end.saturating_sub(1), |(p, _)| p);

    let (inner_dest_bounds, bracket_delims) = if let Some(db) = res.dest_bounds {
        if res.dest_bracketed && db.start + 2 <= db.end {
            let mut dc = base_cur.with_bounds(db);
            dc.step(1);
            let inner_s = dc.pos();
            let inner_e = base_cur
                .prev_pos_before(db.start, db.end)
                .map_or_else(|| db.end.saturating_sub(1), |(p, _)| p);
            (
                Bounds::new(inner_s, inner_e),
                Some((Bounds::new(db.start, inner_s), Bounds::new(inner_e, db.end))),
            )
        } else {
            (db, None)
        }
    } else {
        (Bounds::new(after_open_paren, after_open_paren), None)
    };

    let dest_delims = if inner_dest_bounds.start < inner_dest_bounds.end {
        check
            .ahead
            .collect_str_delims(inner_dest_bounds, allow_esc, allow_ref)
            .unwrap_or_else(|| {
                scan_str_delims_cur(&base_cur, inner_dest_bounds, allow_esc, allow_ref)
            })
    } else {
        Vec::new()
    };

    let dest_lead = inner_dest_bounds.start.saturating_sub(close_start);
    let dest_tail = suffix_end.saturating_sub(inner_dest_bounds.end);
    let same_piece = check
        .open_bounds
        .is_some_and(|ob| ob.start >= check.piece_start);
    let can_defer_url = same_piece
        && res.title.is_none()
        && dest_delims.is_empty()
        && check.ahead.has_esc_or_amp(inner_dest_bounds) == Some(false)
        && dest_lead <= 0xFFFF
        && dest_tail <= 0xFFFF;

    let (base_slot, word_b, has_title) = if can_defer_url {
        (
            NONE_LINK,
            (dest_lead as u32) | ((dest_tail as u32) << 16),
            false,
        )
    } else {
        let dest_val = res.dest.unwrap_or_else(|| {
            if inner_dest_bounds.start >= inner_dest_bounds.end {
                String::new()
            } else if dest_delims.is_empty()
                && check.ahead.has_esc_or_amp(inner_dest_bounds) == Some(false)
            {
                base_cur.slice_str(inner_dest_bounds)
            } else {
                decode_escaped_str(&base_cur.slice_str(inner_dest_bounds), true)
            }
        });
        let slot = check.sink.push_text(dest_val);
        let t_present = if let Some((ref opt_t, tb)) = res.title {
            let t_val = if let Some(ref text_val) = opt_t {
                text_val.clone()
            } else {
                let mut tc = base_cur.with_bounds(tb);
                tc.step(1);
                let ts = tc.pos();
                let te = base_cur
                    .prev_pos_before(tb.start, tb.end)
                    .map_or_else(|| tb.end.saturating_sub(1), |(p, _)| p);
                let tb_in = Bounds::new(ts.min(te), te);
                if check.ahead.has_esc_or_amp(tb_in) == Some(false) {
                    base_cur.slice_str(tb_in)
                } else {
                    decode_escaped_str(&base_cur.slice_str(tb_in), true)
                }
            };
            let _ = check.sink.push_text(t_val);
            true
        } else {
            false
        };
        (slot, 0, t_present)
    };

    check.sink.push_leaf(
        Bounds::new(close_end, after_open_paren),
        RecTag::delimiter(MarkRole::Inner, MarkState::Paired),
        0,
        rule.0,
    );

    let mut cur_pos = after_open_paren;
    if let Some(db) = res.dest_bounds {
        if cur_pos < db.start {
            check
                .sink
                .push_leaf(Bounds::new(cur_pos, db.start), RecTag::SPACE, 0, rule.0);
        }
        if let Some((open_chev, close_chev)) = bracket_delims {
            check.sink.push_leaf(
                open_chev,
                RecTag::delimiter(MarkRole::Open, MarkState::Paired),
                0,
                0,
            );
            if inner_dest_bounds.start < inner_dest_bounds.end {
                check
                    .sink
                    .push_str_leaves(inner_dest_bounds, &dest_delims, RecTag::CONTENT, rule);
            }
            check.sink.push_leaf(
                close_chev,
                RecTag::delimiter(MarkRole::Close, MarkState::Paired),
                0,
                0,
            );
        } else {
            check
                .sink
                .push_str_leaves(db, &dest_delims, RecTag::CONTENT, rule);
        }
        cur_pos = db.end;
    }

    if let Some((_, tb)) = res.title {
        if cur_pos < tb.start {
            check
                .sink
                .push_leaf(Bounds::new(cur_pos, tb.start), RecTag::SPACE, 0, rule.0);
        }
        let mut tc = base_cur.with_bounds(tb);
        tc.step(1);
        let t_inner_s = tc.pos();
        let t_inner_e = base_cur
            .prev_pos_before(tb.start, tb.end)
            .map_or_else(|| tb.end.saturating_sub(1), |(p, _)| p);
        check.sink.push_leaf(
            Bounds::new(tb.start, t_inner_s),
            RecTag::delimiter(MarkRole::Open, MarkState::Paired),
            0,
            0,
        );
        if t_inner_s < t_inner_e {
            let tb_inner = Bounds::new(t_inner_s, t_inner_e);
            let delims = check
                .ahead
                .collect_str_delims(tb_inner, allow_esc, allow_ref)
                .unwrap_or_else(|| scan_str_delims_cur(&base_cur, tb_inner, allow_esc, allow_ref));
            check
                .sink
                .push_str_leaves(tb_inner, &delims, RecTag::CONTENT, rule);
        }
        check.sink.push_leaf(
            Bounds::new(t_inner_e, tb.end),
            RecTag::delimiter(MarkRole::Close, MarkState::Paired),
            0,
            0,
        );
        cur_pos = tb.end;
    }

    if cur_pos < close_paren_start {
        check.sink.push_leaf(
            Bounds::new(cur_pos, close_paren_start),
            RecTag::SPACE,
            0,
            rule.0,
        );
    }
    check.sink.push_leaf(
        Bounds::new(close_paren_start, suffix_end),
        RecTag::delimiter(MarkRole::Close, MarkState::Paired),
        0,
        rule.0,
    );

    PairVerdict::Paired {
        state: ElemState {
            rule,
            flag: (u16::from(has_title) << 8) | open_bit,
            word_a: suffix_len,
            word_b,
            aux: base_slot,
        },
        open_take,
        close_take: 1,
        suffix_end: Some(suffix_end),
        read_to: res.read_to.max(suffix_end),
        forms_link: rule == RuleId::LINK_START,
        lone_close: false,
    }
}

fn emit_ref_verdict(
    check: &mut PairCheck<'_, '_>,
    (open_bounds, rule, open_take): (Bounds, RuleId, usize),
    outer: Bounds,
    inner: Option<Bounds>,
    read_to: usize,
    ref_norm: String,
) -> PairVerdict {
    let base_cur = check.cursor;
    let allow_esc = check.has_rule(RuleId::CHAR_ESCAPE);
    let allow_ref = check.has_rule(RuleId::CHAR_REFERENCE);
    let ref_slot = check.sink.push_text(ref_norm);
    let (open_bit, suffix_len) =
        label_rel_meta(open_bounds, open_take, check.close_bounds.start, outer.end);

    let (open_end, close_start) = if let Some(ib) = inner {
        (ib.start, ib.end)
    } else {
        let mut oc = base_cur.with_bounds(outer);
        oc.step(1);
        let mid = oc.pos();
        (mid, mid)
    };

    check.sink.events.push(DraftEvent::Leaf {
        bounds: Bounds::new(outer.start, open_end),
        tag: RecTag::delimiter(MarkRole::Inner, MarkState::Paired),
        flag: 0,
        rule_or_depth: rule.0,
        text_slot: NONE_LINK,
    });
    if open_end < close_start {
        let ref_inner = Bounds::new(open_end, close_start);
        let delims = check
            .ahead
            .collect_str_delims(ref_inner, allow_esc, allow_ref)
            .unwrap_or_else(|| scan_str_delims_cur(&base_cur, ref_inner, allow_esc, allow_ref));
        check
            .sink
            .push_str_leaves(ref_inner, &delims, RecTag::CONTENT, rule);
    }
    check.sink.events.push(DraftEvent::Leaf {
        bounds: Bounds::new(close_start, outer.end),
        tag: RecTag::delimiter(MarkRole::Close, MarkState::Paired),
        flag: 0,
        rule_or_depth: rule.0,
        text_slot: NONE_LINK,
    });

    PairVerdict::Paired {
        state: ElemState {
            rule,
            flag: 1 | open_bit,
            word_a: suffix_len,
            word_b: 0,
            aux: ref_slot,
        },
        open_take,
        close_take: 1,
        suffix_end: Some(outer.end),
        read_to,
        forms_link: rule == RuleId::LINK_START,
        lone_close: false,
    }
}

fn bracket_label_span(view: &LowerView<'_>, state: ElemState) -> Bounds {
    if state.word_a > 0 {
        let take = if (state.flag & (1 << 12)) != 0 { 2 } else { 1 };
        let full_open_end = (view.actual_bounds.start + take).min(view.actual_bounds.end);
        let full_close_start = view
            .actual_bounds
            .end
            .saturating_sub(state.word_a as usize)
            .clamp(full_open_end, view.actual_bounds.end);
        let raw_open_end = full_open_end.clamp(view.raw_bounds.start, view.raw_bounds.end);
        let raw_close_start = full_close_start.clamp(raw_open_end, view.raw_bounds.end);
        view.leaf_span(raw_open_end, raw_close_start)
    } else {
        view.bracket_label_bounds()
    }
}

fn peel_embed_alt_dimensions(
    view: &LowerView<'_>,
    state: ElemState,
    content: &mut Vec<Node>,
) -> Option<crate::ast::Dimensions> {
    let inner = bracket_label_span(view, state);
    if inner.start >= inner.end {
        return None;
    }
    let (from, to) = {
        let last = content.last()?;
        let Kind::Text { literal } = &last.kind else {
            return None;
        };
        if last.end() != inner.end
            || (!view.omit_text_data && !literal.bytes().any(|b| b == b'|' || b.is_ascii_digit()))
        {
            return None;
        }
        (last.start(), last.end())
    };
    let back_cur = view.text.cursor_in_with_holes(inner, view.holes);
    let slice_start = back_cur
        .prev_pos_before(inner.start, from)
        .map_or(from, |(p, _)| p);
    let tail_bounds = Bounds::new(slice_start, to);
    let tail_slice = view
        .text
        .cursor_in_with_holes(tail_bounds, view.holes)
        .slice_str(tail_bounds);
    let mode = if view.host_delim == Some(b'|') {
        PipeMode::DelimitedHost
    } else {
        PipeMode::Image
    };
    let (rest, sep_width, dims) = extract_label_dimensions(&tail_slice, mode)?;
    let rest_vacant = rest.is_empty() && slice_start == inner.start;
    if rest_vacant && content.len() > 1 {
        return None;
    }
    let drop_raw_bytes = tail_slice.len() - rest.len();
    let mut cut = inner.end;
    for _ in 0..drop_raw_bytes {
        (cut, _) = back_cur.prev_pos_before(inner.start, cut)?;
    }
    if from > cut {
        return None;
    }
    let last = content.last_mut()?;
    let Kind::Text { literal } = &mut last.kind else {
        return None;
    };
    if view.omit_text_data {
        if from >= cut {
            content.pop();
        } else {
            last.span.end = cut;
        }
    } else {
        let take_size = drop_raw_bytes - sep_width.saturating_sub(1);
        if take_size >= literal.len() {
            content.pop();
        } else {
            literal.truncate(literal.len() - take_size);
            last.span.end = cut;
        }
    }
    Some(dims)
}

fn lower_bracket_inline(
    view: &LowerView<'_>,
    state: ElemState,
    children: Vec<BuiltChild>,
    block_anc: Option<String>,
    block_attrs: Attributes,
) -> InlineNodeAction {
    let label = bracket_label_span(view, state);
    let open_end = label.start;
    let label_end = label.end;

    let label_leaves: Vec<_> = view
        .leaves
        .iter()
        .filter(|l| l.bounds.start >= open_end && l.bounds.end <= label_end)
        .cloned()
        .collect();
    let label_children: Vec<_> = children
        .into_iter()
        .filter(|c| c.raw_bounds.start >= open_end && c.raw_bounds.end <= label_end)
        .collect();
    let inner_nodes = view.assemble_inlines_from(&label_leaves, label_children, false);
    let kind = lower_bracket(view, state, inner_nodes);
    let mut node = Node::new(kind, view.bounds);
    attach_attrs_to_node(&mut node, block_anc, block_attrs);
    InlineNodeAction::Node(node)
}

fn lower_bracket(view: &LowerView<'_>, state: ElemState, mut children: Vec<Node>) -> Kind {
    let mode = state.flag & 0xFF;
    match mode {
        // `Span` (`[text]{attrs}`)
        4 => Kind::Span { content: children },
        // `InlineNote` (`^[text]`)
        3 => {
            let inner = bracket_label_span(view, state);
            let cit_end = if inner.start < inner.end {
                note_end(|at| view.text.byte_at(at), inner.start, inner.end)
            } else {
                view.bounds.end
            };
            let raw_cit_span = if inner.start < inner.end {
                view.leaf_span(inner.start, cit_end)
            } else {
                view.bounds
            };
            let cit_span = if view.whole_in_window {
                raw_cit_span
            } else {
                Bounds::new(
                    raw_cit_span.start.clamp(view.bounds.start, view.bounds.end),
                    raw_cit_span.end.clamp(view.bounds.start, view.bounds.end),
                )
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
            let raw_cit_start =
                (view.actual_bounds.start + 1).min(view.actual_bounds.end.saturating_sub(1));
            let raw_cit_end = view.actual_bounds.end.saturating_sub(1).max(raw_cit_start);
            let raw_cit_span = view.leaf_span(raw_cit_start, raw_cit_end);
            let cit_span = if view.whole_in_window {
                raw_cit_span
            } else {
                Bounds::new(
                    raw_cit_span.start.clamp(view.bounds.start, view.bounds.end),
                    raw_cit_span.end.clamp(view.bounds.start, view.bounds.end),
                )
            };
            let citation = Node::new(
                Kind::Citation {
                    referent: Referent::Footnote(Note::Label(label)),
                    prefix: Vec::new(),
                    suffix: Vec::new(),
                },
                cit_span,
            );
            Kind::Cite {
                citations: vec![citation],
            }
        }
        // `CiteGroup` (`5`) or `CiteTail` (`6`) fallback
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
                peel_embed_alt_dimensions(view, state, &mut children)
            } else {
                None
            };
            let (dest, title) = if mode == 1 {
                let ref_label = view.aux_owned(state.aux).unwrap_or_default();
                (Destination::Reference(ref_label), None)
            } else if state.aux == NONE_LINK {
                let raw_close_start = view.actual_bounds.end.saturating_sub(state.word_a as usize);
                let d_start = raw_close_start + (state.word_b & 0xFFFF) as usize;
                let d_end = view
                    .actual_bounds
                    .end
                    .saturating_sub((state.word_b >> 16) as usize);
                let url = if d_start < d_end {
                    view.slice_in(Bounds::new(d_start, d_end))
                } else {
                    String::new()
                };
                (Destination::Url(url), None)
            } else {
                let url = view.aux_owned(state.aux).unwrap_or_default();
                let has_title = (state.flag & (1 << 8)) != 0;
                let t = has_title
                    .then(|| view.aux_owned(state.aux.wrapping_add(1)))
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
