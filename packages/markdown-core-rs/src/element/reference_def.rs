//! Isolated `L3` link reference definition (`[label]: dest "title" {attrs}`) element.

use crate::ast::{Bounds, Destination, Kind, Node};
use crate::contract::{
    DefKey, DefRecord, ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId,
};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, ByteMask, ElementSpec, FlowKind, LowerView, ProbeOutcome,
    SemanticHooks, SlotSpec,
};
use crate::text::{RopeCursor, TextStore};
use crate::util::classes::normalize_label;
use crate::util::parts::{
    scan_attributes_cur, scan_destination_cur, scan_link_label_cur, scan_str_delims_cur,
    scan_title_cur, skip_spaces_tabs, strip_line_end, trim_end_spaces_tabs, ParsedAttrs,
};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::REFERENCE_DEF,
    name: "reference_definition",
    phase: Phase::ContentDef,
    feature: None,
    starts: ByteMask::of(b"\t ["),
    before: &[],
    after: &[],
    requires: &[],
    block: Some(BlockHooks::simple(open, None)),
    inline: None,
    semantic: SemanticHooks {
        slots: &[SlotSpec::enclosed(2, b"[", b"]:")],
        ..SemanticHooks::block(lower)
    },
};

struct ParsedRefDef {
    label_outer: Bounds,
    colon_pos: usize,
    label_norm: String,
    destination: String,
    dest_bounds: Bounds,
    dest_was_bracketed: bool,
    title: Option<(String, Bounds)>,
    attrs: Option<(ParsedAttrs, Bounds)>,
    next_pos: usize,
    read_to: usize,
}

fn skip_ws_max_one_eol_cur(
    base_cur: &RopeCursor<'_>,
    start: usize,
    limit: usize,
) -> (usize, bool, bool) {
    let mut cur = base_cur.with_bounds(Bounds::new(start, limit));
    let mut saw_ws = false;
    let mut saw_eol = false;
    while let Some(b) = cur.peek() {
        if matches!(b, b' ' | b'\t') {
            saw_ws = true;
            cur.step(1);
        } else if matches!(b, b'\r' | b'\n') && !saw_eol {
            saw_ws = true;
            saw_eol = true;
            if b == b'\r' && cur.peek_rel(1) == Some(b'\n') {
                cur.step(2);
            } else {
                cur.step(1);
            }
        } else {
            break;
        }
    }
    (cur.pos(), saw_ws, saw_eol)
}

fn at_line_end_or_limit(store: &TextStore, pos: usize, limit: usize) -> (Option<usize>, usize) {
    let ws_end = skip_spaces_tabs(store, pos, limit);
    if ws_end >= limit {
        return (Some(limit), limit);
    }
    match store.byte_at(ws_end) {
        Some(b'\n') => {
            let end = (ws_end + 1).min(limit);
            (Some(end), end)
        }
        Some(b'\r') => {
            let end = if ws_end + 1 < limit && store.byte_at(ws_end + 1) == Some(b'\n') {
                ws_end + 2
            } else {
                ws_end + 1
            };
            (Some(end), end)
        }
        _ => (None, (ws_end + 1).min(limit)),
    }
}

