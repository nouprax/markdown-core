//! Isolated `L3` fenced code / formula block (```` ``` ```` / `~~~`) element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{
    ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::probe::{
    attach_attrs_to_node, BlockHooks, BlockPeerKind, BlockProbe, BuiltChild, ByteMask,
    CommandHooks, ContOutcome, ElementSpec, FlowKind, LowerView, ProbeOutcome, SemanticHooks,
    SliceResume, SliceStepOut, SlotSpec,
};
use crate::text::CloserMask;
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    consume_indent_cols, decode_escaped_str, scan_indent_at, scan_str_delims_cur, skip_spaces_tabs,
    strip_line_end, trim_end_spaces_tabs, LinePos,
};

const TRIM_WS: &[char] = &[' ', '\t', '\n', '\r'];

const fn fence_flow(state: ElemState) -> FlowKind {
    let closer_mask = if (state.flag & (1 << 1)) != 0 {
        CloserMask::FENCE_TILDE
    } else {
        CloserMask::FENCE_BACKTICK
    };
    FlowKind::RawLeaf {
        concrete: true,
        closer_mask,
    }
}

const fn peer_kind(state: ElemState) -> BlockPeerKind {
    let closer_mask = if (state.flag & (1 << 1)) != 0 {
        CloserMask::FENCE_TILDE
    } else {
        CloserMask::FENCE_BACKTICK
    };
    BlockPeerKind::RawLines {
        fenced: true,
        closed: (state.flag & 1) != 0,
        closer_mask,
    }
}

fn shell_of(view: &LowerView<'_>, state: ElemState, sealed: bool) -> (Kind, u32, bool) {
    let is_formula = (state.flag & 4) != 0 && view.has_feature(Feature::Formulas);
    if is_formula {
        return (
            Kind::FormulaBlock {
                literal: String::new(),
            },
            0,
            sealed,
        );
    }
    let info = (state.aux != NONE_LINK)
        .then(|| view.aux_text(state.aux).map(str::to_string))
        .flatten();
    let language = info.as_deref().and_then(|inf| {
        inf.trim_start_matches([' ', '\t'])
            .split([' ', '\t'])
            .next()
            .filter(|w| !w.is_empty())
            .map(str::to_string)
    });
    (
        Kind::CodeBlock {
            info,
            language,
            literal: String::new(),
            fenced: true,
            closed: sealed,
        },
        0,
        sealed,
    )
}

fn piece_literal(view: &LowerView<'_>, state: ElemState, has_more_after: bool) -> (Bounds, String) {
    let closed = (state.flag & 1) != 0;
    let has_vacant_eof_line = !has_more_after && !closed && (state.flag & (1 << 3)) != 0;
    (view.bounds, view.fenced_literal(has_vacant_eof_line))
}

const fn accepts_block_attrs(state: ElemState) -> bool {
    (state.flag & 4) == 0
}

const fn canonical_tile_state(state: ElemState) -> ElemState {
    let keep_bits = if (state.flag & 4) != 0 {
        4 | 8
    } else {
        1 | 4 | 8
    };
    ElemState {
        flag: state.flag & keep_bits,
        word_a: 0,
        ..state
    }
}

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::RAW_FLOW,
    name: "raw_flow",
    phase: Phase::FlowLeaf,
    feature: None,
    starts: ByteMask::of(b"\t `~"),
    before: &[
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
        step_slice: Some(step_slice),
        peer_kind,
        canonical_tile_state,
        accepts_block_attrs,
        shell_of: Some(shell_of),
        piece_literal: Some(|view, state, has_more| Some(piece_literal(view, state, has_more))),
        peels_inline_tail: true,
        ..BlockHooks::simple(open, Some(cont))
    }),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_block),
        slots: &[SlotSpec::one(4, b"```"), SlotSpec::one(4, b"~~~")],
        command: Some(CommandHooks::paired("```\n", "\n```")),
        ..SemanticHooks::block(lower)
    },
};

