//! Isolated `L3` footnote definition (`[^label]: ...`) container element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{
    DefKey, DefRecord, ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId,
};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, BuiltChild, ByteMask, ContOutcome, ElementSpec, FlowKind, LowerView,
    ProbeOutcome, SemanticHooks, SlotSpec,
};
use crate::util::classes::normalize_label;
use crate::util::constant::{LINK_REFERENCE_SIZE_MAX, TAB_SIZE};
use crate::util::parts::{
    consume_indent_cols, is_blank_range, scan_indent_at, scan_str_delims_cur, skip_spaces_tabs,
    strip_line_end, LinePos,
};

fn shell_of(view: &LowerView<'_>, state: ElemState, _sealed: bool) -> (Kind, u32, bool) {
    (
        Kind::Footnote {
            label: view.aux_text(state.aux).map(str::to_string),
            content: Vec::new(),
        },
        0,
        true,
    )
}

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::FOOTNOTE_DEF,
    name: "footnote_definition",
    phase: Phase::Container,
    feature: Some(Feature::Footnotes),
    starts: ByteMask::of(b"\t ["),
    before: &[RuleId::DIRECTIVE_CONTAINER, RuleId::DEFINITION_BODY],
    after: &[],
    requires: &[],
    block: Some(BlockHooks {
        shell_of: Some(shell_of),
        ..BlockHooks::simple(open, Some(cont))
    }),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_block),
        slots: &[SlotSpec::enclosed(3, b"[^", b"]:")],
        ..SemanticHooks::block(lower)
    },
};

#[allow(clippy::cast_possible_truncation)]
fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let start_lp = LinePos::new(probe.cursor.pos(), probe.start_col, probe.virt_spaces);
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent >= TAB_SIZE
        || probe.store.byte_at(nb.pos) != Some(b'[')
        || probe.store.byte_at(nb.pos + 1) != Some(b'^')
    {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 2).min(probe.line_bounds.end),
        });
    }

    let inner_start = nb.pos + 2;
    let mut cur = probe.store.cursor_in(Bounds::new(inner_start, line_no_eol));
    let mut scalars = 0usize;
    let mut inner_end = None;
    while let Some(b) = cur.peek() {
        if b == b']' {
            if scalars == 0 {
                return ProbeOutcome::Miss(Miss::Refused { at: cur.pos() + 1 });
            }
            inner_end = Some(cur.pos());
            cur.step(1);
            break;
        }
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            return ProbeOutcome::Miss(Miss::Refused { at: cur.pos() + 1 });
        }
        if b == b'\\' {
            scalars += 1;
            if scalars > LINK_REFERENCE_SIZE_MAX {
                return ProbeOutcome::Miss(Miss::Refused { at: cur.pos() + 1 });
            }
            cur.step(1);
            if matches!(cur.peek(), Some(b'[' | b']' | b'\\')) {
                scalars += 1;
                if scalars > LINK_REFERENCE_SIZE_MAX {
                    return ProbeOutcome::Miss(Miss::Refused { at: cur.pos() + 1 });
                }
                cur.step(1);
            }
            continue;
        }
        if (b & 0xC0) != 0x80 {
            scalars += 1;
            if scalars > LINK_REFERENCE_SIZE_MAX {
                return ProbeOutcome::Miss(Miss::Refused { at: cur.pos() + 1 });
            }
        }
        cur.step(1);
    }

    let Some(label_end) = inner_end else {
        return ProbeOutcome::Miss(Miss::Refused { at: line_no_eol });
    };
    if cur.peek() != Some(b':') {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (cur.pos() + 1).min(probe.line_bounds.end),
        });
    }
    cur.step(1);
    let prefix_end = cur.pos();
    let next_pos = skip_spaces_tabs(probe.store, prefix_end, line_no_eol);
    probe.set_out_spaces(0);

    if start_lp.pos < nb.pos {
        probe.emit_leaf(
            Bounds::new(start_lp.pos, nb.pos),
            RecTag::SPACE,
            0,
            RuleId::FOOTNOTE_DEF.0,
        );
    }
    probe.emit_delimiter(
        Bounds::new(nb.pos, nb.pos + 1),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::FOOTNOTE_DEF,
    );
    probe.emit_delimiter(
        Bounds::new(nb.pos + 1, inner_start),
        MarkRole::Inner,
        MarkState::Paired,
        RuleId::FOOTNOTE_DEF,
    );
    if inner_start < label_end {
        let label_bounds = Bounds::new(inner_start, label_end);
        let label_cur = probe.store.cursor_in(label_bounds);
        let delims = scan_str_delims_cur(
            &label_cur,
            label_bounds,
            probe.has_rule(RuleId::CHAR_ESCAPE),
            probe.has_rule(RuleId::CHAR_REFERENCE),
        );
        probe
            .sink
            .push_str_leaves(label_bounds, &delims, RecTag::CONTENT, RuleId::FOOTNOTE_DEF);
    }
    probe.emit_delimiter(
        Bounds::new(label_end, label_end + 1),
        MarkRole::Close,
        MarkState::Paired,
        RuleId::FOOTNOTE_DEF,
    );
    probe.emit_delimiter(
        Bounds::new(label_end + 1, prefix_end),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::FOOTNOTE_DEF,
    );
    if prefix_end < next_pos {
        probe.emit_leaf(
            Bounds::new(prefix_end, next_pos),
            RecTag::SPACE,
            0,
            RuleId::FOOTNOTE_DEF.0,
        );
    }

    let norm = normalize_label(&probe.store.slice_str(Bounds::new(inner_start, label_end)));
    let label_slot = probe.push_text(norm.clone());
    probe.emit_def(DefRecord {
        local_ord: 0,
        key: DefKey::Footnote(norm),
        destination: String::new(),
        title: None,
        bounds: Bounds::new(nb.pos, prefix_end),
    });

    ProbeOutcome::Claim {
        next_pos,
        read_to: (next_pos + 1).min(probe.line_bounds.end),
        state: ElemState {
            rule: RuleId::FOOTNOTE_DEF,
            flag: 0,
            word_a: TAB_SIZE as u32,
            word_b: 0,
            aux: label_slot,
        },
        flow: FlowKind::Container {
            indent_cols: TAB_SIZE as u16,
        },
    }
}

