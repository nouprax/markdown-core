//! Isolated `L3` GFM table (`| h |` + `| - |` + body rows) element.

use crate::ast::{Attributes, Bounds, Flow, Kind, Node};
use crate::contract::{
    ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::probe::{
    pick_prose_slice_cut, BlockHooks, BlockPeerKind, BlockProbe, BuiltChild, ByteMask, ContOutcome,
    DraftEvent, ElementSpec, FlowKind, LowerView, ProbeOutcome, SemanticHooks, SliceHoldProbe,
    SliceLimits, SliceResume, SliceRewind, SliceStepOut,
};
use crate::text::TextStore;
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    scan_indent_at, skip_spaces_tabs, strip_line_end, trim_end_spaces_tabs, LinePos,
};
use crate::util::row::RowScan;

const fn table_peer_kind(state: ElemState) -> BlockPeerKind {
    BlockPeerKind::Table { cols: state.word_a }
}

const fn row_peer_kind(state: ElemState) -> BlockPeerKind {
    BlockPeerKind::TableRow {
        is_head: state.flag != 0,
        cols: state.word_a,
    }
}

const fn cell_peer_kind(_: ElemState) -> BlockPeerKind {
    BlockPeerKind::TableCell
}

fn table_shell_of(_view: &LowerView<'_>, _state: ElemState, _sealed: bool) -> (Kind, u32, bool) {
    (
        Kind::Table {
            columns: Vec::new(),
            head: Vec::new(),
            content: Vec::new(),
        },
        1,
        true,
    )
}

fn row_shell_of(_view: &LowerView<'_>, _state: ElemState, _sealed: bool) -> (Kind, u32, bool) {
    (Kind::TableRow { cells: Vec::new() }, 0, true)
}

fn cell_shell_of(_view: &LowerView<'_>, _state: ElemState, _sealed: bool) -> (Kind, u32, bool) {
    (
        Kind::TableCell {
            content: Vec::new(),
        },
        0,
        true,
    )
}

fn table_delim_bounds(store: &TextStore, raw_bounds: Bounds, state: ElemState) -> Bounds {
    if (state.flag & 2) != 0 {
        return raw_bounds;
    }
    let doc_len = store.len_bytes();
    let line_end = store.next_line_end(raw_bounds.start).min(doc_len);
    if line_end < doc_len {
        let next_end = store.next_line_end(line_end).min(doc_len);
        let no_eol = strip_line_end(store, Bounds::new(line_end, next_end));
        return Bounds::new(line_end, no_eol);
    }
    Bounds::new(line_end, line_end)
}

fn table_columns_in_delim(
    store: &TextStore,
    delim_bounds: Bounds,
    holes: crate::text::HoleSlice<'_>,
    state: ElemState,
    cols: core::ops::Range<usize>,
) -> Vec<Flow> {
    if cols.start >= cols.end {
        return Vec::new();
    }
    if (state.flag & 2) != 0 {
        return parse_align_flows_slice(store, delim_bounds, holes, cols);
    }
    let end = if state.word_a > 0 {
        cols.end.min(state.word_a as usize)
    } else {
        cols.end
    };
    let start = cols.start.min(end);
    if start < end && delim_bounds.start < delim_bounds.end {
        let flows = parse_align_flows_slice(store, delim_bounds, holes, start..end);
        if !flows.is_empty() {
            return flows;
        }
        if start > 0 && !parse_align_flows_slice(store, delim_bounds, holes, 0..1).is_empty() {
            return Vec::new();
        }
    }
    if state.word_a > 0 {
        let total = state.word_a as usize;
        let fb_end = cols.end.min(total);
        let fb_start = cols.start.min(fb_end);
        vec![Flow::None; fb_end - fb_start]
    } else {
        Vec::new()
    }
}

fn table_columns(
    view: &LowerView<'_>,
    state: ElemState,
    cols: core::ops::Range<usize>,
) -> Vec<Flow> {
    let delim = table_delim_bounds(view.text, view.raw_bounds, state);
    table_columns_in_delim(view.text, delim, view.holes, state, cols)
}

fn same_rel_holes(
    old_d: Bounds,
    old_holes: crate::text::HoleSlice<'_>,
    new_d: Bounds,
    new_holes: crate::text::HoleSlice<'_>,
) -> Option<usize> {
    let mut old_iter = old_holes
        .spans()
        .iter()
        .map(|s| s.bounds)
        .filter(|h| h.end > old_d.start && h.start < old_d.end)
        .map(|h| {
            (
                h.start.saturating_sub(old_d.start),
                h.end.min(old_d.end).saturating_sub(old_d.start),
            )
        });
    let mut new_iter = new_holes
        .spans()
        .iter()
        .map(|s| s.bounds)
        .filter(|h| h.end > new_d.start && h.start < new_d.end)
        .map(|h| {
            (
                h.start.saturating_sub(new_d.start),
                h.end.min(new_d.end).saturating_sub(new_d.start),
            )
        });
    let mut max_rel_end = 0usize;
    loop {
        match (old_iter.next(), new_iter.next()) {
            (Some(oh), Some(nh)) if oh == nh => {
                max_rel_end = max_rel_end.max(oh.1);
            }
            (None, None) => return Some(max_rel_end),
            _ => return None,
        }
    }
}