#[allow(clippy::cast_possible_truncation)]
fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let start_lp = LinePos::new(probe.cursor.pos(), probe.start_col, probe.virt_spaces);
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent >= TAB_SIZE {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 1).min(probe.line_bounds.end),
        });
    }
    let Some(marker @ (b'`' | b'~')) = probe.store.byte_at(nb.pos) else {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 1).min(probe.line_bounds.end),
        });
    };

    let mut cur = probe.store.cursor_in(Bounds::new(nb.pos, line_no_eol));
    let mut fence_len = 0usize;
    while cur.peek() == Some(marker) {
        fence_len += 1;
        cur.step(1);
    }
    if fence_len < 3 {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (cur.pos() + 1).min(probe.line_bounds.end),
        });
    }
    let after_fence = cur.pos();

    if marker == b'`' {
        if let Some(tick_pos) = probe.store.find_backtick(after_fence, line_no_eol) {
            return ProbeOutcome::Miss(Miss::Refused { at: tick_pos + 1 });
        }
    }

    let info_start = skip_spaces_tabs(probe.store, after_fence, line_no_eol);
    let peeled_attrs = probe.peel_tail_inline_attrs(info_start, line_no_eol, false);
    let info_end = peeled_attrs.as_ref().map_or_else(
        || trim_end_spaces_tabs(probe.store, info_start, line_no_eol),
        |(te, _)| *te,
    );

    let mut info_slot = NONE_LINK;
    let mut is_formula = false;
    if info_start < info_end {
        let raw_info = probe.store.slice_str(Bounds::new(info_start, info_end));
        let decoded = decode_escaped_str(&raw_info, true);
        if probe.has_feature(Feature::Formulas) && decoded.trim_matches(TRIM_WS) == "formula" {
            is_formula = true;
        }
        info_slot = probe.push_text(decoded);
    }

    if start_lp.pos < nb.pos {
        probe.emit_leaf(
            Bounds::new(start_lp.pos, nb.pos),
            RecTag::SPACE,
            0,
            RuleId::RAW_FLOW.0,
        );
    }
    probe.emit_delimiter(
        Bounds::new(nb.pos, after_fence),
        MarkRole::Open,
        MarkState::Unclosed,
        RuleId::RAW_FLOW,
    );
    if after_fence < info_start {
        probe.emit_leaf(
            Bounds::new(after_fence, info_start),
            RecTag::SPACE,
            0,
            RuleId::RAW_FLOW.0,
        );
    }
    if info_start < info_end {
        let allow_esc = probe.has_rule(RuleId::CHAR_ESCAPE);
        let allow_ref = probe.has_rule(RuleId::CHAR_REFERENCE);
        let base_cur = probe.store.cursor_in(Bounds::new(info_start, info_end));
        let mut split_cur = base_cur;
        while let Some(b) = split_cur.peek() {
            if matches!(b, b' ' | b'\t') {
                break;
            }
            if b == b'\\'
                && split_cur
                    .peek_rel(1)
                    .is_some_and(|n| n.is_ascii_punctuation())
            {
                split_cur.step(2);
            } else {
                split_cur.step(1);
            }
        }
        let first_part_end = split_cur.pos();
        let first_bounds = Bounds::new(info_start, first_part_end);
        let first_delims = scan_str_delims_cur(&base_cur, first_bounds, allow_esc, allow_ref);
        probe.sink.push_str_leaves(
            first_bounds,
            &first_delims,
            RecTag::LITERAL,
            RuleId::RAW_FLOW,
        );
        let meta_start = skip_spaces_tabs(probe.store, first_part_end, info_end);
        if first_part_end < meta_start {
            probe.emit_leaf(
                Bounds::new(first_part_end, meta_start),
                RecTag::SPACE,
                0,
                RuleId::RAW_FLOW.0,
            );
        }
        if meta_start < info_end {
            let meta_bounds = Bounds::new(meta_start, info_end);
            let meta_delims = scan_str_delims_cur(&base_cur, meta_bounds, allow_esc, allow_ref);
            probe.sink.push_str_leaves(
                meta_bounds,
                &meta_delims,
                RecTag::LITERAL,
                RuleId::RAW_FLOW,
            );
        }
    }
    if let Some((_, attr_sink)) = peeled_attrs {
        probe.emit_claim_sink(attr_sink, false);
    }
    if line_no_eol < probe.line_bounds.end {
        probe.emit_leaf(
            Bounds::new(line_no_eol, probe.line_bounds.end),
            RecTag::SPACE,
            1,
            RuleId::RAW_FLOW.0,
        );
    }

    let flag =
        (u16::from(marker == b'~') << 1) | (u16::from(is_formula) << 2) | ((indent as u16) << 8);
    let state = ElemState {
        rule: RuleId::RAW_FLOW,
        flag,
        word_a: fence_len as u32,
        word_b: 0,
        aux: info_slot,
    };

    ProbeOutcome::Claim {
        next_pos: probe.line_bounds.end,
        read_to: probe.line_bounds.end,
        state,
        flow: fence_flow(state),
    }
}

