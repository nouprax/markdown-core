//! Isolated `L3` definition term (`Term` followed by `: Body`) element.

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{ElemState, Feature, Miss, Phase, RecTag, RuleId, NONE_LINK};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, ByteMask, ElementSpec, FlowKind, LowerView, ProbeOutcome, SemanticHooks,
};
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    continue_containers_on_line, is_blank_range, scan_indent_at, scan_reference_def,
    strip_line_end, LinePos,
};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::DEFINITION_TERM,
    name: "definition_term",
    phase: Phase::FlowLeaf,
    feature: Some(Feature::DefinitionLists),
    starts: ByteMask::ALL,
    before: &[RuleId::TABLE, RuleId::PARAGRAPH],
    after: &[],
    requires: &[RuleId::DEFINITION_BODY],
    block: Some(BlockHooks { open, cont: None }),
    inline: None,
    semantic: SemanticHooks {
        lower,
        slots: &[],
        spell: None,
        command: None,
    },
};

fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let from = probe.cursor.pos();
    if probe.prose_open
        || probe.indent_cols >= TAB_SIZE
        || (!probe.blank_before
            && probe.has_feature(Feature::Tables)
            && probe
                .prior_peer
                .is_some_and(|peer| peer.rule == RuleId::TABLE))
    {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (from + 4).min(probe.line_bounds.end),
        });
    }

    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);
    let (_, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if nb.pos >= line_no_eol {
        return ProbeOutcome::Miss(Miss::Refused { at: line_no_eol });
    }

    // A `: ` body marker itself is not a term, and a valid single-line `[ref]: url` is not a term.
    if probe.store.byte_at(nb.pos) == Some(b':')
        && (nb.pos + 1 >= line_no_eol
            || matches!(probe.store.byte_at(nb.pos + 1), Some(b' ' | b'\t')))
    {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 2).min(probe.line_bounds.end),
        });
    }
    if probe.store.byte_at(nb.pos) == Some(b'[')
        && scan_reference_def(
            probe.store,
            Bounds::new(nb.pos, line_no_eol),
            &[],
            probe.has_feature(Feature::Attributes),
        )
        .is_ok()
    {
        return ProbeOutcome::Miss(Miss::Refused { at: line_no_eol });
    }

    // Lookahead 1 or 2 lines (allowing at most 1 blank line) under the exact same active containers
    // for `< 4` cols indent + `:` + (`' ' | '\t' | EOL | EOF`).
    let doc_len = probe.store.len_bytes();
    let mut pos = probe.line_bounds.end;
    let mut blanks = 0usize;
    let mut found_body_at: Option<usize> = None;

    while pos < doc_len && blanks <= 1 {
        let next_end = probe.store.next_line_end(pos).min(doc_len);
        let next_line = Bounds::new(pos, next_end);
        let Some(lp) = continue_containers_on_line(probe.store, next_line, probe.containers) else {
            return ProbeOutcome::Miss(Miss::Refused { at: next_end });
        };
        let next_no_eol = strip_line_end(probe.store, next_line);
        if is_blank_range(probe.store, lp.pos, next_no_eol) {
            blanks += 1;
            if next_end <= pos {
                break;
            }
            pos = next_end;
            continue;
        }
        let (ind, c_nb) = scan_indent_at(probe.store, next_no_eol, lp);
        if ind < TAB_SIZE
            && probe.store.byte_at(c_nb.pos) == Some(b':')
            && (c_nb.pos + 1 >= next_no_eol
                || matches!(probe.store.byte_at(c_nb.pos + 1), Some(b' ' | b'\t')))
        {
            found_body_at = Some(next_end);
        }
        break;
    }

    let Some(read_to) = found_body_at else {
        let miss = if pos >= doc_len {
            Miss::Exhausted { read_to: doc_len }
        } else {
            Miss::Refused {
                at: (pos + 4).min(doc_len),
            }
        };
        return ProbeOutcome::Miss(miss);
    };

    if from < nb.pos {
        probe.emit_leaf(
            Bounds::new(from, nb.pos),
            RecTag::SPACE,
            0,
            RuleId::DEFINITION_TERM.0,
        );
    }
    if nb.pos < line_no_eol {
        probe.emit_host(Bounds::new(nb.pos, line_no_eol), 0, false);
    }

    ProbeOutcome::Claim {
        next_pos: line_no_eol,
        read_to,
        state: ElemState {
            rule: RuleId::DEFINITION_TERM,
            flag: 0,
            word_a: 0,
            word_b: 0,
            aux: NONE_LINK,
        },
        flow: FlowKind::OneLine,
    }
}

fn lower(_view: &LowerView<'_>, _state: ElemState, children: Vec<Node>) -> Kind {
    // If no `DEFINITION_BODY` followed (e.g. an intermediate container pierced), falls back to `Paragraph`.
    Kind::Paragraph { content: children }
}
