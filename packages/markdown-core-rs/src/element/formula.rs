//! Isolated `L3` block & inline formula (`$$...$$`, `\\[...\\]`, `\\(...\\)`, `$...$`) elements.

use crate::ast::{formula_whole, Attributes, Bounds, Kind, Node, Placement};
use crate::contract::{
    ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::inline::{
    ESC_MODE_FORMULA_ONE, ESC_MODE_FORMULA_PAREN, ESC_MODE_FORMULA_SQUARE, ESC_MODE_FORMULA_TWO,
};
use crate::kernel::probe::{
    BlockHooks, BlockPeerKind, BlockProbe, BuiltChild, ByteMask, CommandHooks, ContOutcome,
    ElemRole, ElementSpec, FlowKind, InlineHooks, InlineOutcome, InlineProbe, LowerView,
    ProbeOutcome, SemanticHooks, SliceResume, SliceStepOut, SlotSpec,
};
use crate::text::{CloserMask, TextStore};
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    is_blank_range, scan_indent_at, skip_spaces_tabs, strip_line_end, LinePos,
};

const TRIM_WS: &[char] = &[' ', '\t', '\n', '\r'];

const FORMULA_FLOW_KIND: FlowKind = FlowKind::RawLeaf {
    concrete: true,
    closer_mask: CloserMask::FORMULA_CLOSE,
};

const fn flow_peer_kind(state: ElemState) -> BlockPeerKind {
    BlockPeerKind::RawLines {
        fenced: true,
        closed: (state.flag & 1) != 0,
        closer_mask: CloserMask::FORMULA_CLOSE,
    }
}

fn flow_shell_of(_view: &LowerView<'_>, _state: ElemState, sealed: bool) -> (Kind, u32, bool) {
    (
        Kind::FormulaBlock {
            literal: String::new(),
        },
        0,
        sealed,
    )
}

fn flow_piece_literal(
    view: &LowerView<'_>,
    state: ElemState,
    has_more_after: bool,
) -> (Bounds, String) {
    let closed = (state.flag & 1) != 0;
    let has_vacant_eof_line = !has_more_after && !closed && (state.flag & (1 << 3)) != 0;
    (view.bounds, view.fenced_literal(has_vacant_eof_line))
}

const fn flow_accepts_block_attrs(_: ElemState) -> bool {
    false
}

const fn canonical_flow_tile_state(state: ElemState) -> ElemState {
    ElemState {
        flag: state.flag & (1 | 8),
        word_a: 0,
        ..state
    }
}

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
        step_slice: Some(step_flow_slice),
        peer_kind: flow_peer_kind,
        canonical_tile_state: canonical_flow_tile_state,
        accepts_block_attrs: flow_accepts_block_attrs,
        shell_of: Some(flow_shell_of),
        piece_literal: Some(|view, state, has_more| {
            Some(flow_piece_literal(view, state, has_more))
        }),
        ..BlockHooks::simple(open_flow, Some(cont_flow))
    }),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_flow_block),
        slots: &[SlotSpec::enclosed(5, b"$$", b"$$")],
        command: Some(CommandHooks::paired("$$\n", "\n$$")),
        ..SemanticHooks::block(lower_flow)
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
    inline: Some(InlineHooks::simple(scan_escape, None)),
    semantic: SemanticHooks::inline(lower_inline),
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
    inline: Some(InlineHooks::simple(scan_dollar, None)),
    semantic: SemanticHooks {
        role: ElemRole::Inline,
        lower: lower_inline,
        lower_block: None,
        lower_inline: None,
        extend_folded: None,
        group_blocks: None,
        coalesce_inline: None,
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
        flow: FORMULA_FLOW_KIND,
    }
}

