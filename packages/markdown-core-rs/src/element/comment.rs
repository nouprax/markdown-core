//! Isolated `L3` block & inline comment (`%%...%%`) elements.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{
    ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::inline::RAW_CLOSE_PERCENT;
use crate::kernel::probe::{
    BlockHooks, BlockPeerKind, BlockProbe, BuiltChild, ByteMask, CommandHooks, ContOutcome,
    ElemRole, ElementSpec, FlowKind, InlineHooks, InlineOutcome, InlineProbe, LowerView,
    ProbeOutcome, SemanticHooks, SliceResume, SliceStepOut, SlotSpec,
};
use crate::text::CloserMask;
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    is_blank_range, scan_indent_at, skip_spaces_tabs, strip_line_end, LinePos,
};

const COMMENT_FLOW_KIND: FlowKind = FlowKind::RawLeaf {
    concrete: true,
    closer_mask: CloserMask::COMMENT_PERCENT,
};

const fn flow_peer_kind(state: ElemState) -> BlockPeerKind {
    BlockPeerKind::RawLines {
        fenced: true,
        closed: (state.flag & 1) != 0,
        closer_mask: CloserMask::COMMENT_PERCENT,
    }
}

fn flow_shell_of(_view: &LowerView<'_>, _state: ElemState, sealed: bool) -> (Kind, u32, bool) {
    (
        Kind::Comment {
            literal: String::new(),
        },
        0,
        sealed,
    )
}

pub const FLOW_SPEC: ElementSpec = ElementSpec {
    id: RuleId::COMMENT_FLOW,
    name: "comment_flow",
    phase: Phase::FlowLeaf,
    feature: Some(Feature::Comments),
    starts: ByteMask::of(b"\t %"),
    before: &[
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
        shell_of: Some(flow_shell_of),
        piece_literal: Some(|view, _, _| Some((view.bounds, view.fenced_literal(false)))),
        ..BlockHooks::simple(open_flow, Some(cont_flow))
    }),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_flow_block),
        ..SemanticHooks::block(lower_flow)
    },
};

pub const INLINE_SPEC: ElementSpec = ElementSpec {
    id: RuleId::COMMENT_INLINE,
    name: "comment_inline",
    phase: Phase::InlineLexical,
    feature: Some(Feature::Comments),
    starts: ByteMask::of(b"%"),
    before: &[
        RuleId::CROSS_LINK,
        RuleId::CITATION_INLINE,
        RuleId::DIRECTIVE_INLINE,
        RuleId::TOPIC_INLINE,
        RuleId::ATTRIBUTES_INLINE,
    ],
    after: &[],
    requires: &[],
    block: None,
    inline: Some(InlineHooks::simple(scan_inline, None)),
    semantic: SemanticHooks {
        role: ElemRole::Inline,
        lower: lower_inline,
        lower_block: None,
        lower_inline: None,
        extend_folded: None,
        group_blocks: None,
        coalesce_inline: None,
        slots: &[SlotSpec::enclosed(6, b"%%", b"%%")],
        spell: None,
        command: Some(CommandHooks::twin("%%")),
    },
};

