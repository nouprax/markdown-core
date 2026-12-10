//! Isolated `L3` inline HTML tag / comment / processing instruction / declaration / CDATA element.

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{ElemState, Feature, MarkRole, MarkState, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::inline::{RAW_CLOSE_HTML_CDATA, RAW_CLOSE_HTML_COMMENT, RAW_CLOSE_HTML_PI};
use crate::kernel::probe::{
    ByteMask, ElementSpec, InlineHooks, InlineOutcome, InlineProbe, LowerView, SemanticHooks,
};
use crate::text::RopeCursor;
use crate::util::constant::HTML_CDATA_PREFIX;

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
    inline: Some(InlineHooks { scan, pair: None }),
    semantic: SemanticHooks {
        lower,
        slots: &[],
        spell: None,
        command: None,
    },
};

fn scan_inline_open_or_close_tag(mut cur: RopeCursor<'_>) -> Result<usize, Miss> {
    let start = cur.pos();
    if cur.peek() != Some(b'<') {
        return Err(Miss::Refused { at: start + 1 });
    }
    cur.step(1);
    let closing = cur.peek() == Some(b'/');
    if closing {
        cur.step(1);
    }
    let Some(first) = cur.peek() else {
        return Err(Miss::Exhausted { read_to: cur.pos() });
    };
    if !first.is_ascii_alphabetic() {
        return Err(Miss::Refused { at: cur.pos() + 1 });
    }
    cur.step(1);
    while cur
        .peek()
        .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        cur.step(1);
    }

    if closing {
        while matches!(cur.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            cur.step(1);
        }
        return match cur.peek() {
            None => Err(Miss::Exhausted { read_to: cur.pos() }),
            Some(b'>') => Ok(cur.pos() + 1),
            _ => Err(Miss::Refused { at: cur.pos() + 1 }),
        };
    }

    loop {
        let mut saw_ws = false;
        while matches!(cur.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            saw_ws = true;
            cur.step(1);
        }
        match cur.peek() {
            None => return Err(Miss::Exhausted { read_to: cur.pos() }),
            Some(b'>') => return Ok(cur.pos() + 1),
            Some(b'/') => {
                cur.step(1);
                return match cur.peek() {
                    None => Err(Miss::Exhausted { read_to: cur.pos() }),
                    Some(b'>') => Ok(cur.pos() + 1),
                    _ => Err(Miss::Refused { at: cur.pos() + 1 }),
                };
            }
            Some(nb) if saw_ws && (nb.is_ascii_alphabetic() || matches!(nb, b'_' | b':')) => {
                cur.step(1);
                while cur.peek().is_some_and(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'.' | b'-')
                }) {
                    cur.step(1);
                }
                let saved = cur;
                while matches!(cur.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                    cur.step(1);
                }
                if cur.peek() == Some(b'=') {
                    cur.step(1);
                    while matches!(cur.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                        cur.step(1);
                    }
                    match cur.peek() {
                        None => return Err(Miss::Exhausted { read_to: cur.pos() }),
                        Some(q @ (b'"' | b'\'')) => {
                            cur.step(1);
                            let mut closed = false;
                            while let Some(qb) = cur.peek() {
                                cur.step(1);
                                if qb == q {
                                    closed = true;
                                    break;
                                }
                            }
                            if !closed {
                                return Err(Miss::Exhausted { read_to: cur.pos() });
                            }
                        }
                        Some(b'=' | b'<' | b'>' | b'`') => {
                            return Err(Miss::Refused { at: cur.pos() + 1 });
                        }
                        Some(_) => {
                            while let Some(ub) = cur.peek() {
                                if matches!(
                                    ub,
                                    b' ' | b'\t'
                                        | b'\r'
                                        | b'\n'
                                        | b'"'
                                        | b'\''
                                        | b'='
                                        | b'<'
                                        | b'>'
                                        | b'`'
                                ) {
                                    break;
                                }
                                cur.step(1);
                            }
                        }
                    }
                } else {
                    cur = saved;
                }
            }
            _ => return Err(Miss::Refused { at: cur.pos() + 1 }),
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
    let Some(second) = cur.peek_rel(1) else {
        return InlineOutcome::Miss(Miss::Exhausted {
            read_to: probe.host_bounds.end,
        });
    };

    // 1. Processing instruction `<? ... ?>`
    if second == b'?' {
        let Some(close_bounds) =
            probe
                .ahead
                .find_raw_close(pos + 2, RAW_CLOSE_HTML_PI, probe.host_bounds.end)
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
        let Some(third) = cur.peek_rel(2) else {
            return InlineOutcome::Miss(Miss::Exhausted {
                read_to: probe.host_bounds.end,
            });
        };
        if third == b'-' {
            if cur.peek_rel(3) != Some(b'-') {
                let miss = if cur.left() < 4 {
                    Miss::Exhausted {
                        read_to: probe.host_bounds.end,
                    }
                } else {
                    Miss::Refused { at: pos + 4 }
                };
                return InlineOutcome::Miss(miss);
            }
            // HTML5 / CommonMark 0.31.2 comment: `<!-->`, `<!--->`, or `<!-- ... -->`!
            if cur.peek_rel(4) == Some(b'>') {
                let end = pos + 5;
                probe.emit_delimiter(
                    Bounds::new(pos, end),
                    MarkRole::Open,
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
            if cur.peek_rel(4) == Some(b'-') && cur.peek_rel(5) == Some(b'>') {
                let end = pos + 6;
                probe.emit_delimiter(
                    Bounds::new(pos, end),
                    MarkRole::Open,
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
            let open_end = pos + 4;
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
            cur.step(3);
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
            cur.step(3);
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
            at: (pos + 3).min(probe.host_bounds.end),
        });
    }

    // 3. Open or close tag (`<tag ...>` / `</tag>`)
    match scan_inline_open_or_close_tag(cur) {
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
        Err(miss) => InlineOutcome::Miss(miss),
    }
}

fn normalize_html_multiline(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut first = true;
    for part in raw.split('\n') {
        let clean = part.strip_suffix('\r').unwrap_or(part);
        if first {
            out.push_str(clean);
            first = false;
        } else {
            out.push('\n');
            out.push_str(clean.trim_start_matches([' ', '\t']));
        }
    }
    out
}

fn lower(view: &LowerView<'_>, state: ElemState, _children: Vec<Node>) -> Kind {
    if state.flag == 1 && view.has_feature(Feature::Comments) {
        let inner = normalize_html_multiline(&view.content_str());
        return Kind::Comment { literal: inner };
    }
    let full = normalize_html_multiline(&view.raw_str());
    Kind::Html { literal: full }
}
