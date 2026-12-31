//! Isolated `L3` `CommonMark` HTML block (`1..=7`, plus HTML-comment lowering) element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{
    ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::probe::{
    BlockHooks, BlockPeerKind, BlockProbe, BuiltChild, ByteMask, ContOutcome, ElementSpec,
    FlowKind, LowerView, ProbeOutcome, SemanticHooks, SliceResume, SliceStepOut,
};
use crate::text::{CloserMask, TextStore};
use crate::util::constant::{
    HTML_BLOCK_NAMES, HTML_CDATA_PREFIX, HTML_RAW_NAMES, HTML_RAW_SIZE_MAX, TAB_SIZE,
};
use crate::util::parts::{
    is_blank_range, scan_html_tag_alone_cur, scan_indent_at, skip_spaces_tabs, strip_line_end,
    veto_html_cut_at, LinePos,
};

#[allow(clippy::cast_possible_truncation)]
const fn closer_mask_of(state: ElemState) -> u16 {
    match HtmlFlowKind::from_code(state.word_a as u8) {
        Some(HtmlFlowKind::RawTag) => CloserMask::HTML_RAW_TAG_END,
        Some(HtmlFlowKind::Comment) => CloserMask::HTML_COMMENT_END,
        Some(HtmlFlowKind::Instruction) => CloserMask::HTML_PI_END,
        Some(HtmlFlowKind::Declaration) => CloserMask::HTML_DECL_END,
        Some(HtmlFlowKind::Cdata) => CloserMask::HTML_CDATA_END,
        Some(HtmlFlowKind::BasicTag | HtmlFlowKind::CompleteTag) | None => CloserMask::BLANK_LINE,
    }
}

const fn flow_of(state: ElemState) -> FlowKind {
    FlowKind::RawLeaf {
        concrete: true,
        closer_mask: closer_mask_of(state),
    }
}

const fn peer_kind(state: ElemState) -> BlockPeerKind {
    BlockPeerKind::RawLines {
        fenced: false,
        closed: (state.flag & 1) != 0,
        closer_mask: closer_mask_of(state),
    }
}

fn shell_of(view: &LowerView<'_>, state: ElemState, _sealed: bool) -> (Kind, u32, bool) {
    if state.word_a == u32::from(HtmlFlowKind::Comment.code())
        && (state.flag & 4) != 0
        && view.has_feature(Feature::Comments)
    {
        return (
            Kind::Comment {
                literal: String::new(),
            },
            0,
            true,
        );
    }
    (
        Kind::HtmlBlock {
            literal: String::new(),
        },
        0,
        true,
    )
}

fn piece_literal(view: &LowerView<'_>, state: ElemState) -> (Bounds, String) {
    let closed_on_line = (state.flag & 1) != 0;
    let has_vacant_eof_line = !closed_on_line && (state.flag & (1 << 3)) != 0;
    (
        view.bounds,
        view.html_flow_literal(closed_on_line, has_vacant_eof_line, view.raw_bounds.end),
    )
}

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::HTML_FLOW,
    name: "html_flow",
    phase: Phase::FlowLeaf,
    feature: None,
    starts: ByteMask::of(b"\t <"),
    before: &[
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
        step_slice: Some(step_slice),
        veto_cut_at: Some(veto_html_cut_at),
        peer_kind,
        shell_of: Some(shell_of),
        piece_literal: Some(|view, state, _| Some(piece_literal(view, state))),
        ..BlockHooks::simple(open, Some(cont))
    }),
    inline: None,
    semantic: SemanticHooks {
        lower_block: Some(lower_block),
        ..SemanticHooks::block(lower)
    },
};

/// `CommonMark` HTML block kind (`1..=7`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
enum HtmlFlowKind {
    RawTag = 1,
    Comment = 2,
    Instruction = 3,
    Declaration = 4,
    Cdata = 5,
    BasicTag = 6,
    CompleteTag = 7,
}

impl HtmlFlowKind {
    const fn code(self) -> u8 {
        self as u8
    }

    const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::RawTag),
            2 => Some(Self::Comment),
            3 => Some(Self::Instruction),
            4 => Some(Self::Declaration),
            5 => Some(Self::Cdata),
            6 => Some(Self::BasicTag),
            7 => Some(Self::CompleteTag),
            _ => None,
        }
    }

    const fn closes_on_blank(self) -> bool {
        matches!(self, Self::BasicTag | Self::CompleteTag)
    }
}

