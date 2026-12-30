//! Isolated `L3` frontmatter (`--- ... ---` at document byte `0`) element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{
    ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::probe::{
    BlockHooks, BlockPeerKind, BlockProbe, BuiltChild, ByteMask, ContOutcome, ElemRole,
    ElementSpec, FlowKind, LowerView, ProbeOutcome, SemanticHooks, SliceResume, SliceStepOut,
};
use crate::text::CloserMask;
use crate::util::parts::strip_line_end;
use crate::util::properties::decode;

const FRONTMATTER_FLOW: FlowKind = FlowKind::RawLeaf {
    concrete: true,
    closer_mask: CloserMask::FRONT_RULE,
};

const fn peer_kind(state: ElemState) -> BlockPeerKind {
    BlockPeerKind::RawLines {
        fenced: true,
        closed: state.flag != 0,
        closer_mask: CloserMask::FRONT_RULE,
    }
}

fn shell_of(_view: &LowerView<'_>, _state: ElemState, _sealed: bool) -> (Kind, u32, bool) {
    (
        Kind::Metadata {
            fields: Box::default(),
        },
        0,
        true,
    )
}

fn piece_literal(view: &LowerView<'_>) -> (Bounds, String) {
    if view.omit_text_data {
        return (view.bounds, String::new());
    }
    let close_mark = RecTag::delimiter(MarkRole::Close, MarkState::Paired);
    let inner_start = view
        .text
        .next_line_end(view.raw_bounds.start)
        .max(view.bounds.start)
        .min(view.bounds.end);
    let inner_end = view
        .leaves
        .iter()
        .rev()
        .find(|l| l.tag == close_mark && l.rule_or_depth == RuleId::FRONTMATTER.0)
        .map_or(view.bounds.end, |l| l.bounds.start)
        .max(inner_start)
        .min(view.bounds.end);
    let raw = view.text.slice_str(Bounds::new(inner_start, inner_end));
    let literal = if raw.contains('\r') {
        raw.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        raw
    };
    (view.bounds, literal)
}

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::FRONTMATTER,
    name: "frontmatter",
    phase: Phase::Envelope,
    feature: Some(Feature::Properties),
    starts: ByteMask::of(b"-"),
    before: &[],
    after: &[],
    requires: &[],
    block: Some(BlockHooks {
        step_slice: Some(step_slice),
        peer_kind,
        shell_of: Some(shell_of),
        piece_literal: Some(|view, _, _| Some(piece_literal(view))),
        ..BlockHooks::simple(open, Some(cont))
    }),
    inline: None,
    semantic: SemanticHooks {
        role: ElemRole::Metadata,
        lower_block: Some(lower_block),
        ..SemanticHooks::block(lower)
    },
};

fn is_exact_three_dashes(probe: &BlockProbe<'_, '_>, start: usize, end_no_eol: usize) -> bool {
    end_no_eol == start + 3
        && probe.store.byte_at(start) == Some(b'-')
        && probe.store.byte_at(start + 1) == Some(b'-')
        && probe.store.byte_at(start + 2) == Some(b'-')
}

#[allow(clippy::cast_possible_truncation)]
fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    if !probe.at_doc_start || probe.line_bounds.start != 0 {
        return ProbeOutcome::Miss(Miss::Refused {
            at: probe.cursor.pos(),
        });
    }
    let open_no_eol = strip_line_end(probe.store, probe.line_bounds);
    if open_no_eol == probe.line_bounds.end || !is_exact_three_dashes(probe, 0, open_no_eol) {
        return ProbeOutcome::Miss(Miss::Refused {
            at: open_no_eol.max(1),
        });
    }

    let doc_len = probe.store.len_bytes();
    let Some(close_pos) = probe
        .store
        .line_from(probe.line_bounds.end, crate::util::line::Line::Rule)
    else {
        return ProbeOutcome::Miss(Miss::Exhausted { read_to: doc_len });
    };
    let close_line_end = probe.store.next_line_end(close_pos).min(doc_len);

    probe.emit_delimiter(
        Bounds::new(0, 3),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::FRONTMATTER,
    );
    if open_no_eol < probe.line_bounds.end {
        probe.emit_leaf(
            Bounds::new(open_no_eol, probe.line_bounds.end),
            RecTag::SPACE,
            1,
            RuleId::FRONTMATTER.0,
        );
    }

    ProbeOutcome::Claim {
        next_pos: probe.line_bounds.end,
        read_to: close_line_end,
        state: ElemState {
            rule: RuleId::FRONTMATTER,
            flag: 0,
            word_a: 0,
            word_b: 0,
            aux: NONE_LINK,
        },
        flow: FRONTMATTER_FLOW,
    }
}

