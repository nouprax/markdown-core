//! Isolated `L3` standalone and paragraph-tail block identifier (`#id#`) element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId};
use crate::kernel::probe::{
    BlockGroupEnv, BlockHooks, BlockPeerKind, BlockProbe, BlockSeqState, BlockSidecar, BuiltChild,
    ByteMask, ClaimSink, ElemRole, ElementSpec, FlowKind, LowerView, ProbeOutcome, SemanticHooks,
};
use crate::kernel::run::{advance_col_in, scan_indent};
use crate::text::TextStore;
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    is_blank_range, scan_indent_at, strip_line_end, trim_end_spaces_tabs, LinePos,
};

const fn peer_kind(state: ElemState) -> BlockPeerKind {
    BlockPeerKind::AnchorLine {
        alone: (state.flag & 2) != 0,
        blank_before: (state.flag & 4) != 0,
    }
}

const fn canonical_tile_state(state: ElemState) -> ElemState {
    ElemState {
        flag: state.flag & !4,
        ..state
    }
}

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::BLOCK_IDENTIFIER,
    name: "block_identifier",
    phase: Phase::FlowLeaf,
    feature: Some(Feature::BlockIdentifiers),
    starts: ByteMask::of(b"\t #"),
    before: &[RuleId::DEFINITION_TERM, RuleId::TABLE, RuleId::PARAGRAPH],
    after: &[],
    requires: &[],
    block: Some(BlockHooks {
        peer_kind,
        canonical_tile_state,
        can_interrupt_prose: false,
        peel_prose_tail: Some(peel_prose_tail),
        find_tail_start: Some(find_tail_block_id_open),
        tail_end_bytes: ByteMask::of(b"#"),
        ..BlockHooks::simple(open, None)
    }),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_block),
        group_blocks: Some(group_blocks),
        ..SemanticHooks::block(lower)
    },
};

fn find_tail_block_id_open(store: &TextStore, from: usize, line_no_eol: usize) -> Option<usize> {
    let trim_e = trim_end_spaces_tabs(store, from, line_no_eol);
    if trim_e < from + 3 || store.byte_at(trim_e - 1) != Some(b'#') {
        return None;
    }
    let scan_lim = trim_e.saturating_sub(257);
    let mut val_s = trim_e - 1;
    while val_s > scan_lim && store.byte_at(val_s - 1).is_some_and(is_block_id_char) {
        val_s -= 1;
    }
    if val_s == trim_e - 1 || val_s == 0 || store.byte_at(val_s - 1) != Some(b'#') {
        return None;
    }
    let hash_at = val_s - 1;
    let line_s = store.line_start_from(from);
    if crate::util::parts::skip_spaces_tabs(store, line_s, hash_at) == hash_at {
        return Some(from);
    }
    if hash_at > line_s && matches!(store.byte_at(hash_at - 1), Some(b' ' | b'\t')) {
        return Some(trim_end_spaces_tabs(store, from, hash_at).max(from));
    }
    None
}

const fn is_block_id_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-'
}

fn scan_block_id_token(
    store: &TextStore,
    start: usize,
    line_end_no_eol: usize,
) -> Option<(Bounds, String)> {
    let mut cur = store.cursor_in(Bounds::new(start, line_end_no_eol));
    if cur.peek() != Some(b'#') {
        return None;
    }
    cur.step(1);
    let id_start = cur.pos();
    let first = cur.peek()?;
    if !is_block_id_char(first) {
        return None;
    }
    cur.step(1);
    while cur.peek().is_some_and(is_block_id_char) {
        cur.step(1);
    }
    let id_end = cur.pos();
    if cur.peek() != Some(b'#') {
        return None;
    }
    cur.step(1);
    let token_end = cur.pos();
    if !is_blank_range(store, token_end, line_end_no_eol) {
        return None;
    }
    Some((
        Bounds::new(start, token_end),
        store.slice_str(Bounds::new(id_start, id_end)),
    ))
}

fn skip_line_holes(mut pos: usize, limit: usize, holes: crate::text::HoleSlice<'_>) -> usize {
    let idx = holes.partition_end_le(pos);
    for slot in &holes.spans()[idx..] {
        let h = slot.bounds;
        if h.start <= pos && pos < h.end {
            pos = h.end.min(limit);
        } else {
            break;
        }
    }
    pos
}

