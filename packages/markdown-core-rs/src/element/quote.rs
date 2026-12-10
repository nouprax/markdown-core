//! Isolated `L3` block quote (`> ...`) container element.

use crate::ast::{Kind, Node};
use crate::contract::{ElemState, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, ByteMask, CommandHooks, ContOutcome, ElementSpec, FlowKind, LowerView,
    ProbeOutcome, SemanticHooks,
};
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{consume_indent_cols, scan_indent_at, strip_line_end, LinePos};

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
        open,
        cont: Some(cont),
    }),
    inline: None,
    semantic: SemanticHooks {
        lower,
        slots: &[],
        spell: None,
        command: Some(CommandHooks::PREFIX_ATOM),
    },
};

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

fn lower(_view: &LowerView<'_>, _state: ElemState, children: Vec<Node>) -> Kind {
    Kind::Callout {
        variant: None,
        collapsed: None,
        title: None,
        content: children,
    }
}