#[allow(clippy::cast_possible_truncation)]
fn open_flow(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent >= TAB_SIZE
        || line_no_eol == probe.line_bounds.end
        || probe.store.byte_at(nb.pos) != Some(b'%')
        || probe.store.byte_at(nb.pos + 1) != Some(b'%')
        || !is_blank_range(probe.store, nb.pos + 2, line_no_eol)
    {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 3).min(probe.line_bounds.end),
        });
    }

    let doc_len = probe.store.len_bytes();
    let close_line_end = if probe.containers.is_empty() {
        let Some(close_pos) = probe
            .store
            .line_from(probe.line_bounds.end, crate::util::line::Line::Fence)
        else {
            return ProbeOutcome::Miss(Miss::Exhausted { read_to: doc_len });
        };
        probe.store.next_line_end(close_pos).min(doc_len)
    } else {
        let mut pos = probe.line_bounds.end;
        loop {
            let Some(cand_pos) = probe
                .store
                .line_from(pos, crate::util::line::Line::TailFence)
            else {
                return ProbeOutcome::Miss(Miss::Exhausted { read_to: doc_len });
            };
            if let Some(run_fn) = probe.container_run_end {
                if let Some(run_end) = run_fn(pos, probe.containers) {
                    pos = run_end.min(cand_pos);
                    if pos >= doc_len {
                        return ProbeOutcome::Miss(Miss::Exhausted { read_to: doc_len });
                    }
                }
            }
            let next_end = probe.store.next_line_end(pos).min(doc_len);
            let next_line = Bounds::new(pos, next_end);
            let Some(lp) = probe.continue_containers_on_line(next_line, probe.containers) else {
                return ProbeOutcome::Miss(Miss::Refused { at: next_end });
            };
            let next_no_eol = strip_line_end(probe.store, next_line);
            let (c_indent, c_nb) = scan_indent_at(probe.store, next_no_eol, lp);
            if c_indent < TAB_SIZE
                && probe.store.byte_at(c_nb.pos) == Some(b'%')
                && probe.store.byte_at(c_nb.pos + 1) == Some(b'%')
                && is_blank_range(probe.store, c_nb.pos + 2, next_no_eol)
            {
                break next_end;
            }
            if next_end <= pos || next_end >= doc_len {
                return ProbeOutcome::Miss(Miss::Exhausted { read_to: doc_len });
            }
            pos = next_end;
        }
    };

    if from < nb.pos {
        probe.emit_leaf(
            Bounds::new(from, nb.pos),
            RecTag::SPACE,
            0,
            RuleId::COMMENT_FLOW.0,
        );
    }
    probe.emit_delimiter(
        Bounds::new(nb.pos, nb.pos + 2),
        MarkRole::Open,
        MarkState::Unclosed,
        RuleId::COMMENT_FLOW,
    );
    if nb.pos + 2 < line_no_eol {
        probe.emit_leaf(
            Bounds::new(nb.pos + 2, line_no_eol),
            RecTag::SPACE,
            0,
            RuleId::COMMENT_FLOW.0,
        );
    }
    if line_no_eol < probe.line_bounds.end {
        probe.emit_leaf(
            Bounds::new(line_no_eol, probe.line_bounds.end),
            RecTag::SPACE,
            1,
            RuleId::COMMENT_FLOW.0,
        );
    }

    ProbeOutcome::Claim {
        next_pos: probe.line_bounds.end,
        read_to: close_line_end,
        state: ElemState {
            rule: RuleId::COMMENT_FLOW,
            flag: 0,
            word_a: 0,
            word_b: 0,
            aux: NONE_LINK,
        },
        flow: COMMENT_FLOW_KIND,
    }
}

fn cont_flow(probe: &mut BlockProbe<'_, '_>, mut state: ElemState) -> ContOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);

    let mut closer_read_to = from;
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent < TAB_SIZE
        && probe.store.byte_at(nb.pos) == Some(b'%')
        && probe.store.byte_at(nb.pos + 1) == Some(b'%')
    {
        let first_nb = skip_spaces_tabs(probe.store, nb.pos + 2, line_no_eol);
        if first_nb >= line_no_eol {
            state.flag |= 1;
            if from < nb.pos {
                probe.emit_leaf(
                    Bounds::new(from, nb.pos),
                    RecTag::SPACE,
                    0,
                    RuleId::COMMENT_FLOW.0,
                );
            }
            probe.emit_delimiter(
                Bounds::new(nb.pos, nb.pos + 2),
                MarkRole::Close,
                MarkState::Paired,
                RuleId::COMMENT_FLOW,
            );
            if nb.pos + 2 < line_no_eol {
                probe.emit_leaf(
                    Bounds::new(nb.pos + 2, line_no_eol),
                    RecTag::SPACE,
                    0,
                    RuleId::COMMENT_FLOW.0,
                );
            }
            return ContOutcome::Close {
                next_pos: line_no_eol,
                state,
            };
        }
        closer_read_to = (first_nb + 1).min(line_no_eol);
    }

    if let Some(cut_at) = probe.pick_slice_cut(from, line_no_eol, false, RuleId::COMMENT_FLOW) {
        if probe.virt_spaces > 0 {
            let mut s = " ".repeat(usize::from(probe.virt_spaces));
            if from < cut_at {
                s.push_str(&probe.store.slice_str(Bounds::new(from, cut_at)));
            }
            probe.emit_decoded(
                Bounds::new(from, cut_at.max(from)),
                s,
                false,
                RuleId::COMMENT_FLOW,
            );
        } else if from < cut_at {
            probe.emit_leaf(
                Bounds::new(from, cut_at),
                RecTag::CONTENT,
                0,
                RuleId::COMMENT_FLOW.0,
            );
        }
        return ContOutcome::ContinueSlice {
            cut_at,
            read_to: cut_at.max(closer_read_to),
            state,
            resume: SliceResume::raw_line(state),
            leaf_kept: Some((state, COMMENT_FLOW_KIND)),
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
            RuleId::COMMENT_FLOW,
        );
    } else if from < line_no_eol {
        probe.emit_leaf(
            Bounds::new(from, line_no_eol),
            RecTag::CONTENT,
            0,
            RuleId::COMMENT_FLOW.0,
        );
    }
    if line_no_eol < probe.line_bounds.end {
        probe.emit_leaf(
            Bounds::new(line_no_eol, probe.line_bounds.end),
            RecTag::SPACE,
            3,
            RuleId::COMMENT_FLOW.0,
        );
    }
    ContOutcome::Continue {
        next_pos: probe.line_bounds.end,
        state,
    }
}

