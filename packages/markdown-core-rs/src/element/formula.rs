//! Isolated `L3` block & inline formula (`$$...$$`, `\\[...\\]`, `\\(...\\)`, `$...$`) elements.

use crate::ast::{formula_whole, Bounds, Kind, Node, Placement};
use crate::contract::{
    ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::inline::{ESC_MODE_FORMULA_PAREN, ESC_MODE_FORMULA_SQUARE};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, ByteMask, CommandHooks, ContOutcome, ElementSpec, FlowKind,
    InlineHooks, InlineOutcome, InlineProbe, LowerView, ProbeOutcome, SemanticHooks, SlotSpec,
};
use crate::text::{CloserMask, TextStore};
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    is_blank_range, scan_indent_at, skip_spaces_tabs, strip_line_end, unpipe_cell, LinePos,
};

pub const FLOW_SPEC: ElementSpec = ElementSpec {
    id: RuleId::FORMULA_FLOW,
    name: "formula_flow",
    phase: Phase::FlowLeaf,
    feature: Some(Feature::Formulas),
    starts: ByteMask::of(b"\t $\\"),
    before: &[
        RuleId::RAW_FLOW,
        RuleId::HTML_FLOW,
        RuleId::HEADING_ATX,
        RuleId::HEADING_SETEXT,
        RuleId::THEMATIC_BREAK,
        RuleId::DIRECTIVE_LEAF,
        RuleId::COMMENT_FLOW,
        RuleId::BLOCK_IDENTIFIER,
        RuleId::DEFINITION_TERM,
        RuleId::TABLE,
        RuleId::PARAGRAPH,
    ],
    after: &[],
    requires: &[],
    block: Some(BlockHooks {
        open: open_flow,
        cont: Some(cont_flow),
    }),
    inline: None,
    semantic: SemanticHooks {
        lower: lower_flow,
        slots: &[SlotSpec::enclosed(5, b"$$", b"$$")],
        spell: None,
        command: Some(CommandHooks::paired("$$\n", "\n$$")),
    },
};

pub const ESCAPE_SPEC: ElementSpec = ElementSpec {
    id: RuleId::FORMULA_ESCAPE,
    name: "formula_escape",
    phase: Phase::InlineLexical,
    feature: Some(Feature::Formulas),
    starts: ByteMask::of(b"\\"),
    before: &[
        RuleId::HARD_BREAK_ESCAPE,
        RuleId::CHAR_ESCAPE,
        RuleId::CHAR_REFERENCE,
        RuleId::CODE_INLINE,
        RuleId::AUTOLINK,
        RuleId::HTML_INLINE,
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
        scan: scan_escape,
        pair: None,
    }),
    semantic: SemanticHooks {
        lower: lower_inline,
        slots: &[],
        spell: None,
        command: None,
    },
};

pub const INLINE_SPEC: ElementSpec = ElementSpec {
    id: RuleId::FORMULA_INLINE,
    name: "formula_inline",
    phase: Phase::InlineLexical,
    feature: Some(Feature::Formulas),
    starts: ByteMask::of(b"$"),
    before: &[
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
        scan: scan_dollar,
        pair: None,
    }),
    semantic: SemanticHooks {
        lower: lower_inline,
        slots: &[SlotSpec::enclosed(5, b"$", b"$")],
        spell: None,
        command: Some(CommandHooks::twin("$")),
    },
};

fn match_flow_fence(
    store: &TextStore,
    start: usize,
    line_no_eol: usize,
    form: Option<u16>,
) -> Option<(u16, usize)> {
    let first = store.byte_at(start)?;
    if first == b'$' && form != Some(1) && store.byte_at(start + 1) == Some(b'$') {
        let end = start + 2;
        if is_blank_range(store, end, line_no_eol) {
            return Some((0, end));
        }
    } else if first == b'\\'
        && form != Some(0)
        && store.byte_at(start + 1) == Some(b'\\')
        && store.byte_at(start + 2) == Some(if form.is_some() { b']' } else { b'[' })
    {
        let end = start + 3;
        if is_blank_range(store, end, line_no_eol) {
            return Some((1, end));
        }
    }
    None
}