fn line_contains_bytes(store: &TextStore, from: usize, to: usize, pat: &[u8]) -> bool {
    if from >= to || to - from < pat.len() {
        return false;
    }
    let mut cur = store.cursor_in(Bounds::new(from, to));
    while cur.left() >= pat.len() {
        if cur.peek() == Some(pat[0]) && (1..pat.len()).all(|d| cur.peek_rel(d) == Some(pat[d])) {
            return true;
        }
        cur.step(1);
    }
    false
}

fn find_first_bytes(store: &TextStore, from: usize, to: usize, pat: &[u8]) -> Option<usize> {
    if from >= to || to - from < pat.len() {
        return None;
    }
    let mut cur = store.cursor_in(Bounds::new(from, to));
    while cur.left() >= pat.len() {
        if cur.peek() == Some(pat[0]) && (1..pat.len()).all(|d| cur.peek_rel(d) == Some(pat[d])) {
            return Some(cur.pos());
        }
        cur.step(1);
    }
    None
}

fn line_closes_html_raw(store: &TextStore, from: usize, to: usize) -> bool {
    if from >= to {
        return false;
    }
    let mut cur = store.cursor_in(Bounds::new(from, to));
    while cur.left() >= 6 {
        if cur.peek() == Some(b'<') && cur.peek_rel(1) == Some(b'/') {
            let mut probe = cur;
            probe.step(2);
            let mut buf = [0u8; HTML_RAW_SIZE_MAX + 1];
            let mut len = 0usize;
            while let Some(b) = probe.peek() {
                if b.is_ascii_alphabetic() && len < buf.len() {
                    buf[len] = b.to_ascii_lowercase();
                    len += 1;
                    probe.step(1);
                } else {
                    break;
                }
            }
            if len <= HTML_RAW_SIZE_MAX {
                let name = core::str::from_utf8(&buf[..len]).unwrap_or("");
                if HTML_RAW_NAMES.contains(&name) && probe.peek() == Some(b'>') {
                    return true;
                }
            }
        }
        cur.step(1);
    }
    false
}

fn scan_html_flow_open(
    store: &TextStore,
    start: usize,
    line_end_no_eol: usize,
    scan_to: usize,
    prose_open: bool,
) -> Result<(HtmlFlowKind, bool), usize> {
    let mut cur = store.cursor_in(Bounds::new(start, line_end_no_eol));
    if cur.peek() != Some(b'<') {
        return Err((start + 1).min(line_end_no_eol));
    }
    cur.step(1);
    let Some(second) = cur.peek() else {
        return Err(line_end_no_eol);
    };

    if second == b'?' {
        let closed = line_contains_bytes(store, cur.pos(), scan_to, b"?>");
        return Ok((HtmlFlowKind::Instruction, closed));
    }
    if second == b'!' {
        cur.step(1);
        let Some(third) = cur.peek() else {
            return Err(line_end_no_eol);
        };
        if third == b'-' && cur.peek_rel(1) == Some(b'-') {
            let closed = line_contains_bytes(store, start + 2, scan_to, b"-->");
            return Ok((HtmlFlowKind::Comment, closed));
        }
        if third.is_ascii_alphabetic() {
            let closed = line_contains_bytes(store, cur.pos() + 1, scan_to, b">");
            return Ok((HtmlFlowKind::Declaration, closed));
        }
        if third == b'[' {
            cur.step(1);
            for &expected in &HTML_CDATA_PREFIX {
                if cur.peek() != Some(expected) {
                    return Err((cur.pos() + 1).min(line_end_no_eol));
                }
                cur.step(1);
            }
            let closed = line_contains_bytes(store, cur.pos(), scan_to, b"]]>");
            return Ok((HtmlFlowKind::Cdata, closed));
        }
        return Err((cur.pos() + 1).min(line_end_no_eol));
    }

    let closing = second == b'/';
    if closing {
        cur.step(1);
    }
    let Some(tag_first) = cur.peek() else {
        return Err(line_end_no_eol);
    };
    if !tag_first.is_ascii_alphabetic() {
        return Err((cur.pos() + 1).min(line_end_no_eol));
    }
    let mut tag_lower = [0u8; 32];
    let mut tag_len = 0usize;
    while let Some(b) = cur.peek() {
        if b.is_ascii_alphanumeric() || b == b'-' {
            if tag_len < tag_lower.len() {
                tag_lower[tag_len] = b.to_ascii_lowercase();
            }
            tag_len += 1;
            cur.step(1);
        } else {
            break;
        }
    }
    let tag_str = core::str::from_utf8(&tag_lower[..tag_len.min(tag_lower.len())]).unwrap_or("");
    let next = cur.peek();

    if !closing
        && tag_len <= HTML_RAW_SIZE_MAX
        && HTML_RAW_NAMES.contains(&tag_str)
        && matches!(next, None | Some(b' ' | b'\t' | b'>'))
    {
        let closed = line_closes_html_raw(store, cur.pos(), scan_to);
        return Ok((HtmlFlowKind::RawTag, closed));
    }

    if tag_len <= 16
        && HTML_BLOCK_NAMES.binary_search(&tag_str).is_ok()
        && (matches!(next, None | Some(b' ' | b'\t' | b'>'))
            || (next == Some(b'/') && cur.peek_rel(1) == Some(b'>')))
    {
        return Ok((HtmlFlowKind::BasicTag, false));
    }

    if !prose_open {
        let tag_cur = store.cursor_in(Bounds::new(start, line_end_no_eol));
        return match scan_html_tag_alone_cur(&tag_cur, start, line_end_no_eol) {
            Ok(tag_end) => {
                let first_nb = skip_spaces_tabs(store, tag_end, line_end_no_eol);
                if first_nb >= line_end_no_eol {
                    Ok((HtmlFlowKind::CompleteTag, false))
                } else {
                    Err((first_nb + 1).min(line_end_no_eol))
                }
            }
            Err(Miss::Refused { at }) => Err((at + 1).max(start + 1).min(line_end_no_eol)),
            Err(Miss::Exhausted { read_to }) => Err(read_to.max(start + 1).min(line_end_no_eol)),
        };
    }
    Err((cur.pos() + 1).min(line_end_no_eol))
}

