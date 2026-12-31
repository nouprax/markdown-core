//! Isolated `L3` attention delimiter (`*`, `_`, `~`, `~~`, `^`, `==`, `++`) element.

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{ElemState, Feature, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::pair::{
    DELIM_CONT_RUN, DELIM_MAX_TWO, DELIM_MIN_TWO, DELIM_RULE_OF_THREE, DELIM_WORD_INNER,
    GROUP_ASTERISK, GROUP_INSERTION, GROUP_MARK, GROUP_STRIKETHROUGH, GROUP_SUBSCRIPT,
    GROUP_SUPERSCRIPT, GROUP_UNDERSCORE,
};
use crate::kernel::probe::{
    ByteMask, CommandHooks, ElemRole, ElementSpec, InlineHooks, InlineOutcome, InlineProbe,
    LowerView, PairCheck, PairToken, PairVerdict, PostTextMode, SemanticHooks,
};
use crate::text::TextStore;
use crate::util::classes::{classes, PUNCTUATION, SYMBOL, WHITESPACE};

const fn attention_post_text_mode(_: ElemState) -> PostTextMode {
    PostTextMode::Transparent
}

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::ATTENTION,
    name: "attention_delimiters",
    phase: Phase::Delimiter,
    feature: None,
    starts: ByteMask::of(b"*_~^=+"),
    before: &[],
    after: &[],
    requires: &[],
    block: None,
    inline: Some(InlineHooks {
        post_text_mode: attention_post_text_mode,
        fallback_cut_at: Some(attention_fallback_cut),
        ..InlineHooks::simple(scan, Some(pair))
    }),
    semantic: SemanticHooks {
        role: ElemRole::Inline,
        lower,
        lower_block: None,
        lower_inline: None,
        extend_folded: None,
        group_blocks: None,
        coalesce_inline: None,
        slots: &[],
        spell: None,
        command: Some(CommandHooks::twin("*")),
    },
};

const fn has_feat(features: u64, feat: Feature) -> bool {
    (features & (1u64 << (feat.code() as u32))) != 0
}

fn char_is_ws(ch: Option<char>) -> bool {
    match ch {
        None => true,
        Some(c) if c.is_ascii() => matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{0C}'),
        Some(c) => (classes(c) & WHITESPACE) != 0,
    }
}

fn char_is_punct(ch: Option<char>) -> bool {
    match ch {
        None => false,
        Some(c) if c.is_ascii() => c.is_ascii_punctuation(),
        Some(c) => (classes(c) & (PUNCTUATION | SYMBOL)) != 0,
    }
}

fn flanks(prev: Option<char>, next: Option<char>, loose: bool) -> (bool, bool) {
    let next_ws = char_is_ws(next);
    let next_punct = char_is_punct(next);
    let prev_ws = char_is_ws(prev);
    let prev_punct = char_is_punct(prev);

    let left_flank = !next_ws && (loose || !next_punct || prev_ws || prev_punct);
    let right_flank = !prev_ws && (loose || !prev_punct || next_ws || next_punct);
    (left_flank, right_flank)
}