fn same_table_columns(
    (old_store, old_d, old_holes, old_state): (
        &TextStore,
        Bounds,
        crate::text::HoleSlice<'_>,
        ElemState,
    ),
    (new_store, new_d, new_holes, new_state): (
        &TextStore,
        Bounds,
        crate::text::HoleSlice<'_>,
        ElemState,
    ),
    (kept_pref, kept_suff): (usize, usize),
) -> bool {
    if old_state.word_a != new_state.word_a || (old_state.flag & 2) != (new_state.flag & 2) {
        return false;
    }
    let old_len = old_d.end.saturating_sub(old_d.start);
    let new_len = new_d.end.saturating_sub(new_d.start);
    let Some(hole_rel_end) = same_rel_holes(old_d, old_holes, new_d, new_holes) else {
        return table_columns_in_delim(old_store, old_d, old_holes, old_state, 0..usize::MAX)
            == table_columns_in_delim(new_store, new_d, new_holes, new_state, 0..usize::MAX);
    };
    let pref = kept_pref.min(old_len).min(new_len);
    let suff = kept_suff
        .min(old_len.saturating_sub(pref))
        .min(new_len.saturating_sub(pref));

    let mut pipe_lo = 0usize;
    if pref > hole_rel_end {
        let mut p = pref;
        while p > hole_rel_end {
            p -= 1;
            if old_store.byte_at(old_d.start + p) == Some(b'|') {
                let mut k = p;
                let mut saw_dash = false;
                while k > hole_rel_end {
                    k -= 1;
                    let b = old_store.byte_at(old_d.start + k).unwrap_or(0);
                    if b == b'-' {
                        saw_dash = true;
                        break;
                    }
                    if !matches!(b, b' ' | b'\t' | b':' | b'|') {
                        break;
                    }
                }
                if saw_dash {
                    pipe_lo = p;
                }
                break;
            }
        }
    }

    let mut cut_suff = 0usize;
    if suff > 0 {
        let mut s = suff;
        while s > 0 {
            if old_store.byte_at(old_d.end - s) == Some(b'|')
                && old_len - s + 1 > pipe_lo + 1
                && new_len - s + 1 > pipe_lo + 1
            {
                cut_suff = s - 1;
                break;
            }
            s -= 1;
        }
    }

    if pipe_lo == 0 && cut_suff == 0 {
        return table_columns_in_delim(old_store, old_d, old_holes, old_state, 0..usize::MAX)
            == table_columns_in_delim(new_store, new_d, new_holes, new_state, 0..usize::MAX);
    }

    let sub_old_holes = if pipe_lo > 0 {
        crate::text::HoleSlice::NONE
    } else {
        old_holes
    };
    let sub_new_holes = if pipe_lo > 0 {
        crate::text::HoleSlice::NONE
    } else {
        new_holes
    };
    parse_align_flows_in(
        old_store,
        Bounds::new(old_d.start + pipe_lo, old_d.end - cut_suff),
        sub_old_holes,
    ) == parse_align_flows_in(
        new_store,
        Bounds::new(new_d.start + pipe_lo, new_d.end - cut_suff),
        sub_new_holes,
    )
}

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::TABLE,
    name: "table",
    phase: Phase::FlowLeaf,
    feature: Some(Feature::Tables),
    starts: ByteMask::ALL,
    before: &[RuleId::PARAGRAPH],
    after: &[],
    requires: &[RuleId::TABLE_ROW, RuleId::TABLE_CELL],
    block: Some(BlockHooks {
        step_slice: Some(step_delim_slice),
        slice_holds: Some(delim_slice_holds),
        peer_kind: table_peer_kind,
        shell_of: Some(table_shell_of),
        table_columns: Some(table_columns),
        table_delim_bounds: Some(table_delim_bounds),
        same_table_columns: Some(same_table_columns),
        ..BlockHooks::simple(open, Some(cont))
    }),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_table_block),
        extend_folded: Some(extend_folded_table),
        ..SemanticHooks::block(lower)
    },
};

pub const ROW_SPEC: ElementSpec = ElementSpec {
    id: RuleId::TABLE_ROW,
    name: "table_row",
    phase: Phase::FlowLeaf,
    feature: Some(Feature::Tables),
    starts: ByteMask::NONE,
    before: &[],
    after: &[],
    requires: &[RuleId::TABLE_CELL],
    block: Some(BlockHooks {
        step_slice: Some(step_row_slice),
        slice_holds: Some(row_slice_holds),
        peer_kind: row_peer_kind,
        shell_of: Some(row_shell_of),
        can_interrupt_prose: false,
        ..BlockHooks::simple(refuse_sub_open, None)
    }),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_row_block),
        ..SemanticHooks::block(lower_row)
    },
};

pub const CELL_SPEC: ElementSpec = ElementSpec {
    id: RuleId::TABLE_CELL,
    name: "table_cell",
    phase: Phase::FlowLeaf,
    feature: Some(Feature::Tables),
    starts: ByteMask::NONE,
    before: &[],
    after: &[],
    requires: &[],
    block: Some(BlockHooks {
        peer_kind: cell_peer_kind,
        shell_of: Some(cell_shell_of),
        can_interrupt_prose: false,
        host_delim: Some(b'|'),
        ..BlockHooks::simple(refuse_sub_open, None)
    }),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_cell_block),
        ..SemanticHooks::block(lower_cell)
    },
};

fn refuse_sub_open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    ProbeOutcome::Miss(Miss::Refused {
        at: probe.cursor.pos(),
    })
}

