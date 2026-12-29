//! Isolated `L3` bullet and ordered list item (`*`, `-`, `+`, `1.`, `1)`) container element.

use crate::ast::{Attributes, Bounds, Delimiter, Flavor, Kind, Node, Status};
use crate::contract::{ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId};
use crate::kernel::probe::{
    BlockGroupEnv, BlockHooks, BlockPeerKind, BlockProbe, BlockSeqState, BlockSidecar, BuiltChild,
    ByteMask, CommandHooks, ContOutcome, ElemRole, ElementSpec, FlowKind, LowerView, ProbeOutcome,
    SemanticHooks,
};
use crate::text::TextStore;
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    consume_indent_cols, is_blank_range, scan_indent_at, skip_spaces_tabs, strip_line_end, LinePos,
};

const fn peer_kind(state: ElemState) -> BlockPeerKind {
    BlockPeerKind::ListItem {
        marker: (state.flag >> 8) as u8,
    }
}

fn wrap_shell(first_state: ElemState, tight: bool) -> Kind {
    let marker = (first_state.flag >> 8) as u8;
    let (flavor, start, delimiter) = if matches!(marker, b'.' | b')') {
        (
            Flavor::Ordered,
            Some(u64::from(first_state.word_b)),
            Some(if marker == b')' {
                Delimiter::Parenthesis
            } else {
                Delimiter::Period
            }),
        )
    } else {
        (Flavor::Bullet, None, None)
    };
    Kind::List {
        flavor,
        start,
        delimiter,
        tight,
        items: Vec::new(),
    }
}

fn shell_of(_view: &LowerView<'_>, state: ElemState, _sealed: bool) -> (Kind, u32, bool) {
    (
        Kind::ListItem {
            status: decode_status(state.flag),
            content: Vec::new(),
        },
        0,
        true,
    )
}

const fn canonical_tile_state(state: ElemState) -> ElemState {
    let marker = (state.flag >> 8) as u8;
    let canon_marker = if matches!(marker, b'*' | b'+') {
        b'-'
    } else {
        marker
    };
    ElemState {
        flag: (state.flag & 0x000e) | ((canon_marker as u16) << 8),
        word_a: 0,
        ..state
    }
}

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::LIST_ITEM,
    name: "list_item",
    phase: Phase::Container,
    feature: None,
    starts: ByteMask::of(b"\t *+-0123456789"),
    before: &[
        RuleId::FOOTNOTE_DEF,
        RuleId::DIRECTIVE_CONTAINER,
        RuleId::DEFINITION_BODY,
    ],
    after: &[],
    requires: &[],
    block: Some(BlockHooks {
        peer_kind,
        canonical_tile_state,
        wrap_shell: Some(wrap_shell),
        shell_of: Some(shell_of),
        absorbs_tail_blank: true,
        ..BlockHooks::simple(open, Some(cont))
    }),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_block),
        group_blocks: Some(group_blocks),
        command: Some(CommandHooks::PREFIX_ATOM),
        ..SemanticHooks::block(lower)
    },
};

const fn encode_status(status: Option<Status>) -> u16 {
    match status {
        None => 0,
        Some(Status::Open) => 1 << 1,
        Some(Status::Done) => 2 << 1,
        Some(Status::Question) => 3 << 1,
        Some(Status::Cancelled) => 4 << 1,
    }
}

pub const fn decode_status(flag: u16) -> Option<Status> {
    match (flag >> 1) & 0x7 {
        1 => Some(Status::Open),
        2 => Some(Status::Done),
        3 => Some(Status::Question),
        4 => Some(Status::Cancelled),
        _ => None,
    }
}

fn scan_task_check_prefix(
    store: &TextStore,
    pos: usize,
    line_no_eol: usize,
) -> Option<(Status, usize)> {
    if pos + 3 > line_no_eol
        || store.byte_at(pos) != Some(b'[')
        || store.byte_at(pos + 2) != Some(b']')
    {
        return None;
    }
    let status = match store.byte_at(pos + 1)? {
        b' ' => Status::Open,
        b'x' | b'X' => Status::Done,
        b'?' => Status::Question,
        b'-' => Status::Cancelled,
        _ => return None,
    };
    let after_ket = pos + 3;
    if after_ket >= line_no_eol || !matches!(store.byte_at(after_ket), Some(b' ' | b'\t')) {
        return None;
    }
    let next_pos = skip_spaces_tabs(store, after_ket, line_no_eol);
    Some((status, next_pos))
}