fn attention_fallback_cut(
    store: &TextStore,
    features: u64,
    (from, lo_win, line_no_eol): (usize, usize, usize),
    at: usize,
) -> Option<(usize, usize)> {
    let marker = store.byte_at(at)?;
    match marker {
        b'*' | b'_' => {}
        b'~' if has_feat(features, Feature::Strikethrough)
            || has_feat(features, Feature::Subscripts) => {}
        b'=' if has_feat(features, Feature::Marks) => {}
        b'+' if has_feat(features, Feature::Insertions) => {}
        _ => return None,
    }
    if at == 0 || store.byte_at(at - 1) != Some(marker) {
        return None;
    }

    let doc_len = store.len_bytes();
    let line_s = store.line_start_from(from);
    let span_cap = at.saturating_sub(from).saturating_mul(4).max(2048);
    let back_floor = line_s.max(at.saturating_sub(span_cap));
    let mut r_lo = store.run_start_of(back_floor, at - 1, marker);
    let hit_true_lo = r_lo == line_s || store.byte_at(r_lo - 1) != Some(marker);
    if hit_true_lo {
        let s_pos = store.run_start_of(line_s, r_lo, b'\\');
        let slashes = r_lo - s_pos;
        if !slashes.is_multiple_of(2) {
            r_lo += 1;
            if r_lo >= at {
                return Some((at, (at + 1).min(doc_len)));
            }
        }
    }

    if hit_true_lo && r_lo >= lo_win {
        return Some((r_lo, (at + 1).min(doc_len)));
    }

    let hi_cap = line_no_eol.min(at.saturating_add(span_cap));
    let r_hi = store.run_end_of(at + 1, hi_cap, marker);
    let hit_true_hi = r_hi >= line_no_eol || store.byte_at(r_hi) != Some(marker);
    let r_ref = if hit_true_lo { r_lo } else { from };
    if !hit_true_hi {
        let new_at = if (at - r_ref).is_multiple_of(2) {
            at
        } else {
            at - 1
        };
        return Some((new_at, (at + 1).min(doc_len)));
    }

    let skip_tilde =
        has_feat(features, Feature::Strikethrough) || has_feat(features, Feature::Subscripts);
    let next_at = if skip_tilde {
        store.run_end_of(r_hi, hi_cap, b'~')
    } else {
        r_hi
    };
    let after_cur = store.cursor_in(Bounds::new(next_at, line_no_eol));
    let next_scalar = after_cur.peek_char();
    let read_to = if let Some(ch) = next_scalar {
        (after_cur.pos() + ch.len_utf8()).min(doc_len)
    } else {
        (after_cur.pos() + 1).min(doc_len)
    };

    let prev_scalar = if hit_true_lo {
        let back = if skip_tilde {
            let t_floor = line_s.max(r_lo.saturating_sub(span_cap));
            store.run_start_of(t_floor, r_lo, b'~')
        } else {
            r_lo
        };
        if back <= line_s {
            None
        } else {
            store
                .cursor_in(Bounds::new(line_s, back))
                .prev_char_at(line_s, back)
        }
    } else {
        Some('a')
    };

    let loose = has_feat(features, Feature::LooseFlanks);
    let (l_flank, r_flank) = flanks(prev_scalar, next_scalar, loose);
    let (can_open, can_close) = if marker == b'_' {
        (
            l_flank && (!r_flank || char_is_punct(prev_scalar)),
            r_flank && (!l_flank || char_is_punct(next_scalar)),
        )
    } else {
        (l_flank, r_flank)
    };

    let new_at = if can_open && !can_close {
        if (r_hi - at).is_multiple_of(2) {
            at
        } else {
            at - 1
        }
    } else if (at - r_ref).is_multiple_of(2) {
        at
    } else {
        at - 1
    };

    Some((new_at, read_to))
}

