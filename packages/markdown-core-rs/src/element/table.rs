//! Isolated `L3` GFM table (`| h |` + `| - |` + body rows) element.

use crate::ast::{Attributes, Bounds, Flow, Kind, Node};
use crate::contract::{
    ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, BuiltChild, ByteMask, ContOutcome, ElementSpec, FlowKind, LowerView,
    ProbeOutcome, SemanticHooks,
};
use crate::text::TextStore;
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    scan_indent_at, skip_spaces_tabs, strip_line_end, trim_end_spaces_tabs, LinePos,
};
use crate::util::row::RowScan;

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::TABLE,
    name: "table",
    phase: Phase::FlowLeaf,
    feature: Some(Feature::Tables),
    starts: ByteMask::ALL,
    before: &[RuleId::PARAGRAPH],
    after: &[],
    requires: &[RuleId::TABLE_ROW, RuleId::TABLE_CELL],
    block: Some(BlockHooks::simple(open, Some(cont))),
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
    block: None,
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

fn emit_table_row_events(
    probe: &mut BlockProbe<'_, '_>,
    row_start: usize,
    row_end: usize,
    is_head: bool,
) {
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
            word_a: 0,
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
}

fn parse_align_string(store: &TextStore, start: usize, end: usize) -> String {
    let lead = skip_spaces_tabs(store, start, end);
    let trail = trim_end_spaces_tabs(store, lead, end);
    let mut pos = lead;
    if pos < trail && store.byte_at(pos) == Some(b'|') {
        pos += 1;
    }
    let mut encoded = String::new();
    while pos < trail {
        let mut pipe_at = None;
        let mut cur = store.cursor_in(Bounds::new(pos, trail));
        while let Some(b) = cur.peek() {
            if b == b'|' {
                pipe_at = Some(cur.pos());
                break;
            }
            cur.step(1);
        }
        let cell_end = pipe_at.unwrap_or(trail);
        let c_lead = skip_spaces_tabs(store, pos, cell_end);
        let c_trail = trim_end_spaces_tabs(store, c_lead, cell_end);
        if c_lead < c_trail {
            let left_colon = store.byte_at(c_lead) == Some(b':');
            let right_colon = store.byte_at(c_trail - 1) == Some(b':');
            let code = match (left_colon, right_colon) {
                (true, true) => 'C',
                (true, false) => 'L',
                (false, true) => 'R',
                (false, false) => 'N',
            };
            encoded.push(code);
        }
        if let Some(p) = pipe_at {
            pos = p + 1;
        } else {
            break;
        }
    }
    encoded
}

pub fn decode_align_string(encoded: &str) -> Vec<Flow> {
    encoded
        .bytes()
        .map(|b| match b {
            b'L' => Flow::Left,
            b'C' => Flow::Center,
            b'R' => Flow::Right,
            _ => Flow::None,
        })
        .collect()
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
                    emit_table_row_events(probe, from, line_no_eol, false);
                    return ProbeOutcome::FoldPrior {
                        next_pos: line_no_eol,
                        read_to: probe.line_bounds.end,
                        updated_prior: prior,
                        close_prior: true,
                        prose_end: None,
                    };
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
    if head_cols == 0 || head_cols > usize::from(u16::MAX) {
        return ProbeOutcome::Miss(Miss::Refused { at: line_no_eol });
    }

    // Lookahead onto line 2 under the exact same active containers (rejecting piercing new containers).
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

    let align_str = parse_align_string(probe.store, nb2.pos, next_no_eol);
    let align_slot = probe.push_text(align_str);

    emit_table_row_events(probe, from, line_no_eol, true);
    if line_no_eol < probe.line_bounds.end {
        probe.emit_leaf(
            Bounds::new(line_no_eol, probe.line_bounds.end),
            RecTag::SPACE,
            1,
            RuleId::TABLE.0,
        );
    }

    ProbeOutcome::Claim {
        next_pos: probe.line_bounds.end,
        read_to: next_end,
        state: ElemState {
            rule: RuleId::TABLE,
            flag: 0,
            word_a: head_cols as u32,
            word_b: 0,
            aux: align_slot,
        },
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

    // Emit individual `TableCellDivider` (`|`), `TableDelimiterMarker` (`:`), and
    // `TableDelimiterFiller` (`-+`) `Sort::Lone` delimiter tokens (`MarkRole::Open, MarkState::Paired`).
    let mut cur = probe.store.cursor_in(Bounds::new(nb.pos, seq_end));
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
            b'|' | b':' => {
                cur.step(1);
                probe.emit_delimiter(
                    Bounds::new(pos, pos + 1),
                    MarkRole::Open,
                    MarkState::Paired,
                    RuleId::TABLE,
                );
            }
            b'-' => {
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

    state.flag |= 1;
    ContOutcome::Close {
        next_pos: line_no_eol,
        state,
    }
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
    let columns = view
        .aux_text(state.aux)
        .map_or_else(Vec::new, decode_align_string);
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
