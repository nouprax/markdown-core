//! Isolated `L3` fenced code / formula block (```` ``` ```` / `~~~`) element.

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{
    ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, ByteMask, CommandHooks, ContOutcome, DraftEvent, ElementSpec, FlowKind,
    LowerView, ProbeOutcome, SemanticHooks, SlotSpec,
};
use crate::text::CloserMask;
use crate::util::constant::TAB_SIZE;
use crate::util::parts::{
    consume_indent_cols, decode_string_content, is_blank_range, peel_line_tail_attributes,
    scan_indent_at, skip_spaces_tabs, strip_line_end, trim_end_spaces_tabs, LinePos,
};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::RAW_FLOW,
    name: "raw_flow",
    phase: Phase::FlowLeaf,
    feature: None,
    starts: ByteMask::of(b"\t `~"),
    before: &[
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
    requires: &[],
    block: Some(BlockHooks {
        open,
        cont: Some(cont),
    }),
    inline: None,
    semantic: SemanticHooks {
        lower,
        slots: &[SlotSpec::one(4, b"```"), SlotSpec::one(4, b"~~~")],
        spell: None,
        command: Some(CommandHooks::paired("```\n", "\n```")),
    },
};

#[allow(clippy::cast_possible_truncation)]
fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let start_lp = LinePos::new(probe.cursor.pos(), probe.start_col, probe.virt_spaces);
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent >= TAB_SIZE {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 1).min(probe.line_bounds.end),
        });
    }
    let Some(marker @ (b'`' | b'~')) = probe.store.byte_at(nb.pos) else {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 1).min(probe.line_bounds.end),
        });
    };

    let mut cur = probe.store.cursor_in(Bounds::new(nb.pos, line_no_eol));
    let mut fence_len = 0usize;
    while cur.peek() == Some(marker) {
        fence_len += 1;
        cur.step(1);
    }
    if fence_len < 3 {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (cur.pos() + 1).min(probe.line_bounds.end),
        });
    }
    let after_fence = cur.pos();

    if marker == b'`' {
        let mut check = cur;
        while let Some(b) = check.peek() {
            if b == b'`' {
                return ProbeOutcome::Miss(Miss::Refused {
                    at: check.pos() + 1,
                });
            }
            check.step(1);
        }
    }

    let info_start = skip_spaces_tabs(probe.store, after_fence, line_no_eol);
    let mut peeled_attrs = None;
    let info_end = if probe.has_feature(Feature::Attributes) {
        if let Some((text_end, brace_pos, parsed)) =
            peel_line_tail_attributes(probe.store, info_start, line_no_eol)
        {
            peeled_attrs = Some((Bounds::new(brace_pos, parsed.end_pos), parsed));
            text_end
        } else {
            trim_end_spaces_tabs(probe.store, info_start, line_no_eol)
        }
    } else {
        trim_end_spaces_tabs(probe.store, info_start, line_no_eol)
    };

    let mut info_slot = NONE_LINK;
    let mut is_formula = false;
    if info_start < info_end {
        let raw_info = probe.store.slice_str(Bounds::new(info_start, info_end));
        let decoded = decode_string_content(&raw_info, true, false);
        if probe.has_feature(Feature::Formulas)
            && decoded.trim_matches([' ', '\t', '\n', '\r']) == "formula"
        {
            is_formula = true;
        }
        info_slot = probe.push_text(decoded);
    }

    if start_lp.pos < nb.pos {
        probe.emit_leaf(
            Bounds::new(start_lp.pos, nb.pos),
            RecTag::SPACE,
            0,
            RuleId::RAW_FLOW.0,
        );
    }
    probe.emit_delimiter(
        Bounds::new(nb.pos, after_fence),
        MarkRole::Open,
        MarkState::Unclosed,
        RuleId::RAW_FLOW,
    );
    if after_fence < info_start {
        probe.emit_leaf(
            Bounds::new(after_fence, info_start),
            RecTag::SPACE,
            0,
            RuleId::RAW_FLOW.0,
        );
    }
    if info_start < info_end {
        probe.emit_leaf(
            Bounds::new(info_start, info_end),
            RecTag::LITERAL,
            0,
            RuleId::RAW_FLOW.0,
        );
    }
    let mut head_cur = info_end.max(after_fence);
    if !is_formula {
        if let Some((ab, pa)) = peeled_attrs {
            if head_cur < ab.start {
                probe.emit_leaf(
                    Bounds::new(head_cur, ab.start),
                    RecTag::SPACE,
                    0,
                    RuleId::RAW_FLOW.0,
                );
            }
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
            head_cur = ab.end;
        }
    }
    if head_cur < line_no_eol {
        probe.emit_leaf(
            Bounds::new(head_cur, line_no_eol),
            RecTag::SPACE,
            0,
            RuleId::RAW_FLOW.0,
        );
    }
    if line_no_eol < probe.line_bounds.end {
        probe.emit_leaf(
            Bounds::new(line_no_eol, probe.line_bounds.end),
            RecTag::SPACE,
            1,
            RuleId::RAW_FLOW.0,
        );
    }

    let flag =
        (u16::from(marker == b'~') << 1) | (u16::from(is_formula) << 2) | ((indent as u16) << 8);
    let closer_mask = if marker == b'`' {
        CloserMask::FENCE_BACKTICK
    } else {
        CloserMask::FENCE_TILDE
    };

    ProbeOutcome::Claim {
        next_pos: probe.line_bounds.end,
        read_to: probe.line_bounds.end,
        state: ElemState {
            rule: RuleId::RAW_FLOW,
            flag,
            word_a: fence_len as u32,
            word_b: probe.line_bounds.end as u32,
            aux: info_slot,
        },
        flow: FlowKind::RawLeaf {
            concrete: true,
            closer_mask,
        },
    }
}

