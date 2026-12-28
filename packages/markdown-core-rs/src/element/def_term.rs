//! Isolated `L3` definition term (`Term` followed by `: Body`) element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{ElemState, Feature, Miss, Phase, RecTag, RuleId, NONE_LINK};
use crate::kernel::probe::{
    attach_attrs_to_node, BlockGroupEnv, BlockHooks, BlockPeerKind, BlockProbe, BlockSeqState,
    BuiltChild, ByteMask, ElemRole, ElementSpec, FlowKind, LowerView, ProbeOutcome, SemanticHooks,
    SliceResume, SliceStepOut,
};
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    is_blank_range, scan_indent_at, strip_line_end, trim_end_spaces_tabs, LinePos,
};

const fn peer_kind(_: ElemState) -> BlockPeerKind {
    BlockPeerKind::DefTerm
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
    id: RuleId::DEFINITION_TERM,
    name: "definition_term",
    phase: Phase::FlowLeaf,
    feature: Some(Feature::DefinitionLists),
    starts: ByteMask::ALL,
    before: &[RuleId::TABLE, RuleId::PARAGRAPH],
    after: &[],
    requires: &[RuleId::DEFINITION_BODY],
    block: Some(BlockHooks {
        step_slice: Some(step_slice),
        peer_kind,
        wrap_shell: Some(wrap_shell),
        shell_of: Some(shell_of),
        can_interrupt_prose: false,
        ..BlockHooks::simple(open, None)
    }),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_block),
        group_blocks: Some(group_blocks),
        ..SemanticHooks::block(lower)
    },
};

fn find_body_after_line(probe: &BlockProbe<'_, '_>) -> Result<(usize, usize), Miss> {
    let doc_len = probe.store.len_bytes();
    let mut pos = probe.line_bounds.end;
    let mut blanks = 0usize;

    while pos < doc_len && blanks <= 1 {
        let next_end = probe.store.next_line_end(pos).min(doc_len);
        let next_line = Bounds::new(pos, next_end);
        let Some(lp) = probe.continue_containers_on_line(next_line, probe.containers) else {
            return Err(Miss::Refused { at: next_end });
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
            return Ok((next_end, blanks));
        }
        break;
    }

    if pos >= doc_len {
        Err(Miss::Exhausted { read_to: doc_len })
    } else {
        Err(Miss::Refused {
            at: (pos + 4).min(doc_len),
        })
    }
}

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

    // A `: ` body marker itself is not a term, and an active single-line `ContentDef` (`[ref]: url`) is not a term.
    if probe.store.byte_at(nb.pos) == Some(b':')
        && (nb.pos + 1 >= line_no_eol
            || matches!(probe.store.byte_at(nb.pos + 1), Some(b' ' | b'\t')))
    {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 2).min(probe.line_bounds.end),
        });
    }
    if probe.matches_content_def(Bounds::new(nb.pos, line_no_eol)) {
        return ProbeOutcome::Miss(Miss::Refused { at: line_no_eol });
    }

    let (read_to, blanks) = match find_body_after_line(probe) {
        Ok(pair) => pair,
        Err(miss) => return ProbeOutcome::Miss(miss),
    };

    if from < nb.pos {
        probe.emit_leaf(
            Bounds::new(from, nb.pos),
            RecTag::SPACE,
            0,
            RuleId::DEFINITION_TERM.0,
        );
    }

    let state = ElemState {
        rule: RuleId::DEFINITION_TERM,
        flag: u16::from(blanks > 0),
        word_a: 0,
        word_b: 0,
        aux: NONE_LINK,
    };

    if let Some(cut_at) = probe.pick_slice_cut(nb.pos, line_no_eol, false, RuleId::DEFINITION_TERM)
    {
        probe.emit_linked_host(Bounds::new(nb.pos, cut_at), 0, None, (false, true));
        return ProbeOutcome::ClaimSlice {
            cut_at,
            read_to: cut_at,
            state,
            flow: FlowKind::OneLine,
            resume: SliceResume::inline(state),
            leaf_kept: Some((state, FlowKind::OneLine)),
            enter_folded: None,
            closed_cells: 0,
            row_fresh: false,
        };
    }

    let trimmed_end = trim_end_spaces_tabs(probe.store, nb.pos, line_no_eol);
    if nb.pos < trimmed_end {
        probe.emit_host(Bounds::new(nb.pos, trimmed_end), 0, None);
    }
    if trimmed_end < line_no_eol {
        probe.emit_leaf(
            Bounds::new(trimmed_end, line_no_eol),
            RecTag::SPACE,
            0,
            RuleId::DEFINITION_TERM.0,
        );
    }

    ProbeOutcome::Claim {
        next_pos: line_no_eol,
        read_to,
        state,
        flow: FlowKind::OneLine,
    }
}