fn html_flow_closes_on_line(
    store: &TextStore,
    from: usize,
    line_end_no_eol: usize,
    kind: HtmlFlowKind,
) -> bool {
    match kind {
        HtmlFlowKind::RawTag => line_closes_html_raw(store, from, line_end_no_eol),
        HtmlFlowKind::Comment => line_contains_bytes(store, from, line_end_no_eol, b"-->"),
        HtmlFlowKind::Instruction => line_contains_bytes(store, from, line_end_no_eol, b"?>"),
        HtmlFlowKind::Declaration => line_contains_bytes(store, from, line_end_no_eol, b">"),
        HtmlFlowKind::Cdata => line_contains_bytes(store, from, line_end_no_eol, b"]]>"),
        HtmlFlowKind::BasicTag | HtmlFlowKind::CompleteTag => false,
    }
}

fn sole_html_comment_body(text: &str) -> Option<Bounds> {
    let lead = text.len() - text.trim_start_matches([' ', '\t']).len();
    let rest = &text[lead..];
    if !rest.starts_with("<!--") {
        return None;
    }
    let close = rest[2..].find("-->")? + 2;
    if !rest[close + 3..]
        .trim_end_matches([' ', '\t', '\r', '\n'])
        .is_empty()
    {
        return None;
    }
    let body_start = lead + 4;
    let body_end = (lead + close).max(body_start);
    Some(Bounds::new(body_start, body_end))
}

fn emit_html_line(
    probe: &mut BlockProbe<'_, '_>,
    from: usize,
    virt_spaces: u8,
    to_pos: usize,
    emit_eol_to: Option<usize>,
) {
    if virt_spaces > 0 {
        let mut s = " ".repeat(usize::from(virt_spaces));
        if from < to_pos {
            s.push_str(&probe.store.slice_str(Bounds::new(from, to_pos)));
        }
        probe.emit_decoded(
            Bounds::new(from, to_pos.max(from)),
            s,
            false,
            RuleId::HTML_FLOW,
        );
    } else if from < to_pos {
        probe.emit_leaf(
            Bounds::new(from, to_pos),
            RecTag::CONTENT,
            0,
            RuleId::HTML_FLOW.0,
        );
    }
    if let Some(line_end) = emit_eol_to {
        if to_pos < line_end {
            probe.emit_leaf(
                Bounds::new(to_pos, line_end),
                RecTag::SPACE,
                3,
                RuleId::HTML_FLOW.0,
            );
        }
    }
}

