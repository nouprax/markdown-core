//! Isolated `L3` inline & block-tail attributes (`{#id .class k="v"}`) element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{
    ElemState, Feature, Miss, Phase, RecTag, RuleId, TapeAux, TapeRec, NONE_LINK,
};
use crate::kernel::probe::{
    BuiltChild, ByteMask, ClaimSink, ElemRole, ElementSpec, InlineHooks, InlineNodeAction,
    InlineOutcome, InlineProbe, LowerView, SemanticHooks, SPLIT_CONT_LEAF,
};
use crate::text::{RopeCursor, TextStore};
use crate::util::parts::{
    locate_tail_attributes, scan_attributes, scan_attributes_cur, scan_attributes_slice_cur,
    trim_end_spaces_tabs, ParsedAttrs,
};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::ATTRIBUTES_INLINE,
    name: "attributes_inline",
    phase: Phase::InlineLexical,
    feature: Some(Feature::Attributes),
    starts: ByteMask::of(b"{"),
    before: &[],
    after: &[],
    requires: &[],
    block: None,
    inline: Some(InlineHooks {
        peel_line_tail: Some(peel_line_tail),
        find_tail_start: Some(find_tail_attr_open),
        veto_cut_at: Some(veto_attr_cut),
        tail_end_bytes: ByteMask::of(b"}"),
        ..InlineHooks::simple(scan, None)
    }),
    semantic: SemanticHooks {
        role: ElemRole::InlineSidecar,
        lower,
        lower_block: None,
        lower_inline: Some(lower_inline),
        extend_folded: None,
        group_blocks: None,
        coalesce_inline: None,
        slots: &[],
        spell: None,
        command: None,
    },
};

const fn veto_attr_cut(
    _store: &TextStore,
    _span: (usize, usize, usize),
    (_prev2, prev1, byte): (u8, u8, u8),
) -> bool {
    matches!(prev1, b' ' | b'\t') && byte == b'{'
}

fn find_tail_attr_open(store: &TextStore, from: usize, line_no_eol: usize) -> Option<usize> {
    let line_s = store.line_start_from(from);
    locate_tail_attributes(store, line_s, line_no_eol).map(|(brace_pos, _)| brace_pos)
}

fn peel_line_tail_attributes(
    store: &TextStore,
    content_start: usize,
    line_end_no_eol: usize,
) -> Option<(usize, usize, ParsedAttrs)> {
    let (brace_pos, trimmed_end) = locate_tail_attributes(store, content_start, line_end_no_eol)?;
    let parsed = scan_attributes(store, brace_pos, trimmed_end, true).ok()?;
    if parsed.end_pos != trimmed_end {
        return None;
    }
    let text_end = trim_end_spaces_tabs(store, content_start, brace_pos);
    Some((text_end, brace_pos, parsed))
}

fn peel_line_tail(
    store: &TextStore,
    content_start: usize,
    line_end_no_eol: usize,
    sink: &mut ClaimSink,
) -> Option<(usize, Bounds)> {
    let (trimmed_end, brace_pos, parsed) =
        peel_line_tail_attributes(store, content_start, line_end_no_eol)?;
    let attr_bounds = Bounds::new(brace_pos, parsed.end_pos);
    sink.push_parsed_attrs_frame(RuleId::ATTRIBUTES_INLINE, 1, attr_bounds, parsed);
    Some((trimmed_end, attr_bounds))
}