#[allow(clippy::cast_possible_truncation)]
fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let start_lp = LinePos::new(probe.cursor.pos(), probe.start_col, probe.virt_spaces);
    let (indent, m_lp) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent >= TAB_SIZE {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (m_lp.pos + 1).min(probe.line_bounds.end),
        });
    }
    let Some(first) = probe.store.byte_at(m_lp.pos) else {
        return ProbeOutcome::Miss(Miss::Refused { at: line_no_eol });
    };

    let (marker_byte, start_num, after_m) = match first {
        b'*' | b'-' | b'+' => {
            if matches!(first, b'*' | b'-') && probe.preempted_at_flow_leaf(m_lp.pos) {
                return ProbeOutcome::Miss(Miss::Refused { at: line_no_eol });
            }
            (first, u32::MAX, LinePos::new(m_lp.pos + 1, m_lp.col + 1, 0))
        }
        b'0'..=b'9' => {
            let mut end_num = m_lp.pos + 1;
            while end_num < line_no_eol
                && (end_num - m_lp.pos) < 9
                && probe
                    .store
                    .byte_at(end_num)
                    .is_some_and(|b| b.is_ascii_digit())
            {
                end_num += 1;
            }
            if end_num < line_no_eol
                && probe
                    .store
                    .byte_at(end_num)
                    .is_some_and(|b| b.is_ascii_digit())
            {
                return ProbeOutcome::Miss(Miss::Refused { at: end_num + 1 });
            }
            let Some(delim @ (b'.' | b')')) = probe.store.byte_at(end_num) else {
                return ProbeOutcome::Miss(Miss::Refused {
                    at: (end_num + 1).min(probe.line_bounds.end),
                });
            };
            if probe.prose_open && (end_num - m_lp.pos != 1 || first != b'1') {
                return ProbeOutcome::Miss(Miss::Refused { at: end_num + 1 });
            }
            let val = probe
                .store
                .slice_str(Bounds::new(m_lp.pos, end_num))
                .parse::<u32>()
                .unwrap_or(1);
            let width = (end_num - m_lp.pos) + 1;
            (delim, val, LinePos::new(end_num + 1, m_lp.col + width, 0))
        }
        _ => {
            return ProbeOutcome::Miss(Miss::Refused {
                at: (m_lp.pos + 1).min(probe.line_bounds.end),
            });
        }
    };

    let next_byte = probe.store.byte_at(after_m.pos);
    if after_m.pos < line_no_eol && !matches!(next_byte, Some(b' ' | b'\t')) {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (after_m.pos + 1).min(probe.line_bounds.end),
        });
    }

    let depth = probe.containers.len() as u16;
    let void_cols = (after_m.col - probe.start_col) + 1;
    if is_blank_range(probe.store, after_m.pos, line_no_eol) {
        if probe.prose_open {
            return ProbeOutcome::Miss(Miss::Refused {
                at: probe.line_bounds.end,
            });
        }
        if start_lp.pos < m_lp.pos {
            probe.emit_leaf(
                Bounds::new(start_lp.pos, m_lp.pos),
                RecTag::SPACE,
                crate::kernel::probe::PREFIX_SPACE_LEAF,
                depth,
            );
        }
        probe.emit_leaf(Bounds::new(m_lp.pos, after_m.pos), RecTag::PREFIX, 0, depth);
        let (vt_opt, vt_read) = scan_void_tail(probe, void_cols);
        let vt_slot = vt_opt.map_or(crate::contract::NONE_LINK, |vt| {
            probe.push_text(vt.saturating_sub(start_lp.pos).to_string())
        });
        probe.set_out_spaces(0);
        let flag = 1u16 | (u16::from(marker_byte) << 8);
        return ProbeOutcome::Claim {
            next_pos: after_m.pos,
            read_to: vt_read.max(probe.line_bounds.end),
            state: ElemState {
                rule: RuleId::LIST_ITEM,
                flag,
                word_a: void_cols as u32,
                word_b: start_num,
                aux: vt_slot,
            },
            flow: FlowKind::Container {
                indent_cols: void_cols as u16,
            },
        };
    }

    let (ws_cols, _) = scan_indent_at(probe.store, line_no_eol, after_m);
    let take_cols = if ws_cols > TAB_SIZE { 1 } else { ws_cols };
    let Some((_, mut content_lp)) =
        consume_indent_cols(probe.store, line_no_eol, after_m, take_cols, take_cols)
    else {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (after_m.pos + 1).min(probe.line_bounds.end),
        });
    };
    let prefix_cols = (after_m.col - probe.start_col) + take_cols;

    if start_lp.pos < m_lp.pos {
        probe.emit_leaf(
            Bounds::new(start_lp.pos, m_lp.pos),
            RecTag::SPACE,
            crate::kernel::probe::PREFIX_SPACE_LEAF,
            depth,
        );
    }
    probe.emit_leaf(Bounds::new(m_lp.pos, after_m.pos), RecTag::PREFIX, 0, depth);
    if after_m.pos < content_lp.pos {
        probe.emit_leaf(
            Bounds::new(after_m.pos, content_lp.pos),
            RecTag::SPACE,
            crate::kernel::probe::PREFIX_SPACE_LEAF,
            depth,
        );
    }

    let mut status = None;
    if probe.has_feature(Feature::TaskList)
        && probe.has_rule(RuleId::TASK_CHECK)
        && content_lp.virt_spaces == 0
    {
        let check_pos = content_lp.pos;
        if let Some((st, after_check_pos)) =
            scan_task_check_prefix(probe.store, check_pos, line_no_eol)
        {
            status = Some(st);
            probe.emit_delimiter(
                Bounds::new(check_pos, check_pos + 1),
                MarkRole::Open,
                MarkState::Paired,
                RuleId::TASK_CHECK,
            );
            probe.emit_delimiter(
                Bounds::new(check_pos + 1, check_pos + 2),
                MarkRole::Inner,
                MarkState::Paired,
                RuleId::TASK_CHECK,
            );
            probe.emit_delimiter(
                Bounds::new(check_pos + 2, check_pos + 3),
                MarkRole::Close,
                MarkState::Paired,
                RuleId::TASK_CHECK,
            );
            if check_pos + 3 < after_check_pos {
                probe.emit_leaf(
                    Bounds::new(check_pos + 3, after_check_pos),
                    RecTag::SPACE,
                    0,
                    RuleId::TASK_CHECK.0,
                );
            }
            content_lp.pos = after_check_pos;
            content_lp.virt_spaces = 0;
        }
    }

    let (vt_slot, vt_read) = if is_blank_range(probe.store, content_lp.pos, line_no_eol) {
        let (vt_opt, read_end) = scan_void_tail(probe, void_cols);
        let slot = vt_opt.map_or(crate::contract::NONE_LINK, |vt| {
            probe.push_text(vt.saturating_sub(start_lp.pos).to_string())
        });
        (slot, read_end)
    } else {
        (
            crate::contract::NONE_LINK,
            (content_lp.pos + 4).min(probe.line_bounds.end),
        )
    };
    probe.set_out_spaces(content_lp.virt_spaces);
    let flag = encode_status(status) | (u16::from(marker_byte) << 8);
    ProbeOutcome::Claim {
        next_pos: content_lp.pos,
        read_to: vt_read.max((content_lp.pos + 4).min(probe.line_bounds.end)),
        state: ElemState {
            rule: RuleId::LIST_ITEM,
            flag,
            word_a: prefix_cols as u32,
            word_b: start_num,
            aux: vt_slot,
        },
        flow: FlowKind::Container {
            indent_cols: prefix_cols as u16,
        },
    }
}