fn emit_html_open_indent(probe: &mut BlockProbe<'_, '_>, from: usize, nb_pos: usize) {
    if from < nb_pos {
        probe.emit_leaf(
            Bounds::new(from, nb_pos),
            RecTag::SPACE,
            2,
            RuleId::HTML_FLOW.0,
        );
    }
}

fn check_blank_tail(store: &TextStore, close_end: usize, line_no_eol: usize) -> (bool, usize) {
    let first_nb = skip_spaces_tabs(store, close_end, line_no_eol);
    if first_nb >= line_no_eol {
        (true, line_no_eol)
    } else {
        (false, (first_nb + 1).min(line_no_eol))
    }
}

fn emit_html_comment_open_slice(
    probe: &mut BlockProbe<'_, '_>,
    (from, virt_spaces, nb_pos): (usize, u8, usize),
    (slice_hi, line_no_eol): (usize, usize),
    closed_in_slice: bool,
    emit_eol_to: Option<usize>,
) -> (bool, usize) {
    if virt_spaces > 0 {
        let s = " ".repeat(usize::from(virt_spaces));
        probe.emit_decoded(Bounds::new(from, from), s, false, RuleId::HTML_FLOW);
    }
    emit_html_open_indent(probe, from, nb_pos);
    let open_end = (nb_pos + 4).min(slice_hi);
    probe.emit_delimiter(
        Bounds::new(nb_pos, open_end),
        MarkRole::Open,
        MarkState::Unclosed,
        RuleId::HTML_FLOW,
    );
    let mut tail_read_to = slice_hi;
    if closed_in_slice {
        if let Some(close_at) = find_first_bytes(probe.store, nb_pos + 2, slice_hi, b"-->") {
            let close_end = close_at + 3;
            let (is_blank, rt) = check_blank_tail(probe.store, close_end, line_no_eol);
            tail_read_to = tail_read_to.max(rt);
            if is_blank {
                let close_start = close_at.max(open_end);
                if open_end < close_start {
                    probe.emit_leaf(
                        Bounds::new(open_end, close_start),
                        RecTag::CONTENT,
                        0,
                        RuleId::HTML_FLOW.0,
                    );
                }
                probe.emit_delimiter(
                    Bounds::new(close_start, close_end),
                    MarkRole::Close,
                    MarkState::Paired,
                    RuleId::HTML_FLOW,
                );
                if close_end < slice_hi {
                    probe.emit_leaf(
                        Bounds::new(close_end, slice_hi),
                        RecTag::CONTENT,
                        0,
                        RuleId::HTML_FLOW.0,
                    );
                }
                return (true, tail_read_to);
            }
        }
    }
    if open_end < slice_hi {
        probe.emit_leaf(
            Bounds::new(open_end, slice_hi),
            RecTag::CONTENT,
            0,
            RuleId::HTML_FLOW.0,
        );
    }
    if let Some(line_end) = emit_eol_to {
        if slice_hi < line_end {
            probe.emit_leaf(
                Bounds::new(slice_hi, line_end),
                RecTag::SPACE,
                3,
                RuleId::HTML_FLOW.0,
            );
        }
    }
    (false, tail_read_to)
}

fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent >= TAB_SIZE || probe.store.byte_at(nb.pos) != Some(b'<') {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 1).min(probe.line_bounds.end),
        });
    }

    let opt_cut = probe.pick_slice_cut(nb.pos, line_no_eol, false, RuleId::HTML_FLOW);
    let scan_to = opt_cut.unwrap_or(line_no_eol);
    let (kind, closed_in_slice) =
        match scan_html_flow_open(probe.store, nb.pos, line_no_eol, scan_to, probe.prose_open) {
            Ok(pair) => pair,
            Err(refused_at) => {
                return ProbeOutcome::Miss(Miss::Refused {
                    at: refused_at.max(nb.pos + 1).min(probe.line_bounds.end),
                });
            }
        };

    let track_comment_delims = kind == HtmlFlowKind::Comment;

    if let Some(cut_at) = opt_cut {
        let (sole_comment, comment_read_to) = if track_comment_delims {
            emit_html_comment_open_slice(
                probe,
                (from, probe.virt_spaces, nb.pos),
                (cut_at, line_no_eol),
                closed_in_slice,
                None,
            )
        } else if probe.virt_spaces == 0 && from < nb.pos {
            emit_html_open_indent(probe, from, nb.pos);
            emit_html_line(probe, nb.pos, 0, cut_at, None);
            (false, cut_at)
        } else {
            emit_html_line(probe, from, probe.virt_spaces, cut_at, None);
            (false, cut_at)
        };
        let mut open_flag: u16 = 1 << 4;
        if closed_in_slice {
            open_flag |= 1 | 2;
        }
        if sole_comment {
            open_flag |= 4;
        }
        let state = ElemState {
            rule: RuleId::HTML_FLOW,
            flag: open_flag,
            word_a: u32::from(kind.code()),
            word_b: 0,
            aux: NONE_LINK,
        };
        let flow = flow_of(state);
        return ProbeOutcome::ClaimSlice {
            cut_at,
            read_to: cut_at.max(comment_read_to),
            state,
            flow,
            resume: SliceResume::raw_line(state),
            leaf_kept: Some((state, flow)),
            enter_folded: None,
            closed_cells: 0,
            row_fresh: false,
        };
    }

    if closed_in_slice {
        let (sole_comment, _) = if track_comment_delims {
            emit_html_comment_open_slice(
                probe,
                (from, probe.virt_spaces, nb.pos),
                (line_no_eol, line_no_eol),
                true,
                None,
            )
        } else if probe.virt_spaces == 0 && from < nb.pos {
            emit_html_open_indent(probe, from, nb.pos);
            emit_html_line(probe, nb.pos, 0, line_no_eol, None);
            (false, line_no_eol)
        } else {
            emit_html_line(probe, from, probe.virt_spaces, line_no_eol, None);
            (false, line_no_eol)
        };
        let mut open_flag = 1 | 2;
        if sole_comment {
            open_flag |= 4;
        }
        return ProbeOutcome::Claim {
            next_pos: line_no_eol,
            read_to: probe.line_bounds.end,
            state: ElemState {
                rule: RuleId::HTML_FLOW,
                flag: open_flag,
                word_a: u32::from(kind.code()),
                word_b: 0,
                aux: NONE_LINK,
            },
            flow: FlowKind::OneLine,
        };
    }

    if track_comment_delims {
        let _ = emit_html_comment_open_slice(
            probe,
            (from, probe.virt_spaces, nb.pos),
            (line_no_eol, line_no_eol),
            false,
            Some(probe.line_bounds.end),
        );
    } else if probe.virt_spaces == 0 && from < nb.pos {
        emit_html_open_indent(probe, from, nb.pos);
        emit_html_line(probe, nb.pos, 0, line_no_eol, Some(probe.line_bounds.end));
    } else {
        emit_html_line(
            probe,
            from,
            probe.virt_spaces,
            line_no_eol,
            Some(probe.line_bounds.end),
        );
    }
    let state = ElemState {
        rule: RuleId::HTML_FLOW,
        flag: 0,
        word_a: u32::from(kind.code()),
        word_b: 0,
        aux: NONE_LINK,
    };

    ProbeOutcome::Claim {
        next_pos: probe.line_bounds.end,
        read_to: probe.line_bounds.end,
        state,
        flow: flow_of(state),
    }
}

fn emit_comment_close_in_slice(
    probe: &mut BlockProbe<'_, '_>,
    from: usize,
    virt_spaces: u8,
    scan_lo: usize,
    slice_hi: usize,
    line_no_eol: usize,
) -> (bool, usize) {
    let mut tail_read_to = slice_hi;
    if let Some(close_at) = find_first_bytes(probe.store, scan_lo, slice_hi, b"-->") {
        let close_end = close_at + 3;
        if close_end > from {
            let (is_blank, rt) = check_blank_tail(probe.store, close_end, line_no_eol);
            tail_read_to = tail_read_to.max(rt);
            if is_blank {
                if virt_spaces > 0 {
                    let s = " ".repeat(usize::from(virt_spaces));
                    probe.emit_decoded(Bounds::new(from, from), s, false, RuleId::HTML_FLOW);
                }
                let close_start = close_at.max(from);
                if from < close_start {
                    probe.emit_leaf(
                        Bounds::new(from, close_start),
                        RecTag::CONTENT,
                        0,
                        RuleId::HTML_FLOW.0,
                    );
                }
                probe.emit_delimiter(
                    Bounds::new(close_start, close_end),
                    MarkRole::Close,
                    MarkState::Paired,
                    RuleId::HTML_FLOW,
                );
                if close_end < slice_hi {
                    probe.emit_leaf(
                        Bounds::new(close_end, slice_hi),
                        RecTag::CONTENT,
                        0,
                        RuleId::HTML_FLOW.0,
                    );
                }
                return (true, tail_read_to);
            }
        }
    }
    emit_html_line(probe, from, virt_spaces, slice_hi, None);
    (false, tail_read_to)
}