fn scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() != Some(b'{') {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }

    // Inline attributes attach only immediately after an inline element declaring
    // `InlineHooks::attaches_inline_attrs`.
    if !probe.prev_attaches_attrs {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }
    probe.note_opened((pos + 1).min(probe.host_bounds.end));

    if let Some(ahead_res) = probe.ahead.find_attr_close(pos + 1, probe.host_bounds.end) {
        match ahead_res {
            Err(Miss::Exhausted { .. }) => {
                return InlineOutcome::Miss(Miss::Exhausted {
                    read_to: probe.host_bounds.end,
                });
            }
            Err(Miss::Refused { at }) => {
                return InlineOutcome::Miss(Miss::Refused {
                    at: (at + 1).min(probe.host_bounds.end),
                });
            }
            Ok((end, false, has_anchor)) => {
                probe.sink.push_parsed_attrs_leaves(
                    RuleId::ATTRIBUTES_INLINE,
                    Bounds::new(pos, end),
                    &[],
                    NONE_LINK,
                );
                return InlineOutcome::Atom {
                    next_pos: end,
                    read_to: end,
                    state: ElemState {
                        rule: RuleId::ATTRIBUTES_INLINE,
                        flag: 0,
                        word_a: u32::from(has_anchor),
                        word_b: 0,
                        aux: NONE_LINK,
                    },
                };
            }
            Ok((_end, true, _)) => {}
        }
    }

    let parsed = match scan_attributes_cur(&cur, pos, probe.host_bounds.end, false) {
        Ok(pa) => pa,
        Err(Miss::Exhausted { .. }) => {
            return InlineOutcome::Miss(Miss::Exhausted {
                read_to: probe.host_bounds.end,
            });
        }
        Err(Miss::Refused { at }) => {
            return InlineOutcome::Miss(Miss::Refused {
                at: (at + 1).min(probe.host_bounds.end),
            });
        }
    };

    let end = parsed.end_pos;
    let attr_slot = probe.push_attrs(parsed.attrs);
    let anc_slot = parsed.anchor.map_or(NONE_LINK, |anc| probe.push_text(anc));
    probe.sink.push_parsed_attrs_leaves(
        RuleId::ATTRIBUTES_INLINE,
        Bounds::new(pos, end),
        &parsed.inner_marks,
        anc_slot,
    );

    InlineOutcome::Atom {
        next_pos: end,
        read_to: end,
        state: ElemState {
            rule: RuleId::ATTRIBUTES_INLINE,
            flag: 0,
            word_a: u32::from(anc_slot != NONE_LINK),
            word_b: 0,
            aux: (1u32 << 31) | attr_slot,
        },
    }
}

fn resolve_aux_anchor(view: &LowerView<'_>) -> Option<String> {
    if let Some(anc) = view.leaves.iter().find_map(|leaf| {
        (leaf.flag == 1)
            .then(|| leaf.text.as_deref().map(str::to_string))
            .flatten()
    }) {
        return Some(anc);
    }
    let wt = view.window_tapes?;
    let full = view.actual_bounds;
    let start_p = wt.piece_index_at(full.start)?;
    let mut one_scratch = [TapeRec {
        tag: RecTag::SPACE,
        flag: 0,
        rule_or_depth: 0,
        rel_start: 0,
        rel_end: 0,
        link: NONE_LINK,
    }];
    let vacant_aux = TapeAux::default();
    let (p_bounds, p_tape, p_aux) = wt.piece_tape_at(start_p, &mut one_scratch, &vacant_aux)?;
    for rec in p_tape {
        if rec.tag != RecTag::ENTER && rec.tag != RecTag::EXIT && (rec.flag & !SPLIT_CONT_LEAF) == 1
        {
            let abs_s = p_bounds.start + rec.rel_start as usize;
            let abs_e = p_bounds.start + rec.rel_end as usize;
            if abs_s >= full.start
                && abs_e <= full.end
                && rec.link != NONE_LINK
                && rec.tag.as_delimiter().is_none()
            {
                if let Some(txt) = p_aux.texts.get(rec.link as usize) {
                    return Some(txt.to_string());
                }
            }
        }
    }
    None
}