fn cont(probe: &mut BlockProbe<'_, '_>, mut state: ElemState) -> ContOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);
    let marker = if (state.flag & (1 << 1)) != 0 {
        b'~'
    } else {
        b'`'
    };
    let open_len = state.word_a as usize;
    let fence_indent = usize::from(state.flag >> 8);

    state.flag &= !(1 << 3);
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent < TAB_SIZE && probe.store.byte_at(nb.pos) == Some(marker) {
        let mut cur = probe.store.cursor_in(Bounds::new(nb.pos, line_no_eol));
        let mut close_len = 0usize;
        while cur.peek() == Some(marker) {
            close_len += 1;
            cur.step(1);
        }
        let close_end = cur.pos();
        if close_len >= open_len && is_blank_range(probe.store, close_end, line_no_eol) {
            state.flag |= 1;
            if from < nb.pos {
                probe.emit_leaf(
                    Bounds::new(from, nb.pos),
                    RecTag::SPACE,
                    0,
                    RuleId::RAW_FLOW.0,
                );
            }
            probe.emit_delimiter(
                Bounds::new(nb.pos, close_end),
                MarkRole::Close,
                MarkState::Paired,
                RuleId::RAW_FLOW,
            );
            if close_end < line_no_eol {
                probe.emit_leaf(
                    Bounds::new(close_end, line_no_eol),
                    RecTag::SPACE,
                    0,
                    RuleId::RAW_FLOW.0,
                );
            }
            return ContOutcome::Close {
                next_pos: line_no_eol,
                state,
            };
        }
    }

    let (_, next_lp) = consume_indent_cols(probe.store, line_no_eol, start_lp, 0, fence_indent)
        .unwrap_or((0, start_lp));
    let cut = if next_lp.virt_spaces > 0 {
        next_lp.pos.saturating_sub(1)
    } else {
        next_lp.pos
    };
    if from < cut {
        probe.emit_leaf(Bounds::new(from, cut), RecTag::SPACE, 0, RuleId::RAW_FLOW.0);
    }
    if next_lp.virt_spaces > 0 {
        let mut s = " ".repeat(usize::from(next_lp.virt_spaces));
        if next_lp.pos < line_no_eol {
            s.push_str(&probe.store.slice_str(Bounds::new(next_lp.pos, line_no_eol)));
        }
        probe.emit_decoded(
            Bounds::new(cut, line_no_eol.max(cut)),
            s,
            false,
            RuleId::RAW_FLOW,
        );
    } else if next_lp.pos < line_no_eol {
        probe.emit_leaf(
            Bounds::new(next_lp.pos, line_no_eol),
            RecTag::CONTENT,
            0,
            RuleId::RAW_FLOW.0,
        );
    }
    if line_no_eol < probe.line_bounds.end {
        probe.emit_leaf(
            Bounds::new(line_no_eol, probe.line_bounds.end),
            RecTag::SPACE,
            3,
            RuleId::RAW_FLOW.0,
        );
    } else if next_lp.virt_spaces == 0 && next_lp.pos == line_no_eol {
        // Fully dedented or container-prefixed empty content line at EOF without a line break.
        state.flag |= 1 << 3;
    }

    ContOutcome::Continue {
        next_pos: probe.line_bounds.end,
        state,
    }
}

fn lower(view: &LowerView<'_>, state: ElemState, _children: Vec<Node>) -> Kind {
    let closed = (state.flag & 1) != 0;
    let is_formula = (state.flag & (1 << 2)) != 0;
    if is_formula {
        return Kind::FormulaBlock {
            literal: String::new(),
        };
    }
    let info = view.aux_text(state.aux).map(str::to_string);
    let language = info.as_ref().and_then(|s| {
        s.trim_start_matches([' ', '\t'])
            .split([' ', '\t'])
            .next()
            .filter(|w| !w.is_empty())
            .map(str::to_string)
    });
    Kind::CodeBlock {
        info,
        language,
        literal: String::new(),
        fenced: true,
        closed,
    }
}
