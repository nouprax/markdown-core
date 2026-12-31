//! Isolated `L3` inline HTML tag / comment / processing instruction / declaration / CDATA element.

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{ElemState, Feature, MarkRole, MarkState, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::inline::{RAW_CLOSE_HTML_CDATA, RAW_CLOSE_HTML_COMMENT, RAW_CLOSE_HTML_PI};
use crate::kernel::probe::{
    ByteMask, ElementSpec, InlineHooks, InlineOutcome, InlineProbe, LowerView, SemanticHooks,
};
use crate::util::constant::HTML_CDATA_PREFIX;
use crate::util::parts::{scan_html_tag_alone_cur, veto_html_cut_at};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::HTML_INLINE,
    name: "html_inline",
    phase: Phase::InlineLexical,
    feature: None,
    starts: ByteMask::of(b"<"),
    before: &[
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
        veto_cut_at: Some(veto_html_inline_cut),
        ..InlineHooks::simple(scan, None)
    }),
    semantic: SemanticHooks::inline(lower),
};

fn veto_html_inline_cut(
    store: &crate::text::TextStore,
    (from, line_no_eol, pos): (usize, usize, usize),
    (prev2, prev1, cur_b): (u8, u8, u8),
) -> bool {
    if (prev1 == b'<' && matches!(cur_b, b'!' | b'?' | b'/'))
        || (prev1 == b'?' && cur_b == b'>')
        || (cur_b == b'>' && ((prev2 == b'-' && prev1 == b'-') || (prev2 == b']' && prev1 == b']')))
    {
        return true;
    }
    let in_comment_or_end =
        (cur_b == b'-' && matches!(prev1, b'!' | b'-')) || (prev1 == b']' && cur_b == b']');
    let in_cdata_pair = matches!(
        (prev1, cur_b),
        (b'!' | b'A', b'[') | (b'[', b'C') | (b'C', b'D') | (b'D' | b'T', b'A') | (b'A', b'T')
    );
    let in_close_pair = (cur_b.is_ascii_alphabetic() || cur_b == b'>')
        && ((prev2 == b'<' && prev1 == b'/') || prev1.is_ascii_alphabetic());
    if !in_comment_or_end && !in_cdata_pair && !in_close_pair {
        return false;
    }
    veto_html_cut_at(store, from, line_no_eol, pos)
}