fn cont(probe: &mut BlockProbe<'_, '_>, mut state: ElemState) -> ContOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);
    let marker = if (state.flag & (1 << 1)) != 0 {
        b'~'
    } else {
        b'`'
    };
    let open_len = state.word_a as usize;
    let fence_indent = usize::from(state.flag >> 8);

    state.flag &= !(1 << 3);
    let mut closer_read_to = from;
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent < TAB_SIZE && probe.store.byte_at(nb.pos) == Some(marker) {
        let mut cur = probe.store.cursor_in(Bounds::new(nb.pos, line_no_eol));
        let mut close_len = 0usize;
        while cur.peek() == Some(marker) {
            close_len += 1;
            cur.step(1);
        }
        let close_end = cur.pos();
        if close_len >= open_len {
            let first_nb = skip_spaces_tabs(probe.store, close_end, line_no_eol);
            if first_nb >= line_no_eol {
                state.flag |= 1;
                if from < nb.pos {
                    probe.emit_leaf(
                        Bounds::new(from, nb.pos),
                        RecTag::SPACE,
                        0,
                        RuleId::RAW_FLOW.0,
                    );
                }
                probe.emit_delimiter(
                    Bounds::new(nb.pos, close_end),
                    MarkRole::Close,
                    MarkState::Paired,
                    RuleId::RAW_FLOW,
                );
                if close_end < line_no_eol {
                    probe.emit_leaf(
                        Bounds::new(close_end, line_no_eol),
                        RecTag::SPACE,
                        0,
                        RuleId::RAW_FLOW.0,
                    );
                }
                return ContOutcome::Close {
                    next_pos: line_no_eol,
                    state,
                };
            }
            closer_read_to = (first_nb + 1).min(line_no_eol);
        }
    }

    let (_, next_lp) = consume_indent_cols(probe.store, line_no_eol, start_lp, 0, fence_indent)
        .unwrap_or((0, start_lp));
    let cut = if next_lp.virt_spaces > 0 {
        next_lp.pos.saturating_sub(1).max(from)
    } else {
        next_lp.pos
    };
    if from < cut {
        probe.emit_leaf(Bounds::new(from, cut), RecTag::SPACE, 0, RuleId::RAW_FLOW.0);
    }
    if let Some(cut_at) = probe.pick_slice_cut(cut, line_no_eol, false, RuleId::RAW_FLOW) {
        if next_lp.virt_spaces > 0 {
            let mut s = " ".repeat(usize::from(next_lp.virt_spaces));
            if next_lp.pos < cut_at {
                s.push_str(&probe.store.slice_str(Bounds::new(next_lp.pos, cut_at)));
            }
            probe.emit_decoded(
                Bounds::new(cut, cut_at.max(cut)),
                s,
                false,
                RuleId::RAW_FLOW,
            );
        } else if next_lp.pos < cut_at {
            probe.emit_leaf(
                Bounds::new(next_lp.pos, cut_at),
                RecTag::CONTENT,
                0,
                RuleId::RAW_FLOW.0,
            );
        }
        return ContOutcome::ContinueSlice {
            cut_at,
            read_to: cut_at.max(closer_read_to),
            state,
            resume: SliceResume::raw_line(state),
            leaf_kept: Some((state, fence_flow(state))),
            closed_cells: 0,
            row_fresh: false,
        };
    }
    if next_lp.virt_spaces > 0 {
        let mut s = " ".repeat(usize::from(next_lp.virt_spaces));
        if next_lp.pos < line_no_eol {
            s.push_str(&probe.store.slice_str(Bounds::new(next_lp.pos, line_no_eol)));
        }
        probe.emit_decoded(
            Bounds::new(cut, line_no_eol.max(cut)),
            s,
            false,
            RuleId::RAW_FLOW,
        );
    } else if next_lp.pos < line_no_eol {
        probe.emit_leaf(
            Bounds::new(next_lp.pos, line_no_eol),
            RecTag::CONTENT,
            0,
            RuleId::RAW_FLOW.0,
        );
    }
    if line_no_eol < probe.line_bounds.end {
        probe.emit_leaf(
            Bounds::new(line_no_eol, probe.line_bounds.end),
            RecTag::SPACE,
            3,
            RuleId::RAW_FLOW.0,
        );
    } else if next_lp.virt_spaces == 0 && next_lp.pos == line_no_eol {
        state.flag |= 1 << 3;
    }

    ContOutcome::Continue {
        next_pos: probe.line_bounds.end,
        state,
    }
}

