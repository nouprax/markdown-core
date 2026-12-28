//! Isolated `L3` definition body (`: ...`) container element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{
    ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::probe::{
    BlockHooks, BlockPeerKind, BlockProbe, BuiltChild, ByteMask, ContOutcome, ElemRole,
    ElementSpec, FlowKind, LowerView, ProbeOutcome, SemanticHooks,
};
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    consume_indent_cols, is_blank_range, scan_indent_at, skip_spaces_tabs, strip_line_end, LinePos,
};

const fn peer_kind(_: ElemState) -> BlockPeerKind {
    BlockPeerKind::DefBody
}

fn wrap_shell(_state: ElemState, _tight: bool) -> Kind {
    Kind::DefinitionList {
        definitions: Vec::new(),
    }
}

fn shell_of(_view: &LowerView<'_>, state: ElemState, _sealed: bool) -> (Kind, u32, bool) {
    (
        Kind::Definition {
            term: Vec::new(),
            bodies: Vec::new(),
            compact: state.flag == 0,
        },
        1,
        true,
    )
}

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
        peer_kind,
        wrap_shell: Some(wrap_shell),
        shell_of: Some(shell_of),
        can_interrupt_prose: false,
        excludes_tail_blanks: true,
        ..BlockHooks::simple(open, Some(cont))
    }),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_block),
        ..SemanticHooks::block(lower)
    },
};

#[allow(clippy::cast_possible_truncation)]
fn emit_body_open_prefix(
    probe: &mut BlockProbe<'_, '_>,
    from: usize,
    colon_pos: usize,
    next_pos: usize,
) {
    if from < colon_pos {
        probe.emit_leaf(
            Bounds::new(from, colon_pos),
            RecTag::SPACE,
            0,
            RuleId::DEFINITION_BODY.0,
        );
    }
    probe.emit_delimiter(
        Bounds::new(colon_pos, colon_pos + 1),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::DEFINITION_BODY,
    );
    if colon_pos + 1 < next_pos {
        probe.emit_leaf(
            Bounds::new(colon_pos + 1, next_pos),
            RecTag::SPACE,
            0,
            RuleId::DEFINITION_BODY.0,
        );
    }
}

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
        emit_body_open_prefix(probe, start_lp.pos, nb.pos, line_no_eol);
        return ProbeOutcome::Claim {
            next_pos: line_no_eol,
            read_to: probe.line_bounds.end,
            state: ElemState {
                rule: RuleId::DEFINITION_BODY,
                flag: u16::from(probe.blank_before),
                word_a: prefix_cols as u32,
                word_b: 0,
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
    emit_body_open_prefix(probe, start_lp.pos, nb.pos, content_lp.pos);

    ProbeOutcome::Claim {
        next_pos: content_lp.pos,
        read_to: (content_lp.pos + 1).min(probe.line_bounds.end),
        state: ElemState {
            rule: RuleId::DEFINITION_BODY,
            flag: u16::from(probe.blank_before),
            word_a: prefix_cols as u32,
            word_b: 0,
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

fn lower_block(
    view: &LowerView<'_>,
    state: ElemState,
    mut children: Vec<BuiltChild>,
    _block_anc: Option<String>,
    _block_attrs: Attributes,
) -> BuiltChild {
    let raw_bounds = view.raw_bounds;
    let lead_start = view.lead_start;
    let doc_len = view.doc_len;

    let mut popped_blank_end: Option<usize> = None;
    while children
        .last()
        .is_some_and(|c| c.role == ElemRole::BlankLine)
    {
        if let Some(popped) = children.pop() {
            if popped_blank_end.is_none() {
                popped_blank_end = Some(strip_line_end(view.text, popped.raw_bounds));
            }
        }
    }
    if popped_blank_end.is_none() {
        popped_blank_end = children.last().and_then(|c| c.tail_blank_end);
    }

    let open_line_end = view.text.next_line_end(raw_bounds.start).min(doc_len);
    let open_no_eol = strip_line_end(view.text, Bounds::new(raw_bounds.start, open_line_end));
    let colon_at = skip_spaces_tabs(view.text, raw_bounds.start, open_no_eol);
    let after_colon_ws = if view.text.byte_at(colon_at) == Some(b':') {
        skip_spaces_tabs(view.text, colon_at + 1, open_no_eol)
    } else {
        colon_at
    };

    // `view.assemble_blocks` automatically clamps the rightmost spine using `excludes_tail_blanks: true`.
    let mut seq = view.assemble_blocks(&mut children, raw_bounds.end.min(doc_len), None);
    let content = core::mem::take(&mut seq.content);
    let body_end = content
        .last()
        .map_or(after_colon_ws, |n| n.span.end.max(after_colon_ws));
    let holder = Node::new(
        Kind::Definition {
            term: Vec::new(),
            bodies: vec![content],
            compact: state.flag == 0,
        },
        Bounds::new(lead_start, body_end.max(lead_start)),
    );
    let mut built = BuiltChild::from_block_seq(
        RuleId::DEFINITION_BODY,
        state,
        raw_bounds,
        holder,
        &seq,
        false,
    );
    built.untrimmed_content_end = seq.last_untrimmed_end.or(Some(after_colon_ws));
    built.def_body_lead_end = Some(body_end);
    built.has_tail_blank = popped_blank_end.is_some();
    built.tail_blank_end = popped_blank_end;
    built
}

fn lower(_view: &LowerView<'_>, state: ElemState, children: Vec<Node>) -> Kind {
    Kind::Definition {
        term: Vec::new(),
        bodies: vec![children],
        compact: state.flag == 0,
    }
}
