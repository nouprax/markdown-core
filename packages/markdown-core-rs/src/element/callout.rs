//! Isolated `L3` callout header (`> [!NOTE]+ Title {attrs}`) element.

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{
    ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, ByteMask, DraftEvent, ElementSpec, FlowKind, LowerView, ProbeOutcome,
    SemanticHooks,
};
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    peel_line_tail_attributes, skip_spaces_tabs, strip_line_end, trim_end_spaces_tabs,
};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::CALLOUT_HEADER,
    name: "callout_header",
    phase: Phase::FlowLeaf,
    feature: Some(Feature::Callouts),
    starts: ByteMask::of(b"\t ["),
    before: &[
        RuleId::FORMULA_FLOW,
        RuleId::RAW_FLOW,
        RuleId::HTML_FLOW,
        RuleId::HEADING_ATX,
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
    requires: &[RuleId::BLOCK_QUOTE],
    block: Some(BlockHooks { open, cont: None }),
    inline: None,
    semantic: SemanticHooks {
        lower,
        slots: &[],
        spell: None,
        command: None,
    },
};

const fn is_variant_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let from = probe.cursor.pos();
    if !probe.pierced
        || probe.virt_spaces != 0
        || probe
            .containers
            .last()
            .is_none_or(|c| c.rule != RuleId::BLOCK_QUOTE)
    {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (from + 1).min(probe.line_bounds.end),
        });
    }

    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let mut pos = from;
    let mut spaces = 0usize;
    while pos < line_no_eol && spaces < TAB_SIZE && probe.store.byte_at(pos) == Some(b' ') {
        spaces += 1;
        pos += 1;
    }
    if spaces >= TAB_SIZE
        || pos + 3 > line_no_eol
        || probe.store.byte_at(pos) != Some(b'[')
        || probe.store.byte_at(pos + 1) != Some(b'!')
    {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (pos + 2).min(probe.line_bounds.end),
        });
    }

    let open_pos = pos;
    let var_start = pos + 2;
    let mut var_end = var_start;
    while var_end < line_no_eol && probe.store.byte_at(var_end).is_some_and(is_variant_byte) {
        var_end += 1;
    }
    if var_end == var_start || probe.store.byte_at(var_end) != Some(b']') {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (var_end + 1).min(probe.line_bounds.end),
        });
    }
    pos = var_end + 1;

    let mut fold_code = 0u16;
    if let Some(fold @ (b'+' | b'-')) = probe.store.byte_at(pos) {
        fold_code = if fold == b'+' { 1 } else { 2 };
        pos += 1;
    }
    let marker_end = pos;

    if pos < line_no_eol && !matches!(probe.store.byte_at(pos), Some(b' ' | b'\t')) {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.line_bounds.end),
        });
    }

    let variant_str = probe.store.slice_str(Bounds::new(var_start, var_end));
    let var_slot = probe.push_text(variant_str);

    if from < open_pos {
        probe.emit_leaf(
            Bounds::new(from, open_pos),
            RecTag::SPACE,
            0,
            RuleId::CALLOUT_HEADER.0,
        );
    }
    probe.emit_delimiter(
        Bounds::new(open_pos, var_start),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::CALLOUT_HEADER,
    );
    probe.emit_leaf(
        Bounds::new(var_start, var_end),
        RecTag::LITERAL,
        0,
        RuleId::CALLOUT_HEADER.0,
    );
    probe.emit_delimiter(
        Bounds::new(var_end, marker_end),
        MarkRole::Close,
        MarkState::Paired,
        RuleId::CALLOUT_HEADER,
    );

    let title_start = skip_spaces_tabs(probe.store, marker_end, line_no_eol);
    let mut has_title = false;
    let mut peeled = None;
    let title_end = if probe.has_feature(Feature::Attributes) {
        if let Some((text_end, brace_pos, parsed)) =
            peel_line_tail_attributes(probe.store, title_start, line_no_eol)
        {
            if probe.inline_crosses_cut(Bounds::new(title_start, parsed.end_pos), brace_pos) {
                trim_end_spaces_tabs(probe.store, title_start, line_no_eol)
            } else {
                peeled = Some((Bounds::new(brace_pos, parsed.end_pos), parsed));
                text_end
            }
        } else {
            trim_end_spaces_tabs(probe.store, title_start, line_no_eol)
        }
    } else {
        trim_end_spaces_tabs(probe.store, title_start, line_no_eol)
    };

    if title_start < title_end {
        has_title = true;
        probe.emit_host(Bounds::new(title_start, title_end), 0, false);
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
            rule: RuleId::CALLOUT_HEADER,
            flag: fold_code | (u16::from(has_title) << 2),
            word_a: 0,
            word_b: 0,
            aux: var_slot,
        },
        flow: FlowKind::OneLine,
    }
}

fn lower(view: &LowerView<'_>, state: ElemState, children: Vec<Node>) -> Kind {
    let variant = view.aux_text(state.aux).map(str::to_string);
    let collapsed = match state.flag & 0x3 {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    };
    let has_title = (state.flag & (1 << 2)) != 0;
    Kind::Callout {
        variant,
        collapsed,
        title: has_title.then_some(children),
        content: Vec::new(),
    }
}
