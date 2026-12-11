//! Isolated `L3` `CommonMark` HTML block (`1..=7`, plus HTML-comment lowering) element.

use crate::ast::{Attributes, Bounds, Kind, Node};
use crate::contract::{
    ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::kernel::probe::{
    BlockHooks, BlockProbe, BuiltChild, ByteMask, ContOutcome, ElementSpec, FlowKind, LowerView,
    ProbeOutcome, SemanticHooks,
};
use crate::text::{CloserMask, TextStore};
use crate::util::constant::{
    HTML_BLOCK_NAMES, HTML_CDATA_PREFIX, HTML_RAW_NAMES, HTML_RAW_SIZE_MAX, TAB_SIZE,
};
use crate::util::parts::{
    is_blank_range, scan_html_tag_alone_cur, scan_indent_at, strip_line_end, trim_end_spaces_tabs,
    LinePos,
};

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
    block: Some(BlockHooks::simple(open, Some(cont))),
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
    prose_open: bool,
) -> Option<(HtmlFlowKind, bool)> {
    let mut cur = store.cursor_in(Bounds::new(start, line_end_no_eol));
    if cur.peek() != Some(b'<') {
        return None;
    }
    cur.step(1);
    let second = cur.peek()?;

    if second == b'?' {
        let closed = line_contains_bytes(store, cur.pos(), line_end_no_eol, b"?>");
        return Some((HtmlFlowKind::Instruction, closed));
    }
    if second == b'!' {
        cur.step(1);
        let third = cur.peek()?;
        if third == b'-' && cur.peek_rel(1) == Some(b'-') {
            let closed = line_contains_bytes(store, start + 2, line_end_no_eol, b"-->");
            return Some((HtmlFlowKind::Comment, closed));
        }
        if third.is_ascii_alphabetic() {
            let closed = line_contains_bytes(store, cur.pos() + 1, line_end_no_eol, b">");
            return Some((HtmlFlowKind::Declaration, closed));
        }
        if third == b'[' {
            cur.step(1);
            for &expected in &HTML_CDATA_PREFIX {
                if cur.peek() != Some(expected) {
                    return None;
                }
                cur.step(1);
            }
            let closed = line_contains_bytes(store, cur.pos(), line_end_no_eol, b"]]>");
            return Some((HtmlFlowKind::Cdata, closed));
        }
        return None;
    }

    let closing = second == b'/';
    if closing {
        cur.step(1);
    }
    let tag_first = cur.peek()?;
    if !tag_first.is_ascii_alphabetic() {
        return None;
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
        let closed = line_closes_html_raw(store, cur.pos(), line_end_no_eol);
        return Some((HtmlFlowKind::RawTag, closed));
    }

    if tag_len <= 16
        && HTML_BLOCK_NAMES.binary_search(&tag_str).is_ok()
        && (matches!(next, None | Some(b' ' | b'\t' | b'>'))
            || (next == Some(b'/') && cur.peek_rel(1) == Some(b'>')))
    {
        return Some((HtmlFlowKind::BasicTag, false));
    }

    if !prose_open {
        let tag_cur = store.cursor_in(Bounds::new(start, line_end_no_eol));
        if let Ok(tag_end) = scan_html_tag_alone_cur(&tag_cur, start, line_end_no_eol) {
            if is_blank_range(store, tag_end, line_end_no_eol) {
                return Some((HtmlFlowKind::CompleteTag, false));
            }
        }
    }
    None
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
    line_no_eol: usize,
    emit_eol_to: Option<usize>,
) {
    if virt_spaces > 0 {
        let mut s = " ".repeat(usize::from(virt_spaces));
        if from < line_no_eol {
            s.push_str(&probe.store.slice_str(Bounds::new(from, line_no_eol)));
        }
        let span_start = from.saturating_sub(1).max(from);
        probe.emit_decoded(
            Bounds::new(span_start, line_no_eol.max(span_start)),
            s,
            false,
            RuleId::HTML_FLOW,
        );
    } else if from < line_no_eol {
        probe.emit_leaf(
            Bounds::new(from, line_no_eol),
            RecTag::CONTENT,
            0,
            RuleId::HTML_FLOW.0,
        );
    }
    if let Some(line_end) = emit_eol_to {
        if line_no_eol < line_end {
            probe.emit_leaf(
                Bounds::new(line_no_eol, line_end),
                RecTag::SPACE,
                3,
                RuleId::HTML_FLOW.0,
            );
        }
    }
}