fn expand_attr_token_bounds(
    full_cur: &RopeCursor<'_>,
    inner_lo: usize,
    inner_hi: usize,
    raw_lo: usize,
    raw_hi: usize,
) -> (usize, usize) {
    let mut tok_lo = raw_lo.clamp(inner_lo, inner_hi);
    while tok_lo > inner_lo {
        let Some((prev_p, prev_b)) = full_cur.prev_pos_before(inner_lo, tok_lo) else {
            break;
        };
        if matches!(prev_b, b' ' | b'\t' | b'\n' | b'\r') {
            break;
        }
        tok_lo = prev_p;
    }
    let mut tok_hi = raw_hi.clamp(tok_lo, inner_hi);
    let mut fwd = full_cur.with_bounds(Bounds::new(tok_hi, inner_hi));
    while let Some(b) = fwd.peek() {
        if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
            break;
        }
        fwd.step(1);
    }
    tok_hi = fwd.pos();
    (tok_lo, tok_hi)
}

fn lower_inline(
    view: &LowerView<'_>,
    state: ElemState,
    _children: Vec<BuiltChild>,
    _block_anc: Option<String>,
    _block_attrs: Attributes,
) -> InlineNodeAction {
    if view.omit_text_data {
        return InlineNodeAction::InlineAttrs {
            anchor: (state.word_a != 0).then(String::new),
            attrs: Attributes::default(),
        };
    }
    if state.aux != NONE_LINK && (state.aux & (1u32 << 31)) != 0 {
        let attrs = view
            .aux_attrs(state.aux & 0x7FFF_FFFF)
            .cloned()
            .unwrap_or_default();
        let anchor = if state.word_a == 0 {
            None
        } else {
            resolve_aux_anchor(view).or_else(|| {
                let full = view.actual_bounds;
                let cur = view.text.cursor_in_with_holes(full, view.holes);
                scan_attributes_cur(&cur, full.start, full.end, state.flag != 0)
                    .ok()
                    .and_then(|p| p.anchor)
            })
        };
        return InlineNodeAction::InlineAttrs { anchor, attrs };
    }
    if view.whole_in_window {
        let cur = view.text.cursor_in_with_holes(view.raw_bounds, view.holes);
        let (anchor, attrs) = match scan_attributes_cur(
            &cur,
            view.raw_bounds.start,
            view.raw_bounds.end,
            state.flag != 0,
        ) {
            Ok(parsed) => (parsed.anchor, parsed.attrs),
            Err(_) => (None, Attributes::default()),
        };
        return InlineNodeAction::InlineAttrs { anchor, attrs };
    }

    let full = view.actual_bounds;
    if full.end <= full.start + 2 {
        return InlineNodeAction::InlineAttrs {
            anchor: None,
            attrs: Attributes::default(),
        };
    }
    let inner_lo = full.start + 1;
    let inner_hi = full.end - 1;
    let full_cur = view.text.cursor_in_with_holes(full, view.holes);
    let (tok_lo, tok_hi) = expand_attr_token_bounds(
        &full_cur,
        inner_lo,
        inner_hi,
        view.bounds.start,
        view.bounds.end,
    );
    let win_attrs = if tok_lo < tok_hi {
        scan_attributes_slice_cur(&full_cur, tok_lo, tok_hi, state.flag != 0)
            .map_or_else(|_| Attributes::default(), |parsed| parsed.attrs)
    } else {
        Attributes::default()
    };
    let anchor = if state.word_a == 0 {
        None
    } else if let Some(anc_span) = view
        .window_tapes
        .and_then(|wt| wt.last_attr_anchor_span(inner_lo, full.end))
    {
        let (anc_lo, anc_hi) = expand_attr_token_bounds(
            &full_cur,
            inner_lo,
            inner_hi,
            anc_span.start.saturating_sub(1),
            anc_span.end,
        );
        scan_attributes_slice_cur(&full_cur, anc_lo, anc_hi, state.flag != 0)
            .ok()
            .and_then(|parsed| parsed.anchor)
    } else {
        scan_attributes_cur(&full_cur, full.start, full.end, state.flag != 0)
            .ok()
            .and_then(|parsed| parsed.anchor)
    };
    InlineNodeAction::InlineAttrs {
        anchor,
        attrs: win_attrs,
    }
}

fn lower(view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    Kind::Text {
        literal: view.raw_inline_literal(false, false, false),
    }
}
