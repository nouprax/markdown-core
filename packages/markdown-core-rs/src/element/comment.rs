//! Isolated `L3` block & inline comment (`%%...%%`) elements.

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{
    ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::inline::RAW_CLOSE_PERCENT;
use crate::kernel::probe::{
    BlockHooks, BlockProbe, ByteMask, CommandHooks, ContOutcome, ElementSpec, FlowKind,
    InlineHooks, InlineOutcome, InlineProbe, LowerView, ProbeOutcome, SemanticHooks, SlotSpec,
};
use crate::text::CloserMask;
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    continue_containers_on_line, is_blank_range, scan_indent_at, strip_line_end, unpipe_cell,
    LinePos,
};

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
        open: open_flow,
        cont: Some(cont_flow),
    }),
    inline: None,
    semantic: SemanticHooks {
        lower: lower_flow,
        slots: &[],
        spell: None,
        command: None,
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
    inline: Some(InlineHooks {
        scan: scan_inline,
        pair: None,
    }),
    semantic: SemanticHooks {
        lower: lower_inline,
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
    let mut pos = probe.line_bounds.end;
    let mut close_found: Option<(usize, usize)> = None;
    while pos < doc_len {
        let next_end = probe.store.next_line_end(pos).min(doc_len);
        let next_line = Bounds::new(pos, next_end);
        let Some(lp) = continue_containers_on_line(probe.store, next_line, probe.containers) else {
            return ProbeOutcome::Miss(Miss::Refused { at: next_end });
        };
        let next_no_eol = strip_line_end(probe.store, next_line);
        let (c_indent, c_nb) = scan_indent_at(probe.store, next_no_eol, lp);
        if c_indent < TAB_SIZE
            && probe.store.byte_at(c_nb.pos) == Some(b'%')
            && probe.store.byte_at(c_nb.pos + 1) == Some(b'%')
            && is_blank_range(probe.store, c_nb.pos + 2, next_no_eol)
        {
            close_found = Some((pos, next_end));
            break;
        }
        if next_end <= pos {
            break;
        }
        pos = next_end;
    }

    let Some((close_line_start, close_line_end)) = close_found else {
        return ProbeOutcome::Miss(Miss::Exhausted { read_to: doc_len });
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
        MarkState::Paired,
        RuleId::COMMENT_FLOW,
    );
    if nb.pos + 2 < probe.line_bounds.end {
        probe.emit_leaf(
            Bounds::new(nb.pos + 2, probe.line_bounds.end),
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
            word_a: close_line_start as u32,
            word_b: 0,
            aux: NONE_LINK,
        },
        flow: FlowKind::RawLeaf {
            concrete: true,
            closer_mask: CloserMask::COMMENT_PERCENT,
        },
    }
}

fn cont_flow(probe: &mut BlockProbe<'_, '_>, mut state: ElemState) -> ContOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);

    if probe.line_bounds.start == state.word_a as usize {
        let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
        if indent < TAB_SIZE
            && probe.store.byte_at(nb.pos) == Some(b'%')
            && probe.store.byte_at(nb.pos + 1) == Some(b'%')
            && is_blank_range(probe.store, nb.pos + 2, line_no_eol)
        {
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

fn lower_flow(_view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    Kind::Comment {
        literal: String::new(),
    }
}

fn scan_inline(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let cur = probe.cursor;
    let pos = cur.pos();
    if cur.left() < 2 || cur.peek() != Some(b'%') || cur.peek_rel(1) != Some(b'%') {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 2).min(probe.host_bounds.end),
        });
    }
    let open_end = pos + 2;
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
    let raw = view.content_str();
    let mut out = String::with_capacity(raw.len());
    let mut first = true;
    for part in raw.split('\n') {
        let clean = part.strip_suffix('\r').unwrap_or(part);
        if first {
            out.push_str(&unpipe_cell(clean, view.in_table_cell));
            first = false;
        } else {
            out.push('\n');
            let trimmed = clean.trim_start_matches([' ', '\t']);
            out.push_str(&unpipe_cell(trimmed, view.in_table_cell));
        }
    }
    Kind::Comment { literal: out }
}