fn scan_row_range(store: &TextStore, start: usize, end: usize) -> RowScan {
    store.row(Bounds::new(start, end))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RowCutPick {
    Whole,
    AfterPipe { cut_at: usize },
    MidCell { cut_at: usize },
}

const fn mix_roll(h: u64, b: u8) -> u64 {
    (h ^ (b as u64)).wrapping_mul(0x0100_0000_01B3)
}

fn hash8_at(store: &TextStore, from: usize, limit: usize) -> usize {
    let mut cur = store.cursor_in(Bounds::new(from, (from + 8).min(limit)));
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    while let Some(b) = cur.peek() {
        h = mix_roll(h, b);
        cur.step(1);
    }
    #[allow(clippy::cast_possible_truncation)]
    let out = h as usize;
    out
}

fn find_row_cut(
    store: &TextStore,
    table_opt: Option<&crate::kernel::table::PhaseTable>,
    from: usize,
    line_no_eol: usize,
    limits: SliceLimits<'_>,
    start_mid_cell: bool,
) -> (RowCutPick, usize) {
    let (row_cells, row_bytes) = limits.row_limits;
    if row_bytes == 0 {
        let Some(prior_fn) = limits.prior_cut else {
            return (RowCutPick::Whole, 0);
        };
        if line_no_eol.saturating_sub(from) <= 1 || prior_fn(from + 1, line_no_eol).is_none() {
            return (RowCutPick::Whole, 0);
        }
        let mut cur = store.cursor_in(Bounds::new(from, line_no_eol));
        if !start_mid_cell {
            while matches!(cur.peek(), Some(b' ' | b'\t')) {
                cur.step(1);
            }
            if cur.peek() == Some(b'|') {
                cur.step(1);
            }
        }
        let mut cell_start = cur.pos();
        let mut prev_slash = start_mid_cell && from > 0 && store.byte_at(from - 1) == Some(b'\\');
        while let Some(byte) = cur.peek() {
            let pos = cur.pos();
            if byte == b'|' && !prev_slash {
                if let Some(table) = table_opt {
                    if let Some((cut_at, cut_read_to)) = pick_prose_slice_cut(
                        store,
                        table,
                        (cell_start.max(from), pos),
                        (0, Some(prior_fn)),
                        false,
                        RuleId::TABLE_CELL,
                    ) {
                        if cut_at > from && cut_at < pos {
                            return (RowCutPick::MidCell { cut_at }, cut_read_to);
                        }
                    }
                }
                cur.step(1);
                let after_pipe = cur.pos();
                let rest_ws = skip_spaces_tabs(store, after_pipe, line_no_eol);
                if rest_ws >= line_no_eol {
                    break;
                }
                if after_pipe > from && prior_fn(after_pipe, after_pipe + 1) == Some(after_pipe) {
                    return (RowCutPick::AfterPipe { cut_at: after_pipe }, rest_ws + 1);
                }
                cell_start = after_pipe;
                prev_slash = false;
                continue;
            }
            prev_slash = byte == b'\\';
            cur.step(1);
        }
        if let Some(table) = table_opt {
            if let Some((cut_at, cut_read_to)) = pick_prose_slice_cut(
                store,
                table,
                (cell_start.max(from), line_no_eol),
                (0, Some(prior_fn)),
                false,
                RuleId::TABLE_CELL,
            ) {
                if cut_at > from && cut_at < line_no_eol {
                    return (RowCutPick::MidCell { cut_at }, cut_read_to);
                }
            }
        }
        return (RowCutPick::Whole, 0);
    }
    let cell_span = limits.prose_span.max(row_bytes / 2);
    let max_cell = SliceLimits::most_span(cell_span).max(8);
    if line_no_eol.saturating_sub(from) <= row_bytes && line_no_eol.saturating_sub(from) <= max_cell
    {
        return (RowCutPick::Whole, 0);
    }

    if !start_mid_cell && row_bytes <= max_cell {
        let lo_pipe = from + (row_bytes / 2).max(1);
        let hi_pipe = (from + row_bytes + (row_bytes / 2).max(1))
            .min(from + max_cell)
            .min(line_no_eol);
        if lo_pipe < hi_pipe {
            if let Some(snapped) = limits.prior_cut.and_then(|f| f(lo_pipe, hi_pipe)) {
                if snapped > from
                    && snapped < line_no_eol
                    && store.byte_at(snapped - 1) == Some(b'|')
                    && (snapped < 2 || store.byte_at(snapped - 2) != Some(b'\\'))
                    && skip_spaces_tabs(store, snapped, line_no_eol) < line_no_eol
                {
                    return (RowCutPick::AfterPipe { cut_at: snapped }, snapped);
                }
            }
        }
    }

    let mut cur = store.cursor_in(Bounds::new(from, line_no_eol));
    if !start_mid_cell {
        while matches!(cur.peek(), Some(b' ' | b'\t')) {
            cur.step(1);
        }
        if cur.peek() == Some(b'|') {
            cur.step(1);
        }
    }

    let mut cell_start = cur.pos();
    let mut prev_slash = start_mid_cell && from > 0 && store.byte_at(from - 1) == Some(b'\\');
    let mut saw_pipe = false;

    while let Some(byte) = cur.peek() {
        let pos = cur.pos();
        if pos.saturating_sub(cell_start) > max_cell {
            if saw_pipe && cell_start > from {
                return (RowCutPick::AfterPipe { cut_at: cell_start }, pos);
            }
            if let Some(table) = table_opt {
                if let Some((cut_at, cut_read_to)) = pick_prose_slice_cut(
                    store,
                    table,
                    (cell_start.max(from), line_no_eol),
                    (cell_span, limits.prior_cut),
                    false,
                    RuleId::TABLE_CELL,
                ) {
                    if cut_at > from && cut_at < line_no_eol {
                        return (RowCutPick::MidCell { cut_at }, cut_read_to);
                    }
                }
            }
        }
        if byte == b'|' && !prev_slash {
            cur.step(1);
            let after_pipe = cur.pos();
            let rest_ws = skip_spaces_tabs(store, after_pipe, line_no_eol);
            if rest_ws >= line_no_eol {
                break;
            }
            let rel_len = after_pipe - from;
            let div = row_cells.max(1);
            if rel_len >= row_bytes
                || (rel_len >= (row_bytes / 2).max(1)
                    && hash8_at(store, after_pipe, line_no_eol).is_multiple_of(div))
            {
                return (RowCutPick::AfterPipe { cut_at: after_pipe }, rest_ws + 1);
            }
            saw_pipe = true;
            cell_start = after_pipe;
            prev_slash = false;
            continue;
        }
        prev_slash = byte == b'\\';
        cur.step(1);
    }

    if line_no_eol.saturating_sub(cell_start.max(from)) > max_cell {
        if saw_pipe && cell_start > from {
            return (RowCutPick::AfterPipe { cut_at: cell_start }, line_no_eol);
        }
        if let Some(table) = table_opt {
            if let Some((cut_at, cut_read_to)) = pick_prose_slice_cut(
                store,
                table,
                (cell_start.max(from), line_no_eol),
                (cell_span, limits.prior_cut),
                false,
                RuleId::TABLE_CELL,
            ) {
                if cut_at > from && cut_at < line_no_eol {
                    return (RowCutPick::MidCell { cut_at }, cut_read_to);
                }
            }
        }
    }

    (RowCutPick::Whole, 0)
}

fn find_row_cut_in_probe(
    probe: &mut BlockProbe<'_, '_>,
    from: usize,
    line_no_eol: usize,
    start_mid_cell: bool,
) -> RowCutPick {
    let Some(limits) = probe.slice_limits else {
        return RowCutPick::Whole;
    };
    let (pick, cut_read_to) = find_row_cut(
        probe.store,
        probe.table_opt,
        from,
        line_no_eol,
        limits,
        start_mid_cell,
    );
    if cut_read_to > 0 {
        probe
            .sink
            .note_read(cut_read_to.min(probe.store.len_bytes()));
    }
    pick
}

fn emit_one_cell_slice(
    probe: &mut BlockProbe<'_, '_>,
    raw_s: usize,
    raw_e: usize,
    from_prev: bool,
    to_next: bool,
) {
    let trim_s = if from_prev {
        raw_s
    } else {
        skip_spaces_tabs(probe.store, raw_s, raw_e)
    };
    let trim_e = if to_next {
        raw_e
    } else {
        trim_end_spaces_tabs(probe.store, trim_s, raw_e)
    };
    if !from_prev {
        probe.emit_enter(
            raw_s,
            ElemState {
                rule: RuleId::TABLE_CELL,
                ..ElemState::default()
            },
        );
    }
    if trim_s < trim_e || from_prev || to_next {
        probe.emit_linked_host(
            Bounds::new(trim_s, trim_e.max(trim_s)),
            0,
            Some(b'|'),
            (from_prev, to_next),
        );
    }
    if !to_next {
        probe.emit_exit(raw_e, RuleId::TABLE_CELL);
    }
}

fn emit_row_slice_events(
    probe: &mut BlockProbe<'_, '_>,
    row_s: usize,
    scan_hi: usize,
    (at_row_start, start_mid_cell, end_mid_cell, at_row_end): (bool, bool, bool, bool),
) -> usize {
    let mut cur = probe.store.cursor_in(Bounds::new(row_s, scan_hi));
    if at_row_start {
        while matches!(cur.peek(), Some(b' ' | b'\t')) {
            cur.step(1);
        }
        if cur.peek() == Some(b'|') {
            let p_at = cur.pos();
            cur.step(1);
            probe.emit_delimiter(
                Bounds::new(p_at, p_at + 1),
                MarkRole::Open,
                MarkState::Paired,
                RuleId::TABLE_ROW,
            );
        }
    }

    let mut closed_cells = 0usize;
    let mut cell_s = cur.pos();
    let mut in_cell_from_prev = start_mid_cell;
    let mut prev_slash =
        start_mid_cell && cell_s > 0 && probe.store.byte_at(cell_s - 1) == Some(b'\\');

    while let Some(byte) = cur.peek() {
        if byte == b'|' && !prev_slash {
            let pipe_at = cur.pos();
            emit_one_cell_slice(probe, cell_s, pipe_at, in_cell_from_prev, false);
            closed_cells += 1;
            in_cell_from_prev = false;
            cur.step(1);
            probe.emit_delimiter(
                Bounds::new(pipe_at, pipe_at + 1),
                MarkRole::Open,
                MarkState::Paired,
                RuleId::TABLE_ROW,
            );
            cell_s = cur.pos();
            prev_slash = false;
            continue;
        }
        prev_slash = byte == b'\\';
        cur.step(1);
    }

    let tail_ws = skip_spaces_tabs(probe.store, cell_s, scan_hi);
    if end_mid_cell {
        emit_one_cell_slice(probe, cell_s, scan_hi, in_cell_from_prev, true);
    } else if at_row_end
        && (in_cell_from_prev || tail_ws < scan_hi || (closed_cells == 0 && cell_s <= scan_hi))
    {
        emit_one_cell_slice(probe, cell_s, scan_hi, in_cell_from_prev, false);
        closed_cells += 1;
    }

    closed_cells
}

fn emit_table_row_events(
    probe: &mut BlockProbe<'_, '_>,
    row_start: usize,
    row_end: usize,
    is_head: bool,
    table_cols: u32,
) -> usize {
    let lead = skip_spaces_tabs(probe.store, row_start, row_end);
    if row_start < lead {
        probe.emit_leaf(
            Bounds::new(row_start, lead),
            RecTag::SPACE,
            0,
            RuleId::TABLE.0,
        );
    }
    let row_trim_end = trim_end_spaces_tabs(probe.store, lead, row_end);
    probe.emit_enter(
        lead,
        ElemState {
            rule: RuleId::TABLE_ROW,
            flag: u16::from(is_head),
            word_a: table_cols,
            word_b: 0,
            aux: NONE_LINK,
        },
    );

    let mut pos = lead;
    if pos < row_trim_end && probe.store.byte_at(pos) == Some(b'|') {
        probe.emit_delimiter(
            Bounds::new(pos, pos + 1),
            MarkRole::Open,
            MarkState::Paired,
            RuleId::TABLE_ROW,
        );
        pos += 1;
    }

    let mut closed_cells = 0usize;
    while pos < row_trim_end {
        let cell_raw_start = pos;
        let mut cur = probe.store.cursor_in(Bounds::new(pos, row_trim_end));
        let mut prev_slash = false;
        let mut pipe_at: Option<usize> = None;
        while let Some(b) = cur.peek() {
            if b == b'|' && !prev_slash {
                pipe_at = Some(cur.pos());
                break;
            }
            prev_slash = b == b'\\';
            cur.step(1);
        }

        let cell_raw_end = pipe_at.unwrap_or(row_end);
        let cell_lead = skip_spaces_tabs(probe.store, cell_raw_start, cell_raw_end);
        let cell_trail = trim_end_spaces_tabs(probe.store, cell_lead, cell_raw_end);
        let cell_span = Bounds::new(cell_raw_start, cell_raw_end);

        probe.emit_enter(
            cell_span.start,
            ElemState {
                rule: RuleId::TABLE_CELL,
                flag: 0,
                word_a: 0,
                word_b: 0,
                aux: NONE_LINK,
            },
        );
        if cell_lead < cell_trail {
            probe.emit_host(Bounds::new(cell_lead, cell_trail), 0, Some(b'|'));
        }
        probe.emit_exit(cell_span.end, RuleId::TABLE_CELL);
        closed_cells += 1;

        if let Some(p_pos) = pipe_at {
            probe.emit_delimiter(
                Bounds::new(p_pos, p_pos + 1),
                MarkRole::Open,
                MarkState::Paired,
                RuleId::TABLE_ROW,
            );
            pos = p_pos + 1;
        } else {
            pos = row_end;
            break;
        }
    }

    let space_start = pos.max(row_trim_end);
    if space_start < row_end {
        probe.emit_leaf(
            Bounds::new(space_start, row_end),
            RecTag::SPACE,
            2,
            RuleId::TABLE_ROW.0,
        );
    }
    probe.emit_exit(row_end, RuleId::TABLE_ROW);
    closed_cells
}

fn emit_delim_slice_events(
    probe: &mut BlockProbe<'_, '_>,
    from: usize,
    to_pos: usize,
    (at_line_start, start_mid_cell, is_whole): (bool, bool, bool),
) -> (usize, bool) {
    let mut cur = probe.store.cursor_in(Bounds::new(from, to_pos));
    let mut saw_any_content = !at_line_start;
    let mut saw_lead_pipe = !at_line_start;
    let mut in_cell_with_dash = start_mid_cell;
    let mut closed_cells = 0usize;
    while let Some(b) = cur.peek() {
        let pos = cur.pos();
        match b {
            b' ' | b'\t' => {
                cur.step(1);
                while matches!(cur.peek(), Some(b' ' | b'\t')) {
                    cur.step(1);
                }
                probe.emit_leaf(
                    Bounds::new(pos, cur.pos()),
                    RecTag::SPACE,
                    0,
                    RuleId::TABLE.0,
                );
            }
            b'|' => {
                cur.step(1);
                if !saw_any_content && !saw_lead_pipe {
                    saw_lead_pipe = true;
                } else if in_cell_with_dash {
                    closed_cells += 1;
                    in_cell_with_dash = false;
                }
                probe.emit_delimiter(
                    Bounds::new(pos, pos + 1),
                    MarkRole::Open,
                    MarkState::Paired,
                    RuleId::TABLE,
                );
            }
            b':' => {
                saw_any_content = true;
                cur.step(1);
                probe.emit_delimiter(
                    Bounds::new(pos, pos + 1),
                    MarkRole::Open,
                    MarkState::Paired,
                    RuleId::TABLE,
                );
            }
            b'-' => {
                saw_any_content = true;
                in_cell_with_dash = true;
                cur.step(1);
                while cur.peek() == Some(b'-') {
                    cur.step(1);
                }
                probe.emit_delimiter(
                    Bounds::new(pos, cur.pos()),
                    MarkRole::Open,
                    MarkState::Paired,
                    RuleId::TABLE,
                );
            }
            _ => {
                saw_any_content = true;
                cur.step(1);
                probe.emit_leaf(
                    Bounds::new(pos, cur.pos()),
                    RecTag::CONTENT,
                    0,
                    RuleId::TABLE.0,
                );
            }
        }
    }
    if is_whole && in_cell_with_dash {
        closed_cells += 1;
        in_cell_with_dash = false;
    }
    (closed_cells, in_cell_with_dash)
}

fn parse_align_flows_in(
    store: &TextStore,
    bounds: Bounds,
    holes: crate::text::HoleSlice<'_>,
) -> Vec<Flow> {
    parse_align_flows_slice(store, bounds, holes, 0..usize::MAX)
}

fn parse_align_flows_slice(
    store: &TextStore,
    bounds: Bounds,
    holes: crate::text::HoleSlice<'_>,
    cols: core::ops::Range<usize>,
) -> Vec<Flow> {
    if cols.start >= cols.end {
        return Vec::new();
    }
    let mut cur = store.cursor_in_with_holes(bounds, holes);
    while matches!(cur.peek(), Some(b' ' | b'\t')) {
        cur.step(1);
    }
    if cur.peek() == Some(b'|') {
        cur.step(1);
    }
    let cells_start = cur.pos();
    let has_mid_holes = holes
        .spans()
        .iter()
        .any(|h| h.bounds.end > cells_start && h.bounds.start < bounds.end);
    let mut skip_before = cols.start;
    if skip_before > 0 && !has_mid_holes {
        let Some(pipe_pos) =
            store.nth_row_pipe(Bounds::new(cells_start, bounds.end), skip_before - 1)
        else {
            return Vec::new();
        };
        cur = store.cursor_in_with_holes(
            Bounds::new(pipe_pos + 1, bounds.end),
            crate::text::HoleSlice::NONE,
        );
        skip_before = 0;
    }
    let take = cols.end - cols.start;
    let mut out = Vec::new();
    while !cur.at_end() && out.len() < take {
        while matches!(cur.peek(), Some(b' ' | b'\t')) {
            cur.step(1);
        }
        if cur.at_end() || matches!(cur.peek(), Some(b'\r' | b'\n')) {
            break;
        }
        let mut saw_dash = false;
        let left_colon = cur.peek() == Some(b':');
        let mut last_non_ws = 0u8;
        while let Some(b) = cur.peek() {
            if matches!(b, b'|' | b'\r' | b'\n') {
                break;
            }
            if b == b'-' {
                saw_dash = true;
            }
            if !matches!(b, b' ' | b'\t') {
                last_non_ws = b;
            }
            cur.step(1);
        }
        if saw_dash {
            if skip_before > 0 {
                skip_before -= 1;
            } else {
                let right_colon = last_non_ws == b':';
                let flow = match (left_colon, right_colon) {
                    (true, true) => Flow::Center,
                    (true, false) => Flow::Left,
                    (false, true) => Flow::Right,
                    (false, false) => Flow::None,
                };
                out.push(flow);
            }
        }
        if cur.peek() == Some(b'|') {
            cur.step(1);
        } else {
            break;
        }
    }
    out
}

#[allow(clippy::cast_possible_truncation)]
fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let from = probe.cursor.pos();
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);

    // 1. Body row folding into an adjacent closed `TABLE` peer (`!prose_open && !blank_before && prior_peer == TABLE`).
    if !probe.prose_open && !probe.blank_before {
        if let Some(prior) = probe.prior_peer {
            if prior.rule == RuleId::TABLE && probe.indent_cols < TAB_SIZE {
                let row_scan = scan_row_range(probe.store, from, line_no_eol);
                if !row_scan.blank() && !row_scan.celless() {
                    let table_cols = prior.word_a;
                    let pick = find_row_cut_in_probe(probe, from, line_no_eol, false);
                    match pick {
                        RowCutPick::Whole => {
                            let _ =
                                emit_table_row_events(probe, from, line_no_eol, false, table_cols);
                            return ProbeOutcome::FoldPrior {
                                next_pos: line_no_eol,
                                read_to: probe.line_bounds.end,
                                updated_prior: prior,
                                close_prior: true,
                                prose_end: None,
                            };
                        }
                        RowCutPick::AfterPipe { cut_at } | RowCutPick::MidCell { cut_at } => {
                            let is_mid_cell = matches!(pick, RowCutPick::MidCell { .. });
                            let open_at = skip_spaces_tabs(probe.store, from, line_no_eol);
                            if from < open_at {
                                probe.sink.pre_events.push(DraftEvent::Leaf {
                                    bounds: Bounds::new(from, open_at),
                                    tag: RecTag::SPACE,
                                    flag: 0,
                                    rule_or_depth: RuleId::TABLE.0,
                                    text_slot: NONE_LINK,
                                });
                            }
                            let peer_table_st = ElemState {
                                rule: RuleId::TABLE,
                                flag: 1,
                                word_a: table_cols,
                                word_b: 0,
                                aux: NONE_LINK,
                            };
                            let row_st = ElemState {
                                rule: RuleId::TABLE_ROW,
                                flag: 0,
                                word_a: table_cols,
                                word_b: 0,
                                aux: NONE_LINK,
                            };
                            let cell_st = ElemState {
                                rule: RuleId::TABLE_CELL,
                                ..ElemState::default()
                            };
                            probe.emit_enter(open_at, row_st);
                            let closed_cells = emit_row_slice_events(
                                probe,
                                open_at,
                                cut_at,
                                (true, false, is_mid_cell, false),
                            );
                            return ProbeOutcome::ClaimSlice {
                                cut_at,
                                read_to: cut_at,
                                state: peer_table_st,
                                flow: FlowKind::TableRows,
                                resume: SliceResume::sub_frame(
                                    row_st,
                                    is_mid_cell.then_some(cell_st),
                                    false,
                                    is_mid_cell,
                                ),
                                leaf_kept: Some((peer_table_st, FlowKind::TableRows)),
                                enter_folded: Some((open_at, peer_table_st)),
                                closed_cells,
                                row_fresh: true,
                            };
                        }
                    }
                }
            }
        }
    }

    // 2. Table header + delimiter-row opening.
    if (!probe.prose_open && probe.indent_cols >= TAB_SIZE)
        || line_no_eol == probe.line_bounds.end
        || probe.line_bounds.end >= probe.store.len_bytes()
    {
        return ProbeOutcome::Miss(Miss::Refused { at: line_no_eol });
    }

    let head_scan = scan_row_range(probe.store, from, line_no_eol);
    let Some(head_cols) = head_scan.cells() else {
        return ProbeOutcome::Miss(Miss::Refused { at: line_no_eol });
    };
    if head_cols == 0 || u32::try_from(head_cols).is_err() {
        return ProbeOutcome::Miss(Miss::Refused { at: line_no_eol });
    }

    let doc_len = probe.store.len_bytes();
    let next_end = probe
        .store
        .next_line_end(probe.line_bounds.end)
        .min(doc_len);
    let next_line = Bounds::new(probe.line_bounds.end, next_end);
    let Some(lp2) = probe.next_line_flow_pos(next_line) else {
        return ProbeOutcome::Miss(Miss::Refused { at: next_end });
    };
    let next_no_eol = strip_line_end(probe.store, next_line);
    let (ind2, nb2) = scan_indent_at(probe.store, next_no_eol, lp2);
    if ind2 >= TAB_SIZE {
        return ProbeOutcome::Miss(Miss::Refused { at: next_end });
    }
    let delim_scan = scan_row_range(probe.store, nb2.pos, next_no_eol);
    if delim_scan.rule_cells() != Some(head_cols) {
        return ProbeOutcome::Miss(Miss::Refused { at: next_end });
    }

    let table_cols = head_cols as u32;
    let table_st = ElemState {
        rule: RuleId::TABLE,
        flag: 0,
        word_a: table_cols,
        word_b: 0,
        aux: NONE_LINK,
    };

    let head_pick = find_row_cut_in_probe(probe, from, line_no_eol, false);
    match head_pick {
        RowCutPick::AfterPipe { cut_at } | RowCutPick::MidCell { cut_at } => {
            let is_mid_cell = matches!(head_pick, RowCutPick::MidCell { .. });
            let open_at = skip_spaces_tabs(probe.store, from, line_no_eol);
            if from < open_at {
                probe.sink.pre_events.push(DraftEvent::Leaf {
                    bounds: Bounds::new(from, open_at),
                    tag: RecTag::SPACE,
                    flag: 0,
                    rule_or_depth: RuleId::TABLE.0,
                    text_slot: NONE_LINK,
                });
            }
            let row_st = ElemState {
                rule: RuleId::TABLE_ROW,
                flag: 1,
                word_a: table_cols,
                word_b: 0,
                aux: NONE_LINK,
            };
            let cell_st = ElemState {
                rule: RuleId::TABLE_CELL,
                ..ElemState::default()
            };
            probe.emit_enter(open_at, row_st);
            let closed_cells =
                emit_row_slice_events(probe, open_at, cut_at, (true, false, is_mid_cell, false));
            return ProbeOutcome::ClaimSlice {
                cut_at,
                read_to: cut_at,
                state: table_st,
                flow: FlowKind::TableRows,
                resume: SliceResume::sub_frame(
                    row_st,
                    is_mid_cell.then_some(cell_st),
                    false,
                    is_mid_cell,
                ),
                leaf_kept: Some((table_st, FlowKind::TableRows)),
                enter_folded: None,
                closed_cells,
                row_fresh: true,
            };
        }
        RowCutPick::Whole => {}
    }

    let closed_cells = emit_table_row_events(probe, from, line_no_eol, true, table_cols);
    if line_no_eol < probe.line_bounds.end {
        probe.emit_leaf(
            Bounds::new(line_no_eol, probe.line_bounds.end),
            RecTag::SPACE,
            1,
            RuleId::TABLE.0,
        );
    }

    let delim_pick = find_row_cut_in_probe(probe, nb2.pos, next_no_eol, false);
    if !matches!(delim_pick, RowCutPick::Whole) {
        return ProbeOutcome::ClaimSlice {
            cut_at: probe.line_bounds.end,
            read_to: probe.line_bounds.end,
            state: table_st,
            flow: FlowKind::TableRows,
            resume: SliceResume::sub_frame(table_st, None, true, false),
            leaf_kept: Some((table_st, FlowKind::TableRows)),
            enter_folded: None,
            closed_cells,
            row_fresh: true,
        };
    }

    ProbeOutcome::Claim {
        next_pos: probe.line_bounds.end,
        read_to: next_end,
        state: table_st,
        flow: FlowKind::TableRows,
    }
}