fn cont(probe: &mut BlockProbe<'_, '_>, state: ElemState) -> ContOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let start_lp = LinePos::new(probe.cursor.pos(), probe.start_col, probe.virt_spaces);
    if is_blank_range(probe.store, start_lp.pos, line_no_eol) {
        let (_, next_lp) = consume_indent_cols(probe.store, line_no_eol, start_lp, 0, TAB_SIZE)
            .unwrap_or((0, start_lp));
        probe.set_out_spaces(next_lp.virt_spaces);
        return ContOutcome::Continue {
            next_pos: next_lp.pos,
            state,
        };
    }
    if let Some((_, next_lp)) =
        consume_indent_cols(probe.store, line_no_eol, start_lp, TAB_SIZE, TAB_SIZE)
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
    let label = view.aux_text(state.aux).map(str::to_string);
    let mut seq = view.assemble_blocks(&mut children, raw_bounds.end.min(doc_len), None);
    let content = core::mem::take(&mut seq.content);
    let last_blank_no_eol = seq.tail_blank_end;

    let first_eol = view.text.next_line_end(lead_start).min(doc_len);
    let first_no_eol = strip_line_end(view.text, Bounds::new(lead_start, first_eol));
    let untrimmed_end = seq
        .last_untrimmed_end
        .or_else(|| content.last().map(Node::end))
        .unwrap_or(first_no_eol)
        .max(lead_start);
    let fn_end = match (content.last(), last_blank_no_eol) {
        (_, Some(bno)) => bno,
        (Some(last_n), None) => last_n.span.end,
        (None, None) => strip_line_end(view.text, raw_bounds),
    }
    .max(lead_start);

    let node = Node::new(
        Kind::Footnote { label, content },
        Bounds::new(lead_start, fn_end),
    );
    let mut built =
        BuiltChild::from_block_seq(RuleId::FOOTNOTE_DEF, state, raw_bounds, node, &seq, false);
    built.untrimmed_content_end = Some(untrimmed_end);
    built.tail_blank_end = last_blank_no_eol;
    built
}

fn lower(view: &LowerView<'_>, state: ElemState, children: Vec<Node>) -> Kind {
    let label = view.aux_text(state.aux).map(str::to_string);
    Kind::Footnote {
        label,
        content: children,
    }
}