fn cont(probe: &mut BlockProbe<'_, '_>, mut state: ElemState) -> ContOutcome {
    let line = probe.line_bounds;
    let no_eol = strip_line_end(probe.store, line);
    if is_exact_three_dashes(probe, line.start, no_eol) {
        state.flag = 1;
        probe.emit_delimiter(
            Bounds::new(line.start, no_eol),
            MarkRole::Close,
            MarkState::Paired,
            RuleId::FRONTMATTER,
        );
        return ContOutcome::Close {
            next_pos: no_eol,
            state,
        };
    }
    if let Some(cut_at) = probe.pick_slice_cut(line.start, no_eol, false, RuleId::FRONTMATTER) {
        if line.start < cut_at {
            probe.emit_leaf(
                Bounds::new(line.start, cut_at),
                RecTag::CONTENT,
                0,
                RuleId::FRONTMATTER.0,
            );
        }
        return ContOutcome::ContinueSlice {
            cut_at,
            read_to: cut_at,
            state,
            resume: SliceResume::raw_line(state),
            leaf_kept: Some((state, FRONTMATTER_FLOW)),
            closed_cells: 0,
            row_fresh: false,
        };
    }
    if line.start < no_eol {
        probe.emit_leaf(
            Bounds::new(line.start, no_eol),
            RecTag::CONTENT,
            0,
            RuleId::FRONTMATTER.0,
        );
    }
    if no_eol < line.end {
        probe.emit_leaf(
            Bounds::new(no_eol, line.end),
            RecTag::SPACE,
            1,
            RuleId::FRONTMATTER.0,
        );
    }
    ContOutcome::Continue {
        next_pos: line.end,
        state,
    }
}

fn step_slice(probe: &mut BlockProbe<'_, '_>, resume: SliceResume) -> SliceStepOut {
    let state = resume.state.unwrap_or(ElemState {
        rule: RuleId::FRONTMATTER,
        ..ElemState::default()
    });
    let from = probe.cursor.pos();
    let no_eol = strip_line_end(probe.store, probe.line_bounds);
    if let Some(cut_at) = probe.pick_slice_cut(from, no_eol, false, RuleId::FRONTMATTER) {
        if from < cut_at {
            probe.emit_leaf(
                Bounds::new(from, cut_at),
                RecTag::CONTENT,
                0,
                RuleId::FRONTMATTER.0,
            );
        }
        return SliceStepOut {
            slice_end: cut_at,
            read_to: cut_at,
            resume: SliceResume::raw_line(state),
            leaf_after: Some((state, FRONTMATTER_FLOW)),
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
    if from < no_eol {
        probe.emit_leaf(
            Bounds::new(from, no_eol),
            RecTag::CONTENT,
            0,
            RuleId::FRONTMATTER.0,
        );
    }
    if no_eol < probe.line_bounds.end {
        probe.emit_leaf(
            Bounds::new(no_eol, probe.line_bounds.end),
            RecTag::SPACE,
            1,
            RuleId::FRONTMATTER.0,
        );
    }
    SliceStepOut {
        slice_end: probe.line_bounds.end,
        read_to: probe.line_bounds.end,
        resume: SliceResume::LINE_START,
        leaf_after: Some((state, FRONTMATTER_FLOW)),
        enter_frame: None,
        exit_frame: None,
        exit_sub_frame: None,
        record_peer: None,
        is_header: false,
        check_prose_after: false,
        closed_cells: 0,
        row_fresh: false,
    }
}

fn lower_block(
    view: &LowerView<'_>,
    state: ElemState,
    _children: Vec<BuiltChild>,
    _block_anc: Option<String>,
    _block_attrs: Attributes,
) -> BuiltChild {
    let kind = lower(view, state, Vec::new());
    let node = Node::new(
        kind,
        Bounds::new(view.raw_bounds.start, view.raw_bounds.end),
    );
    let mut built = BuiltChild::block_node(RuleId::FRONTMATTER, state, view.raw_bounds, node);
    built.role = ElemRole::Metadata;
    built
}

fn lower(view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    if view.omit_text_data {
        return Kind::Metadata {
            fields: Box::default(),
        };
    }
    let close_tag = RecTag::delimiter(MarkRole::Close, MarkState::Paired);
    let body_start = view
        .text
        .next_line_end(view.raw_bounds.start)
        .min(view.bounds.end);
    let body_end = view
        .leaves
        .iter()
        .rev()
        .find(|l| l.tag == close_tag && l.rule_or_depth == RuleId::FRONTMATTER.0)
        .map_or(view.bounds.end, |l| l.bounds.start)
        .max(body_start)
        .min(view.bounds.end);
    let raw = view.text.slice_str(Bounds::new(body_start, body_end));
    let normalized = if raw.contains('\r') {
        raw.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        raw
    };
    Kind::Metadata {
        fields: Box::new(decode(normalized.as_bytes(), 0, normalized.len())),
    }
}