fn scan_void_tail(probe: &BlockProbe<'_, '_>, void_cols: usize) -> (Option<usize>, usize) {
    let doc_len = probe.store.len_bytes();
    let mut pos = probe.line_bounds.end;
    let mut read_to = pos;
    let mut found: Option<usize> = None;
    while pos < doc_len {
        let next_end = probe.store.next_line_end(pos).min(doc_len);
        read_to = read_to.max(next_end);
        let next_line = Bounds::new(pos, next_end);
        let Some(lp) = probe.continue_containers_on_line(next_line, probe.containers) else {
            break;
        };
        let no_eol = strip_line_end(probe.store, next_line);
        if !is_blank_range(probe.store, lp.pos, no_eol) {
            break;
        }
        let (rem_cols, _) = scan_indent_at(probe.store, no_eol, lp);
        if rem_cols == 0 && lp.pos == no_eol && lp.virt_spaces == 0 {
            if found.is_some() {
                found = Some(no_eol);
            } else {
                break;
            }
        } else if rem_cols >= void_cols {
            found = Some(no_eol);
        } else {
            break;
        }
        if next_end <= pos {
            break;
        }
        pos = next_end;
    }
    (found, read_to)
}

fn cont(probe: &mut BlockProbe<'_, '_>, mut state: ElemState) -> ContOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let start_lp = LinePos::new(probe.cursor.pos(), probe.start_col, probe.virt_spaces);
    let need = state.word_a as usize;

    if (state.flag & 1) == 0 {
        if let Some((_, next_lp)) =
            consume_indent_cols(probe.store, line_no_eol, start_lp, need, need)
        {
            probe.set_out_spaces(next_lp.virt_spaces);
            return ContOutcome::Continue {
                next_pos: next_lp.pos,
                state,
            };
        }
        if is_blank_range(probe.store, start_lp.pos, line_no_eol) {
            let (_, next_lp) = consume_indent_cols(probe.store, line_no_eol, start_lp, 0, need)
                .unwrap_or((0, start_lp));
            probe.set_out_spaces(next_lp.virt_spaces);
            return ContOutcome::Continue {
                next_pos: next_lp.pos,
                state,
            };
        }
        return ContOutcome::End {
            read_to: probe.line_bounds.end,
        };
    }

    if is_blank_range(probe.store, start_lp.pos, line_no_eol) {
        return ContOutcome::End {
            read_to: probe.line_bounds.end,
        };
    }

    if let Some((_, next_lp)) = consume_indent_cols(probe.store, line_no_eol, start_lp, need, need)
    {
        state.flag &= !1;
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

fn lower_block(
    view: &LowerView<'_>,
    state: ElemState,
    children: Vec<BuiltChild>,
    _block_anc: Option<String>,
    _block_attrs: Attributes,
) -> BuiltChild {
    let raw_bounds = view.raw_bounds;
    let lead_start = view.lead_start;
    let doc_len = view.doc_len;
    let mut status = decode_status(state.flag);

    let mut body_children = Vec::with_capacity(children.len());
    for c in children {
        if let Some(BlockSidecar::TaskStatus(st)) = c.sidecar {
            if status.is_none() {
                status = Some(st);
            }
        } else {
            body_children.push(c);
        }
    }

    let has_blank = body_children.iter().any(|c| c.role == ElemRole::BlankLine);
    let first_non_blank_wants_hook = body_children
        .iter()
        .find(|c| c.role != ElemRole::BlankLine && c.role != ElemRole::Metadata)
        .is_some_and(|c| {
            matches!(c.sidecar, Some(BlockSidecar::BlockId { .. })) || c.peeled_block_id.is_some()
        });
    let need_first_line_hook = has_blank || first_non_blank_wants_hook;
    let mut open_line_end_opt =
        need_first_line_hook.then(|| view.text.next_line_end(raw_bounds.start).min(doc_len));

    let mut item_anchor: Option<String> = None;
    let mut seq = view.assemble_blocks(
        &mut body_children,
        raw_bounds.end.min(doc_len),
        open_line_end_opt.map(|eol| (eol, &mut item_anchor)),
    );
    let content = core::mem::take(&mut seq.content);
    let last_blank_no_eol = seq.tail_blank_end;

    let (item_end, untrimmed_end) = if content.is_empty() {
        let open_line_end = *open_line_end_opt
            .get_or_insert_with(|| view.text.next_line_end(raw_bounds.start).min(doc_len));
        let first_no_eol = strip_line_end(
            view.text,
            Bounds::new(lead_start, open_line_end.min(raw_bounds.end)),
        );
        let vt_end = if state.aux == crate::contract::NONE_LINK {
            None
        } else {
            view.aux_text(state.aux)
                .and_then(|s| s.parse::<usize>().ok())
                .map(|rel_vt| raw_bounds.start + rel_vt)
                .filter(|&vt| vt <= raw_bounds.end.max(doc_len))
        };
        let end = vt_end.map_or(first_no_eol, |vt| first_no_eol.max(vt));
        (end, end)
    } else {
        let last_c = content.last().map_or(lead_start, Node::end);
        let untrimmed = seq.last_untrimmed_end.unwrap_or(last_c).max(lead_start);
        (
            last_blank_no_eol.map_or(last_c, |b| b.max(last_c)),
            untrimmed,
        )
    };
    let mut node = Node::new(
        Kind::ListItem { status, content },
        Bounds::new(lead_start, item_end.max(lead_start)),
    );
    node.anchor = item_anchor;

    let mut built =
        BuiltChild::from_block_seq(RuleId::LIST_ITEM, state, raw_bounds, node, &seq, true);
    built.untrimmed_content_end = Some(untrimmed_end);
    built
}

fn group_blocks(
    env: &BlockGroupEnv<'_>,
    children: &mut [BuiltChild],
    idx: usize,
    state: &mut BlockSeqState<'_>,
) -> Option<usize> {
    if children[idx].rule != RuleId::LIST_ITEM {
        return None;
    }
    state.saw_first_non_blank = true;
    if state.seen_blank_after_open {
        state.inner_loose = true;
    }

    let marker = (children[idx].state.flag >> 8) as u8;
    let first_state = children[idx].state;
    let mut items: Vec<Node> = Vec::new();
    let mut loose = false;
    let mut scan = idx;
    let mut blank_between = false;
    let mut last_item_was_void = false;
    let mut last_item_untrimmed: Option<usize> = None;

    while scan < children.len() {
        if children[scan].role == ElemRole::BlankLine {
            let mut look = scan;
            while look < children.len() && children[look].role == ElemRole::BlankLine {
                look += 1;
            }
            if look < children.len()
                && children[look].rule == RuleId::LIST_ITEM
                && ((children[look].state.flag >> 8) as u8) == marker
            {
                blank_between = true;
                let last_b_no_eol = strip_line_end(env.store, children[look - 1].raw_bounds);
                if !last_item_was_void {
                    if let Some(prev_item) = items.last_mut() {
                        prev_item.span.end = prev_item.span.end.max(last_b_no_eol);
                    }
                }
                scan = look;
                continue;
            }
            break;
        }
        if children[scan].rule != RuleId::LIST_ITEM
            || ((children[scan].state.flag >> 8) as u8) != marker
        {
            break;
        }
        if blank_between {
            loose = true;
            blank_between = false;
        }
        if children[scan].has_inner_loose {
            loose = true;
        }
        let has_tail_blank = children[scan].has_tail_blank;
        let item_untrimmed = children[scan].untrimmed_content_end;

        if let Some(item_node) = children[scan].node.take() {
            last_item_was_void = matches!(
                &item_node.kind,
                Kind::ListItem { content, .. } if content.is_empty()
            );
            last_item_untrimmed = item_untrimmed.or(Some(item_node.span.end));
            items.push(item_node);
        }
        scan += 1;
        if has_tail_blank {
            let mut look = scan;
            while look < children.len() && children[look].role == ElemRole::BlankLine {
                look += 1;
            }
            if look < children.len()
                && children[look].rule == RuleId::LIST_ITEM
                && ((children[look].state.flag >> 8) as u8) == marker
            {
                loose = true;
            }
        }
    }

    let (flavor, start_val, delim) = if matches!(marker, b'.' | b')') {
        (
            Flavor::Ordered,
            Some(u64::from(first_state.word_b)),
            Some(if marker == b')' {
                Delimiter::Parenthesis
            } else {
                Delimiter::Period
            }),
        )
    } else {
        (Flavor::Bullet, None, None)
    };
    let list_start = items
        .first()
        .map_or(children[idx].raw_bounds.start, Node::start);
    let tail_b = children[scan - 1].tail_blank_end.unwrap_or(0);
    let list_end = items.last().map_or(list_start, Node::end).max(tail_b);
    state.last_untrimmed_end = last_item_untrimmed.or(Some(list_end));
    state.out.push(Node::new(
        Kind::List {
            flavor,
            start: start_val,
            delimiter: delim,
            tight: !loose,
            items,
        },
        Bounds::new(list_start, list_end.max(list_start)),
    ));
    let end_has_blank = children[scan - 1].has_tail_blank;
    if end_has_blank {
        state.seen_blank_after_open = true;
    }
    state.tail_blank = end_has_blank;
    state.last_blank_no_eol = children[scan - 1].tail_blank_end;
    state.out_had_tail_blank = false;
    state.can_extend_blank_tail = true;
    state.out_absorbs_tail_blank = true;
    state.out_accepts_block_id = true;
    Some(scan)
}

fn lower(_view: &LowerView<'_>, state: ElemState, children: Vec<Node>) -> Kind {
    Kind::ListItem {
        status: decode_status(state.flag),
        content: children,
    }
}
