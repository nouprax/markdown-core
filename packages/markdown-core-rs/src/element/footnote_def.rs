//! Isolated `L3` footnote definition (`[^label]: ...`) container element.

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{DefKey, DefRecord, ElemState, Feature, Miss, Phase, RuleId};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, ByteMask, ContOutcome, ElementSpec, FlowKind, LowerView, ProbeOutcome,
    SemanticHooks, SlotSpec,
};
use crate::util::classes::normalize_label;
use crate::util::constant::{LINK_REFERENCE_SIZE_MAX, TAB_SIZE};
use crate::util::parts::{
    consume_indent_cols, is_blank_range, scan_indent_at, skip_spaces_tabs, strip_line_end, LinePos,
};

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
        open,
        cont: Some(cont),
    }),
    inline: None,
    semantic: SemanticHooks {
        lower,
        slots: &[SlotSpec::enclosed(3, b"[^", b"]:")],
        spell: None,
        command: None,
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

fn lower(view: &LowerView<'_>, state: ElemState, children: Vec<Node>) -> Kind {
    let label = view.aux_text(state.aux).map(str::to_string);
    Kind::Footnote {
        label,
        content: children,
    }
}
