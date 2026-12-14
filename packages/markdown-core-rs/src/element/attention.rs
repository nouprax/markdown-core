//! Isolated `L3` attention delimiter (`*`, `_`, `~`, `~~`, `^`, `==`, `++`) element.

use crate::ast::{Kind, Node};
use crate::contract::{ElemState, Feature, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::pair::{
    DELIM_MAX_TWO, DELIM_MIN_TWO, DELIM_RULE_OF_THREE, DELIM_WORD_INNER, GROUP_ASTERISK,
    GROUP_INSERTION, GROUP_MARK, GROUP_STRIKETHROUGH, GROUP_SUBSCRIPT, GROUP_SUPERSCRIPT,
    GROUP_UNDERSCORE,
};
use crate::kernel::probe::{
    ByteMask, CommandHooks, ElemRole, ElementSpec, InlineHooks, InlineOutcome, InlineProbe,
    LowerView, PairCheck, PairToken, PairVerdict, PostTextMode, SemanticHooks,
};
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

fn scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let mut cur = probe.cursor;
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
        while cur.peek() == Some(marker) {
            cur.step(1);
        }
    }
    let end = cur.pos();
    let run_len = end - pos;

    let skip_tilde =
        probe.has_feature(Feature::Strikethrough) || probe.has_feature(Feature::Subscripts);
    let mut after_cur = cur;
    if skip_tilde {
        while after_cur.peek() == Some(b'~') {
            after_cur.step(1);
        }
    }
    let next_scalar = after_cur.peek_char();
    let read_to = after_cur.pos() + next_scalar.map_or(0, char::len_utf8);

    let prev_scalar = if skip_tilde && probe.prev_scalar == Some('~') {
        let mut back = pos;
        let mut hit_eol = false;
        while let Some((prev_pos, prev_byte)) = cur.prev_pos_before(probe.host_bounds.start, back) {
            if prev_byte == b'~' {
                back = prev_pos;
            } else {
                break;
            }
        }
        if let Some((_, prev_byte)) = cur.prev_pos_before(probe.host_bounds.start, back) {
            if matches!(prev_byte, b'\n' | b'\r') {
                hit_eol = true;
            }
        }
        if hit_eol {
            Some('\n')
        } else if back <= probe.host_bounds.start {
            None
        } else {
            cur.prev_char_at(probe.host_bounds.start, back)
        }
    } else {
        probe.prev_scalar
    };

    let loose = probe.has_feature(Feature::LooseFlanks);
    let (left_flank, right_flank) = flanks(prev_scalar, next_scalar, loose);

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
                flag: DELIM_RULE_OF_THREE | DELIM_MAX_TWO,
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
                    flag: DELIM_RULE_OF_THREE | DELIM_MAX_TWO,
                },
            }
        }
        b'~' => {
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
                            flag: DELIM_WORD_INNER,
                        },
                    };
                }
                if cur.at_end() && probe.has_feature(Feature::Strikethrough) {
                    return InlineOutcome::Miss(Miss::Exhausted { read_to });
                }
                return InlineOutcome::Candidate {
                    next_pos: end,
                    read_to,
                    token: PairToken {
                        rule: RuleId::ATTENTION,
                        group: GROUP_SUBSCRIPT,
                        can_open: false,
                        can_close: false,
                        run_len: 1,
                        flag: 0,
                    },
                };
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
                    flag: DELIM_MIN_TWO | DELIM_MAX_TWO,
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
                        flag: DELIM_WORD_INNER,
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
                        flag: DELIM_MIN_TWO | DELIM_MAX_TWO,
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
                        flag: DELIM_MIN_TWO | DELIM_MAX_TWO,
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