fn scan_reference_def(
    store: &TextStore,
    bounds: Bounds,
    holes: crate::text::HoleSlice<'_>,
    allow_attrs: bool,
    at_prose_end: bool,
) -> Result<ParsedRefDef, Miss> {
    let limit = bounds.end;
    let base_cur = store.cursor_in_with_holes(bounds, holes);
    let mut lead_cur = base_cur;
    while matches!(lead_cur.peek(), Some(b' ' | b'\t')) {
        lead_cur.step(1);
    }
    let pos = lead_cur.pos();
    if lead_cur.peek() != Some(b'[') {
        return Err(Miss::Refused { at: pos });
    }

    let (label_outer, label_inner) = scan_link_label_cur(&base_cur, pos, limit, true)?;
    let mut colon_cur = base_cur.with_bounds(Bounds::new(label_outer.end, limit));
    if colon_cur.peek() != Some(b':') {
        return Err(Miss::Refused {
            at: (colon_cur.pos() + 1).min(limit),
        });
    }
    let colon_pos = colon_cur.pos();
    colon_cur.step(1);
    let after_colon = colon_cur.pos();

    let (dest_pos, _, _) = skip_ws_max_one_eol_cur(&base_cur, after_colon, limit);
    let dest_was_bracketed =
        base_cur.with_bounds(Bounds::new(dest_pos, limit)).peek() == Some(b'<');
    let (destination, after_dest) = scan_destination_cur(&base_cur, dest_pos, limit, false)?;
    let dest_bounds = Bounds::new(dest_pos, after_dest);
    let mut max_read = after_dest;

    let (dest_line_next, dest_eol_read) = at_line_end_or_limit(store, after_dest, limit);
    max_read = max_read.max(dest_eol_read);
    let (after_dest_ws, saw_ws_after_dest, eol_before_title) =
        skip_ws_max_one_eol_cur(&base_cur, after_dest, limit);
    max_read = max_read.max(after_dest_ws);

    let mut chosen_title: Option<(String, Bounds)> = None;
    let mut pos_after_title = after_dest;
    let mut line_next_after_title: Option<usize> = None;
    let mut title_exhausted = false;

    if saw_ws_after_dest
        && after_dest_ws < limit
        && matches!(
            base_cur
                .with_bounds(Bounds::new(after_dest_ws, limit))
                .peek(),
            Some(b'"' | b'\'' | b'(')
        )
    {
        match scan_title_cur(&base_cur, after_dest_ws, limit, false) {
            Ok(parsed_title) => {
                max_read = max_read.max(parsed_title.read_to);
                if parsed_title.exhausted && !at_prose_end {
                    title_exhausted = true;
                } else {
                    let abs_end = parsed_title.end_pos;
                    title_exhausted = parsed_title.exhausted;
                    let (direct_eol, title_eol_read) = at_line_end_or_limit(store, abs_end, limit);
                    max_read = max_read.max(title_eol_read);
                    chosen_title = Some((parsed_title.value, Bounds::new(after_dest_ws, abs_end)));
                    pos_after_title = abs_end;
                    line_next_after_title = direct_eol;
                }
            }
            Err(Miss::Exhausted { read_to }) => {
                max_read = max_read.max(read_to);
                title_exhausted = true;
            }
            Err(Miss::Refused { at }) => {
                max_read = max_read.max(at);
            }
        }
    }

    if allow_attrs {
        let probe_from = if chosen_title.is_some() {
            pos_after_title
        } else {
            after_dest
        };
        let (attr_ws_pos, saw_ws_for_attr, _) =
            skip_ws_max_one_eol_cur(&base_cur, probe_from, limit);
        max_read = max_read.max(attr_ws_pos);
        if (saw_ws_for_attr || chosen_title.is_some() || dest_was_bracketed)
            && base_cur.with_bounds(Bounds::new(attr_ws_pos, limit)).peek() == Some(b'{')
        {
            match scan_attributes_cur(&base_cur, attr_ws_pos, limit, false) {
                Ok(parsed_attr) => {
                    let abs_attr_end = parsed_attr.end_pos;
                    let (attr_eol_opt, attr_eol_read) =
                        at_line_end_or_limit(store, abs_attr_end, limit);
                    max_read = max_read.max(abs_attr_end).max(attr_eol_read);
                    if let Some(next_line) = attr_eol_opt {
                        let raw_label = base_cur.slice_str(label_inner);
                        return Ok(ParsedRefDef {
                            label_outer,
                            colon_pos,
                            label_norm: normalize_label(&raw_label),
                            destination,
                            dest_bounds,
                            dest_was_bracketed,
                            title: chosen_title,
                            attrs: Some((parsed_attr, Bounds::new(attr_ws_pos, abs_attr_end))),
                            next_pos: next_line,
                            read_to: max_read.max(next_line),
                        });
                    }
                }
                Err(Miss::Exhausted { read_to }) => {
                    max_read = max_read.max(read_to);
                    title_exhausted = true;
                }
                Err(Miss::Refused { at }) => {
                    max_read = max_read.max(at);
                }
            }
        }
    }

    if let (Some(title_pair), Some(next_line)) = (chosen_title.clone(), line_next_after_title) {
        let raw_label = base_cur.slice_str(label_inner);
        return Ok(ParsedRefDef {
            label_outer,
            colon_pos,
            label_norm: normalize_label(&raw_label),
            destination,
            dest_bounds,
            dest_was_bracketed,
            title: Some(title_pair),
            attrs: None,
            next_pos: next_line,
            read_to: max_read.max(next_line),
        });
    }

    if (!title_exhausted || at_prose_end) && (chosen_title.is_none() || eol_before_title) {
        if let Some(next_line) = dest_line_next {
            let raw_label = base_cur.slice_str(label_inner);
            return Ok(ParsedRefDef {
                label_outer,
                colon_pos,
                label_norm: normalize_label(&raw_label),
                destination,
                dest_bounds,
                dest_was_bracketed,
                title: None,
                attrs: None,
                next_pos: next_line,
                read_to: max_read.max(next_line),
            });
        }
    }

    if title_exhausted {
        Err(Miss::Exhausted {
            read_to: max_read.min(limit),
        })
    } else {
        Err(Miss::Refused {
            at: max_read.min(limit),
        })
    }
}

fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let from = probe.cursor.pos();
    let allow_attrs =
        probe.has_feature(Feature::Attributes) && probe.has_rule(RuleId::ATTRIBUTES_INLINE);
    let parsed = match scan_reference_def(
        probe.store,
        Bounds::new(from, probe.line_bounds.end),
        probe.holes,
        allow_attrs,
        !probe.prose_open,
    ) {
        Ok(def) => def,
        Err(miss) => return ProbeOutcome::Miss(miss),
    };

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
    let allow_esc = probe.has_rule(RuleId::CHAR_ESCAPE);
    let allow_ref = probe.has_rule(RuleId::CHAR_REFERENCE);
    let base_cur = probe
        .store
        .cursor_in_with_holes(Bounds::new(from, parsed.next_pos), probe.holes);
    probe.emit_delimiter(
        Bounds::new(parsed.label_outer.start, parsed.label_outer.start + 1),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::REFERENCE_DEF,
    );
    if parsed.label_outer.start + 1 < parsed.label_outer.end - 1 {
        let lbl_inner = Bounds::new(parsed.label_outer.start + 1, parsed.label_outer.end - 1);
        let delims = scan_str_delims_cur(&base_cur, lbl_inner, allow_esc, allow_ref);
        probe
            .sink
            .push_str_leaves(lbl_inner, &delims, RecTag::CONTENT, RuleId::REFERENCE_DEF);
    }
    probe.emit_delimiter(
        Bounds::new(parsed.label_outer.end - 1, parsed.label_outer.end),
        MarkRole::Close,
        MarkState::Paired,
        RuleId::REFERENCE_DEF,
    );
    probe.emit_delimiter(
        Bounds::new(parsed.colon_pos, parsed.colon_pos + 1),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::REFERENCE_DEF,
    );

    if parsed.dest_was_bracketed && parsed.dest_bounds.start + 2 <= parsed.dest_bounds.end {
        probe.emit_delimiter(
            Bounds::new(parsed.dest_bounds.start, parsed.dest_bounds.start + 1),
            MarkRole::Open,
            MarkState::Paired,
            RuleId::REFERENCE_DEF,
        );
        if parsed.dest_bounds.start + 1 < parsed.dest_bounds.end - 1 {
            let db_inner = Bounds::new(parsed.dest_bounds.start + 1, parsed.dest_bounds.end - 1);
            let delims = scan_str_delims_cur(&base_cur, db_inner, allow_esc, allow_ref);
            probe
                .sink
                .push_str_leaves(db_inner, &delims, RecTag::CONTENT, RuleId::REFERENCE_DEF);
        }
        probe.emit_delimiter(
            Bounds::new(parsed.dest_bounds.end - 1, parsed.dest_bounds.end),
            MarkRole::Close,
            MarkState::Paired,
            RuleId::REFERENCE_DEF,
        );
    } else if parsed.dest_bounds.start < parsed.dest_bounds.end {
        let delims = scan_str_delims_cur(&base_cur, parsed.dest_bounds, allow_esc, allow_ref);
        probe.sink.push_str_leaves(
            parsed.dest_bounds,
            &delims,
            RecTag::CONTENT,
            RuleId::REFERENCE_DEF,
        );
    }

    if let Some((_, t_bounds)) = parsed.title.clone() {
        if t_bounds.start + 2 <= t_bounds.end {
            probe.emit_delimiter(
                Bounds::new(t_bounds.start, t_bounds.start + 1),
                MarkRole::Open,
                MarkState::Paired,
                RuleId::REFERENCE_DEF,
            );
            if t_bounds.start + 1 < t_bounds.end - 1 {
                let tb_inner = Bounds::new(t_bounds.start + 1, t_bounds.end - 1);
                let delims = scan_str_delims_cur(&base_cur, tb_inner, allow_esc, allow_ref);
                probe.sink.push_str_leaves(
                    tb_inner,
                    &delims,
                    RecTag::CONTENT,
                    RuleId::REFERENCE_DEF,
                );
            }
            probe.emit_delimiter(
                Bounds::new(t_bounds.end - 1, t_bounds.end),
                MarkRole::Close,
                MarkState::Paired,
                RuleId::REFERENCE_DEF,
            );
        }
    }

    if let Some((pa, ab)) = parsed.attrs {
        probe
            .sink
            .push_parsed_attrs_frame(RuleId::ATTRIBUTES_INLINE, 1, ab, pa);
    }

    let def_end_no_eol = strip_line_end(
        probe.store,
        Bounds::new(parsed.label_outer.start, parsed.next_pos),
    );
    let def_end_trimmed =
        trim_end_spaces_tabs(probe.store, parsed.label_outer.start, def_end_no_eol);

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