fn cont(probe: &mut BlockProbe<'_, '_>, mut state: ElemState) -> ContOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);
    let (_, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    let seq_end = trim_end_spaces_tabs(probe.store, nb.pos, line_no_eol);

    if from < nb.pos {
        probe.emit_leaf(Bounds::new(from, nb.pos), RecTag::SPACE, 0, RuleId::TABLE.0);
    }

    let _ = emit_delim_slice_events(probe, nb.pos, seq_end, (true, false, true));

    state.flag |= 1;
    ContOutcome::Close {
        next_pos: line_no_eol,
        state,
    }
}

fn step_row_slice(probe: &mut BlockProbe<'_, '_>, resume: SliceResume) -> SliceStepOut {
    let row_st = resume.state.unwrap_or(ElemState {
        rule: RuleId::TABLE_ROW,
        ..ElemState::default()
    });
    let is_head = row_st.flag != 0;
    let table_cols = row_st.word_a;
    let start_mid_cell = resume.sub_state.is_some();
    let cell_st = ElemState {
        rule: RuleId::TABLE_CELL,
        ..ElemState::default()
    };
    let table_st = ElemState {
        rule: RuleId::TABLE,
        flag: u16::from(!is_head),
        word_a: table_cols,
        word_b: 0,
        aux: NONE_LINK,
    };
    let peer_table_st = ElemState {
        rule: RuleId::TABLE,
        flag: 1,
        word_a: table_cols,
        word_b: 0,
        aux: NONE_LINK,
    };

    let from = probe.cursor.pos();
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let pick = find_row_cut_in_probe(probe, from, line_no_eol, start_mid_cell);

    match pick {
        RowCutPick::AfterPipe { cut_at } | RowCutPick::MidCell { cut_at } => {
            let is_mid_cell = matches!(pick, RowCutPick::MidCell { .. });
            let closed_cells = emit_row_slice_events(
                probe,
                from,
                cut_at,
                (false, start_mid_cell, is_mid_cell, false),
            );
            SliceStepOut {
                slice_end: cut_at,
                read_to: cut_at,
                resume: SliceResume::sub_frame(
                    row_st,
                    is_mid_cell.then_some(cell_st),
                    false,
                    is_mid_cell,
                ),
                leaf_after: Some((table_st, FlowKind::TableRows)),
                enter_frame: None,
                exit_frame: None,
                exit_sub_frame: None,
                record_peer: None,
                is_header: false,
                check_prose_after: false,
                closed_cells,
                row_fresh: false,
            }
        }
        RowCutPick::Whole => {
            let closed_cells = emit_row_slice_events(
                probe,
                from,
                line_no_eol,
                (false, start_mid_cell, false, true),
            );
            probe.emit_exit(line_no_eol, RuleId::TABLE_ROW);

            if !is_head {
                return SliceStepOut {
                    slice_end: probe.line_bounds.end,
                    read_to: probe.line_bounds.end,
                    resume: SliceResume::LINE_START,
                    leaf_after: None,
                    enter_frame: None,
                    exit_frame: Some((line_no_eol, peer_table_st, true)),
                    exit_sub_frame: None,
                    record_peer: Some(peer_table_st),
                    is_header: false,
                    check_prose_after: false,
                    closed_cells,
                    row_fresh: false,
                };
            }

            if line_no_eol < probe.line_bounds.end {
                probe.emit_leaf(
                    Bounds::new(line_no_eol, probe.line_bounds.end),
                    RecTag::SPACE,
                    1,
                    RuleId::TABLE.0,
                );
            }

            let doc_len = probe.store.len_bytes();
            let d_start = probe.line_bounds.end;
            let mut delim_sliced = false;
            if d_start < doc_len {
                let d_end = probe.store.next_line_end(d_start).min(doc_len);
                let d_line = Bounds::new(d_start, d_end);
                let d_no_eol = strip_line_end(probe.store, d_line);
                let d_from = probe
                    .continue_containers_on_line(d_line, probe.containers)
                    .map_or(d_start, |lp| lp.pos);
                delim_sliced = !matches!(
                    find_row_cut_in_probe(probe, d_from, d_no_eol, false),
                    RowCutPick::Whole
                );
            }

            let next_resume = if delim_sliced {
                SliceResume::sub_frame(table_st, None, true, false)
            } else {
                SliceResume::LINE_START
            };

            SliceStepOut {
                slice_end: probe.line_bounds.end,
                read_to: probe.line_bounds.end,
                resume: next_resume,
                leaf_after: Some((table_st, FlowKind::TableRows)),
                enter_frame: None,
                exit_frame: None,
                exit_sub_frame: None,
                record_peer: None,
                is_header: false,
                check_prose_after: false,
                closed_cells,
                row_fresh: false,
            }
        }
    }
}