#[allow(clippy::cast_possible_truncation)]
fn cont(probe: &mut BlockProbe<'_, '_>, mut state: ElemState) -> ContOutcome {
    state.flag &= !((1 << 3) | (1 << 4));
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    let Some(kind) = HtmlFlowKind::from_code(state.word_a as u8) else {
        return ContOutcome::End { read_to: from };
    };

    if kind.closes_on_blank() && is_blank_range(probe.store, from, line_no_eol) {
        return ContOutcome::End {
            read_to: probe.line_bounds.end,
        };
    }

    if let Some(cut_at) = probe.pick_slice_cut(from, line_no_eol, false, RuleId::HTML_FLOW) {
        let mut comment_read_to = cut_at;
        if html_flow_closes_on_line(probe.store, from, cut_at, kind) {
            state.flag |= 1;
            if kind == HtmlFlowKind::Comment {
                let (sole, rt) = emit_comment_close_in_slice(
                    probe,
                    from,
                    probe.virt_spaces,
                    from,
                    cut_at,
                    line_no_eol,
                );
                comment_read_to = rt;
                if sole {
                    state.flag |= 4;
                }
            } else {
                emit_html_line(probe, from, probe.virt_spaces, cut_at, None);
            }
        } else {
            emit_html_line(probe, from, probe.virt_spaces, cut_at, None);
        }
        let flow = flow_of(state);
        return ContOutcome::ContinueSlice {
            cut_at,
            read_to: cut_at.max(comment_read_to),
            state,
            resume: SliceResume::raw_line(state),
            leaf_kept: Some((state, flow)),
            closed_cells: 0,
            row_fresh: false,
        };
    }

    if html_flow_closes_on_line(probe.store, from, line_no_eol, kind) {
        state.flag |= 1;
        if kind == HtmlFlowKind::Comment {
            let (sole, _) = emit_comment_close_in_slice(
                probe,
                from,
                probe.virt_spaces,
                from,
                line_no_eol,
                line_no_eol,
            );
            if sole {
                state.flag |= 4;
            }
        } else {
            emit_html_line(probe, from, probe.virt_spaces, line_no_eol, None);
        }
        return ContOutcome::Close {
            next_pos: line_no_eol,
            state,
        };
    }

    emit_html_line(
        probe,
        from,
        probe.virt_spaces,
        line_no_eol,
        Some(probe.line_bounds.end),
    );
    if probe.virt_spaces == 0 && from == line_no_eol && line_no_eol == probe.line_bounds.end {
        state.flag |= 1 << 3;
    }
    ContOutcome::Continue {
        next_pos: probe.line_bounds.end,
        state,
    }
}