fn emit_html_comment_open_line(
    probe: &mut BlockProbe<'_, '_>,
    from: usize,
    virt_spaces: u8,
    nb_pos: usize,
    line_no_eol: usize,
    closed_on_open: bool,
    emit_eol_to: Option<usize>,
) {
    if virt_spaces > 0 {
        // When virtual spaces precede `<!--`, fall back to decoded raw chunk if `nb_pos == from`,
        // or emit virtual spaces before `from` and `<!--` at `nb_pos..nb_pos+4`.
        let s = " ".repeat(usize::from(virt_spaces));
        probe.emit_decoded(Bounds::new(from, from), s, false, RuleId::HTML_FLOW);
    }
    if from < nb_pos {
        probe.emit_leaf(
            Bounds::new(from, nb_pos),
            RecTag::CONTENT,
            0,
            RuleId::HTML_FLOW.0,
        );
    }
    let open_end = (nb_pos + 4).min(line_no_eol);
    probe.emit_delimiter(
        Bounds::new(nb_pos, open_end),
        MarkRole::Open,
        MarkState::Unclosed,
        RuleId::HTML_FLOW,
    );
    if closed_on_open {
        let trimmed_end = trim_end_spaces_tabs(probe.store, open_end, line_no_eol);
        if let Some(close_at) = find_first_bytes(probe.store, nb_pos + 2, line_no_eol, b"-->") {
            let close_end = close_at + 3;
            if close_end == trimmed_end {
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
                if close_end < line_no_eol {
                    probe.emit_leaf(
                        Bounds::new(close_end, line_no_eol),
                        RecTag::CONTENT,
                        0,
                        RuleId::HTML_FLOW.0,
                    );
                }
                return;
            }
        }
    }
    if open_end < line_no_eol {
        probe.emit_leaf(
            Bounds::new(open_end, line_no_eol),
            RecTag::CONTENT,
            0,
            RuleId::HTML_FLOW.0,
        );
    }
    if let Some(line_end) = emit_eol_to {
        if line_no_eol < line_end {
            probe.emit_leaf(
                Bounds::new(line_no_eol, line_end),
                RecTag::SPACE,
                3,
                RuleId::HTML_FLOW.0,
            );
        }
    }
}