/// Peels a trailing `#id#` token from the end of a closing prose fallback block (`Paragraph`).
fn peel_prose_tail(
    store: &TextStore,
    prose_lines: &[Bounds],
    holes: crate::text::HoleSlice<'_>,
    clean_end: usize,
    sink: &mut ClaimSink,
) -> Option<usize> {
    let last_idx = prose_lines.len().checked_sub(1)?;
    let last_line = prose_lines[last_idx];
    let last_end = strip_line_end(store, last_line).min(clean_end);
    let last_start = skip_line_holes(last_line.start, last_end, holes);
    let id_end = trim_end_spaces_tabs(store, last_start, last_end);
    if id_end < last_start + 3 || store.byte_at(id_end - 1) != Some(b'#') {
        return None;
    }
    let mut val_start = id_end - 1;
    while val_start > last_start && store.byte_at(val_start - 1).is_some_and(is_block_id_char) {
        val_start -= 1;
    }
    if val_start == last_start
        || val_start == id_end - 1
        || store.byte_at(val_start - 1) != Some(b'#')
    {
        return None;
    }
    let id_start = val_start - 1;
    let before_ws = trim_end_spaces_tabs(store, last_start, id_start);
    let alone = before_ws == last_start;
    if !alone && before_ws == id_start {
        return None;
    }
    let trimmed_end = if alone {
        let line_zero = store
            .line_at(last_start)
            .and_then(|line| store.line_start(line))
            .unwrap_or(0);
        let col_at_start = advance_col_in(store, line_zero, last_start, 1, 0, 0);
        let (indent_cols, _) = scan_indent(
            store.cursor_in(Bounds::new(last_start, id_start)),
            col_at_start,
        );
        if indent_cols >= TAB_SIZE {
            return None;
        }
        if last_idx >= 1 {
            let prev_line = prose_lines[last_idx - 1];
            let prev_no_eol = strip_line_end(store, prev_line);
            let prev_start = skip_line_holes(prev_line.start, prev_no_eol, holes);
            trim_end_spaces_tabs(store, prev_start, prev_no_eol)
        } else {
            prose_lines[0].start
        }
    } else {
        before_ws
    };

    let id_bounds = Bounds::new(id_start, id_end);
    let id_val = store.slice_str(Bounds::new(val_start, id_end - 1));
    let text_slot = sink.push_text(id_val);
    #[allow(clippy::cast_possible_truncation)]
    sink.push_enter(
        id_bounds.start,
        ElemState {
            rule: RuleId::BLOCK_IDENTIFIER,
            flag: u16::from(alone),
            word_a: 0,
            word_b: (id_bounds.end - id_bounds.start) as u32,
            aux: text_slot,
        },
    );
    sink.push_leaf(
        Bounds::new(id_bounds.start, id_bounds.start + 1),
        RecTag::delimiter(MarkRole::Open, MarkState::Paired),
        0,
        RuleId::BLOCK_IDENTIFIER.0,
    );
    if id_bounds.start + 1 < id_bounds.end - 1 {
        sink.push_leaf(
            Bounds::new(id_bounds.start + 1, id_bounds.end - 1),
            RecTag::CONTENT,
            0,
            RuleId::BLOCK_IDENTIFIER.0,
        );
    }
    sink.push_leaf(
        Bounds::new(id_bounds.end - 1, id_bounds.end),
        RecTag::delimiter(MarkRole::Close, MarkState::Paired),
        0,
        RuleId::BLOCK_IDENTIFIER.0,
    );
    sink.push_exit(id_bounds.end, RuleId::BLOCK_IDENTIFIER);
    Some(trimmed_end)
}

fn is_near_def_body(probe: &BlockProbe<'_, '_>) -> bool {
    if !probe.has_feature(Feature::DefinitionLists) || !probe.has_rule(RuleId::DEFINITION_BODY) {
        return false;
    }
    let doc_len = probe.store.len_bytes();
    let mut pos = probe.line_bounds.end;
    let mut blanks = 0usize;
    while pos < doc_len && blanks <= 1 {
        let next_end = probe.store.next_line_end(pos).min(doc_len);
        let next_line = Bounds::new(pos, next_end);
        let Some(lp) = probe.continue_containers_on_line(next_line, probe.containers) else {
            return false;
        };
        let next_no_eol = strip_line_end(probe.store, next_line);
        if is_blank_range(probe.store, lp.pos, next_no_eol) {
            blanks += 1;
            if next_end <= pos {
                break;
            }
            pos = next_end;
            continue;
        }
        let (ind, nb) = scan_indent_at(probe.store, next_no_eol, lp);
        return ind < TAB_SIZE
            && probe.store.byte_at(nb.pos) == Some(b':')
            && (nb.pos + 1 >= next_no_eol
                || matches!(probe.store.byte_at(nb.pos + 1), Some(b' ' | b'\t')));
    }
    false
}