fn step_delim_slice(probe: &mut BlockProbe<'_, '_>, resume: SliceResume) -> SliceStepOut {
    let raw_table_st = resume.state.unwrap_or(ElemState {
        rule: RuleId::TABLE,
        ..ElemState::default()
    });
    let base_table_st = ElemState {
        word_b: 0,
        ..raw_table_st
    };
    let peer_table_st = ElemState {
        rule: RuleId::TABLE,
        flag: 1,
        word_a: base_table_st.word_a,
        word_b: 0,
        aux: NONE_LINK,
    };
    let start_mid_cell = !resume.at_line_border && raw_table_st.word_b != 0;
    let from = probe.cursor.pos();
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let pick = find_row_cut_in_probe(probe, from, line_no_eol, false);
    match pick {
        RowCutPick::AfterPipe { cut_at } | RowCutPick::MidCell { cut_at } => {
            let (closed_cells, in_cell_with_dash) = emit_delim_slice_events(
                probe,
                from,
                cut_at,
                (resume.at_line_border, start_mid_cell, false),
            );
            let resume_table_st = ElemState {
                word_b: u32::from(in_cell_with_dash),
                ..base_table_st
            };
            SliceStepOut {
                slice_end: cut_at,
                read_to: cut_at,
                resume: SliceResume::sub_frame(resume_table_st, None, false, false),
                leaf_after: Some((base_table_st, FlowKind::TableRows)),
                enter_frame: None,
                exit_frame: None,
                exit_sub_frame: None,
                record_peer: None,
                is_header: false,
                check_prose_after: false,
                closed_cells,
                row_fresh: resume.at_line_border,
            }
        }
        RowCutPick::Whole => {
            let seq_end = trim_end_spaces_tabs(probe.store, from, line_no_eol);
            let (closed_cells, _) = emit_delim_slice_events(
                probe,
                from,
                seq_end,
                (resume.at_line_border, start_mid_cell, true),
            );
            SliceStepOut {
                slice_end: probe.line_bounds.end,
                read_to: probe.line_bounds.end,
                resume: SliceResume::LINE_START,
                leaf_after: None,
                enter_frame: None,
                exit_frame: Some((line_no_eol, peer_table_st, false)),
                exit_sub_frame: None,
                record_peer: Some(peer_table_st),
                is_header: false,
                check_prose_after: false,
                closed_cells,
                row_fresh: resume.at_line_border,
            }
        }
    }
}

