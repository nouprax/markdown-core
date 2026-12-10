//! Isolated `L3` bullet and ordered list item (`*`, `-`, `+`, `1.`, `1)`) container element.

use crate::ast::{Kind, Node, Status};
use crate::contract::{ElemState, Feature, Miss, Phase, RuleId};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, ByteMask, CommandHooks, ContOutcome, ElementSpec, FlowKind, LowerView,
    ProbeOutcome, SemanticHooks,
};
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    consume_indent_cols, is_blank_range, is_thematic_break_line, scan_indent_at,
    scan_task_check_prefix, strip_line_end, LinePos,
};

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
        open,
        cont: Some(cont),
    }),
    inline: None,
    semantic: SemanticHooks {
        lower,
        slots: &[],
        spell: None,
        command: Some(CommandHooks::PREFIX_ATOM),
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
            if matches!(first, b'*' | b'-')
                && is_thematic_break_line(probe.store, m_lp.pos, line_no_eol).is_some()
            {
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
                .slice_str(crate::ast::Bounds::new(m_lp.pos, end_num))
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

    let void_cols = (after_m.col - probe.start_col) + 1;
    if is_blank_range(probe.store, after_m.pos, line_no_eol) {
        if probe.prose_open {
            return ProbeOutcome::Miss(Miss::Refused {
                at: probe.line_bounds.end,
            });
        }
        probe.set_out_spaces(0);
        let flag = 1u16 | (u16::from(marker_byte) << 8);
        return ProbeOutcome::Claim {
            next_pos: after_m.pos,
            read_to: probe.line_bounds.end,
            state: ElemState {
                rule: RuleId::LIST_ITEM,
                flag,
                word_a: void_cols as u32,
                word_b: start_num,
                aux: void_cols as u32,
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

    let mut status = None;
    if probe.has_feature(Feature::TaskList) && content_lp.virt_spaces == 0 {
        if let Some((st, _, after_check_pos)) =
            scan_task_check_prefix(probe.store, content_lp.pos, line_no_eol)
        {
            status = Some(st);
            content_lp.pos = after_check_pos;
            content_lp.virt_spaces = 0;
        }
    }

    probe.set_out_spaces(content_lp.virt_spaces);
    let flag = encode_status(status) | (u16::from(marker_byte) << 8);
    ProbeOutcome::Claim {
        next_pos: content_lp.pos,
        read_to: (content_lp.pos + 4).min(probe.line_bounds.end),
        state: ElemState {
            rule: RuleId::LIST_ITEM,
            flag,
            word_a: prefix_cols as u32,
            word_b: start_num,
            aux: void_cols as u32,
        },
        flow: FlowKind::Container {
            indent_cols: prefix_cols as u16,
        },
    }
}

fn cont(probe: &mut BlockProbe<'_, '_>, mut state: ElemState) -> ContOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let start_lp = LinePos::new(probe.cursor.pos(), probe.start_col, probe.virt_spaces);
    let need = state.word_a as usize;

    if is_blank_range(probe.store, start_lp.pos, line_no_eol) {
        if (state.flag & 1) != 0 {
            return ContOutcome::End {
                read_to: probe.line_bounds.end,
            };
        }
        let (_, next_lp) = consume_indent_cols(probe.store, line_no_eol, start_lp, 0, need)
            .unwrap_or((0, start_lp));
        probe.set_out_spaces(next_lp.virt_spaces);
        return ContOutcome::Continue {
            next_pos: next_lp.pos,
            state,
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

fn lower(_view: &LowerView<'_>, state: ElemState, children: Vec<Node>) -> Kind {
    Kind::ListItem {
        status: decode_status(state.flag),
        content: children,
    }
}