fn step_slice(probe: &mut BlockProbe<'_, '_>, resume: SliceResume) -> SliceStepOut {
    let mut state = resume.state.unwrap_or(ElemState {
        rule: RuleId::DEFINITION_TERM,
        ..ElemState::default()
    });
    let from = probe.cursor.pos();
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    if let Some(cut_at) = probe.pick_slice_cut(from, line_no_eol, false, RuleId::DEFINITION_TERM) {
        probe.emit_linked_host(Bounds::new(from, cut_at), 0, None, (true, true));
        return SliceStepOut {
            slice_end: cut_at,
            read_to: cut_at,
            resume: SliceResume::inline(state),
            leaf_after: Some((state, FlowKind::OneLine)),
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

    let (body_read_to, blanks) =
        find_body_after_line(probe).unwrap_or((probe.line_bounds.end, usize::from(state.flag)));
    let folded_flag = u16::from(blanks > 0);
    let state_altered = state.flag != folded_flag;
    state.flag = folded_flag;

    let trimmed_end = trim_end_spaces_tabs(probe.store, from, line_no_eol);
    probe.emit_linked_host(
        Bounds::new(from, trimmed_end.max(from)),
        0,
        None,
        (true, false),
    );
    if trimmed_end < line_no_eol {
        probe.emit_leaf(
            Bounds::new(trimmed_end, line_no_eol),
            RecTag::SPACE,
            0,
            RuleId::DEFINITION_TERM.0,
        );
    }

    SliceStepOut {
        slice_end: probe.line_bounds.end,
        read_to: body_read_to,
        resume: SliceResume::LINE_START,
        leaf_after: None,
        enter_frame: None,
        exit_frame: Some((line_no_eol, state, state_altered)),
        exit_sub_frame: None,
        record_peer: Some(state),
        is_header: false,
        check_prose_after: false,
        closed_cells: 0,
        row_fresh: false,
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
    let span = view.leaf_span(view.lead_start, view.raw_bounds.end);
    let mut node = Node::new(Kind::Paragraph { content }, span);
    attach_attrs_to_node(&mut node, block_anc, block_attrs);
    BuiltChild::block_node(RuleId::DEFINITION_TERM, state, view.raw_bounds, node)
}

fn group_blocks(
    _env: &BlockGroupEnv<'_>,
    children: &mut [BuiltChild],
    idx: usize,
    state: &mut BlockSeqState<'_>,
) -> Option<usize> {
    if children[idx].rule != RuleId::DEFINITION_TERM {
        return None;
    }

    let mut definitions: Vec<Node> = Vec::new();
    let mut scan = idx;
    while scan < children.len() && children[scan].rule == RuleId::DEFINITION_TERM {
        let term_idx = scan;
        let mut probe_b = term_idx + 1;
        let mut compact = true;
        while probe_b < children.len() && children[probe_b].role == ElemRole::BlankLine {
            compact = false;
            probe_b += 1;
        }
        if probe_b >= children.len() || children[probe_b].rule != RuleId::DEFINITION_BODY {
            break;
        }
        let (term_start, mut def_end, term_inlines) =
            if let Some(mut term_node) = children[term_idx].node.take() {
                let ts = term_node.start();
                let te = term_node.end();
                let ti = match &mut term_node.kind {
                    Kind::Paragraph { content } => core::mem::take(content),
                    _ => Vec::new(),
                };
                (ts, te, ti)
            } else {
                (
                    children[term_idx].raw_bounds.start,
                    children[term_idx].raw_bounds.end,
                    Vec::new(),
                )
            };
        let mut bodies: Vec<Vec<Node>> = Vec::new();
        while probe_b < children.len() {
            if children[probe_b].role == ElemRole::BlankLine {
                let mut after_blanks = probe_b;
                while after_blanks < children.len()
                    && children[after_blanks].role == ElemRole::BlankLine
                {
                    after_blanks += 1;
                }
                if after_blanks < children.len()
                    && children[after_blanks].rule == RuleId::DEFINITION_BODY
                {
                    probe_b = after_blanks;
                } else {
                    break;
                }
            }
            if children[probe_b].rule != RuleId::DEFINITION_BODY {
                break;
            }
            let body_blocks = if let Some(mut body_node) = children[probe_b].node.take() {
                match &mut body_node.kind {
                    Kind::Definition {
                        bodies: ref mut b_vec,
                        ..
                    } if !b_vec.is_empty() => core::mem::take(&mut b_vec[0]),
                    _ => Vec::new(),
                }
            } else {
                Vec::new()
            };
            if let Some(b_end) = children[probe_b].def_body_lead_end {
                def_end = def_end.max(b_end);
            }
            bodies.push(body_blocks);
            probe_b += 1;
        }
        definitions.push(Node::new(
            Kind::Definition {
                term: term_inlines,
                bodies,
                compact,
            },
            Bounds::new(term_start, def_end.max(term_start)),
        ));
        scan = probe_b;
        let mut next_term = scan;
        while next_term < children.len() && children[next_term].role == ElemRole::BlankLine {
            next_term += 1;
        }
        if next_term < children.len() && children[next_term].rule == RuleId::DEFINITION_TERM {
            let mut check_body = next_term + 1;
            while check_body < children.len() && children[check_body].role == ElemRole::BlankLine {
                check_body += 1;
            }
            if check_body < children.len() && children[check_body].rule == RuleId::DEFINITION_BODY {
                scan = next_term;
                continue;
            }
        }
        break;
    }

    if definitions.is_empty() {
        return None;
    }

    state.saw_first_non_blank = true;
    if state.seen_blank_after_open {
        state.inner_loose = true;
    }
    let dl_start = definitions.first().map_or(0, Node::start);
    let dl_end = definitions.last().map_or(dl_start, Node::end);
    state.last_untrimmed_end = Some(dl_end);
    state.out.push(Node::new(
        Kind::DefinitionList { definitions },
        Bounds::new(dl_start, dl_end.max(dl_start)),
    ));
    state.tail_blank = false;
    state.last_blank_no_eol = children[scan - 1].tail_blank_end;
    state.out_had_tail_blank = false;
    state.can_extend_blank_tail = true;
    state.out_absorbs_tail_blank = false;
    state.out_accepts_block_id = false;
    Some(scan)
}

fn lower(_view: &LowerView<'_>, _state: ElemState, children: Vec<Node>) -> Kind {
    Kind::Paragraph { content: children }
}
