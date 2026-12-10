//! Isolated `L3` link reference definition (`[label]: dest "title" {attrs}`) element.

use crate::ast::{Bounds, Destination, Kind, Node};
use crate::contract::{
    DefKey, DefRecord, ElemState, Feature, MarkRole, MarkState, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, ByteMask, DraftEvent, ElementSpec, FlowKind, LowerView, ProbeOutcome,
    SemanticHooks, SlotSpec,
};
use crate::util::parts::scan_reference_def;

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::REFERENCE_DEF,
    name: "reference_definition",
    phase: Phase::ContentDef,
    feature: None,
    starts: ByteMask::of(b"\t ["),
    before: &[],
    after: &[],
    requires: &[],
    block: Some(BlockHooks { open, cont: None }),
    inline: None,
    semantic: SemanticHooks {
        lower,
        slots: &[SlotSpec::enclosed(2, b"[", b"]:")],
        spell: None,
        command: None,
    },
};

fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let from = probe.cursor.pos();
    let allow_attrs = probe.has_feature(Feature::Attributes);
    let parsed = match scan_reference_def(
        probe.store,
        Bounds::new(from, probe.line_bounds.end),
        probe.holes,
        allow_attrs,
    ) {
        Ok(def) => def,
        Err(miss) => return ProbeOutcome::Miss(miss),
    };

    // Push `label_norm`, `destination`, and optional `title` contiguously into `probe.sink.texts`
    // so `state.aux` indexes `label_norm`, `state.aux + 1` indexes `destination`, and
    // (when `state.flag & 1 != 0`) `state.aux + 2` indexes `title`!
    let base_slot = probe.push_text(parsed.label_norm.clone());
    let _ = probe.push_text(parsed.destination.clone());
    let has_title = if let Some((ref t_val, _)) = parsed.title {
        let _ = probe.push_text(t_val.clone());
        true
    } else {
        false
    };

    if from < parsed.label_outer.start {
        probe.emit_leaf(
            Bounds::new(from, parsed.label_outer.start),
            RecTag::SPACE,
            0,
            RuleId::REFERENCE_DEF.0,
        );
    }
    probe.emit_delimiter(
        Bounds::new(parsed.label_outer.start, parsed.label_outer.start + 1),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::REFERENCE_DEF,
    );
    if parsed.label_outer.start + 1 < parsed.label_outer.end - 1 {
        probe.emit_leaf(
            Bounds::new(parsed.label_outer.start + 1, parsed.label_outer.end - 1),
            RecTag::CONTENT,
            0,
            RuleId::REFERENCE_DEF.0,
        );
    }
    probe.emit_delimiter(
        Bounds::new(parsed.label_outer.end - 1, parsed.label_outer.end + 1),
        MarkRole::Close,
        MarkState::Paired,
        RuleId::REFERENCE_DEF,
    );
    if parsed.dest_bounds.start < parsed.dest_bounds.end {
        probe.emit_leaf(
            parsed.dest_bounds,
            RecTag::LITERAL,
            0,
            RuleId::REFERENCE_DEF.0,
        );
    }
    if let Some((_, t_bounds)) = parsed.title.clone() {
        probe.emit_leaf(t_bounds, RecTag::LITERAL, 0, RuleId::REFERENCE_DEF.0);
    }
    if let Some((pa, ab)) = parsed.attrs {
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

    let def_end_no_eol = crate::util::parts::strip_line_end(
        probe.store,
        Bounds::new(parsed.label_outer.start, parsed.next_pos),
    );
    let def_end_trimmed = crate::util::parts::trim_end_spaces_tabs(
        probe.store,
        parsed.label_outer.start,
        def_end_no_eol,
    );

    probe.emit_def(DefRecord {
        local_ord: 0,
        key: DefKey::LinkRef(parsed.label_norm),
        destination: parsed.destination,
        title: parsed.title.map(|(t, _)| t),
        bounds: Bounds::new(parsed.label_outer.start, def_end_trimmed),
    });

    ProbeOutcome::Claim {
        next_pos: parsed.next_pos,
        read_to: parsed.read_to,
        state: ElemState {
            rule: RuleId::REFERENCE_DEF,
            flag: u16::from(has_title),
            word_a: 0,
            word_b: 0,
            aux: base_slot,
        },
        flow: FlowKind::OneLine,
    }
}

fn lower(view: &LowerView<'_>, state: ElemState, _children: Vec<Node>) -> Kind {
    let label = view.aux_text(state.aux).unwrap_or("").to_string();
    let dest_url = view
        .aux_text(state.aux.wrapping_add(1))
        .unwrap_or("")
        .to_string();
    let title = ((state.flag & 1) != 0)
        .then(|| view.aux_text(state.aux.wrapping_add(2)).map(str::to_string))
        .flatten();
    Kind::Reference {
        label,
        dest: Destination::Url(dest_url),
        title,
    }
}
