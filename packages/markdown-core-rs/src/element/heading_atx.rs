//! Isolated `L3` ATX heading (`# ... ###### {attrs}`) element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{ElemState, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK};
use crate::kernel::probe::{
    attach_attrs_to_node, BlockHooks, BlockProbe, BuiltChild, ByteMask, CommandHooks, ElementSpec,
    FlowKind, LowerView, ProbeOutcome, SemanticHooks,
};
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    scan_indent_at, skip_spaces_tabs, strip_line_end, trim_end_spaces_tabs, LinePos,
};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::HEADING_ATX,
    name: "heading_atx",
    phase: Phase::FlowLeaf,
    feature: None,
    starts: ByteMask::of(b"\t #"),
    before: &[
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
    block: Some(BlockHooks::simple(open, None)),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_block),
        command: Some(CommandHooks::PREFIX_ATOM),
        ..SemanticHooks::block(lower)
    },
};

#[allow(clippy::cast_possible_truncation)]
fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent >= TAB_SIZE || probe.store.byte_at(nb.pos) != Some(b'#') {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 1).min(probe.line_bounds.end),
        });
    }

    let mut cur = probe.store.cursor_in(Bounds::new(nb.pos, line_no_eol));
    let mut level = 0usize;
    while cur.peek() == Some(b'#') && level <= 6 {
        level += 1;
        cur.step(1);
    }
    if !(1..=6).contains(&level) || !matches!(cur.peek(), None | Some(b' ' | b'\t')) {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (cur.pos() + 1).min(probe.line_bounds.end),
        });
    }
    let open_end = cur.pos();

    if from < nb.pos {
        probe.emit_leaf(
            Bounds::new(from, nb.pos),
            RecTag::SPACE,
            0,
            RuleId::HEADING_ATX.0,
        );
    }

    let after_open = skip_spaces_tabs(probe.store, open_end, line_no_eol);
    let peeled = probe.peel_tail_inline_attrs(after_open, line_no_eol, true);
    let mut text_end = peeled.as_ref().map_or_else(
        || trim_end_spaces_tabs(probe.store, after_open, line_no_eol),
        |(te, _)| *te,
    );

    let pre_close_end = text_end;
    let mut close_hash_start = text_end;
    while close_hash_start > after_open && probe.store.byte_at(close_hash_start - 1) == Some(b'#') {
        close_hash_start -= 1;
    }
    let mut close_seq: Option<Bounds> = None;
    if close_hash_start < text_end {
        if close_hash_start == after_open {
            close_seq = Some(Bounds::new(close_hash_start, pre_close_end));
            text_end = after_open;
        } else if matches!(
            probe.store.byte_at(close_hash_start - 1),
            Some(b' ' | b'\t')
        ) {
            close_seq = Some(Bounds::new(close_hash_start, pre_close_end));
            text_end = trim_end_spaces_tabs(probe.store, after_open, close_hash_start);
        }
    }

    probe.emit_delimiter(
        Bounds::new(nb.pos, open_end),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::HEADING_ATX,
    );
    if after_open < text_end {
        probe.emit_host(Bounds::new(after_open, text_end), 0, false);
    }
    if let Some(cs) = close_seq {
        probe.emit_delimiter(cs, MarkRole::Close, MarkState::Paired, RuleId::HEADING_ATX);
    }
    if let Some((_, attr_sink)) = peeled {
        probe.emit_claim_sink(attr_sink, false);
    }

    ProbeOutcome::Claim {
        next_pos: line_no_eol,
        read_to: probe.line_bounds.end,
        state: ElemState {
            rule: RuleId::HEADING_ATX,
            flag: level as u16,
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
    children: Vec<BuiltChild>,
    block_anc: Option<String>,
    block_attrs: Attributes,
) -> BuiltChild {
    let content = view.assemble_inlines(children, true);
    let level = u8::try_from(state.flag).unwrap_or(1).clamp(1, 6);
    let span = view.leaf_span(view.lead_start, view.raw_bounds.end);
    let mut node = Node::new(Kind::Heading { level, content }, span);
    attach_attrs_to_node(&mut node, block_anc, block_attrs);
    BuiltChild::block_node(RuleId::HEADING_ATX, state, view.raw_bounds, node)
}

#[allow(clippy::cast_possible_truncation)]
fn lower(_view: &LowerView<'_>, state: ElemState, children: Vec<Node>) -> Kind {
    Kind::Heading {
        level: (state.flag as u8).clamp(1, 6),
        content: children,
    }
}