fn scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let mut cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() != Some(b'<') {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }
    let mut open_cur = cur;
    open_cur.step(1);
    let after_lt = open_cur.pos();
    probe.note_opened(after_lt);

    let Some(second) = open_cur.peek() else {
        return InlineOutcome::Miss(Miss::Exhausted {
            read_to: probe.host_bounds.end,
        });
    };

    // 1. Processing instruction `<? ... ?>`
    if second == b'?' {
        open_cur.step(1);
        let pi_body_start = open_cur.pos();
        let Some(close_bounds) =
            probe
                .ahead
                .find_raw_close(pi_body_start, RAW_CLOSE_HTML_PI, probe.host_bounds.end)
        else {
            return InlineOutcome::Miss(Miss::Exhausted {
                read_to: probe.host_bounds.end,
            });
        };
        probe.emit_content(Bounds::new(pos, close_bounds.end), false);
        return InlineOutcome::Atom {
            next_pos: close_bounds.end,
            read_to: close_bounds.end,
            state: ElemState {
                rule: RuleId::HTML_INLINE,
                flag: 0,
                word_a: 0,
                word_b: 0,
                aux: NONE_LINK,
            },
        };
    }

    // 2. `<!...` (HTML comment `<!--...-->`, declaration `<!DECL ...>`, or `<![CDATA[...]]>`)
    if second == b'!' {
        open_cur.step(1);
        let Some(third) = open_cur.peek() else {
            return InlineOutcome::Miss(Miss::Exhausted {
                read_to: probe.host_bounds.end,
            });
        };
        if third == b'-' {
            open_cur.step(1);
            let after_first_dash = open_cur.pos();
            probe.note_opened(after_first_dash);
            match open_cur.peek() {
                None => {
                    return InlineOutcome::Miss(Miss::Exhausted {
                        read_to: probe.host_bounds.end,
                    });
                }
                Some(b) if b != b'-' => {
                    return InlineOutcome::Miss(Miss::Refused {
                        at: (open_cur.pos() + 1).min(probe.host_bounds.end),
                    });
                }
                Some(_) => {}
            }
            open_cur.step(1);
            let open_end = open_cur.pos();
            probe.note_opened(open_end);

            // HTML5 / CommonMark 0.31.2 comment: `<!-->`, `<!--->`, or `<!-- ... -->`.
            if open_cur.peek() == Some(b'>') {
                open_cur.step(1);
                let end = open_cur.pos();
                probe.emit_delimiter(
                    Bounds::new(pos, open_end),
                    MarkRole::Open,
                    MarkState::Paired,
                    RuleId::HTML_INLINE,
                );
                probe.emit_delimiter(
                    Bounds::new(open_end, end),
                    MarkRole::Close,
                    MarkState::Paired,
                    RuleId::HTML_INLINE,
                );
                return InlineOutcome::Atom {
                    next_pos: end,
                    read_to: end,
                    state: ElemState {
                        rule: RuleId::HTML_INLINE,
                        flag: 1,
                        word_a: 0,
                        word_b: 0,
                        aux: NONE_LINK,
                    },
                };
            }
            if open_cur.peek() == Some(b'-') && open_cur.peek_rel(1) == Some(b'>') {
                open_cur.step(2);
                let end = open_cur.pos();
                probe.emit_delimiter(
                    Bounds::new(pos, open_end),
                    MarkRole::Open,
                    MarkState::Paired,
                    RuleId::HTML_INLINE,
                );
                probe.emit_delimiter(
                    Bounds::new(open_end, end),
                    MarkRole::Close,
                    MarkState::Paired,
                    RuleId::HTML_INLINE,
                );
                return InlineOutcome::Atom {
                    next_pos: end,
                    read_to: end,
                    state: ElemState {
                        rule: RuleId::HTML_INLINE,
                        flag: 1,
                        word_a: 0,
                        word_b: 0,
                        aux: NONE_LINK,
                    },
                };
            }
            let Some(close_bounds) =
                probe
                    .ahead
                    .find_raw_close(open_end, RAW_CLOSE_HTML_COMMENT, probe.host_bounds.end)
            else {
                return InlineOutcome::Miss(Miss::Exhausted {
                    read_to: probe.host_bounds.end,
                });
            };
            probe.emit_delimiter(
                Bounds::new(pos, open_end),
                MarkRole::Open,
                MarkState::Paired,
                RuleId::HTML_INLINE,
            );
            if open_end < close_bounds.start {
                probe.emit_content(Bounds::new(open_end, close_bounds.start), false);
            }
            probe.emit_delimiter(
                close_bounds,
                MarkRole::Close,
                MarkState::Paired,
                RuleId::HTML_INLINE,
            );
            return InlineOutcome::Atom {
                next_pos: close_bounds.end,
                read_to: close_bounds.end,
                state: ElemState {
                    rule: RuleId::HTML_INLINE,
                    flag: 1,
                    word_a: 0,
                    word_b: 0,
                    aux: NONE_LINK,
                },
            };
        }

        if third.is_ascii_alphabetic() {
            open_cur.step(1);
            cur = open_cur;
            while cur.peek().is_some_and(|b| b.is_ascii_alphabetic()) {
                cur.step(1);
            }
            let scan_from = cur.pos();
            if probe.is_mode_barren(1, scan_from) {
                return InlineOutcome::Miss(Miss::Exhausted {
                    read_to: probe.host_bounds.end,
                });
            }
            while let Some(b) = cur.peek() {
                cur.step(1);
                if b == b'>' {
                    let end = cur.pos();
                    probe.emit_content(Bounds::new(pos, end), false);
                    return InlineOutcome::Atom {
                        next_pos: end,
                        read_to: end,
                        state: ElemState {
                            rule: RuleId::HTML_INLINE,
                            flag: 0,
                            word_a: 0,
                            word_b: 0,
                            aux: NONE_LINK,
                        },
                    };
                }
            }
            probe.mark_mode_barren(1, scan_from);
            return InlineOutcome::Miss(Miss::Exhausted {
                read_to: probe.host_bounds.end,
            });
        }

        if third == b'[' {
            open_cur.step(1);
            cur = open_cur;
            for &expected in &HTML_CDATA_PREFIX {
                match cur.peek() {
                    None => {
                        return InlineOutcome::Miss(Miss::Exhausted {
                            read_to: probe.host_bounds.end,
                        });
                    }
                    Some(b) if b == expected => cur.step(1),
                    Some(_) => {
                        return InlineOutcome::Miss(Miss::Refused {
                            at: (cur.pos() + 1).min(probe.host_bounds.end),
                        });
                    }
                }
            }
            let Some(close_bounds) =
                probe
                    .ahead
                    .find_raw_close(cur.pos(), RAW_CLOSE_HTML_CDATA, probe.host_bounds.end)
            else {
                return InlineOutcome::Miss(Miss::Exhausted {
                    read_to: probe.host_bounds.end,
                });
            };
            probe.emit_content(Bounds::new(pos, close_bounds.end), false);
            return InlineOutcome::Atom {
                next_pos: close_bounds.end,
                read_to: close_bounds.end,
                state: ElemState {
                    rule: RuleId::HTML_INLINE,
                    flag: 0,
                    word_a: 0,
                    word_b: 0,
                    aux: NONE_LINK,
                },
            };
        }

        return InlineOutcome::Miss(Miss::Refused {
            at: (open_cur.pos() + 1).min(probe.host_bounds.end),
        });
    }

    // 3. Open or close tag (`<tag ...>` / `</tag>`)
    match scan_html_tag_alone_cur(&cur, pos, probe.host_bounds.end) {
        Ok(end) => {
            probe.emit_content(Bounds::new(pos, end), false);
            InlineOutcome::Atom {
                next_pos: end,
                read_to: end,
                state: ElemState {
                    rule: RuleId::HTML_INLINE,
                    flag: 0,
                    word_a: 0,
                    word_b: 0,
                    aux: NONE_LINK,
                },
            }
        }
        Err(Miss::Refused { at }) => InlineOutcome::Miss(Miss::Refused {
            at: (at + 1).min(probe.host_bounds.end),
        }),
        Err(miss) => InlineOutcome::Miss(miss),
    }
}

fn lower(view: &LowerView<'_>, state: ElemState, _children: Vec<Node>) -> Kind {
    if state.flag == 1 && view.has_feature(Feature::Comments) {
        return Kind::Comment {
            literal: view.raw_inline_literal(false, true, false),
        };
    }
    Kind::Html {
        literal: view.raw_inline_literal(false, false, false),
    }
}
