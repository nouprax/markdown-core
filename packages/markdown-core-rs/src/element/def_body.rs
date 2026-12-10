//! Isolated `L3` definition body (`: ...`) container element.

use crate::ast::{Kind, Node};
use crate::contract::{ElemState, Feature, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, ByteMask, ContOutcome, ElementSpec, FlowKind, LowerView, ProbeOutcome,
    SemanticHooks,
};
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    consume_indent_cols, is_blank_range, scan_indent_at, strip_line_end, LinePos,
};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::DEFINITION_BODY,
    name: "definition_body",
    phase: Phase::Container,
    feature: Some(Feature::DefinitionLists),
    starts: ByteMask::of(b"\t :"),
    before: &[],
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
        command: None,
    },
};

#[allow(clippy::cast_possible_truncation)]
fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let can_open = match probe.uncontinued_container {
        None => probe
            .prior_peer
            .is_some_and(|peer| peer.rule == RuleId::DEFINITION_TERM),
        Some(uncont) => uncont.rule == RuleId::DEFINITION_BODY,
    };
    if !can_open {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (probe.cursor.pos() + 1).min(probe.line_bounds.end),
        });
    }

    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let start_lp = LinePos::new(probe.cursor.pos(), probe.start_col, probe.virt_spaces);
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent >= TAB_SIZE || probe.store.byte_at(nb.pos) != Some(b':') {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 1).min(probe.line_bounds.end),
        });
    }

    let after_colon = LinePos::new(nb.pos + 1, nb.col + 1, 0);
    if after_colon.pos < line_no_eol
        && !matches!(probe.store.byte_at(after_colon.pos), Some(b' ' | b'\t'))
    {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (after_colon.pos + 1).min(probe.line_bounds.end),
        });
    }

    if is_blank_range(probe.store, after_colon.pos, line_no_eol) {
        let prefix_cols = (after_colon.col - probe.start_col) + 1;
        probe.set_out_spaces(0);
        return ProbeOutcome::Claim {
            next_pos: after_colon.pos,
            read_to: probe.line_bounds.end,
            state: ElemState {
                rule: RuleId::DEFINITION_BODY,
                flag: u16::from(probe.blank_before),
                word_a: prefix_cols as u32,
                word_b: after_colon.pos as u32,
                aux: NONE_LINK,
            },
            flow: FlowKind::Container {
                indent_cols: prefix_cols as u16,
            },
        };
    }

    let (ws_cols, _) = scan_indent_at(probe.store, line_no_eol, after_colon);
    let take_cols = if ws_cols > TAB_SIZE { 1 } else { ws_cols };
    let Some((_, content_lp)) =
        consume_indent_cols(probe.store, line_no_eol, after_colon, take_cols, take_cols)
    else {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (after_colon.pos + 1).min(probe.line_bounds.end),
        });
    };
    let prefix_cols = (after_colon.col - probe.start_col) + take_cols;
    probe.set_out_spaces(content_lp.virt_spaces);

    ProbeOutcome::Claim {
        next_pos: content_lp.pos,
        read_to: (content_lp.pos + 1).min(probe.line_bounds.end),
        state: ElemState {
            rule: RuleId::DEFINITION_BODY,
            flag: u16::from(probe.blank_before),
            word_a: prefix_cols as u32,
            word_b: content_lp.pos as u32,
            aux: NONE_LINK,
        },
        flow: FlowKind::Container {
            indent_cols: prefix_cols as u16,
        },
    }
}

fn cont(probe: &mut BlockProbe<'_, '_>, state: ElemState) -> ContOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let start_lp = LinePos::new(probe.cursor.pos(), probe.start_col, probe.virt_spaces);
    let need = state.word_a as usize;

    if is_blank_range(probe.store, start_lp.pos, line_no_eol) {
        let (_, next_lp) = consume_indent_cols(probe.store, line_no_eol, start_lp, 0, need)
            .unwrap_or((0, start_lp));
        probe.set_out_spaces(next_lp.virt_spaces);
        return ContOutcome::Continue {
            next_pos: next_lp.pos,
            state,
        };
    }

    if let Some((_, next_lp)) = consume_indent_cols(probe.store, line_no_eol, start_lp, need, need)
    {
        probe.set_out_spaces(next_lp.virt_spaces);
        ContOutcome::Continue {
            next_pos: next_lp.pos,
            state,
        }
    } else {
        ContOutcome::End {
            read_to: probe.line_bounds.end,
        }
    }
}

fn lower(_view: &LowerView<'_>, state: ElemState, children: Vec<Node>) -> Kind {
    Kind::Definition {
        term: Vec::new(),
        bodies: vec![children],
        compact: state.flag == 0,
    }
}