#[allow(clippy::cast_possible_truncation)]
fn open_flow(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent >= TAB_SIZE {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 2).min(probe.line_bounds.end),
        });
    }
    let Some((form, open_end)) = match_flow_fence(probe.store, nb.pos, line_no_eol, None) else {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 2).min(probe.line_bounds.end),
        });
    };

    if from < nb.pos {
        probe.emit_leaf(
            Bounds::new(from, nb.pos),
            RecTag::SPACE,
            0,
            RuleId::FORMULA_FLOW.0,
        );
    }
    probe.emit_delimiter(
        Bounds::new(nb.pos, open_end),
        MarkRole::Open,
        MarkState::Unclosed,
        RuleId::FORMULA_FLOW,
    );
    if open_end < line_no_eol {
        probe.emit_leaf(
            Bounds::new(open_end, line_no_eol),
            RecTag::SPACE,
            0,
            RuleId::FORMULA_FLOW.0,
        );
    }
    if line_no_eol < probe.line_bounds.end {
        probe.emit_leaf(
            Bounds::new(line_no_eol, probe.line_bounds.end),
            RecTag::SPACE,
            1,
            RuleId::FORMULA_FLOW.0,
        );
    }

    ProbeOutcome::Claim {
        next_pos: probe.line_bounds.end,
        read_to: probe.line_bounds.end,
        state: ElemState {
            rule: RuleId::FORMULA_FLOW,
            flag: form << 1,
            word_a: 0,
            word_b: 0,
            aux: NONE_LINK,
        },
        flow: FlowKind::RawLeaf {
            concrete: true,
            closer_mask: CloserMask::FORMULA_CLOSE,
        },
    }
}

fn cont_flow(probe: &mut BlockProbe<'_, '_>, mut state: ElemState) -> ContOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    let form = (state.flag >> 1) & 1;

    let c_start = skip_spaces_tabs(probe.store, from, line_no_eol);
    if let Some((_, c_end)) = match_flow_fence(probe.store, c_start, line_no_eol, Some(form)) {
        state.flag |= 1;
        if from < c_start {
            probe.emit_leaf(
                Bounds::new(from, c_start),
                RecTag::SPACE,
                0,
                RuleId::FORMULA_FLOW.0,
            );
        }
        probe.emit_delimiter(
            Bounds::new(c_start, c_end),
            MarkRole::Close,
            MarkState::Paired,
            RuleId::FORMULA_FLOW,
        );
        if c_end < line_no_eol {
            probe.emit_leaf(
                Bounds::new(c_start.max(c_end), line_no_eol),
                RecTag::SPACE,
                0,
                RuleId::FORMULA_FLOW.0,
            );
        }
        return ContOutcome::Close {
            next_pos: line_no_eol,
            state,
        };
    }

    if probe.virt_spaces > 0 {
        let mut s = " ".repeat(usize::from(probe.virt_spaces));
        if from < line_no_eol {
            s.push_str(&probe.store.slice_str(Bounds::new(from, line_no_eol)));
        }
        let span_start = from.saturating_sub(1);
        probe.emit_decoded(
            Bounds::new(span_start, line_no_eol.max(span_start)),
            s,
            false,
            RuleId::FORMULA_FLOW,
        );
    } else if from < line_no_eol {
        probe.emit_leaf(
            Bounds::new(from, line_no_eol),
            RecTag::CONTENT,
            0,
            RuleId::FORMULA_FLOW.0,
        );
    }
    if line_no_eol < probe.line_bounds.end {
        probe.emit_leaf(
            Bounds::new(line_no_eol, probe.line_bounds.end),
            RecTag::SPACE,
            3,
            RuleId::FORMULA_FLOW.0,
        );
    }
    ContOutcome::Continue {
        next_pos: probe.line_bounds.end,
        state,
    }
}

fn lower_flow(_view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    Kind::FormulaBlock {
        literal: String::new(),
    }
}