fn step_slice(probe: &mut BlockProbe<'_, '_>, resume: SliceResume) -> SliceStepOut {
    let state = resume.state.unwrap_or(ElemState {
        rule: RuleId::RAW_FLOW,
        ..ElemState::default()
    });
    let flow = fence_flow(state);
    let from = probe.cursor.pos();
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    if let Some(cut_at) = probe.pick_slice_cut(from, line_no_eol, false, RuleId::RAW_FLOW) {
        if from < cut_at {
            probe.emit_leaf(
                Bounds::new(from, cut_at),
                RecTag::CONTENT,
                0,
                RuleId::RAW_FLOW.0,
            );
        }
        return SliceStepOut {
            slice_end: cut_at,
            read_to: cut_at,
            resume: SliceResume::raw_line(state),
            leaf_after: Some((state, flow)),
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
            RuleId::RAW_FLOW.0,
        );
    }
    if line_no_eol < probe.line_bounds.end {
        probe.emit_leaf(
            Bounds::new(line_no_eol, probe.line_bounds.end),
            RecTag::SPACE,
            3,
            RuleId::RAW_FLOW.0,
        );
    }
    SliceStepOut {
        slice_end: probe.line_bounds.end,
        read_to: probe.line_bounds.end,
        resume: SliceResume::LINE_START,
        leaf_after: Some((state, flow)),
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

fn lower_block(
    view: &LowerView<'_>,
    state: ElemState,
    _children: Vec<BuiltChild>,
    block_anc: Option<String>,
    block_attrs: Attributes,
) -> BuiltChild {
    let raw_bounds = view.raw_bounds;
    let lead_start = view.lead_start;
    let closed = (state.flag & 1) != 0;
    let is_formula = (state.flag & 4) != 0 && view.has_feature(Feature::Formulas);
    let has_vacant_eof_line = !closed && (state.flag & (1 << 3)) != 0;
    let literal = view.fenced_literal(has_vacant_eof_line);
    let stop_end = if closed {
        raw_bounds.end
    } else {
        let ended_on_eol = view.leaves.last().is_some_and(|l| {
            l.tag == RecTag::SPACE && (l.flag == 1 || l.flag == 3) && l.bounds.end == raw_bounds.end
        });
        view.stop_at_doc_end(lead_start, raw_bounds.end, ended_on_eol)
    };
    let span = view.leaf_span(lead_start, stop_end);
    if is_formula {
        let node = Node::new(
            Kind::FormulaBlock {
                literal: literal.trim_matches(TRIM_WS).to_string(),
            },
            span,
        );
        return BuiltChild::block_node(RuleId::RAW_FLOW, state, raw_bounds, node);
    }
    let info = (state.aux != NONE_LINK)
        .then(|| view.aux_text(state.aux).map(str::to_string))
        .flatten();
    let language = info.as_deref().and_then(|inf| {
        inf.trim_start_matches([' ', '\t'])
            .split([' ', '\t'])
            .next()
            .filter(|w| !w.is_empty())
            .map(str::to_string)
    });
    let mut node = Node::new(
        Kind::CodeBlock {
            info,
            language,
            literal,
            fenced: true,
            closed,
        },
        span,
    );
    attach_attrs_to_node(&mut node, block_anc, block_attrs);
    BuiltChild::block_node(RuleId::RAW_FLOW, state, raw_bounds, node)
}

fn lower(view: &LowerView<'_>, state: ElemState, _children: Vec<Node>) -> Kind {
    let closed = (state.flag & 1) != 0;
    let is_formula = (state.flag & (1 << 2)) != 0;
    if is_formula {
        return Kind::FormulaBlock {
            literal: String::new(),
        };
    }
    let info = view.aux_text(state.aux).map(str::to_string);
    let language = info.as_ref().and_then(|s| {
        s.trim_start_matches([' ', '\t'])
            .split([' ', '\t'])
            .next()
            .filter(|w| !w.is_empty())
            .map(str::to_string)
    });
    Kind::CodeBlock {
        info,
        language,
        literal: String::new(),
        fenced: true,
        closed,
    }
}
