//! Isolated `L3` bracket openers (`^[`, `[^`, `![`, `[`) & unified `]` (`LABEL_END`) closer element.

use crate::ast::{note_end, Attributes, Bounds, Destination, Kind, Mode, Node, Note, Referent};
use crate::contract::{
    DefKey, ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::pair::{
    BRA_GROUP_FOOTNOTE, BRA_GROUP_IMAGE, BRA_GROUP_LINK, BRA_GROUP_NOTE, PAIR_WALLS_LABEL,
};
use crate::kernel::probe::{
    attach_attrs_to_node, BuiltChild, ByteMask, CommandHooks, DraftEvent, ElemRole, ElementSpec,
    InlineHooks, InlineNodeAction, InlineOutcome, InlineProbe, LowerView, PairCheck, PairToken,
    PairVerdict, PostTextMode, SemanticHooks, SlotSpec,
};
use crate::text::RopeCursor;
use crate::util::classes::normalize_label;
use crate::util::constant::LINK_REFERENCE_SIZE_MAX;
use crate::util::parts::{
    extract_label_dimensions, scan_attributes_cur, scan_destination_cur, scan_link_label_cur,
    scan_str_delims_cur, scan_title_cur, PipeMode,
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
    if cur.peek() == Some(b'!') && cur.peek_rel(1) == Some(b'[') {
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

fn has_non_blank_note_cur(base_cur: &RopeCursor<'_>, bounds: Bounds) -> bool {
    if bounds.start >= bounds.end {
        return false;
    }
    let mut cur = base_cur.with_bounds(bounds);
    while let Some(b) = cur.peek() {
        if !matches!(b, b' ' | b'\t') {
            return true;
        }
        cur.step(1);
    }
    false
}

fn extract_norm_label_cur(base_cur: &RopeCursor<'_>, bounds: Bounds) -> Option<String> {
    if bounds.start >= bounds.end {
        return None;
    }
    if bounds.end - bounds.start > LINK_REFERENCE_SIZE_MAX * 4
        && base_cur.store().line_end_from(bounds.start) >= bounds.end
    {
        return None;
    }
    let mut cur = base_cur.with_bounds(bounds);
    let mut cleaned = Vec::with_capacity((bounds.end - bounds.start).min(256));
    let mut scalars = 0usize;
    let mut has_ink = false;
    let mut after_eol = false;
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
                return None;
            }
            cleaned.push(b' ');
            after_eol = true;
            continue;
        }
        if !matches!(b, b' ' | b'\t') {
            has_ink = true;
        }
        if (b & 0xC0) != 0x80 {
            scalars += 1;
            if scalars > LINK_REFERENCE_SIZE_MAX {
                return None;
            }
        }
        cleaned.push(b);
        cur.step(1);
    }
    if !has_ink {
        return None;
    }
    let norm = normalize_label(&String::from_utf8_lossy(&cleaned));
    (!norm.is_empty()).then_some(norm)
}