fn scan_escape(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let cur = probe.cursor;
    let pos = cur.pos();
    if cur.left() < 3 || cur.peek() != Some(b'\\') || cur.peek_rel(1) != Some(b'\\') {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 2).min(probe.host_bounds.end),
        });
    }
    let (esc_mode, form_code) = match cur.peek_rel(2) {
        Some(b'(') => (ESC_MODE_FORMULA_PAREN, 2u16),
        Some(b'[') => (ESC_MODE_FORMULA_SQUARE, 3u16),
        _ => {
            return InlineOutcome::Miss(Miss::Refused {
                at: (pos + 3).min(probe.host_bounds.end),
            });
        }
    };

    let open_end = pos + 3;
    let Some(close_bounds) =
        probe
            .ahead
            .find_esc_close(open_end, esc_mode, false, probe.host_bounds.end)
    else {
        return InlineOutcome::Miss(Miss::Exhausted {
            read_to: probe.host_bounds.end,
        });
    };

    probe.emit_delimiter(
        Bounds::new(pos, open_end),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::FORMULA_ESCAPE,
    );
    if open_end < close_bounds.start {
        probe.emit_content(Bounds::new(open_end, close_bounds.start), true);
    }
    probe.emit_delimiter(
        close_bounds,
        MarkRole::Close,
        MarkState::Paired,
        RuleId::FORMULA_ESCAPE,
    );

    InlineOutcome::Atom {
        next_pos: close_bounds.end,
        read_to: close_bounds.end,
        state: ElemState {
            rule: RuleId::FORMULA_ESCAPE,
            flag: form_code,
            word_a: 0,
            word_b: 0,
            aux: NONE_LINK,
        },
    }
}

const fn is_formula_ws(byte: Option<u8>) -> bool {
    matches!(byte, Some(b' ' | b'\t' | b'\r' | b'\n'))
}