fn step_flow_slice(probe: &mut BlockProbe<'_, '_>, resume: SliceResume) -> SliceStepOut {
    let state = resume.state.unwrap_or(ElemState {
        rule: RuleId::COMMENT_FLOW,
        ..ElemState::default()
    });
    let from = probe.cursor.pos();
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    if let Some(cut_at) = probe.pick_slice_cut(from, line_no_eol, false, RuleId::COMMENT_FLOW) {
        if from < cut_at {
            probe.emit_leaf(
                Bounds::new(from, cut_at),
                RecTag::CONTENT,
                0,
                RuleId::COMMENT_FLOW.0,
            );
        }
        return SliceStepOut {
            slice_end: cut_at,
            read_to: cut_at,
            resume: SliceResume::raw_line(state),
            leaf_after: Some((state, COMMENT_FLOW_KIND)),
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
            RuleId::COMMENT_FLOW.0,
        );
    }
    if line_no_eol < probe.line_bounds.end {
        probe.emit_leaf(
            Bounds::new(line_no_eol, probe.line_bounds.end),
            RecTag::SPACE,
            3,
            RuleId::COMMENT_FLOW.0,
        );
    }
    SliceStepOut {
        slice_end: probe.line_bounds.end,
        read_to: probe.line_bounds.end,
        resume: SliceResume::LINE_START,
        leaf_after: Some((state, COMMENT_FLOW_KIND)),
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
    let literal = view.fenced_literal(false);
    let span = view.leaf_span(view.lead_start, view.raw_bounds.end);
    let node = Node::new(Kind::Comment { literal }, span);
    BuiltChild::block_node(RuleId::COMMENT_FLOW, state, view.raw_bounds, node)
}

fn lower_flow(_view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    Kind::Comment {
        literal: String::new(),
    }
}

fn scan_inline(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let mut cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() != Some(b'%') {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }
    cur.step(1);
    probe.note_partial(cur.pos());
    match cur.peek() {
        None => {
            return InlineOutcome::Miss(Miss::Exhausted {
                read_to: probe.host_bounds.end,
            });
        }
        Some(b) if b != b'%' => {
            return InlineOutcome::Miss(Miss::Refused {
                at: (cur.pos() + 1).min(probe.host_bounds.end),
            });
        }
        Some(_) => {}
    }
    cur.step(1);
    let open_end = cur.pos();
    probe.note_opened(open_end);

    let Some(close_bounds) =
        probe
            .ahead
            .find_raw_close(open_end, RAW_CLOSE_PERCENT, probe.host_bounds.end)
    else {
        return InlineOutcome::Miss(Miss::Exhausted {
            read_to: probe.host_bounds.end,
        });
    };

    probe.emit_delimiter(
        Bounds::new(pos, open_end),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::COMMENT_INLINE,
    );
    if open_end < close_bounds.start {
        probe.emit_content(Bounds::new(open_end, close_bounds.start), false);
    }
    probe.emit_delimiter(
        close_bounds,
        MarkRole::Close,
        MarkState::Paired,
        RuleId::COMMENT_INLINE,
    );

    InlineOutcome::Atom {
        next_pos: close_bounds.end,
        read_to: close_bounds.end,
        state: ElemState {
            rule: RuleId::COMMENT_INLINE,
            flag: 0,
            word_a: 0,
            word_b: 0,
            aux: NONE_LINK,
        },
    }
}

fn lower_inline(view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    Kind::Comment {
        literal: view.raw_inline_literal(false, true, true),
    }
}