fn cont_flow(probe: &mut BlockProbe<'_, '_>, mut state: ElemState) -> ContOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    let form = (state.flag >> 1) & 1;

    state.flag &= !(1 << 3);
    let c_start = skip_spaces_tabs(probe.store, from, line_no_eol);
    let closer_end = match probe.store.byte_at(c_start) {
        Some(b'$') if form == 0 && probe.store.byte_at(c_start + 1) == Some(b'$') => {
            Some(c_start + 2)
        }
        Some(b'\\')
            if form == 1
                && probe.store.byte_at(c_start + 1) == Some(b'\\')
                && probe.store.byte_at(c_start + 2) == Some(b']') =>
        {
            Some(c_start + 3)
        }
        _ => None,
    };
    let mut closer_read_to = from;
    if let Some(c_end) = closer_end {
        let first_nb = skip_spaces_tabs(probe.store, c_end, line_no_eol);
        if first_nb >= line_no_eol {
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
        closer_read_to = (first_nb + 1).min(line_no_eol);
    }

    if let Some(cut_at) = probe.pick_slice_cut(from, line_no_eol, false, RuleId::FORMULA_FLOW) {
        if probe.virt_spaces > 0 {
            let mut s = " ".repeat(usize::from(probe.virt_spaces));
            if from < cut_at {
                s.push_str(&probe.store.slice_str(Bounds::new(from, cut_at)));
            }
            probe.emit_decoded(
                Bounds::new(from, cut_at.max(from)),
                s,
                false,
                RuleId::FORMULA_FLOW,
            );
        } else if from < cut_at {
            probe.emit_leaf(
                Bounds::new(from, cut_at),
                RecTag::CONTENT,
                0,
                RuleId::FORMULA_FLOW.0,
            );
        }
        return ContOutcome::ContinueSlice {
            cut_at,
            read_to: cut_at.max(closer_read_to),
            state,
            resume: SliceResume::raw_line(state),
            leaf_kept: Some((state, FORMULA_FLOW_KIND)),
            closed_cells: 0,
            row_fresh: false,
        };
    }

    if probe.virt_spaces > 0 {
        let mut s = " ".repeat(usize::from(probe.virt_spaces));
        if from < line_no_eol {
            s.push_str(&probe.store.slice_str(Bounds::new(from, line_no_eol)));
        }
        probe.emit_decoded(
            Bounds::new(from, line_no_eol.max(from)),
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
    } else if probe.virt_spaces == 0 && from == line_no_eol {
        state.flag |= 1 << 3;
    }
    ContOutcome::Continue {
        next_pos: probe.line_bounds.end,
        state,
    }
}

fn step_flow_slice(probe: &mut BlockProbe<'_, '_>, resume: SliceResume) -> SliceStepOut {
    let state = resume.state.unwrap_or(ElemState {
        rule: RuleId::FORMULA_FLOW,
        ..ElemState::default()
    });
    let from = probe.cursor.pos();
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    if let Some(cut_at) = probe.pick_slice_cut(from, line_no_eol, false, RuleId::FORMULA_FLOW) {
        if from < cut_at {
            probe.emit_leaf(
                Bounds::new(from, cut_at),
                RecTag::CONTENT,
                0,
                RuleId::FORMULA_FLOW.0,
            );
        }
        return SliceStepOut {
            slice_end: cut_at,
            read_to: cut_at,
            resume: SliceResume::raw_line(state),
            leaf_after: Some((state, FORMULA_FLOW_KIND)),
            enter_frame: None,
            exit_frame: None,
            exit_sub_frame: None,
            record_peer: None,
            is_header: false,
            check_prose_after: false,
            closed_cells: 0,
            row_fresh: false,
        };
    }
    if from < line_no_eol {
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
    SliceStepOut {
        slice_end: probe.line_bounds.end,
        read_to: probe.line_bounds.end,
        resume: SliceResume::LINE_START,
        leaf_after: Some((state, FORMULA_FLOW_KIND)),
        enter_frame: None,
        exit_frame: None,
        exit_sub_frame: None,
        record_peer: None,
        is_header: false,
        check_prose_after: false,
        closed_cells: 0,
        row_fresh: false,
    }
}

fn lower_flow_block(
    view: &LowerView<'_>,
    state: ElemState,
    _children: Vec<BuiltChild>,
    _block_anc: Option<String>,
    _block_attrs: Attributes,
) -> BuiltChild {
    let raw_bounds = view.raw_bounds;
    let lead_start = view.lead_start;
    let closed = (state.flag & 1) != 0;
    let has_vacant_eof_line = !closed && (state.flag & (1 << 3)) != 0;
    let literal = view
        .fenced_literal(has_vacant_eof_line)
        .trim_matches(TRIM_WS)
        .to_string();
    let stop_end = if closed {
        raw_bounds.end
    } else {
        let ended_on_eol = view.leaves.last().is_some_and(|l| {
            l.tag == RecTag::SPACE && (l.flag == 1 || l.flag == 3) && l.bounds.end == raw_bounds.end
        });
        view.stop_at_doc_end(lead_start, raw_bounds.end, ended_on_eol)
    };
    let span = view.leaf_span(lead_start, stop_end);
    let node = Node::new(Kind::FormulaBlock { literal }, span);
    BuiltChild::block_node(RuleId::FORMULA_FLOW, state, raw_bounds, node)
}

fn lower_flow(_view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    Kind::FormulaBlock {
        literal: String::new(),
    }
}

fn scan_escape(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let mut cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() != Some(b'\\') {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }
    cur.step(1);
    match cur.peek() {
        None => {
            return InlineOutcome::Miss(Miss::Exhausted {
                read_to: probe.host_bounds.end,
            });
        }
        Some(b) if b != b'\\' => {
            return InlineOutcome::Miss(Miss::Refused {
                at: (cur.pos() + 1).min(probe.host_bounds.end),
            });
        }
        Some(_) => {}
    }
    cur.step(1);
    let (esc_mode, form_code) = match cur.peek() {
        Some(b'(') => (ESC_MODE_FORMULA_PAREN, 2u16),
        Some(b'[') => (ESC_MODE_FORMULA_SQUARE, 3u16),
        None => {
            return InlineOutcome::Miss(Miss::Exhausted {
                read_to: probe.host_bounds.end,
            });
        }
        Some(_) => {
            return InlineOutcome::Miss(Miss::Refused {
                at: (cur.pos() + 1).min(probe.host_bounds.end),
            });
        }
    };
    cur.step(1);
    let open_end = cur.pos();
    probe.note_opened(open_end);
    let barren_mode = if form_code == 2 { 2 } else { 3 };
    if probe.is_mode_barren(barren_mode, open_end) {
        return InlineOutcome::Miss(Miss::Exhausted {
            read_to: probe.host_bounds.end,
        });
    }

    let Some(close_bounds) =
        probe
            .ahead
            .find_esc_close(open_end, esc_mode, false, probe.host_bounds.end)
    else {
        probe.mark_mode_barren(barren_mode, open_end);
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

    // Only contiguous unconsumed plain-text `$` bytes immediately before `pos`
    // suppress opening on odd runs (e.g. `$$x$` where `$$` had no closer);
    // dollars already consumed by earlier formulas or escapes are never rescanned.
    let prev_dollars = if probe.prev_plain_run.0 == b'$' {
        probe.prev_plain_run.1
    } else {
        0
    };
    if !prev_dollars.is_multiple_of(2) {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }

    cur.step(1);
    let after_first = cur.pos();
    if cur.peek() == Some(b'$') {
        cur.step(1);
        let open_end = cur.pos();
        probe.note_opened(open_end);
        if probe.is_mode_barren(2, open_end) {
            return InlineOutcome::Miss(Miss::Exhausted {
                read_to: probe.host_bounds.end,
            });
        }
        let Some(close_bounds) = probe.ahead.find_esc_close(
            open_end,
            ESC_MODE_FORMULA_TWO,
            false,
            probe.host_bounds.end,
        ) else {
            probe.mark_mode_barren(2, open_end);
            return InlineOutcome::Miss(Miss::Exhausted {
                read_to: probe.host_bounds.end,
            });
        };
        probe.emit_delimiter(
            Bounds::new(pos, open_end),
            MarkRole::Open,
            MarkState::Paired,
            RuleId::FORMULA_INLINE,
        );
        if open_end < close_bounds.start {
            probe.emit_content(Bounds::new(open_end, close_bounds.start), false);
        }
        probe.emit_delimiter(
            close_bounds,
            MarkRole::Close,
            MarkState::Paired,
            RuleId::FORMULA_INLINE,
        );
        return InlineOutcome::Atom {
            next_pos: close_bounds.end,
            read_to: close_bounds.end,
            state: ElemState {
                rule: RuleId::FORMULA_INLINE,
                flag: 1,
                word_a: 0,
                word_b: 0,
                aux: NONE_LINK,
            },
        };
    }

    // Single `$`:
    let open_end = after_first;
    let Some(first_body) = cur.peek() else {
        probe.note_opened(open_end);
        return InlineOutcome::Miss(Miss::Exhausted {
            read_to: probe.host_bounds.end,
        });
    };
    if is_formula_ws(Some(first_body)) {
        return InlineOutcome::Miss(Miss::Refused {
            at: (open_end + 1).min(probe.host_bounds.end),
        });
    }
    probe.note_opened(open_end);

    let starts_with_tick = first_body == b'`';
    let sub_mode = u8::from(starts_with_tick);
    if probe.is_mode_barren(sub_mode, open_end) {
        return InlineOutcome::Miss(Miss::Exhausted {
            read_to: probe.host_bounds.end,
        });
    }
    let mut first_body_cur = cur;
    first_body_cur.step(1);
    let after_first_body = first_body_cur.pos();
    if starts_with_tick {
        if let Some(refused_at) = probe.span_refusal_limit(sub_mode, after_first_body) {
            return InlineOutcome::Miss(Miss::Refused { at: refused_at });
        }
    }
    let mut search_from = open_end;

    while let Some(cand) = probe.ahead.find_esc_close(
        search_from,
        ESC_MODE_FORMULA_ONE,
        false,
        probe.host_bounds.end,
    ) {
        let at = cand.start;
        let close_end = cand.end;
        let prev_b = cur.prev_pos_before(open_end, at).map(|(_, b)| b);
        let mut after_cur = cur.with_bounds(Bounds::new(close_end, probe.host_bounds.end));
        let next_after = after_cur.peek();
        let can_close = prev_b.is_some()
            && !is_formula_ws(prev_b)
            && !matches!(next_after, Some(b'$' | b'0'..=b'9'));
        if can_close {
            let tick_ok = !starts_with_tick || (at > after_first_body && prev_b == Some(b'`'));
            if !tick_ok {
                if prev_b != Some(b'`') {
                    probe.mark_span_refusal(sub_mode, after_first_body, at + 1, close_end);
                }
                return InlineOutcome::Miss(Miss::Refused { at: close_end });
            }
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
        if next_after == Some(b'$') {
            after_cur.step(1);
            search_from = after_cur.pos();
        } else {
            search_from = close_end;
        }
    }

    probe.mark_mode_barren(sub_mode, open_end);
    InlineOutcome::Miss(Miss::Exhausted {
        read_to: probe.host_bounds.end,
    })
}

fn lower_inline(view: &LowerView<'_>, state: ElemState, _children: Vec<Node>) -> Kind {
    let mut body = view.raw_inline_literal(false, true, true);
    let has_open = view.bounds.start == view.actual_bounds.start;
    let has_close = view.bounds.end == view.actual_bounds.end;
    let mode = match state.flag {
        0 => Placement::Embedded,
        4 => {
            if view.whole_in_window {
                if body.len() > 1 && body.starts_with('`') && body.ends_with('`') {
                    body = body[1..body.len() - 1].to_string();
                }
            } else {
                if has_open && body.starts_with('`') {
                    body.remove(0);
                }
                if has_close && body.ends_with('`') {
                    body.pop();
                }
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
    if view.whole_in_window {
        formula_whole(&mut body);
    }
    Kind::Formula {
        mode,
        literal: body,
    }
}