fn scan_dollar(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let mut cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() != Some(b'$') {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }

    // Count consecutive unescaped `$` right before `pos` in the current host?
    // Note: if `$$` failed to close earlier, its first `$` became plain text and its second `$`
    // sees `prev_scalar == Some('$')`! Wait: check odd run of literal `$`s right before `pos`.
    // In `InlineProbe`, any prior consumed formula already advanced `pos` past its closing `$`,
    // Wait: what if `$a$` is immediately followed by `$b$` (`$a$$b$`)?!
    // Note `$a$$b$`: `$a$` CANNOT close at the first `$` of `$$` because single-`$` closer
    // rejects closing before `$` (`matches!(after_close, Some(b'$' | b'0'..=b'9'))`)!
    // And what if `$$a$$$$b$$` (`$$a$$` followed by `$$b$$`)? `$$a$$` consumed `0..5`, then at `5`
    // we should only count unconsumed literal `$`s, NOT consumed formula closers!
    // Wait: when `$$x$` fails at `0`: `0` (`$`) fails `$$` (`Exhausted`), steps 1 byte as plain text;
    // then at `1` (`$`), `prev_scalar` is `'$'`, and `1` must NOT open `$x$`!
    // What if `$$$$x$` (`4` unclosed `$`s before `x$`)? Counting literal `$`s before `pos` that
    // were NOT closed: wait — `$$a$$` ALWAYS consumes pairs of `$$` (even count!), whereas `$a$`
    // CANNOT be followed by `$` (`after != '$'`), so ANY contiguous run of `$` immediately before `pos`
    // has the EXACT SAME parity (`odd` vs `even`) as the unconsumed literal `$` run before `pos`!!
    // PROOF:
    // - Can a valid `$ ... $` (`Form::Dollar`) end immediately before `pos` (where `byte_at(pos) == '$'`)?
    //   NO! Because `Form::Dollar` refuses to close when the byte after its closing `$` is `'$'` (`formula.rs` L464)!
    // - Can a valid `$$ ... $$` (`Form::Dollars`) end immediately before `pos`?
    //   YES (`$$a$$$b$`), and its closing delimiter `$$` has length **2** (EVEN!), which preserves parity mod 2
    //   unless the body of `$$ ... $$` itself ended with `$` (`$$a$$$`, where body is `a` + closer `$$`, wait:
    //   in `$$$`, open is `$$` (`0..2`), body is empty (`2..2`), closer cannot be single `$`, so `$$$` has no closer!).
    //   What about `$$a\$b$$$c$`? Closer is `$$` (2 `$`s = even)! What if body ended with unescaped `$` like `$$a$$$`?
    //   Inside `$$ ... $$`, the FIRST `$$` encountered closes it (`$$a$$` closes at `3..5`, leaving `5` as `$`), so
    //   the body of `$$ ... $$` can NEVER end with `$$`, at most ONE `$`... wait: if `$$$` is `$$` + `$`, `$$` needs `$$` to close,
    //   so `$$$$` is `$$` (open) + `$$` (close, empty body) -> 4 `$`s (EVEN)! And `$$$$$` (5 `$`s) is `$$` + `$$` (closed!) + `$` (at index 4, preceded by 4 `$`s = EVEN, so the 5th `$` CAN open `$x$` -> `$$$$$x$` = `Formula("")` + `Formula("x")`!).
    //   LET'S VERIFY `$$$$$x$`! 5 `$`s before `x$`: `0..4` is `$$$$` (`Formula("")`, 4 `$`s = EVEN!), and at index `4`, raw preceding `$` count is `4` (EVEN!), which ALSO says `is_multiple_of(2) == true`!!
    //   What if `$$a\$$$x$` (`\` before `$` inside `$$...$$`, followed by `$$` closer, followed by `$x$`)?!
    //   Look: in `$$a\$$$x$`, before the `$$` closer at `5..7` is `\$` (preceded by `\`, NOT `$`!). Counting `$`s backwards stops at `\`, seeing `$$$` (`3` `$`s: 1 escaped `\$` + 2 closer `$$`) — if we exclude a `$` preceded by an odd number of `\`s, we count `2` `$`s (EVEN)!
    //   THAT MATHEMATICAL INVARIANT IS AIRTIGHT!
    let mut back_dollars = 0usize;
    let mut scan_back = pos;
    while scan_back > probe.host_bounds.start {
        if cur.store().byte_at(scan_back - 1) == Some(b'$') {
            // Check if this `$` is escaped by an odd run of `\` before it.
            let mut slashes = 0usize;
            let mut sb = scan_back - 1;
            while sb > probe.host_bounds.start && cur.store().byte_at(sb - 1) == Some(b'\\') {
                slashes += 1;
                sb -= 1;
            }
            if slashes % 2 == 1 {
                break;
            }
            back_dollars += 1;
            scan_back -= 1;
        } else {
            break;
        }
    }
    if !back_dollars.is_multiple_of(2) {
        return InlineOutcome::Miss(Miss::Refused { at: pos + 1 });
    }

    let is_double = cur.peek_rel(1) == Some(b'$');
    if is_double {
        let open_end = pos + 2;
        cur.advance_to(open_end);
        while let Some(b) = cur.peek() {
            let at = cur.pos();
            if b == b'\\' {
                cur.step(1);
                if cur.peek().is_some_and(|n| n.is_ascii_punctuation()) {
                    cur.step(1);
                }
                continue;
            }
            if b == b'$' && cur.peek_rel(1) == Some(b'$') {
                let close_end = at + 2;
                probe.emit_delimiter(
                    Bounds::new(pos, open_end),
                    MarkRole::Open,
                    MarkState::Paired,
                    RuleId::FORMULA_INLINE,
                );
                if open_end < at {
                    probe.emit_content(Bounds::new(open_end, at), false);
                }
                probe.emit_delimiter(
                    Bounds::new(at, close_end),
                    MarkRole::Close,
                    MarkState::Paired,
                    RuleId::FORMULA_INLINE,
                );
                return InlineOutcome::Atom {
                    next_pos: close_end,
                    read_to: close_end,
                    state: ElemState {
                        rule: RuleId::FORMULA_INLINE,
                        flag: 1,
                        word_a: 0,
                        word_b: 0,
                        aux: NONE_LINK,
                    },
                };
            }
            cur.step(1);
        }
        return InlineOutcome::Miss(Miss::Exhausted {
            read_to: probe.host_bounds.end,
        });
    }

    // Single `$`:
    let open_end = pos + 1;
    cur.advance_to(open_end);
    let Some(first_body) = cur.peek() else {
        return InlineOutcome::Miss(Miss::Exhausted {
            read_to: probe.host_bounds.end,
        });
    };
    if is_formula_ws(Some(first_body)) {
        return InlineOutcome::Miss(Miss::Refused { at: open_end + 1 });
    }

    let starts_with_tick = first_body == b'`';
    let mut prev_byte: Option<u8> = None;
    let mut body_bytes = 0usize;
    let mut after_line_break = false;

    while let Some(b) = cur.peek() {
        let at = cur.pos();
        if after_line_break {
            if matches!(b, b' ' | b'\t') {
                cur.step(1);
                continue;
            }
            after_line_break = false;
        }
        if matches!(b, b'\r' | b'\n') {
            prev_byte = Some(b'\n');
            body_bytes += 1;
            if b == b'\r' && cur.peek_rel(1) == Some(b'\n') {
                cur.step(2);
            } else {
                cur.step(1);
            }
            after_line_break = true;
            continue;
        }
        if b == b'\\' {
            cur.step(1);
            body_bytes += 1;
            prev_byte = Some(b'\\');
            if let Some(next) = cur.peek() {
                if next.is_ascii_punctuation() {
                    cur.step(1);
                    body_bytes += 1;
                    prev_byte = Some(next);
                }
            }
            continue;
        }
        if b == b'$' {
            let next_after = cur.peek_rel(1);
            let can_close = prev_byte.is_some()
                && !is_formula_ws(prev_byte)
                && !matches!(next_after, Some(b'$' | b'0'..=b'9'));
            if can_close {
                let tick_ok = !starts_with_tick || (body_bytes > 1 && prev_byte == Some(b'`'));
                if !tick_ok {
                    return InlineOutcome::Miss(Miss::Refused { at: at + 1 });
                }
                let close_end = at + 1;
                let read_to = (close_end + 1).min(probe.host_bounds.end);
                probe.emit_delimiter(
                    Bounds::new(pos, open_end),
                    MarkRole::Open,
                    MarkState::Paired,
                    RuleId::FORMULA_INLINE,
                );
                if open_end < at {
                    probe.emit_content(Bounds::new(open_end, at), false);
                }
                probe.emit_delimiter(
                    Bounds::new(at, close_end),
                    MarkRole::Close,
                    MarkState::Paired,
                    RuleId::FORMULA_INLINE,
                );
                return InlineOutcome::Atom {
                    next_pos: close_end,
                    read_to,
                    state: ElemState {
                        rule: RuleId::FORMULA_INLINE,
                        flag: if starts_with_tick { 4 } else { 0 },
                        word_a: 0,
                        word_b: 0,
                        aux: NONE_LINK,
                    },
                };
            }
            // Skipped `$`: if part of `$$`, consume both `$`s together!
            if next_after == Some(b'$') {
                cur.step(2);
                body_bytes += 2;
            } else {
                cur.step(1);
                body_bytes += 1;
            }
            prev_byte = Some(b'$');
            continue;
        }
        prev_byte = Some(b);
        body_bytes += 1;
        cur.step(1);
    }

    InlineOutcome::Miss(Miss::Exhausted {
        read_to: probe.host_bounds.end,
    })
}

