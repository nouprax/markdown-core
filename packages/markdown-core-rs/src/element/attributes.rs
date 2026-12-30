//! Isolated `L3` inline & block-tail attributes (`{#id .class k="v"}`) element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{ElemState, Feature, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::probe::{
    BuiltChild, ByteMask, ClaimSink, ElemRole, ElementSpec, InlineHooks, InlineNodeAction,
    InlineOutcome, InlineProbe, LowerView, SemanticHooks,
};
use crate::text::TextStore;
use crate::util::parts::{scan_attributes, scan_attributes_cur, trim_end_spaces_tabs, ParsedAttrs};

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
    let trim_e = trim_end_spaces_tabs(store, from, line_no_eol);
    if trim_e <= from || store.byte_at(trim_e - 1) != Some(b'}') {
        return None;
    }
    if has_odd_prior_slashes(store, from, trim_e - 1) {
        return None;
    }

    let line_s = store.line_start_from(from);
    let mut search_hi = trim_e - 1;
    let has_quotes = store.has_quote_in(Bounds::new(line_s, trim_e));
    let mut cand_open: Option<usize> = None;
    let mut attempts = 0usize;

    while let Some(brace_at) = store.rfind_open_brace(line_s, search_hi) {
        if !has_odd_prior_slashes(store, line_s, brace_at) {
            if cand_open.is_none() {
                cand_open = Some(brace_at);
            }
            if !has_quotes {
                return Some(brace_at);
            }
            let cur = store.cursor_in(Bounds::new(brace_at, trim_e));
            if scan_attributes_cur(&cur, brace_at, trim_e, false).is_ok_and(|p| p.end_pos == trim_e)
            {
                return Some(brace_at);
            }
            attempts += 1;
            if attempts >= 4 {
                break;
            }
        }
        if brace_at <= line_s {
            break;
        }
        search_hi = brace_at;
    }
    cand_open
}

fn has_odd_prior_slashes(store: &TextStore, floor: usize, mut pos: usize) -> bool {
    let mut slashes = 0usize;
    while pos > floor && store.byte_at(pos - 1) == Some(b'\\') {
        slashes += 1;
        pos -= 1;
    }
    slashes % 2 == 1
}

fn peel_line_tail_attributes(
    store: &TextStore,
    content_start: usize,
    line_end_no_eol: usize,
) -> Option<(usize, usize, ParsedAttrs)> {
    let trimmed_end = trim_end_spaces_tabs(store, content_start, line_end_no_eol);
    if trimmed_end <= content_start || store.byte_at(trimmed_end - 1) != Some(b'}') {
        return None;
    }
    let mut candidates: Vec<usize> = Vec::new();
    let mut search_before = trimmed_end - 1;
    while let Some(brace_pos) = store.rfind_open_brace(content_start, search_before) {
        if !has_odd_prior_slashes(store, content_start, brace_pos) {
            candidates.push(brace_pos);
            let after_ws_or_start = brace_pos == content_start
                || matches!(store.byte_at(brace_pos - 1), Some(b' ' | b'\t'));
            if after_ws_or_start && !store.has_quote_in(Bounds::new(brace_pos + 1, trimmed_end - 1))
            {
                break;
            }
        }
        if brace_pos <= content_start {
            break;
        }
        search_before = brace_pos;
    }
    for &pos in candidates.iter().rev() {
        if let Ok(parsed) = scan_attributes(store, pos, trimmed_end, true) {
            if parsed.end_pos == trimmed_end {
                let text_end = trim_end_spaces_tabs(store, content_start, pos);
                return Some((text_end, pos, parsed));
            }
        }
    }
    None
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
            word_a: 0,
            word_b: 0,
            aux: (1u32 << 31) | attr_slot,
        },
    }
}

fn lower_inline(
    view: &LowerView<'_>,
    state: ElemState,
    _children: Vec<BuiltChild>,
    _block_anc: Option<String>,
    _block_attrs: Attributes,
) -> InlineNodeAction {
    if !view.whole_in_window {
        let attrs = if !view.omit_text_data && view.clip_window.is_some() {
            let clipped = view.slice_in(view.bounds);
            if clipped.is_empty() {
                Attributes::default()
            } else {
                Attributes {
                    classes: vec![clipped],
                    records: Vec::new(),
                }
            }
        } else {
            Attributes::default()
        };
        return InlineNodeAction::InlineAttrs {
            anchor: None,
            attrs,
        };
    }
    if state.aux != NONE_LINK && (state.aux & (1u32 << 31)) != 0 {
        if view.omit_text_data && state.flag == 0 {
            let has_anc = view.leaves.iter().any(|leaf| leaf.flag == 1);
            return InlineNodeAction::InlineAttrs {
                anchor: has_anc.then(String::new),
                attrs: Attributes::default(),
            };
        }
        let attrs = view
            .aux_attrs(state.aux & 0x7FFF_FFFF)
            .cloned()
            .unwrap_or_default();
        let anchor = view.leaves.iter().find_map(|leaf| {
            (leaf.flag == 1)
                .then(|| {
                    if view.omit_text_data {
                        Some(String::new())
                    } else {
                        leaf.text.as_deref().map(str::to_string)
                    }
                })
                .flatten()
        });
        return InlineNodeAction::InlineAttrs { anchor, attrs };
    }
    if view.omit_text_data {
        return InlineNodeAction::InlineAttrs {
            anchor: (state.word_a != 0).then(String::new),
            attrs: Attributes::default(),
        };
    }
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
    InlineNodeAction::InlineAttrs { anchor, attrs }
}

fn lower(view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    Kind::Text {
        literal: view.raw_inline_literal(false, false, false),
    }
}
