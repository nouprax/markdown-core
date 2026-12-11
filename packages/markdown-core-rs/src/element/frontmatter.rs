//! Isolated `L3` frontmatter (`--- ... ---` at document byte `0`) element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{
    ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, BuiltChild, ByteMask, ContOutcome, ElemRole, ElementSpec, FlowKind,
    LowerView, ProbeOutcome, SemanticHooks,
};
use crate::text::CloserMask;
use crate::util::parts::strip_line_end;
use crate::util::properties::decode;

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::FRONTMATTER,
    name: "frontmatter",
    phase: Phase::Envelope,
    feature: Some(Feature::Properties),
    starts: ByteMask::of(b"-"),
    before: &[],
    after: &[],
    requires: &[],
    block: Some(BlockHooks::simple(open, Some(cont))),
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
    let mut pos = probe.line_bounds.end;
    let mut found_close: Option<(usize, usize)> = None;
    while pos < doc_len {
        let line_end = probe.store.next_line_end(pos).min(doc_len);
        let no_eol = strip_line_end(probe.store, Bounds::new(pos, line_end));
        if is_exact_three_dashes(probe, pos, no_eol) {
            found_close = Some((pos, line_end));
            break;
        }
        if line_end <= pos {
            break;
        }
        pos = line_end;
    }
    let Some((close_start, close_line_end)) = found_close else {
        return ProbeOutcome::Miss(Miss::Exhausted { read_to: doc_len });
    };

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
            word_a: close_start as u32,
            word_b: probe.line_bounds.end as u32,
            aux: NONE_LINK,
        },
        flow: FlowKind::RawLeaf {
            concrete: true,
            closer_mask: CloserMask::FRONT_RULE,
        },
    }
}

fn cont(probe: &mut BlockProbe<'_, '_>, mut state: ElemState) -> ContOutcome {
    let line = probe.line_bounds;
    let no_eol = strip_line_end(probe.store, line);
    if line.start == state.word_a as usize && is_exact_three_dashes(probe, line.start, no_eol) {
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
    probe.emit_leaf(line, RecTag::CONTENT, 0, RuleId::FRONTMATTER.0);
    ContOutcome::Continue {
        next_pos: line.end,
        state,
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

fn lower(view: &LowerView<'_>, state: ElemState, _children: Vec<Node>) -> Kind {
    let body_start = (state.word_b as usize).min(view.bounds.end);
    let body_end = (state.word_a as usize).max(body_start).min(view.bounds.end);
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