fn row_slice_holds(hold: &SliceHoldProbe<'_>, state: ElemState) -> SliceRewind {
    if hold.has_line_break {
        return SliceRewind::Line0;
    }
    let is_head = state.flag != 0;
    let table_cols = state.word_a as usize;
    let new_doc_len = hold.new_text.len_bytes();
    let new_r0_end = hold
        .new_text
        .next_line_end(hold.new_line0_start)
        .min(new_doc_len);
    let new_r0 = Bounds::new(hold.new_line0_start, new_r0_end);
    let new_r0_no_eol = strip_line_end(hold.new_text, new_r0);

    if is_head {
        if hold.exit_containers.len() != hold.entry_containers.len() || new_r0_end >= new_doc_len {
            return SliceRewind::Line0;
        }
        let Some(lp0) = hold.continue_containers(hold.new_text, new_r0, hold.entry_containers)
        else {
            return SliceRewind::Line0;
        };
        let new_d_end = hold.new_text.next_line_end(new_r0_end).min(new_doc_len);
        let new_d = Bounds::new(new_r0_end, new_d_end);
        let Some(lp1) = hold.continue_containers(hold.new_text, new_d, hold.exit_containers) else {
            return SliceRewind::Line0;
        };
        let new_d_no_eol = strip_line_end(hold.new_text, new_d);
        let kept = hold
            .new_text
            .row(Bounds::new(lp0.pos, new_r0_no_eol))
            .cells()
            == Some(table_cols)
            && hold
                .new_text
                .row(Bounds::new(lp1.pos, new_d_no_eol))
                .rule_cells()
                == Some(table_cols);
        if !kept {
            return SliceRewind::Line0;
        }
        return SliceRewind::Keep;
    }

    let Some(lp0) = hold.continue_containers(hold.new_text, new_r0, hold.entry_containers) else {
        return SliceRewind::Line0;
    };
    let row_scan = hold.new_text.row(Bounds::new(lp0.pos, new_r0_no_eol));
    if row_scan.blank() || row_scan.celless() {
        return SliceRewind::Line0;
    }
    SliceRewind::Keep
}