fn scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let mut cur = probe.cursor;
    let start_cur = cur;
    let pos = cur.pos();
    let Some(marker) = cur.peek() else {
        return InlineOutcome::Miss(Miss::Exhausted { read_to: pos });
    };
    if !matches!(marker, b'*' | b'_' | b'~' | b'^' | b'=' | b'+') {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }

    if marker == b'^' {
        cur.step(1);
    } else {
        cur.step_while_byte(marker);
    }
    let mut run_start = pos;
    let mut raw_prev = probe.prev_scalar;
    if marker != b'^'
        && !probe.prev_is_escape
        && probe.prev_atom.is_none()
        && probe.prev_scalar == Some(char::from(marker))
    {
        let mut back = start_cur.run_start_before(probe.host_bounds.start, pos, marker);
        let s_at = start_cur.run_start_before(probe.host_bounds.start, back, b'\\');
        let slashes = start_cur.non_hole_bytes_in(Bounds::new(s_at, back));
        if !slashes.is_multiple_of(2) && back < pos {
            let mut step_c = start_cur.with_bounds(Bounds::new(back, pos));
            step_c.step(1);
            back = step_c.pos();
        }
        if back < pos {
            run_start = back;
            raw_prev = if back <= probe.host_bounds.start {
                None
            } else if start_cur
                .prev_pos_before(probe.host_bounds.start, back)
                .is_some_and(|(_, pb)| matches!(pb, b'\n' | b'\r'))
            {
                Some('\n')
            } else {
                start_cur.prev_char_at(probe.host_bounds.start, back)
            };
        }
    }

    let end = cur.pos();
    let run_len = end - run_start;

    let skip_tilde =
        probe.has_feature(Feature::Strikethrough) || probe.has_feature(Feature::Subscripts);
    let mut after_cur = cur;
    if skip_tilde {
        after_cur.step_while_byte(b'~');
    }
    let next_scalar = after_cur.peek_char();
    let read_to = after_cur.pos() + next_scalar.map_or(0, char::len_utf8);

    let prev_scalar = if skip_tilde && raw_prev == Some('~') {
        let back = start_cur.run_start_before(probe.host_bounds.start, run_start, b'~');
        let mut hit_eol = false;
        if let Some((_, prev_byte)) = start_cur.prev_pos_before(probe.host_bounds.start, back) {
            if matches!(prev_byte, b'\n' | b'\r') {
                hit_eol = true;
            }
        }
        if hit_eol {
            Some('\n')
        } else if back <= probe.host_bounds.start {
            None
        } else {
            start_cur.prev_char_at(probe.host_bounds.start, back)
        }
    } else {
        raw_prev
    };

    let loose = probe.has_feature(Feature::LooseFlanks);
    let (left_flank, right_flank) = flanks(prev_scalar, next_scalar, loose);
    let cont_bit = if run_start < pos { DELIM_CONT_RUN } else { 0 };

    match marker {
        b'*' => InlineOutcome::Candidate {
            next_pos: end,
            read_to,
            token: PairToken {
                rule: RuleId::ATTENTION,
                group: GROUP_ASTERISK,
                can_open: left_flank,
                can_close: right_flank,
                run_len,
                flag: DELIM_RULE_OF_THREE | DELIM_MAX_TWO | cont_bit,
            },
        },
        b'_' => {
            let can_open = left_flank && (!right_flank || char_is_punct(prev_scalar));
            let can_close = right_flank && (!left_flank || char_is_punct(next_scalar));
            InlineOutcome::Candidate {
                next_pos: end,
                read_to,
                token: PairToken {
                    rule: RuleId::ATTENTION,
                    group: GROUP_UNDERSCORE,
                    can_open,
                    can_close,
                    run_len,
                    flag: DELIM_RULE_OF_THREE | DELIM_MAX_TWO | cont_bit,
                },
            }
        }
        b'~' => {
            if !probe.has_feature(Feature::Strikethrough) && !probe.has_feature(Feature::Subscripts)
            {
                return InlineOutcome::Miss(Miss::Refused {
                    at: end.min(probe.host_bounds.end),
                });
            }
            if run_len == 1 {
                if probe.has_feature(Feature::Subscripts) {
                    return InlineOutcome::Candidate {
                        next_pos: end,
                        read_to,
                        token: PairToken {
                            rule: RuleId::ATTENTION,
                            group: GROUP_SUBSCRIPT,
                            can_open: true,
                            can_close: true,
                            run_len: 1,
                            flag: DELIM_WORD_INNER | cont_bit,
                        },
                    };
                }
                if cur.at_end() && probe.has_feature(Feature::Strikethrough) {
                    probe.note_partial(end);
                    return InlineOutcome::Miss(Miss::Exhausted { read_to });
                }
                return InlineOutcome::Miss(Miss::Refused {
                    at: end.min(probe.host_bounds.end),
                });
            }
            let exact_two = run_len == 2 && probe.has_feature(Feature::Strikethrough);
            InlineOutcome::Candidate {
                next_pos: end,
                read_to,
                token: PairToken {
                    rule: RuleId::ATTENTION,
                    group: GROUP_STRIKETHROUGH,
                    can_open: exact_two && left_flank,
                    can_close: exact_two && right_flank,
                    run_len,
                    flag: DELIM_MIN_TWO | DELIM_MAX_TWO | cont_bit,
                },
            }
        }
        b'^' => {
            if probe.has_feature(Feature::Superscripts) {
                return InlineOutcome::Candidate {
                    next_pos: end,
                    read_to,
                    token: PairToken {
                        rule: RuleId::ATTENTION,
                        group: GROUP_SUPERSCRIPT,
                        can_open: true,
                        can_close: true,
                        run_len: 1,
                        flag: DELIM_WORD_INNER | cont_bit,
                    },
                };
            }
            InlineOutcome::Miss(Miss::Refused {
                at: read_to.min(probe.host_bounds.end),
            })
        }
        b'=' => {
            if probe.has_feature(Feature::Marks) {
                if cur.at_end() && run_len == 1 {
                    probe.note_partial(end);
                    return InlineOutcome::Miss(Miss::Exhausted { read_to });
                }
                let ok = run_len >= 2;
                return InlineOutcome::Candidate {
                    next_pos: end,
                    read_to,
                    token: PairToken {
                        rule: RuleId::ATTENTION,
                        group: GROUP_MARK,
                        can_open: ok && left_flank,
                        can_close: ok && right_flank,
                        run_len,
                        flag: DELIM_MIN_TWO | DELIM_MAX_TWO | cont_bit,
                    },
                };
            }
            InlineOutcome::Miss(Miss::Refused {
                at: read_to.min(probe.host_bounds.end),
            })
        }
        b'+' => {
            if probe.has_feature(Feature::Insertions) {
                if cur.at_end() && run_len == 1 {
                    probe.note_partial(end);
                    return InlineOutcome::Miss(Miss::Exhausted { read_to });
                }
                let ok = run_len >= 2;
                return InlineOutcome::Candidate {
                    next_pos: end,
                    read_to,
                    token: PairToken {
                        rule: RuleId::ATTENTION,
                        group: GROUP_INSERTION,
                        can_open: ok && left_flank,
                        can_close: ok && right_flank,
                        run_len,
                        flag: DELIM_MIN_TWO | DELIM_MAX_TWO | cont_bit,
                    },
                };
            }
            InlineOutcome::Miss(Miss::Refused {
                at: read_to.min(probe.host_bounds.end),
            })
        }
        _ => InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        }),
    }
}