#[allow(clippy::cast_possible_truncation)]
fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let from = probe.cursor.pos();
    if probe.prose_open
        || (!probe.blank_before
            && probe.has_feature(Feature::Tables)
            && probe
                .prior_peer
                .is_some_and(|peer| peer.rule == RuleId::TABLE))
    {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (from + 1).min(probe.line_bounds.end),
        });
    }

    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent >= TAB_SIZE {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 1).min(probe.line_bounds.end),
        });
    }
    let Some((token_bounds, id_val)) = scan_block_id_token(probe.store, nb.pos, line_no_eol) else {
        return ProbeOutcome::Miss(Miss::Refused { at: line_no_eol });
    };

    if is_near_def_body(probe) {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (probe.line_bounds.end + 4).min(probe.store.len_bytes()),
        });
    }

    let doc_len = probe.store.len_bytes();
    let read_to = if probe.line_bounds.end >= doc_len {
        doc_len
    } else {
        let next_end = probe
            .store
            .next_line_end(probe.line_bounds.end)
            .min(doc_len);
        let next_line = Bounds::new(probe.line_bounds.end, next_end);
        let Some(lp) = probe.continue_containers_on_line(next_line, probe.containers) else {
            return ProbeOutcome::Miss(Miss::Refused { at: next_end });
        };
        let next_no_eol = strip_line_end(probe.store, next_line);
        if !is_blank_range(probe.store, lp.pos, next_no_eol) {
            return ProbeOutcome::Miss(Miss::Refused { at: next_end });
        }
        next_end
    };

    let id_slot = probe.push_text(id_val);
    if from < token_bounds.start {
        probe.emit_leaf(
            Bounds::new(from, token_bounds.start),
            RecTag::SPACE,
            0,
            RuleId::BLOCK_IDENTIFIER.0,
        );
    }
    probe.emit_delimiter(
        Bounds::new(token_bounds.start, token_bounds.start + 1),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::BLOCK_IDENTIFIER,
    );
    probe.emit_leaf(
        Bounds::new(token_bounds.start + 1, token_bounds.end - 1),
        RecTag::CONTENT,
        0,
        RuleId::BLOCK_IDENTIFIER.0,
    );
    probe.emit_delimiter(
        Bounds::new(token_bounds.end - 1, token_bounds.end),
        MarkRole::Close,
        MarkState::Paired,
        RuleId::BLOCK_IDENTIFIER,
    );

    let flag = 2u16 | (u16::from(probe.blank_before) << 2);
    ProbeOutcome::Claim {
        next_pos: line_no_eol,
        read_to,
        state: ElemState {
            rule: RuleId::BLOCK_IDENTIFIER,
            flag,
            word_a: (token_bounds.start - from) as u32,
            word_b: (token_bounds.end - token_bounds.start) as u32,
            aux: id_slot,
        },
        flow: FlowKind::OneLine,
    }
}

fn lower_block(
    view: &LowerView<'_>,
    state: ElemState,
    _children: Vec<BuiltChild>,
    _block_anc: Option<String>,
    _block_attrs: Attributes,
) -> BuiltChild {
    let id_str = view
        .aux_text(state.aux)
        .map(str::to_string)
        .or_else(|| {
            view.leaves
                .iter()
                .find_map(|l| l.text.as_deref().map(str::to_string))
        })
        .unwrap_or_default();
    let token_bounds = view
        .leaves
        .iter()
        .filter(|l| l.tag != RecTag::SPACE && l.tag != RecTag::PREFIX)
        .fold(None::<Bounds>, |acc, l| match acc {
            Some(b) => Some(Bounds::new(
                b.start.min(l.bounds.start),
                b.end.max(l.bounds.end),
            )),
            None => Some(l.bounds),
        })
        .unwrap_or(view.raw_bounds);
    BuiltChild::sidecar(
        RuleId::BLOCK_IDENTIFIER,
        ElemRole::Block,
        state,
        view.raw_bounds,
        BlockSidecar::BlockId {
            id: id_str,
            token_bounds,
        },
    )
}