fn delim_slice_holds(hold: &SliceHoldProbe<'_>, state: ElemState) -> SliceRewind {
    if hold.has_line_break || hold.old_line0_start == 0 {
        return SliceRewind::PrevLine0;
    }
    let table_cols = state.word_a as usize;
    let new_doc_len = hold.new_text.len_bytes();
    let new_d_end = hold
        .new_text
        .next_line_end(hold.new_line0_start)
        .min(new_doc_len);
    let new_d = Bounds::new(hold.new_line0_start, new_d_end);
    let Some(lp1) = hold.continue_containers(hold.new_text, new_d, hold.entry_containers) else {
        return SliceRewind::PrevLine0;
    };
    let new_d_no_eol = strip_line_end(hold.new_text, new_d);
    if hold
        .new_text
        .row(Bounds::new(lp1.pos, new_d_no_eol))
        .rule_cells()
        != Some(table_cols)
    {
        return SliceRewind::PrevLine0;
    }
    SliceRewind::Keep
}

fn pad_and_trim_row_node(mut row_node: Node, col_count: usize) -> Node {
    let row_span = row_node.span;
    let mut cells = match &mut row_node.kind {
        Kind::TableRow { cells } => core::mem::take(cells),
        _ => Vec::new(),
    };
    cells.truncate(col_count);
    let pad_end = row_span.end;
    let pad_start = pad_end.saturating_sub(1).max(row_span.start);
    while cells.len() < col_count {
        cells.push(Node::new(
            Kind::TableCell {
                content: Vec::new(),
            },
            Bounds::new(pad_start, pad_end),
        ));
    }
    Node::new(Kind::TableRow { cells }, row_span)
}