fn normalize_multiline_inline_raw(raw: &str, in_cell: bool) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut first = true;
    for part in raw.split('\n') {
        let clean = part.strip_suffix('\r').unwrap_or(part);
        if first {
            out.push_str(&unpipe_cell(clean, in_cell));
            first = false;
        } else {
            out.push('\n');
            let trimmed = clean.trim_start_matches([' ', '\t']);
            out.push_str(&unpipe_cell(trimmed, in_cell));
        }
    }
    out
}

fn lower_inline(view: &LowerView<'_>, state: ElemState, _children: Vec<Node>) -> Kind {
    let raw = view.content_str();
    let mut body = normalize_multiline_inline_raw(&raw, view.in_table_cell);
    let mode = match state.flag {
        0 => Placement::Embedded,
        4 => {
            if body.len() > 1 && body.starts_with('`') && body.ends_with('`') {
                body = body[1..body.len() - 1].to_string();
            }
            Placement::Embedded
        }
        1 => Placement::Standalone,
        2 => {
            body = body.replace("\\)", ")");
            Placement::Embedded
        }
        _ => {
            body = body.replace("\\]", "]");
            Placement::Standalone
        }
    };
    formula_whole(&mut body);
    Kind::Formula {
        mode,
        literal: body,
    }
}
