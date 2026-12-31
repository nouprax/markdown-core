//! Isolated `L3` block quote (`> ...`) container element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{ElemState, Miss, Phase, RecTag, RuleId, NONE_LINK};
use crate::kernel::probe::{
    attach_attrs_to_node, BlockHooks, BlockPeerKind, BlockProbe, BlockSidecar, BuiltChild,
    ByteMask, CommandHooks, ContOutcome, ElementSpec, FlowKind, LowerView, ProbeOutcome,
    SemanticHooks, PREFIX_SPACE_LEAF,
};
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    consume_indent_cols, scan_indent_at, skip_spaces_tabs, strip_line_end, LinePos,
};

const fn peer_kind(_: ElemState) -> BlockPeerKind {
    BlockPeerKind::Plain { takes_anchor: true }
}

fn shell_of(_view: &LowerView<'_>, _state: ElemState, _sealed: bool) -> (Kind, u32, bool) {
    (
        Kind::Callout {
            variant: None,
            collapsed: None,
            title: None,
            content: Vec::new(),
        },
        0,
        true,
    )
}

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::BLOCK_QUOTE,
    name: "block_quote",
    phase: Phase::Container,
    feature: None,
    starts: ByteMask::of(b"\t >"),
    before: &[
        RuleId::LIST_ITEM,
        RuleId::FOOTNOTE_DEF,
        RuleId::DIRECTIVE_CONTAINER,
        RuleId::DEFINITION_BODY,
    ],
    after: &[],
    requires: &[],
    block: Some(BlockHooks {
        cont_prefix_bytes: ByteMask::of(b" \t>"),
        peer_kind,
        shell_of: Some(shell_of),
        retains_tail_blanks: true,
        ..BlockHooks::simple(open, Some(cont))
    }),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_block),
        command: Some(CommandHooks::PREFIX_ATOM),
        ..SemanticHooks::block(lower)
    },
};

#[allow(clippy::cast_possible_truncation)]
fn scan_quote_prefix(probe: &mut BlockProbe<'_, '_>) -> Result<usize, usize> {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let start_lp = LinePos::new(probe.cursor.pos(), probe.start_col, probe.virt_spaces);
    let (indent, non_blank) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent >= TAB_SIZE || probe.store.byte_at(non_blank.pos) != Some(b'>') {
        return Err(non_blank.pos);
    }
    let after_mark = LinePos::new(non_blank.pos + 1, non_blank.col + 1, 0);
    let (_, next_lp) =
        consume_indent_cols(probe.store, line_no_eol, after_mark, 0, 1).unwrap_or((0, after_mark));
    let depth = probe.containers.len() as u16;
    if start_lp.pos < non_blank.pos {
        probe.emit_leaf(
            Bounds::new(start_lp.pos, non_blank.pos),
            RecTag::SPACE,
            PREFIX_SPACE_LEAF,
            depth,
        );
    }
    probe.emit_leaf(
        Bounds::new(non_blank.pos, after_mark.pos),
        RecTag::PREFIX,
        0,
        depth,
    );
    if after_mark.pos < next_lp.pos {
        probe.emit_leaf(
            Bounds::new(after_mark.pos, next_lp.pos),
            RecTag::SPACE,
            PREFIX_SPACE_LEAF,
            depth,
        );
    }
    probe.set_out_spaces(next_lp.virt_spaces);
    Ok(next_lp.pos)
}

fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    match scan_quote_prefix(probe) {
        Ok(next_pos) => ProbeOutcome::Claim {
            next_pos,
            read_to: (next_pos + 1).min(probe.line_bounds.end),
            state: ElemState {
                rule: RuleId::BLOCK_QUOTE,
                flag: 0,
                word_a: 0,
                word_b: 0,
                aux: NONE_LINK,
            },
            flow: FlowKind::Container { indent_cols: 2 },
        },
        Err(at) => ProbeOutcome::Miss(Miss::Refused {
            at: (at + 1).min(probe.line_bounds.end),
        }),
    }
}

fn cont(probe: &mut BlockProbe<'_, '_>, state: ElemState) -> ContOutcome {
    match scan_quote_prefix(probe) {
        Ok(next_pos) => ContOutcome::Continue { next_pos, state },
        Err(at) => ContOutcome::End {
            read_to: (at + 1).min(probe.line_bounds.end),
        },
    }
}

fn lower_block(
    view: &LowerView<'_>,
    state: ElemState,
    children: Vec<BuiltChild>,
    block_anc: Option<String>,
    block_attrs: Attributes,
) -> BuiltChild {
    let raw_bounds = view.raw_bounds;
    let lead_start = view.lead_start;
    let doc_len = view.doc_len;

    let mut variant = None;
    let mut collapsed = None;
    let mut title = None;
    let mut head_anc = None;
    let mut head_attrs = Attributes::default();
    let mut body_children = Vec::with_capacity(children.len());

    for c in children {
        if let Some(BlockSidecar::ContainerHeader {
            variant: v,
            collapsed: col,
            title: t,
            anchor: anc,
            attrs: at,
        }) = c.sidecar
        {
            variant = v;
            collapsed = col;
            title = t;
            head_anc = anc;
            head_attrs = at;
        } else {
            body_children.push(c);
        }
    }

    let mut seq = view.assemble_blocks(&mut body_children, raw_bounds.end.min(doc_len), None);
    let content = core::mem::take(&mut seq.content);
    let mut quote_end = raw_bounds.end;
    if quote_end > lead_start && quote_end == doc_len {
        if quote_end >= 2
            && view.text.byte_at(quote_end - 2) == Some(b'\r')
            && view.text.byte_at(quote_end - 1) == Some(b'\n')
        {
            quote_end -= 2;
        } else if matches!(view.text.byte_at(quote_end - 1), Some(b'\n' | b'\r')) {
            quote_end -= 1;
        }
    }
    let last_hole_in_quote = view
        .holes
        .partition_end_le(raw_bounds.end)
        .checked_sub(1)
        .and_then(|idx| view.holes.get(idx))
        .filter(|h| h.start >= raw_bounds.start);
    if let Some(lh) = last_hole_in_quote {
        let lh_line_end = view.text.next_line_end(lh.start).min(doc_len);
        let lh_no_eol = strip_line_end(view.text, Bounds::new(lh.start, lh_line_end));
        let is_vacant_quote_tail = content.last().is_none_or(|n| n.span.end <= lh.start)
            && skip_spaces_tabs(view.text, lh.end, lh_no_eol) == lh_no_eol;
        if is_vacant_quote_tail && lh_line_end == raw_bounds.end {
            quote_end = lh_no_eol;
        }
    }
    if let Some(last_child) = content.last() {
        quote_end = quote_end.max(last_child.span.end);
    }

    let mut node = Node::new(
        Kind::Callout {
            variant,
            collapsed,
            title,
            content,
        },
        Bounds::new(lead_start, quote_end.max(lead_start)),
    );
    attach_attrs_to_node(&mut node, head_anc, head_attrs);
    attach_attrs_to_node(&mut node, block_anc, block_attrs);

    let mut built =
        BuiltChild::from_block_seq(RuleId::BLOCK_QUOTE, state, raw_bounds, node, &seq, false);
    built.accepts_tail_block_id = true;
    built
}

fn lower(_view: &LowerView<'_>, _state: ElemState, children: Vec<Node>) -> Kind {
    Kind::Callout {
        variant: None,
        collapsed: None,
        title: None,
        content: children,
    }
}