fn lower_table_block(
    view: &LowerView<'_>,
    state: ElemState,
    children: Vec<BuiltChild>,
    _block_anc: Option<String>,
    _block_attrs: Attributes,
) -> BuiltChild {
    let col_count = state.word_a as usize;
    let mut row_nodes: Vec<Node> = Vec::with_capacity(children.len());
    for row_c in children {
        if row_c.rule == RuleId::TABLE_ROW {
            if let Some(row_node) = row_c.node {
                row_nodes.push(pad_and_trim_row_node(row_node, col_count));
            }
        }
    }
    let kind = lower(view, state, row_nodes);
    let node = Node::new(
        kind,
        Bounds::new(view.lead_start, view.raw_bounds.end.max(view.lead_start)),
    );
    let mut built = BuiltChild::block_node(RuleId::TABLE, state, view.raw_bounds, node);
    built.accepts_tail_block_id = true;
    built
}

fn extend_folded_table(
    table_node: &mut Node,
    state: ElemState,
    children: Vec<BuiltChild>,
    _end: usize,
) {
    let col_count = state.word_a as usize;
    if let Kind::Table {
        ref mut content, ..
    } = table_node.kind
    {
        for row_c in children {
            if row_c.rule == RuleId::TABLE_ROW {
                if let Some(row_node) = row_c.node {
                    content.push(pad_and_trim_row_node(row_node, col_count));
                }
            }
        }
    }
}

fn lower_row_block(
    view: &LowerView<'_>,
    state: ElemState,
    children: Vec<BuiltChild>,
    _block_anc: Option<String>,
    _block_attrs: Attributes,
) -> BuiltChild {
    let cells: Vec<Node> = children.into_iter().filter_map(|c| c.node).collect();
    let span = view.leaf_span(view.lead_start, view.raw_bounds.end);
    let node = Node::new(Kind::TableRow { cells }, span);
    BuiltChild::block_node(RuleId::TABLE_ROW, state, view.raw_bounds, node)
}

fn lower_cell_block(
    view: &LowerView<'_>,
    state: ElemState,
    children: Vec<BuiltChild>,
    _block_anc: Option<String>,
    _block_attrs: Attributes,
) -> BuiltChild {
    let content = view.assemble_inlines(children, true);
    let mut span = view.leaf_span(view.raw_bounds.start, view.raw_bounds.end);
    if span.start == span.end
        && span.end < view.doc_len
        && !matches!(view.text.byte_at(span.end), Some(b'\r' | b'\n'))
    {
        span.end += 1;
    }
    let node = Node::new(Kind::TableCell { content }, span);
    BuiltChild::block_node(RuleId::TABLE_CELL, state, view.raw_bounds, node)
}

fn lower(view: &LowerView<'_>, state: ElemState, mut children: Vec<Node>) -> Kind {
    let columns = table_columns(view, state, 0..usize::MAX);
    let head = if children.is_empty() {
        Vec::new()
    } else {
        vec![children.remove(0)]
    };
    Kind::Table {
        columns,
        head,
        content: children,
    }
}

fn lower_row(_view: &LowerView<'_>, _state: ElemState, children: Vec<Node>) -> Kind {
    Kind::TableRow { cells: children }
}

fn lower_cell(_view: &LowerView<'_>, _state: ElemState, children: Vec<Node>) -> Kind {
    Kind::TableCell { content: children }
}
