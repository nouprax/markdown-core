//! Isolated `L3` thematic break (`***`, `---`, `___`) element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{ElemState, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, BuiltChild, ByteMask, CommandHooks, ElementSpec, FlowKind, LowerView,
    ProbeOutcome, SemanticHooks,
};
use crate::text::TextStore;
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{scan_indent_at, strip_line_end, LinePos};

const fn canonical_tile_state(state: ElemState) -> ElemState {
    ElemState { flag: 0, ..state }
}

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::THEMATIC_BREAK,
    name: "thematic_break",
    phase: Phase::FlowLeaf,
    feature: None,
    starts: ByteMask::of(b"\t *_-"),
    before: &[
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
        canonical_tile_state,
        preempts_container: true,
        absorbs_tail_blank: true,
        ..BlockHooks::simple(open, None)
    }),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_block),
        command: Some(CommandHooks::PREFIX_ATOM),
        ..SemanticHooks::block(lower)
    },
};

fn is_thematic_break_line(
    store: &TextStore,
    start: usize,
    line_end_no_eol: usize,
) -> Result<(u8, usize), (u8, usize)> {
    let mut cur = store.cursor_in(Bounds::new(start, line_end_no_eol));
    let Some(marker) = cur.peek() else {
        return Err((0, start));
    };
    if !matches!(marker, b'*' | b'-' | b'_') {
        return Err((0, start));
    }
    let mut count = 0usize;
    while let Some(b) = cur.peek() {
        if b == marker {
            count += 1;
            cur.step(1);
        } else if matches!(b, b' ' | b'\t') {
            cur.step(1);
        } else {
            return Err((marker, cur.pos()));
        }
    }
    if count >= 3 {
        Ok((marker, count))
    } else {
        Err((marker, line_end_no_eol))
    }
}

fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent >= TAB_SIZE {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 1).min(probe.line_bounds.end),
        });
    }
    if let Some(first_b) = probe.store.byte_at(nb.pos) {
        if matches!(first_b, b'*' | b'-' | b'_')
            && probe.is_span_refused(RuleId::THEMATIC_BREAK, first_b, nb.pos, line_no_eol)
        {
            return ProbeOutcome::Miss(Miss::Refused { at: line_no_eol });
        }
    }
    let (marker, _) = match is_thematic_break_line(probe.store, nb.pos, line_no_eol) {
        Ok(hit) => hit,
        Err((failed_marker, fail_pos)) => {
            if failed_marker != 0 {
                probe.mark_span_refused(
                    RuleId::THEMATIC_BREAK,
                    failed_marker,
                    nb.pos,
                    fail_pos,
                    line_no_eol,
                );
            }
            return ProbeOutcome::Miss(Miss::Refused { at: line_no_eol });
        }
    };
    if from < nb.pos {
        probe.emit_leaf(
            Bounds::new(from, nb.pos),
            RecTag::SPACE,
            0,
            RuleId::THEMATIC_BREAK.0,
        );
    }
    let mut cur = probe.store.cursor_in(Bounds::new(nb.pos, line_no_eol));
    while let Some(b) = cur.peek() {
        let run_start = cur.pos();
        if b == marker {
            while cur.peek() == Some(marker) {
                cur.step(1);
            }
            probe.emit_delimiter(
                Bounds::new(run_start, cur.pos()),
                MarkRole::Open,
                MarkState::Paired,
                RuleId::THEMATIC_BREAK,
            );
        } else {
            while matches!(cur.peek(), Some(b' ' | b'\t')) {
                cur.step(1);
            }
            probe.emit_leaf(
                Bounds::new(run_start, cur.pos()),
                RecTag::SPACE,
                0,
                RuleId::THEMATIC_BREAK.0,
            );
        }
    }

    ProbeOutcome::Claim {
        next_pos: line_no_eol,
        read_to: probe.line_bounds.end,
        state: ElemState {
            rule: RuleId::THEMATIC_BREAK,
            flag: u16::from(marker),
            word_a: 0,
            word_b: 0,
            aux: NONE_LINK,
        },
        flow: FlowKind::OneLine,
    }
}

fn lower_block(
    view: &LowerView<'_>,
    state: ElemState,
    _children: Vec<BuiltChild>,
    _block_anc: Option<String>,
    _block_attrs: Attributes,
) -> BuiltChild {
    let span = view.leaf_span(view.lead_start, view.raw_bounds.end);
    let node = Node::new(Kind::ThematicBreak, span);
    let mut built = BuiltChild::block_node(RuleId::THEMATIC_BREAK, state, view.raw_bounds, node);
    built.absorbs_tail_blank = true;
    built
}

fn lower(_view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    Kind::ThematicBreak
}
