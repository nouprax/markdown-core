//! Isolated `L3` ATX heading (`# ... ###### {attrs}`) element.

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{
    ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, ByteMask, CommandHooks, DraftEvent, ElementSpec, FlowKind, LowerView,
    ProbeOutcome, SemanticHooks,
};
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    peel_line_tail_attributes, scan_indent_at, skip_spaces_tabs, strip_line_end,
    trim_end_spaces_tabs, LinePos,
};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::HEADING_ATX,
    name: "heading_atx",
    phase: Phase::FlowLeaf,
    feature: None,
    starts: ByteMask::of(b"\t #"),
    before: &[
        RuleId::HEADING_SETEXT,
        RuleId::THEMATIC_BREAK,
        RuleId::DIRECTIVE_LEAF,
        RuleId::COMMENT_FLOW,
        RuleId::BLOCK_IDENTIFIER,
        RuleId::DEFINITION_TERM,
        RuleId::TABLE,
        RuleId::PARAGRAPH,
    ],
    after: &[],
    requires: &[],
    block: Some(BlockHooks { open, cont: None }),
    inline: None,
    semantic: SemanticHooks {
        lower,
        slots: &[],
        spell: None,
        command: Some(CommandHooks::PREFIX_ATOM),
    },
};

#[allow(clippy::cast_possible_truncation)]
fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent >= TAB_SIZE || probe.store.byte_at(nb.pos) != Some(b'#') {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 1).min(probe.line_bounds.end),
        });
    }

    let mut cur = probe.store.cursor_in(Bounds::new(nb.pos, line_no_eol));
    let mut level = 0usize;
    while cur.peek() == Some(b'#') && level <= 6 {
        level += 1;
        cur.step(1);
    }
    if !(1..=6).contains(&level) || !matches!(cur.peek(), None | Some(b' ' | b'\t')) {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (cur.pos() + 1).min(probe.line_bounds.end),
        });
    }
    let open_end = cur.pos();

    if from < nb.pos {
        probe.emit_leaf(
            Bounds::new(from, nb.pos),
            RecTag::SPACE,
            0,
            RuleId::HEADING_ATX.0,
        );
    }
    probe.emit_delimiter(
        Bounds::new(nb.pos, open_end),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::HEADING_ATX,
    );

    let after_open = skip_spaces_tabs(probe.store, open_end, line_no_eol);
    let mut peeled = None;
    let mut text_end = if probe.has_feature(Feature::Attributes) {
        if let Some((te, brace_pos, parsed)) =
            peel_line_tail_attributes(probe.store, after_open, line_no_eol)
        {
            if probe.inline_crosses_cut(Bounds::new(after_open, parsed.end_pos), brace_pos) {
                trim_end_spaces_tabs(probe.store, after_open, line_no_eol)
            } else {
                peeled = Some((Bounds::new(brace_pos, parsed.end_pos), parsed));
                te
            }
        } else {
            trim_end_spaces_tabs(probe.store, after_open, line_no_eol)
        }
    } else {
        trim_end_spaces_tabs(probe.store, after_open, line_no_eol)
    };

    let pre_close_end = text_end;
    let mut close_hash_start = text_end;
    while close_hash_start > after_open && probe.store.byte_at(close_hash_start - 1) == Some(b'#') {
        close_hash_start -= 1;
    }
    let mut close_seq: Option<Bounds> = None;
    if close_hash_start < text_end {
        if close_hash_start == after_open {
            close_seq = Some(Bounds::new(close_hash_start, pre_close_end));
            text_end = after_open;
        } else if matches!(
            probe.store.byte_at(close_hash_start - 1),
            Some(b' ' | b'\t')
        ) {
            close_seq = Some(Bounds::new(close_hash_start, pre_close_end));
            text_end = trim_end_spaces_tabs(probe.store, after_open, close_hash_start);
        }
    }

    if after_open < text_end {
        probe.emit_host(Bounds::new(after_open, text_end), 0, false);
    }
    if let Some(cs) = close_seq {
        probe.emit_delimiter(cs, MarkRole::Close, MarkState::Paired, RuleId::HEADING_ATX);
    }
    if let Some((ab, pa)) = peeled {
        let attr_slot = probe.push_attrs(pa.attrs);
        let anc_slot = pa.anchor.map_or(NONE_LINK, |anc| probe.push_text(anc));
        probe.emit_enter(
            ab.start,
            ElemState {
                rule: RuleId::ATTRIBUTES_INLINE,
                flag: 0,
                word_a: 0,
                word_b: 0,
                aux: (1u32 << 31) | attr_slot,
            },
        );
        probe.sink.events.push(DraftEvent::Leaf {
            bounds: ab,
            tag: RecTag::CONTENT,
            flag: u8::from(anc_slot != NONE_LINK),
            rule_or_depth: RuleId::ATTRIBUTES_INLINE.0,
            text_slot: anc_slot,
        });
        probe.emit_exit(ab.end, RuleId::ATTRIBUTES_INLINE);
    }

    ProbeOutcome::Claim {
        next_pos: line_no_eol,
        read_to: probe.line_bounds.end,
        state: ElemState {
            rule: RuleId::HEADING_ATX,
            flag: level as u16,
            word_a: 0,
            word_b: 0,
            aux: NONE_LINK,
        },
        flow: FlowKind::OneLine,
    }
}

#[allow(clippy::cast_possible_truncation)]
fn lower(_view: &LowerView<'_>, state: ElemState, children: Vec<Node>) -> Kind {
    Kind::Heading {
        level: (state.flag as u8).clamp(1, 6),
        content: children,
    }
}