struct ParsedResource {
    dest: String,
    dest_bounds: Option<Bounds>,
    dest_bracketed: bool,
    title: Option<(String, Bounds)>,
    end_pos: usize,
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

fn parse_resource_suffix_cur(
    base_cur: &RopeCursor<'_>,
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
        return Ok(ParsedResource {
            dest: String::new(),
            dest_bounds: None,
            dest_bracketed: false,
            title: None,
            end_pos: pcur.pos(),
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
    let (dest, after_dest) = match scan_destination_cur(base_cur, pos, limit, true) {
        Ok(pair) => pair,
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
        return Ok(ParsedResource {
            dest,
            dest_bounds,
            dest_bracketed,
            title: None,
            end_pos: wcur.pos(),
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

    let has_title_opener = matches!(wcur.peek(), Some(b'"' | b'\'' | b'('));
    let (title, after_title) = match scan_title_cur(base_cur, ws_pos, limit, false) {
        Ok(pair) => pair,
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
    let close_quote_pos = {
        let mut tc = base_cur.with_bounds(Bounds::new(ws_pos, after_title));
        let mut last_pos = ws_pos;
        while tc.peek().is_some() {
            last_pos = tc.pos();
            tc.step(1);
        }
        last_pos
    };
    if close_quote_pos > ws_pos {
        quotes.push(close_quote_pos);
    }

    let close_ws = match skip_inline_ws_cur(base_cur, after_title, limit) {
        Ok(p) => p,
        Err(err_at) => {
            return Err(ResourceFail {
                exhausted: false,
                read_to: err_at.min(limit),
                quotes,
            });
        }
    };
    let mut ccur = base_cur.with_bounds(Bounds::new(close_ws, limit));
    if ccur.peek() == Some(b')') {
        ccur.step(1);
        Ok(ParsedResource {
            dest,
            dest_bounds,
            dest_bracketed,
            title: Some((title, Bounds::new(ws_pos, after_title))),
            end_pos: ccur.pos(),
        })
    } else if ccur.at_end() {
        Err(ResourceFail {
            exhausted: true,
            read_to: limit,
            quotes,
        })
    } else {
        Err(ResourceFail {
            exhausted: false,
            read_to: (close_ws + 1).min(limit),
            quotes,
        })
    }
}

fn is_cite_key_char(ch: char) -> bool {
    ch == '_'
        || (crate::util::classes::classes(ch)
            & (crate::util::classes::LETTER | crate::util::classes::NUMBER))
            != 0
}

const fn is_cite_joiner_byte(byte: u8) -> bool {
    matches!(
        byte,
        b':' | b'.' | b'#' | b'$' | b'%' | b'&' | b'-' | b'+' | b'?' | b'<' | b'>' | b'~' | b'/'
    )
}

fn prev_char_cur(base_cur: &RopeCursor<'_>, floor: usize, end: usize) -> Option<(usize, char)> {
    let (prev_pos, _) = base_cur.prev_pos_before(floor, end)?;
    let ch = base_cur.prev_char_at(floor, end)?;
    let start_pos = if ch.len_utf8() == 1 {
        prev_pos
    } else {
        let mut p = end;
        for _ in 0..ch.len_utf8() {
            (p, _) = base_cur.prev_pos_before(floor, p)?;
        }
        p
    };
    Some((start_pos, ch))
}

fn scan_bracket_cite_shape(check: &PairCheck<'_, '_>, bounds: Bounds) -> (bool, bool, bool, bool) {
    let mut has_semi = false;
    let mut first_has_key = false;
    let mut mid_has_key = true;
    let mut cur_sec_has_key = false;
    let mut seen_semi = false;
    let mut has_non_blank = false;
    let mut depth = 0usize;

    let mut span_idx = check
        .opaque_spans
        .partition_point(|(b, _)| b.end <= bounds.start);
    let mut cur = check.cursor.with_bounds(bounds);

    while let Some(b) = cur.peek() {
        let pos = cur.pos();
        while check
            .opaque_spans
            .get(span_idx)
            .is_some_and(|(sb, _)| sb.end <= pos)
        {
            span_idx += 1;
        }
        if let Some(&(sb, atom_rule)) = check.opaque_spans.get(span_idx) {
            if sb.start == pos && sb.end <= bounds.end {
                has_non_blank = true;
                if atom_rule == Some(RuleId::CITATION_INLINE) && depth == 0 {
                    cur_sec_has_key = true;
                }
                cur.advance_to(sb.end);
                span_idx += 1;
                continue;
            }
        }

        if !matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            has_non_blank = true;
        }
        if b == b'\\' {
            cur.step(1);
            if let Some(nb) = cur.peek() {
                if !matches!(nb, b'\r' | b'\n') {
                    has_non_blank = true;
                    cur.step(1);
                }
            }
            continue;
        }
        if b == b'`' {
            let start_t = pos;
            while cur.peek() == Some(b'`') {
                cur.step(1);
            }
            let tick_end = cur.pos();
            let ticks = tick_end - start_t;
            if start_t < check.opaque_from {
                if let Some(close_b) = check.ahead.find_tick_run(tick_end, ticks, bounds.end) {
                    cur.advance_to(close_b.end);
                }
            }
            continue;
        }
        if b == b'[' {
            depth += 1;
            cur.step(1);
            continue;
        }
        if b == b']' {
            depth = depth.saturating_sub(1);
            cur.step(1);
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
            cur.step(1);
            continue;
        }
        if pos < check.opaque_from && depth == 0 && matches!(b, b'@' | b'-') {
            let prev_is_key = check
                .cursor
                .prev_char_at(bounds.start, pos)
                .is_some_and(is_cite_key_char);
            if !prev_is_key {
                let mut mcur = cur;
                let has_at = if b == b'-' {
                    if mcur.peek_rel(1) == Some(b'@') {
                        mcur.step(2);
                        true
                    } else {
                        false
                    }
                } else {
                    mcur.step(1);
                    true
                };
                if has_at {
                    if let Some(after_at) = mcur.peek() {
                        if after_at == b'{' {
                            mcur.step(1);
                            let body_start = mcur.pos();
                            let mut bdepth = 0usize;
                            let mut closed_at = None;
                            while let Some(pb) = mcur.peek() {
                                let p = mcur.pos();
                                if matches!(pb, b' ' | b'\t' | b'\r' | b'\n')
                                    || (pb == b'}' && p == body_start)
                                {
                                    break;
                                }
                                if pb == b'}' && bdepth == 0 {
                                    mcur.step(1);
                                    closed_at = Some(mcur.pos());
                                    break;
                                }
                                if pb == b'{' {
                                    bdepth += 1;
                                } else if pb == b'}' {
                                    bdepth -= 1;
                                }
                                mcur.step(1);
                            }
                            if let Some(next_p) = closed_at {
                                cur_sec_has_key = true;
                                cur.advance_to(next_p);
                                continue;
                            }
                        } else if let Some(ch) = mcur.peek_char() {
                            if is_cite_key_char(ch) {
                                mcur.step(ch.len_utf8());
                                cur_sec_has_key = true;
                                cur.advance_to(mcur.pos());
                                continue;
                            }
                        }
                    }
                }
            }
        }
        cur.step(1);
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
    let host_start = check.host_bounds.start;
    if bra_start <= host_start + 1 {
        return false;
    }
    let base_cur = check.cursor;
    let mut pos = bra_start;
    let mut saw_eol = false;
    while let Some((prev_pos, prev_b)) = base_cur.prev_pos_before(host_start, pos) {
        match prev_b {
            b' ' | b'\t' => pos = prev_pos,
            b'\n' if !saw_eol => {
                saw_eol = true;
                pos = prev_pos;
                if let Some((cr_pos, b'\r')) = base_cur.prev_pos_before(host_start, pos) {
                    pos = cr_pos;
                }
            }
            b'\r' if !saw_eol => {
                saw_eol = true;
                pos = prev_pos;
            }
            _ => break,
        }
    }
    if pos <= host_start + 1 {
        return false;
    }
    if pos > check.opaque_from {
        let idx = check.opaque_spans.partition_point(|(b, _)| b.end <= pos);
        return idx > 0
            && check.opaque_spans[idx - 1].0.end == pos
            && check.opaque_spans[idx - 1].1 == Some(RuleId::CITATION_INLINE);
    }

    let Some((last_pos, last_b)) = base_cur.prev_pos_before(host_start, pos) else {
        return false;
    };
    if last_b == b'}' {
        let mut scan = last_pos;
        let mut depth = 0usize;
        while let Some((prev_p, b)) = base_cur.prev_pos_before(host_start, scan) {
            scan = prev_p;
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                return false;
            }
            if b == b'}' {
                depth += 1;
            } else if b == b'{' {
                if depth == 0 {
                    let Some((at_idx, at_b)) = base_cur.prev_pos_before(host_start, scan) else {
                        return false;
                    };
                    if at_b != b'@' || scan + 1 >= last_pos {
                        return false;
                    }
                    let marker_start = match base_cur.prev_pos_before(host_start, at_idx) {
                        Some((dp, b'-')) => dp,
                        _ => at_idx,
                    };
                    let mut slashes = 0usize;
                    let mut s = marker_start;
                    while let Some((sp, sb)) = base_cur.prev_pos_before(host_start, s) {
                        if sb == b'\\' {
                            slashes += 1;
                            s = sp;
                        } else {
                            break;
                        }
                    }
                    if !slashes.is_multiple_of(2) {
                        return false;
                    }
                    return !base_cur
                        .prev_char_at(host_start, marker_start)
                        .is_some_and(is_cite_key_char);
                }
                depth -= 1;
            }
        }
        return false;
    }

    let Some((mut cur_pos, last_ch)) = prev_char_cur(&base_cur, host_start, pos) else {
        return false;
    };
    if !is_cite_key_char(last_ch) {
        return false;
    }
    while let Some((prev_pos, ch)) = prev_char_cur(&base_cur, host_start, cur_pos) {
        if is_cite_key_char(ch) {
            cur_pos = prev_pos;
            continue;
        }
        if ch.is_ascii() && is_cite_joiner_byte(ch as u8) {
            if let Some((before_pos, before_ch)) = prev_char_cur(&base_cur, host_start, prev_pos) {
                if is_cite_key_char(before_ch) {
                    cur_pos = before_pos;
                    continue;
                }
            }
        }
        if ch == '@' {
            let marker_start = match base_cur.prev_pos_before(host_start, prev_pos) {
                Some((dp, b'-')) => {
                    if base_cur
                        .prev_char_at(host_start, dp)
                        .is_some_and(is_cite_key_char)
                    {
                        prev_pos
                    } else {
                        dp
                    }
                }
                _ => prev_pos,
            };
            let mut slashes = 0usize;
            let mut s = marker_start;
            while let Some((sp, sb)) = base_cur.prev_pos_before(host_start, s) {
                if sb == b'\\' {
                    slashes += 1;
                    s = sp;
                } else {
                    break;
                }
            }
            if !slashes.is_multiple_of(2) {
                return false;
            }
            return !base_cur
                .prev_char_at(host_start, marker_start)
                .is_some_and(is_cite_key_char);
        }
        break;
    }
    false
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
    let close_end = check.close_bounds.end;
    let inner_bounds = Bounds::new(open_bounds.end, check.close_bounds.start);

    // 1. `INLINE_NOTE_START` (`^[...]`): takes NO suffix and requires at least one non-blank byte.
    if open.rule == RuleId::INLINE_NOTE_START {
        if !has_non_blank_note_cur(&base_cur, inner_bounds) {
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
            forms_link: false,
            lone_close: false,
        };
    }

    let next_byte = check.cursor.peek();
    let mut suffix_unclosed: Option<(usize, Vec<usize>)> = None;
    let mut suffix_literal_marks: Vec<usize> = Vec::new();

    // 2. `Feature::Spans`: `[text]{attrs}`
    if check.has_feature(Feature::Spans)
        && check.has_feature(Feature::Attributes)
        && next_byte == Some(b'{')
    {
        match scan_attributes_cur(&base_cur, close_end, host_end, false) {
            Ok(parsed) => {
                let suffix_end = parsed.end_pos;
                let ab = Bounds::new(close_end, suffix_end);
                check
                    .sink
                    .push_parsed_attrs_frame(RuleId::ATTRIBUTES_INLINE, 0, ab, parsed);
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
                    forms_link: false,
                    lone_close: false,
                };
            }
            Err(Miss::Exhausted { .. }) => {
                suffix_unclosed = Some((1, Vec::new()));
            }
            Err(Miss::Refused { .. }) => {}
        }
    }

    let inactive = check.has_inner_link
        && matches!(open.rule, RuleId::LINK_START | RuleId::FOOTNOTE_CALL_START);
    if inactive && open.rule != RuleId::LINK_START {
        if let Some((extra, quotes)) = suffix_unclosed {
            return PairVerdict::UnclosedSuffix {
                extra_close_len: extra,
                quote_marks: quotes,
                read_to: host_end,
            };
        }
        return PairVerdict::Pass;
    }

    let mut effective_rule = open.rule;
    let mut effective_open_take = open.run_len;
    let mut max_read = (close_end + 1).min(host_end);
    let mut probed_unresolved: Option<DefKey> = None;

    // Fast path for active `[...](dest "title")` / `![...](dest "title")`
    let mut resource_failed = false;
    if !inactive && open.rule != RuleId::FOOTNOTE_CALL_START && next_byte == Some(b'(') {
        match parse_resource_suffix_cur(&base_cur, close_end, host_end) {
            Ok(res) => {
                return emit_resource_verdict(
                    check,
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

    let mut norm_id = extract_norm_label_cur(&base_cur, inner_bounds);

    // 3. `FOOTNOTE_CALL_START` (`[^id]`)
    let mut resource_exhausted_paren = false;
    if resource_failed && suffix_unclosed.is_some() && next_byte == Some(b'(') {
        resource_exhausted_paren = true;
    }
    let mut open_paren_after_close = base_cur.with_bounds(Bounds::new(close_end, host_end));
    open_paren_after_close.step(1);
    let paren_end = open_paren_after_close.pos();

    if !inactive && open.rule == RuleId::FOOTNOTE_CALL_START {
        if let Some(ref id) = norm_id {
            if check.defs.has_footnote(id) {
                if matches!(next_byte, Some(b'(' | b'[')) {
                    if next_byte == Some(b'(') {
                        match parse_resource_suffix_cur(&base_cur, close_end, host_end) {
                            Ok(res) => {
                                return emit_resource_verdict(
                                    check,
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
                                        RuleId::LINK_START,
                                    );
                                }
                            }
                        }
                    } else if let Ok((outer_b, inner_b)) =
                        scan_link_label_cur(&base_cur, close_end, host_end, true)
                    {
                        max_read = max_read.max(outer_b.end);
                        let raw_ref = base_cur.slice_str(inner_b);
                        let ref_norm = normalize_multiline_label(&raw_ref);
                        if check.defs.has_link_ref(&ref_norm) {
                            return emit_ref_verdict(
                                check,
                                RuleId::LINK_START,
                                1,
                                outer_b,
                                Some(inner_b),
                                max_read,
                                ref_norm,
                            );
                        }
                    }
                }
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
                    forms_link: false,
                    lone_close: false,
                };
            }
            probed_unresolved = Some(DefKey::Footnote(id.clone()));
        }
        effective_rule = RuleId::LINK_START;
        effective_open_take = 1;
        norm_id = norm_id.map(|id| format!("^{id}"));
    }

    // 4. Inline resource `(dest "title")` or Full `[label]` / Collapsed `[]` / Shortcut `[label]`
    //    reference order (`full -> collapsed -> shortcut` when `]` is followed by `[`).
    let mut tail_allowed = !matches!(next_byte, Some(b'(' | b'['));
    let mut has_ref_tail_label = false;
    let mut unresolved_ref_end = close_end;
    let own_defined = !inactive
        && norm_id
            .as_deref()
            .is_some_and(|own_id| check.defs.has_link_ref(own_id));
    if !inactive {
        if !own_defined {
            if let Some(ref own_id) = norm_id {
                if probed_unresolved.is_none() {
                    probed_unresolved = Some(DefKey::LinkRef(own_id.clone()));
                }
            }
        }
        if next_byte == Some(b'(') {
            if resource_failed {
                tail_allowed = false;
            } else {
                match parse_resource_suffix_cur(&base_cur, close_end, host_end) {
                    Ok(res) => {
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
                if let Some(ref own_id) = norm_id {
                    if own_defined {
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
                                outer,
                                Some(inner),
                                max_read,
                                ref_norm,
                            );
                        }
                        probed_unresolved = Some(DefKey::LinkRef(ref_norm));
                        unresolved_ref_end = outer.end;
                        if own_defined {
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
                                forms_link: effective_rule == RuleId::LINK_START,
                                lone_close: false,
                            };
                        }
                    }
                }
            }
        }
    }

    let shortcut_defined = own_defined && !has_ref_tail_label;

    // 5. Pandoc citation tail (`@author [p. 4]`) & citation group (`[@a; @b]` or `![@a]`)
    if check.has_feature(Feature::Citations)
        && matches!(open.rule, RuleId::LINK_START | RuleId::IMAGE_START)
    {
        let (_, is_cite_group, is_cite_tail, first_has_key) =
            scan_bracket_cite_shape(check, inner_bounds);
        if open.rule == RuleId::IMAGE_START {
            if is_cite_group {
                if resource_exhausted_paren {
                    check.sink.push_post_mark(
                        Bounds::new(close_end, paren_end),
                        RecTag::delimiter(MarkRole::Open, MarkState::Unclosed),
                        effective_rule,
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
                        word_a: 0,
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
                        word_a: 0,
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
                        effective_rule,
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
                        word_a: 0,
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
                effective_rule,
            );
        }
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

    if probed_unresolved.is_some() || !suffix_literal_marks.is_empty() {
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

fn emit_resource_verdict(
    check: &mut PairCheck<'_, '_>,
    rule: RuleId,
    open_take: usize,
    close_end: usize,
    res: ParsedResource,
) -> PairVerdict {
    let suffix_end = res.end_pos;
    let base_cur = check.cursor;
    let allow_esc = check.has_rule(RuleId::CHAR_ESCAPE);
    let allow_ref = check.has_rule(RuleId::CHAR_REFERENCE);

    let mut open_paren_cur = base_cur.with_bounds(Bounds::new(close_end, suffix_end));
    open_paren_cur.step(1);
    let after_open_paren = open_paren_cur.pos();
    let close_paren_start = base_cur
        .prev_pos_before(close_end, suffix_end)
        .map_or_else(|| suffix_end.saturating_sub(1), |(p, _)| p);

    let base_slot = check.sink.push_text(res.dest);
    let has_title = if let Some((t, _)) = res.title.clone() {
        let _ = check.sink.push_text(t);
        true
    } else {
        false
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
                .push_leaf(Bounds::new(cur_pos, db.start), RecTag::LITERAL, 0, rule.0);
        }
        if res.dest_bracketed && db.start + 2 <= db.end {
            let mut dc = base_cur.with_bounds(db);
            dc.step(1);
            let inner_s = dc.pos();
            let inner_e = base_cur
                .prev_pos_before(db.start, db.end)
                .map_or_else(|| db.end.saturating_sub(1), |(p, _)| p);
            check.sink.push_leaf(
                Bounds::new(db.start, inner_s),
                RecTag::delimiter(MarkRole::Open, MarkState::Paired),
                0,
                rule.0,
            );
            if inner_s < inner_e {
                let db_inner = Bounds::new(inner_s, inner_e);
                let delims = scan_str_delims_cur(&base_cur, db_inner, allow_esc, allow_ref);
                check
                    .sink
                    .push_str_leaves(db_inner, &delims, RecTag::LITERAL, rule);
            }
            check.sink.push_leaf(
                Bounds::new(inner_e, db.end),
                RecTag::delimiter(MarkRole::Close, MarkState::Paired),
                0,
                rule.0,
            );
        } else {
            let delims = scan_str_delims_cur(&base_cur, db, allow_esc, allow_ref);
            check
                .sink
                .push_str_leaves(db, &delims, RecTag::LITERAL, rule);
        }
        cur_pos = db.end;
    }

    if let Some((_, tb)) = res.title {
        if cur_pos < tb.start {
            check
                .sink
                .push_leaf(Bounds::new(cur_pos, tb.start), RecTag::LITERAL, 0, rule.0);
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
            rule.0,
        );
        if t_inner_s < t_inner_e {
            let tb_inner = Bounds::new(t_inner_s, t_inner_e);
            let delims = scan_str_delims_cur(&base_cur, tb_inner, allow_esc, allow_ref);
            check
                .sink
                .push_str_leaves(tb_inner, &delims, RecTag::LITERAL, rule);
        }
        check.sink.push_leaf(
            Bounds::new(t_inner_e, tb.end),
            RecTag::delimiter(MarkRole::Close, MarkState::Paired),
            0,
            rule.0,
        );
        cur_pos = tb.end;
    }

    if cur_pos < close_paren_start {
        check.sink.push_leaf(
            Bounds::new(cur_pos, close_paren_start),
            RecTag::LITERAL,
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
            flag: u16::from(has_title) << 8,
            word_a: 0,
            word_b: 0,
            aux: base_slot,
        },
        open_take,
        close_take: 1,
        suffix_end: Some(suffix_end),
        read_to: suffix_end,
        forms_link: rule == RuleId::LINK_START,
        lone_close: false,
    }
}

fn emit_ref_verdict(
    check: &mut PairCheck<'_, '_>,
    rule: RuleId,
    open_take: usize,
    outer: Bounds,
    inner: Option<Bounds>,
    read_to: usize,
    ref_norm: String,
) -> PairVerdict {
    let base_cur = check.cursor;
    let allow_esc = check.has_rule(RuleId::CHAR_ESCAPE);
    let allow_ref = check.has_rule(RuleId::CHAR_REFERENCE);
    let ref_slot = check.sink.push_text(ref_norm);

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
        let delims = scan_str_delims_cur(&base_cur, ref_inner, allow_esc, allow_ref);
        check
            .sink
            .push_str_leaves(ref_inner, &delims, RecTag::LITERAL, rule);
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
            flag: 1,
            word_a: 0,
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

fn peel_embed_alt_dimensions(
    view: &LowerView<'_>,
    content: &mut Vec<Node>,
) -> Option<crate::ast::Dimensions> {
    let inner = view.bracket_label_bounds();
    if inner.start >= inner.end {
        return None;
    }
    let (from, to) = {
        let last = content.last()?;
        let Kind::Text { literal } = &last.kind else {
            return None;
        };
        if last.end() != inner.end || !literal.bytes().any(|b| b == b'|' || b.is_ascii_digit()) {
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
    let take_size = drop_raw_bytes - sep_width.saturating_sub(1);
    if take_size >= literal.len() {
        content.pop();
    } else {
        literal.truncate(literal.len() - take_size);
        last.span.end = cut;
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
    let label = view.bracket_label_bounds();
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
            let inner = view.bracket_label_bounds();
            let cit_end = if inner.start < inner.end {
                note_end(|at| view.text.byte_at(at), inner.start, inner.end)
            } else {
                view.bounds.end
            };
            let cit_span = if inner.start < inner.end {
                view.leaf_span(inner.start, cit_end)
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
                view.leaf_span(cit_start, cit_end),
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