#[allow(clippy::cast_possible_truncation)]
fn step_slice(probe: &mut BlockProbe<'_, '_>, resume: SliceResume) -> SliceStepOut {
    let mut state = resume.state.unwrap_or(ElemState {
        rule: RuleId::HTML_FLOW,
        ..ElemState::default()
    });
    let kind = HtmlFlowKind::from_code(state.word_a as u8).unwrap_or(HtmlFlowKind::BasicTag);
    let from = probe.cursor.pos();
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let opt_cut = probe.pick_slice_cut(from, line_no_eol, false, RuleId::HTML_FLOW);
    let slice_hi = opt_cut.unwrap_or(line_no_eol);
    let on_open_line = (state.flag & (1 << 4)) != 0;
    let line_start = probe.store.line_start_from(from);
    let scan_lo = from.saturating_sub(12).max(line_start);
    let mut comment_read_to = slice_hi;

    if (state.flag & 1) == 0 && html_flow_closes_on_line(probe.store, scan_lo, slice_hi, kind) {
        state.flag |= 1;
        if on_open_line {
            state.flag |= 2;
        }
        if kind == HtmlFlowKind::Comment {
            let (sole, rt) =
                emit_comment_close_in_slice(probe, from, 0, scan_lo, slice_hi, line_no_eol);
            comment_read_to = rt;
            if sole {
                state.flag |= 4;
            }
        } else {
            emit_html_line(probe, from, 0, slice_hi, None);
        }
    } else {
        emit_html_line(probe, from, 0, slice_hi, None);
    }

    let flow = flow_of(state);
    if let Some(cut_at) = opt_cut {
        return SliceStepOut {
            slice_end: cut_at,
            read_to: cut_at.max(comment_read_to),
            resume: SliceResume::raw_line(state),
            leaf_after: Some((state, flow)),
            enter_frame: None,
            exit_frame: None,
            exit_sub_frame: None,
            record_peer: None,
            is_header: false,
            check_prose_after: false,
            closed_cells: 0,
            row_fresh: false,
        };
    }

    state.flag &= !(1 << 4);
    if (state.flag & 1) != 0 {
        return SliceStepOut {
            slice_end: probe.line_bounds.end,
            read_to: probe.line_bounds.end,
            resume: SliceResume::LINE_START,
            leaf_after: None,
            enter_frame: None,
            exit_frame: Some((line_no_eol, state, true)),
            exit_sub_frame: None,
            record_peer: Some(state),
            is_header: false,
            check_prose_after: false,
            closed_cells: 0,
            row_fresh: false,
        };
    }

    if line_no_eol < probe.line_bounds.end {
        probe.emit_leaf(
            Bounds::new(line_no_eol, probe.line_bounds.end),
            RecTag::SPACE,
            3,
            RuleId::HTML_FLOW.0,
        );
    }
    SliceStepOut {
        slice_end: probe.line_bounds.end,
        read_to: probe.line_bounds.end,
        resume: SliceResume::LINE_START,
        leaf_after: Some((state, flow)),
        enter_frame: None,
        exit_frame: None,
        exit_sub_frame: None,
        record_peer: None,
        is_header: false,
        check_prose_after: false,
        closed_cells: 0,
        row_fresh: false,
    }
}

fn lower_block(
    view: &LowerView<'_>,
    state: ElemState,
    _children: Vec<BuiltChild>,
    _block_anc: Option<String>,
    _block_attrs: Attributes,
) -> BuiltChild {
    let raw_bounds = view.raw_bounds;
    let lead_start = view.lead_start;
    let closed_on_line = (state.flag & 1) != 0;
    let has_vacant_eof_line = !closed_on_line && (state.flag & (1 << 3)) != 0;
    let literal = view.html_flow_literal(closed_on_line, has_vacant_eof_line, raw_bounds.end);
    let ended_on_eol = !closed_on_line
        && view.leaves.last().is_some_and(|l| {
            l.tag == RecTag::SPACE && l.flag == 3 && l.bounds.end == raw_bounds.end
        });
    let stop_end = view.stop_at_doc_end(lead_start, raw_bounds.end, ended_on_eol);
    let span = view.leaf_span(lead_start, stop_end);

    let closed_on_open = (state.flag & 2) != 0;
    let is_sole_comment =
        state.word_a == u32::from(HtmlFlowKind::Comment.code()) && (state.flag & 4) != 0;
    let (kind, suppress_delims) = if is_sole_comment && view.has_feature(Feature::Comments) {
        let comment_text = if view.omit_text_data {
            String::new()
        } else {
            sole_html_comment_body(&literal).map_or_else(
                || literal.clone(),
                |inner| literal[inner.start..inner.end].to_string(),
            )
        };
        (
            Kind::Comment {
                literal: comment_text,
            },
            false,
        )
    } else if is_sole_comment {
        (Kind::HtmlBlock { literal }, !closed_on_open)
    } else {
        (Kind::HtmlBlock { literal }, true)
    };
    let node = Node::new(kind, span);
    let mut built = BuiltChild::block_node(RuleId::HTML_FLOW, state, raw_bounds, node);
    built.suppress_delimiters = suppress_delims;
    built
}

fn lower(_view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    Kind::HtmlBlock {
        literal: String::new(),
    }
}