fn pair(check: &mut PairCheck<'_, '_>, open: PairToken, close: PairToken) -> PairVerdict {
    let take = open.run_len.min(close.run_len).clamp(1, 2);
    PairVerdict::Paired {
        state: ElemState {
            rule: RuleId::ATTENTION,
            flag: u16::try_from(take).unwrap_or(1),
            word_a: u32::from(open.group),
            word_b: 0,
            aux: NONE_LINK,
        },
        open_take: take,
        close_take: take,
        suffix_end: None,
        read_to: check.close_bounds.end,
        forms_link: false,
        lone_close: false,
    }
}

/// Replaces `\ ` inside Pandoc superscript / subscript subtrees with U+00A0 (`\u{00A0}`)
/// iteratively via an explicit slice stack.
fn script_nbsp_in_nodes(nodes: &mut [Node]) {
    let mut left: Vec<&mut Node> = nodes.iter_mut().collect();
    while let Some(node) = left.pop() {
        match &mut node.kind {
            Kind::Text { literal } => {
                if literal.contains("\\ ") {
                    *literal = literal.replace("\\ ", "\u{00A0}");
                }
            }
            Kind::Footnote { .. } => {}
            _ => left.extend(node.owned_mut()),
        }
    }
}

#[allow(clippy::cast_possible_truncation)]
fn lower(_view: &LowerView<'_>, state: ElemState, mut children: Vec<Node>) -> Kind {
    match state.word_a as u8 {
        GROUP_ASTERISK | GROUP_UNDERSCORE => {
            if state.flag >= 2 {
                Kind::Strong { content: children }
            } else {
                Kind::Emphasis { content: children }
            }
        }
        GROUP_STRIKETHROUGH => Kind::Strikethrough { content: children },
        GROUP_SUBSCRIPT => {
            script_nbsp_in_nodes(&mut children);
            Kind::Subscript { content: children }
        }
        GROUP_SUPERSCRIPT => {
            script_nbsp_in_nodes(&mut children);
            Kind::Superscript { content: children }
        }
        GROUP_MARK => Kind::Mark { content: children },
        GROUP_INSERTION => Kind::Insertion { content: children },
        _ => Kind::Emphasis { content: children },
    }
}
