//! Isolated `L3` standalone block identifier (`#id#`) element.

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, ByteMask, ElementSpec, FlowKind, LowerView, ProbeOutcome, SemanticHooks,
};
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    continue_containers_on_line, is_blank_range, scan_block_id_token, scan_indent_at,
    strip_line_end, LinePos,
};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::BLOCK_IDENTIFIER,
    name: "block_identifier",
    phase: Phase::FlowLeaf,
    feature: Some(Feature::BlockIdentifiers),
    starts: ByteMask::of(b"\t #"),
    before: &[RuleId::DEFINITION_TERM, RuleId::TABLE, RuleId::PARAGRAPH],
    after: &[],
    requires: &[],
    block: Some(BlockHooks { open, cont: None }),
    inline: None,
    semantic: SemanticHooks {
        lower,
        slots: &[],
        spell: None,
        command: None,
    },
};

fn is_near_def_body(probe: &BlockProbe<'_, '_>) -> bool {
    if !probe.has_feature(Feature::DefinitionLists) {
        return false;
    }
    let doc_len = probe.store.len_bytes();
    let mut pos = probe.line_bounds.end;
    let mut blanks = 0usize;
    while pos < doc_len && blanks <= 1 {
        let next_end = probe.store.next_line_end(pos).min(doc_len);
        let next_line = Bounds::new(pos, next_end);
        let Some(lp) = continue_containers_on_line(probe.store, next_line, probe.containers) else {
            return false;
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
        let (ind, nb) = scan_indent_at(probe.store, next_no_eol, lp);
        return ind < TAB_SIZE
            && probe.store.byte_at(nb.pos) == Some(b':')
            && (nb.pos + 1 >= next_no_eol
                || matches!(probe.store.byte_at(nb.pos + 1), Some(b' ' | b'\t')));
    }
    false
}

#[allow(clippy::cast_possible_truncation)]
fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let from = probe.cursor.pos();
    if probe.prose_open
        || (!probe.blank_before
            && probe.has_feature(Feature::Tables)
            && probe
                .prior_peer
                .is_some_and(|peer| peer.rule == RuleId::TABLE))
    {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (from + 1).min(probe.line_bounds.end),
        });
    }

    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent >= TAB_SIZE {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 1).min(probe.line_bounds.end),
        });
    }
    let Some((token_bounds, id_val)) = scan_block_id_token(probe.store, nb.pos, line_no_eol) else {
        return ProbeOutcome::Miss(Miss::Refused { at: line_no_eol });
    };

    if is_near_def_body(probe) {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (probe.line_bounds.end + 4).min(probe.store.len_bytes()),
        });
    }

    // Must be followed either by document EOF OR by a blank line in the exact same containers!
    let doc_len = probe.store.len_bytes();
    let read_to = if probe.line_bounds.end >= doc_len {
        doc_len
    } else {
        let next_end = probe
            .store
            .next_line_end(probe.line_bounds.end)
            .min(doc_len);
        let next_line = Bounds::new(probe.line_bounds.end, next_end);
        let Some(lp) = continue_containers_on_line(probe.store, next_line, probe.containers) else {
            return ProbeOutcome::Miss(Miss::Refused { at: next_end });
        };
        let next_no_eol = strip_line_end(probe.store, next_line);
        if !is_blank_range(probe.store, lp.pos, next_no_eol) {
            return ProbeOutcome::Miss(Miss::Refused { at: next_end });
        }
        next_end
    };

    let id_slot = probe.push_text(id_val);
    if from < token_bounds.start {
        probe.emit_leaf(
            Bounds::new(from, token_bounds.start),
            RecTag::SPACE,
            0,
            RuleId::BLOCK_IDENTIFIER.0,
        );
    }
    probe.emit_delimiter(
        Bounds::new(token_bounds.start, token_bounds.start + 1),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::BLOCK_IDENTIFIER,
    );
    probe.emit_leaf(
        Bounds::new(token_bounds.start + 1, token_bounds.end - 1),
        RecTag::CONTENT,
        0,
        RuleId::BLOCK_IDENTIFIER.0,
    );
    probe.emit_delimiter(
        Bounds::new(token_bounds.end - 1, token_bounds.end),
        MarkRole::Close,
        MarkState::Paired,
        RuleId::BLOCK_IDENTIFIER,
    );

    let flag = 2u16 | (u16::from(probe.blank_before) << 2);
    ProbeOutcome::Claim {
        next_pos: line_no_eol,
        read_to,
        state: ElemState {
            rule: RuleId::BLOCK_IDENTIFIER,
            flag,
            word_a: token_bounds.start as u32,
            word_b: token_bounds.end as u32,
            aux: id_slot,
        },
        flow: FlowKind::OneLine,
    }
}

fn lower(view: &LowerView<'_>, state: ElemState, _children: Vec<Node>) -> Kind {
    let id = view.aux_text(state.aux).unwrap_or("");
    let tok_start = (state.word_a as usize).max(view.bounds.start);
    let tok_end = (state.word_b as usize).max(tok_start).min(view.bounds.end);
    Kind::Paragraph {
        content: vec![Node::new(
            Kind::Text {
                literal: format!("#{id}#"),
            },
            Bounds::new(tok_start, tok_end),
        )],
    }
}