fn blank_line_before(store: &TextStore, at: usize) -> bool {
    let mut index = at;
    let mut quotes = 0usize;
    while index > 0 && !matches!(store.byte_at(index - 1), Some(b'\n' | b'\r')) {
        index -= 1;
        if store.byte_at(index) == Some(b'>') {
            quotes += 1;
        }
    }
    if index == 0 {
        return false;
    }
    index -= 1;
    if index > 0 && store.byte_at(index) == Some(b'\n') && store.byte_at(index - 1) == Some(b'\r') {
        index -= 1;
    }
    while index > 0 && !matches!(store.byte_at(index - 1), Some(b'\n' | b'\r')) {
        index -= 1;
        match store.byte_at(index) {
            Some(b' ' | b'\t' | b'\r') => {}
            Some(b'>') if quotes > 0 => quotes -= 1,
            _ => return false,
        }
    }
    true
}

fn group_blocks(
    env: &BlockGroupEnv<'_>,
    children: &mut [BuiltChild],
    idx: usize,
    state: &mut BlockSeqState<'_>,
) -> Option<usize> {
    if children[idx].rule != RuleId::BLOCK_IDENTIFIER {
        return None;
    }
    if state.seen_blank_after_open {
        state.inner_loose = true;
    }
    let (tok_bounds, id_val) = match children[idx].sidecar.take() {
        Some(BlockSidecar::BlockId { id, token_bounds }) => (token_bounds, id),
        _ => (children[idx].raw_bounds, String::new()),
    };
    let line_raw_end = children[idx].raw_bounds.end;
    if !state.saw_first_non_blank {
        state.saw_first_non_blank = true;
        if let Some((open_line_end, ref mut item_anc)) = state.item_first_line_hook {
            if tok_bounds.start < open_line_end {
                **item_anc = Some(id_val);
                let span = env.leaf_span(tok_bounds.start, line_raw_end);
                state.last_untrimmed_end = Some(span.end);
                state.out.push(Node::new(
                    Kind::Paragraph {
                        content: Vec::new(),
                    },
                    span,
                ));
                state.tail_blank = false;
                state.last_blank_no_eol = None;
                state.out_had_tail_blank = false;
                state.can_extend_blank_tail = true;
                state.out_absorbs_tail_blank = false;
                state.out_accepts_block_id = false;
                return Some(idx + 1);
            }
        }
    }

    let can_name_prev = (state.out_had_tail_blank
        || blank_line_before(env.store, tok_bounds.start))
        && state.out_accepts_block_id
        && state.out.last().is_some_and(|prev| prev.anchor.is_none());
    if can_name_prev {
        if let Some(prev) = state.out.last_mut() {
            prev.anchor = Some(id_val);
            prev.span.end = tok_bounds.end.max(prev.span.start);
            state.last_untrimmed_end = Some(prev.span.end);
        }
        state.can_extend_blank_tail = false;
        state.out_absorbs_tail_blank = false;
        state.out_accepts_block_id = false;
    } else {
        let raw_tok = format!("#{id_val}#");
        let tok_span = env.leaf_span(tok_bounds.start, tok_bounds.end);
        let para_span = env.leaf_span(tok_bounds.start, line_raw_end);
        state.last_untrimmed_end = Some(para_span.end);
        state.out.push(Node::new(
            Kind::Paragraph {
                content: vec![Node::new(Kind::Text { literal: raw_tok }, tok_span)],
            },
            para_span,
        ));
        state.can_extend_blank_tail = true;
        state.out_absorbs_tail_blank = false;
        state.out_accepts_block_id = false;
    }
    state.tail_blank = false;
    state.last_blank_no_eol = None;
    state.out_had_tail_blank = false;
    Some(idx + 1)
}

fn lower(view: &LowerView<'_>, state: ElemState, _children: Vec<Node>) -> Kind {
    let id = view.aux_text(state.aux).unwrap_or("");
    let tok_start = (view.raw_bounds.start + state.word_a as usize).max(view.bounds.start);
    let tok_end = (tok_start + state.word_b as usize)
        .max(tok_start)
        .min(view.bounds.end);
    Kind::Paragraph {
        content: vec![Node::new(
            Kind::Text {
                literal: format!("#{id}#"),
            },
            Bounds::new(tok_start, tok_end),
        )],
    }
}