fn open(probe: &mut BlockProbe<'_, '_>) -> ProbeOutcome {
    let line_no_eol = strip_line_end(probe.store, probe.line_bounds);
    let from = probe.cursor.pos();
    let start_lp = LinePos::new(from, probe.start_col, probe.virt_spaces);
    let (indent, nb) = scan_indent_at(probe.store, line_no_eol, start_lp);
    if indent >= TAB_SIZE {
        return ProbeOutcome::Miss(Miss::Refused {
            at: (nb.pos + 1).min(probe.line_bounds.end),
        });
    }

    let Some((kind, closed_on_open)) =
        scan_html_flow_open(probe.store, nb.pos, line_no_eol, probe.prose_open)
    else {
        return ProbeOutcome::Miss(Miss::Refused { at: line_no_eol });
    };

    let track_comment_delims = kind == HtmlFlowKind::Comment;

    if closed_on_open {
        if track_comment_delims {
            emit_html_comment_open_line(
                probe,
                from,
                probe.virt_spaces,
                nb.pos,
                line_no_eol,
                true,
                None,
            );
        } else {
            emit_html_line(probe, from, probe.virt_spaces, line_no_eol, None);
        }
        return ProbeOutcome::Claim {
            next_pos: line_no_eol,
            read_to: probe.line_bounds.end,
            state: ElemState {
                rule: RuleId::HTML_FLOW,
                flag: 1 | 2,
                word_a: u32::from(kind.code()),
                word_b: 0,
                aux: NONE_LINK,
            },
            flow: FlowKind::OneLine,
        };
    }

    if track_comment_delims {
        emit_html_comment_open_line(
            probe,
            from,
            probe.virt_spaces,
            nb.pos,
            line_no_eol,
            false,
            Some(probe.line_bounds.end),
        );
    } else {
        emit_html_line(
            probe,
            from,
            probe.virt_spaces,
            line_no_eol,
            Some(probe.line_bounds.end),
        );
    }
    let closer_mask = match kind {
        HtmlFlowKind::BasicTag | HtmlFlowKind::CompleteTag => CloserMask::BLANK_LINE,
        HtmlFlowKind::RawTag => CloserMask::HTML_RAW_TAG_END,
        HtmlFlowKind::Comment => CloserMask::HTML_COMMENT_END,
        HtmlFlowKind::Instruction => CloserMask::HTML_PI_END,
        HtmlFlowKind::Declaration => CloserMask::HTML_DECL_END,
        HtmlFlowKind::Cdata => CloserMask::HTML_CDATA_END,
    };

    ProbeOutcome::Claim {
        next_pos: probe.line_bounds.end,
        read_to: probe.line_bounds.end,
        state: ElemState {
            rule: RuleId::HTML_FLOW,
            flag: 0,
            word_a: u32::from(kind.code()),
            word_b: 0,
            aux: NONE_LINK,
        },
        flow: FlowKind::RawLeaf {
            concrete: true,
            closer_mask,
        },
    }
}

#[allow(clippy::cast_possible_truncation)]
fn cont(probe: &mut BlockProbe<'_, '_>, mut state: ElemState) -> ContOutcome {
    state.flag &= !(1 << 3);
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

    if html_flow_closes_on_line(probe.store, from, line_no_eol, kind) {
        state.flag |= 1;
        if kind == HtmlFlowKind::Comment {
            if let Some(close_at) = find_first_bytes(probe.store, from, line_no_eol, b"-->") {
                let trimmed_end = trim_end_spaces_tabs(probe.store, close_at, line_no_eol);
                if close_at + 3 == trimmed_end {
                    if probe.virt_spaces > 0 {
                        let s = " ".repeat(usize::from(probe.virt_spaces));
                        probe.emit_decoded(Bounds::new(from, from), s, false, RuleId::HTML_FLOW);
                    }
                    if from < close_at {
                        probe.emit_leaf(
                            Bounds::new(from, close_at),
                            RecTag::CONTENT,
                            0,
                            RuleId::HTML_FLOW.0,
                        );
                    }
                    probe.emit_delimiter(
                        Bounds::new(close_at, close_at + 3),
                        MarkRole::Close,
                        MarkState::Paired,
                        RuleId::HTML_FLOW,
                    );
                    if close_at + 3 < line_no_eol {
                        probe.emit_leaf(
                            Bounds::new(close_at + 3, line_no_eol),
                            RecTag::CONTENT,
                            0,
                            RuleId::HTML_FLOW.0,
                        );
                    }
                    return ContOutcome::Close {
                        next_pos: line_no_eol,
                        state,
                    };
                }
            }
        }
        emit_html_line(probe, from, probe.virt_spaces, line_no_eol, None);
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
    let (kind, suppress_delims) = match sole_html_comment_body(&literal) {
        Some(body_b) if view.has_feature(Feature::Comments) => (
            Kind::Comment {
                literal: literal[body_b.start..body_b.end].to_string(),
            },
            false,
        ),
        Some(_) => (Kind::HtmlBlock { literal }, !closed_on_open),
        None => (Kind::HtmlBlock { literal }, true),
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
