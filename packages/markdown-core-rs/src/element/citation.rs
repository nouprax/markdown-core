//! Isolated `L3` Pandoc citation (`@key`, `-@key`, `@{braced}`, `[@a; @b]`, `@a [p. 4]`) element.

use std::collections::BTreeSet;

use crate::ast::{Attributes, Bounds, Kind, Mode, Node, Referent};
use crate::contract::{ElemState, Feature, MarkRole, MarkState, Miss, Phase, RecTag, RuleId};
use crate::kernel::inline::{RAW_CLOSE_HTML_CDATA, RAW_CLOSE_HTML_COMMENT, RAW_CLOSE_HTML_PI};
use crate::kernel::probe::{
    attach_attrs_to_node, leaf_bra_delta, BraDelta, BraItemInfo, BuiltChild, ByteMask, ElemRole,
    ElementSpec, InlineHooks, InlineNodeAction, InlineOutcome, InlineProbe, LowerView,
    PostTextMode, SemanticHooks, SettledBra, SlotSpec, TextDraft, WalkLeaf,
};
use crate::text::{RopeCursor, TextStore};
use crate::util::classes::{classes, LETTER, NUMBER};
use crate::util::constant::HTML_CDATA_PREFIX;
use crate::util::parts::{scan_attributes_cur, scan_autolink_inner_cur, scan_html_tag_alone_cur};

const fn cite_post_text_mode(state: ElemState) -> PostTextMode {
    if matches!(state.flag & 0xFF, 5 | 6) {
        PostTextMode::Transparent
    } else {
        PostTextMode::Opaque
    }
}

pub const INLINE_SPEC: ElementSpec = ElementSpec {
    id: RuleId::CITATION_INLINE,
    name: "citation_inline",
    phase: Phase::InlineLexical,
    feature: Some(Feature::Citations),
    starts: ByteMask::of(b"-@"),
    before: &[
        RuleId::DIRECTIVE_INLINE,
        RuleId::TOPIC_INLINE,
        RuleId::ATTRIBUTES_INLINE,
    ],
    after: &[],
    requires: &[],
    block: None,
    inline: Some(InlineHooks {
        depends_on_bra_ctx_bytes: ByteMask::of(b"@"),
        splits_section_scope: true,
        post_text_mode: cite_post_text_mode,
        splits_scope_on_semi: Some(splits_scope_on_semi),
        settle_brackets: Some(settle_brackets),
        ..InlineHooks::simple(scan, None)
    }),
    semantic: SemanticHooks {
        role: ElemRole::Inline,
        lower,
        lower_block: None,
        lower_inline: Some(lower_inline),
        extend_folded: None,
        group_blocks: None,
        coalesce_inline: Some(coalesce_inline),
        slots: &[SlotSpec::one(7, b"@"), SlotSpec::enclosed(7, b"@{", b"}")],
        spell: None,
        command: None,
    },
};

const fn splits_scope_on_semi(state: ElemState) -> bool {
    matches!(state.flag & 0xFF, 5 | 6)
}

pub fn is_cite_key_char(ch: Option<char>) -> bool {
    ch.is_some_and(|c| c == '_' || (classes(c) & (LETTER | NUMBER)) != 0)
}

const fn is_bare_joiner(byte: u8) -> bool {
    matches!(
        byte,
        b':' | b'.' | b'#' | b'$' | b'%' | b'&' | b'-' | b'+' | b'?' | b'<' | b'>' | b'~' | b'/'
    )
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum OpaqueInBrace {
    Unmatched,
    Matched(usize),
    RefusedAt(usize),
}

fn extend_with_inline_attrs(probe: &InlineProbe<'_, '_>, end: usize) -> usize {
    if probe.has_feature(Feature::Attributes) && end < probe.host_bounds.end {
        let mut cur = probe.cursor;
        cur.advance_to(end);
        if cur.peek() == Some(b'{') {
            if let Ok(parsed) = scan_attributes_cur(&cur, end, probe.host_bounds.end, false) {
                return parsed.end_pos;
            }
        }
    }
    end
}

fn finish_opaque_span(cur: RopeCursor<'_>, end: usize) -> OpaqueInBrace {
    let mut check = cur;
    while check.pos() < end {
        if matches!(check.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            return OpaqueInBrace::RefusedAt(check.pos() + 1);
        }
        check.step(1);
    }
    OpaqueInBrace::Matched(end)
}

fn probe_opaque_code_in_brace(
    probe: &InlineProbe<'_, '_>,
    mut cur: RopeCursor<'_>,
    prev_code: u8,
) -> OpaqueInBrace {
    if prev_code == b'`' {
        return OpaqueInBrace::Unmatched;
    }
    let start = cur.pos();
    let base = cur;
    while cur.peek() == Some(b'`') {
        cur.step(1);
    }
    let open_end = cur.pos();
    let ticks = open_end - start;
    if ticks == 0 {
        return OpaqueInBrace::Unmatched;
    }
    let Some(close) = probe
        .ahead
        .find_tick_run(open_end, ticks, probe.host_bounds.end)
    else {
        return OpaqueInBrace::Unmatched;
    };
    let full_end = extend_with_inline_attrs(probe, close.end);
    finish_opaque_span(base, full_end)
}

fn probe_autolink_in_brace(probe: &InlineProbe<'_, '_>, cur: RopeCursor<'_>) -> Option<usize> {
    let mut open_cur = cur;
    open_cur.step(1);
    let (stop_pos, _) = scan_autolink_inner_cur(&mut open_cur, probe.host_bounds.end).ok()?;
    open_cur.advance_to(stop_pos);
    open_cur.step(1);
    Some(extend_with_inline_attrs(probe, open_cur.pos()))
}

fn probe_opaque_chevron_in_brace(
    probe: &InlineProbe<'_, '_>,
    cur: RopeCursor<'_>,
) -> OpaqueInBrace {
    let start = cur.pos();
    if cur.peek() != Some(b'<') {
        return OpaqueInBrace::Unmatched;
    }
    let Some(second) = cur.peek_rel(1) else {
        return OpaqueInBrace::Unmatched;
    };
    let html_end_opt = if second == b'?' {
        let mut pcur = cur;
        pcur.step(2);
        probe
            .ahead
            .find_raw_close(pcur.pos(), RAW_CLOSE_HTML_PI, probe.host_bounds.end)
            .map(|b| b.end)
    } else if second == b'!' {
        match cur.peek_rel(2) {
            Some(b'-') if cur.peek_rel(3) == Some(b'-') => {
                let mut scan_cur = cur;
                scan_cur.step(4);
                if scan_cur.peek() == Some(b'>') {
                    scan_cur.step(1);
                    Some(scan_cur.pos())
                } else if scan_cur.peek() == Some(b'-') && scan_cur.peek_rel(1) == Some(b'>') {
                    scan_cur.step(2);
                    Some(scan_cur.pos())
                } else {
                    probe
                        .ahead
                        .find_raw_close(
                            scan_cur.pos(),
                            RAW_CLOSE_HTML_COMMENT,
                            probe.host_bounds.end,
                        )
                        .map(|b| b.end)
                }
            }
            Some(c) if c.is_ascii_alphabetic() => {
                let mut d = cur;
                d.step(3);
                let mut found = None;
                while let Some(b) = d.peek() {
                    d.step(1);
                    if b == b'>' {
                        found = Some(d.pos());
                        break;
                    }
                }
                found
            }
            Some(b'[') => {
                let mut d = cur;
                d.step(3);
                let mut ok = true;
                for &exp in &HTML_CDATA_PREFIX {
                    if d.peek() == Some(exp) {
                        d.step(1);
                    } else {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    probe
                        .ahead
                        .find_raw_close(d.pos(), RAW_CLOSE_HTML_CDATA, probe.host_bounds.end)
                        .map(|b| b.end)
                } else {
                    None
                }
            }
            _ => None,
        }
    } else {
        scan_html_tag_alone_cur(&cur, start, probe.host_bounds.end).ok()
    };

    let Some(end) = html_end_opt.or_else(|| probe_autolink_in_brace(probe, cur)) else {
        return OpaqueInBrace::Unmatched;
    };
    finish_opaque_span(cur, end)
}

fn scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let mut cur = probe.cursor;
    let pos = cur.pos();
    if is_cite_key_char(probe.prev_scalar) {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }

    let suppress = cur.peek() == Some(b'-');
    if suppress {
        if cur.peek_rel(1) != Some(b'@') {
            let miss = if cur.left() < 2 {
                Miss::Exhausted {
                    read_to: probe.host_bounds.end,
                }
            } else {
                Miss::Refused {
                    at: (pos + 2).min(probe.host_bounds.end),
                }
            };
            return InlineOutcome::Miss(miss);
        }
        cur.step(2);
    } else if cur.peek() == Some(b'@') {
        cur.step(1);
    } else {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }

    let marker_end = cur.pos();
    // 1. Braced key: `@{...}`
    if cur.peek() == Some(b'{') {
        cur.step(1);
        let key_start = cur.pos();
        let mut depth = 0usize;
        let mut slash_run = 0usize;
        let mut prev_byte = b'{';
        while let Some(b) = cur.peek() {
            let at = cur.pos();
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                return InlineOutcome::Miss(Miss::Refused { at: at + 1 });
            }
            if b == b'}' && prev_byte == b'{' {
                return InlineOutcome::Miss(Miss::Refused { at: at + 1 });
            }
            if b == b'}' && depth == 0 {
                let key_end = at;
                cur.step(1);
                let close_end = cur.pos();
                let key_str = probe.cursor.slice_str(Bounds::new(key_start, key_end));
                let key_slot = probe.push_text(key_str);
                probe.emit_delimiter(
                    Bounds::new(pos, marker_end),
                    MarkRole::Open,
                    MarkState::Paired,
                    RuleId::CITATION_INLINE,
                );
                probe.emit_delimiter(
                    Bounds::new(marker_end, key_start),
                    MarkRole::Inner,
                    MarkState::Paired,
                    RuleId::CITATION_INLINE,
                );
                probe.emit_content(Bounds::new(key_start, key_end), false);
                probe.emit_delimiter(
                    Bounds::new(key_end, close_end),
                    MarkRole::Close,
                    MarkState::Paired,
                    RuleId::CITATION_INLINE,
                );
                return InlineOutcome::Atom {
                    next_pos: close_end,
                    read_to: close_end,
                    state: ElemState {
                        rule: RuleId::CITATION_INLINE,
                        flag: u16::from(suppress) | 2,
                        word_a: 0,
                        word_b: 0,
                        aux: key_slot,
                    },
                };
            }
            if slash_run.is_multiple_of(2) {
                if b == b'`' {
                    match probe_opaque_code_in_brace(probe, cur, prev_byte) {
                        OpaqueInBrace::Matched(op_end) => {
                            cur.advance_to(op_end);
                            slash_run = 0;
                            prev_byte = b'`';
                            continue;
                        }
                        OpaqueInBrace::RefusedAt(err_at) => {
                            return InlineOutcome::Miss(Miss::Refused {
                                at: err_at.min(probe.host_bounds.end),
                            });
                        }
                        OpaqueInBrace::Unmatched => {
                            while cur.peek() == Some(b'`') {
                                cur.step(1);
                            }
                            slash_run = 0;
                            prev_byte = b'`';
                            continue;
                        }
                    }
                } else if b == b'<' {
                    match probe_opaque_chevron_in_brace(probe, cur) {
                        OpaqueInBrace::Matched(op_end) => {
                            cur.advance_to(op_end);
                            slash_run = 0;
                            prev_byte = b'>';
                            continue;
                        }
                        OpaqueInBrace::RefusedAt(err_at) => {
                            return InlineOutcome::Miss(Miss::Refused {
                                at: err_at.min(probe.host_bounds.end),
                            });
                        }
                        OpaqueInBrace::Unmatched => {}
                    }
                }
            }
            if b == b'{' {
                depth += 1;
            } else if b == b'}' {
                depth -= 1;
            }
            if b == b'\\' {
                slash_run += 1;
            } else {
                slash_run = 0;
            }
            prev_byte = b;
            cur.step(1);
        }
        return InlineOutcome::Miss(Miss::Exhausted {
            read_to: probe.host_bounds.end,
        });
    }

    // 2. Bare key: `key_char *key_char *(joiner 1*key_char)`
    let key_start = cur.pos();
    let Some(first_ch) = cur.peek_char() else {
        return InlineOutcome::Miss(Miss::Exhausted {
            read_to: probe.host_bounds.end,
        });
    };
    if !is_cite_key_char(Some(first_ch)) {
        return InlineOutcome::Miss(Miss::Refused {
            at: (key_start + first_ch.len_utf8()).min(probe.host_bounds.end),
        });
    }
    cur.step(first_ch.len_utf8());
    let mut key_end = cur.pos();
    let mut max_read = key_end;

    loop {
        if let Some(ch) = cur.peek_char() {
            if is_cite_key_char(Some(ch)) {
                cur.step(ch.len_utf8());
                key_end = cur.pos();
                max_read = max_read.max(key_end);
                continue;
            }
            if ch.is_ascii() && is_bare_joiner(ch as u8) {
                let mut look = cur;
                look.step(1);
                max_read = max_read.max(look.pos());
                if let Some(after_sep) = look.peek_char() {
                    max_read = max_read.max(look.pos() + after_sep.len_utf8());
                    if is_cite_key_char(Some(after_sep)) {
                        look.step(after_sep.len_utf8());
                        cur = look;
                        key_end = cur.pos();
                        continue;
                    }
                }
            } else {
                max_read = max_read.max(cur.pos() + ch.len_utf8());
            }
        }
        break;
    }

    let key_str = probe.cursor.slice_str(Bounds::new(key_start, key_end));
    let key_slot = probe.push_text(key_str);
    probe.emit_delimiter(
        Bounds::new(pos, key_start),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::CITATION_INLINE,
    );
    probe.emit_content(Bounds::new(key_start, key_end), false);

    InlineOutcome::Atom {
        next_pos: key_end,
        read_to: max_read.min(probe.host_bounds.end),
        state: ElemState {
            rule: RuleId::CITATION_INLINE,
            flag: u16::from(suppress),
            word_a: 0,
            word_b: 0,
            aux: key_slot,
        },
    }
}

fn find_prior_cite_atom_start(
    store: &TextStore,
    holes: crate::text::HoleSlice<'_>,
    items: &[BraItemInfo],
    bra_start: usize,
) -> Option<usize> {
    let idx = items.partition_point(|it| it.bounds.end <= bra_start);
    let mut k = idx;
    let mut saw_eol = false;
    while k > 0 {
        k -= 1;
        let it = items[k];
        if it.atom_rule == Some(RuleId::CITATION_INLINE) {
            return Some(it.bounds.start);
        }
        let mut cur = store.cursor_in_with_holes(it.bounds, holes);
        while let Some(b) = cur.peek() {
            match b {
                b' ' | b'\t' => cur.step(1),
                b'\r' => {
                    if saw_eol {
                        return None;
                    }
                    saw_eol = true;
                    if cur.peek_rel(1) == Some(b'\n') {
                        cur.step(2);
                    } else {
                        cur.step(1);
                    }
                }
                b'\n' => {
                    if saw_eol {
                        return None;
                    }
                    saw_eol = true;
                    cur.step(1);
                }
                _ => return None,
            }
        }
    }
    None
}

#[derive(Clone, Copy)]
struct SettledIndex<'a> {
    settled: &'a [SettledBra],
    open_at_item: &'a [Option<(u32, u32)>],
    outer_idx: usize,
}

fn collect_section_first_names(
    store: &TextStore,
    holes: crate::text::HoleSlice<'_>,
    items: &[BraItemInfo],
    index: SettledIndex<'_>,
    inner_bounds: Bounds,
    referents: &mut BTreeSet<usize>,
) {
    let start_i = items.partition_point(|it| it.bounds.end <= inner_bounds.start);
    let end_i = items.partition_point(|it| it.bounds.start < inner_bounds.end);
    let mut sec_has_name = false;
    let mut depth = 0usize;
    let mut idx = start_i;
    while idx < end_i {
        if let Some((s_idx, after_idx)) = index.open_at_item[idx] {
            let s_idx = s_idx as usize;
            if s_idx < index.outer_idx && index.settled[s_idx].alive {
                idx = (after_idx as usize).max(idx + 1);
                continue;
            }
        }
        let it = items[idx];
        if it.open_ord.is_some() {
            depth += 1;
            idx += 1;
            continue;
        }
        if it.close_ord.is_some() {
            depth = depth.saturating_sub(1);
            idx += 1;
            continue;
        }
        if depth == 0 && it.atom_rule == Some(RuleId::CITATION_INLINE) {
            if !sec_has_name {
                referents.insert(it.bounds.start);
                sec_has_name = true;
            }
            idx += 1;
            continue;
        }
        if depth == 0 && it.is_plain_text {
            let mut cur = store.cursor_in_with_holes(it.bounds, holes);
            while let Some(b) = cur.peek() {
                if b == b';' {
                    sec_has_name = false;
                }
                cur.step(1);
            }
        }
        idx += 1;
    }
}

/// Reconciles nested Pandoc citation tails (`@a [p. 4]`) outer-to-inner: a tail whose author `@key`
/// is already the section-referent key of an enclosing `CiteGroup` or `CiteTail` downgrades to its
/// recorded fallback (`Link`, `CiteGroup`, or unresolved plain brackets).
#[allow(clippy::cast_possible_truncation)]
fn settle_brackets(
    store: &TextStore,
    holes: crate::text::HoleSlice<'_>,
    items: &[BraItemInfo],
    settled: &mut [SettledBra],
) {
    let mut open_at_item: Vec<Option<(u32, u32)>> = vec![None; items.len()];
    for (s_idx, sb) in settled.iter().enumerate() {
        let open_item = items.partition_point(|x| x.bounds.start < sb.open_bounds.start);
        if items
            .get(open_item)
            .is_some_and(|x| x.open_ord == Some(sb.open_ord))
        {
            let after_item =
                open_item + items[open_item..].partition_point(|x| x.bounds.start < sb.suffix_end);
            open_at_item[open_item] = Some((s_idx as u32, after_item as u32));
        }
    }

    let mut referents: BTreeSet<usize> = BTreeSet::new();
    let mut idx = settled.len();
    while idx > 0 {
        idx -= 1;
        let entry = settled[idx];
        if !entry.alive {
            continue;
        }
        if entry.state.rule == RuleId::CITATION_INLINE && (entry.state.flag & 0xFF) == 6 {
            if let Some(author_start) =
                find_prior_cite_atom_start(store, holes, items, entry.open_bounds.start)
            {
                if referents.contains(&author_start) {
                    let fb_code = (entry.state.flag >> 8) & 0x3;
                    match fb_code {
                        2 => {
                            settled[idx].state = ElemState {
                                rule: RuleId::LINK_START,
                                flag: 1,
                                word_a: 0,
                                word_b: 0,
                                aux: entry.state.aux,
                            };
                            settled[idx].lone_close = false;
                        }
                        1 => {
                            settled[idx].state.flag = 5;
                            settled[idx].lone_close = false;
                        }
                        _ => {
                            settled[idx].alive = false;
                            settled[idx].lone_close = false;
                            continue;
                        }
                    }
                }
            }
        }
        let updated = settled[idx];
        if updated.alive
            && updated.state.rule == RuleId::CITATION_INLINE
            && matches!(updated.state.flag & 0xFF, 5 | 6)
        {
            let inner = Bounds::new(updated.open_bounds.end, updated.close_bounds.start);
            collect_section_first_names(
                store,
                holes,
                items,
                SettledIndex {
                    settled,
                    open_at_item: &open_at_item,
                    outer_idx: idx,
                },
                inner,
                &mut referents,
            );
        }
    }
}

enum CiteItem {
    Leaf(WalkLeaf),
    Child(Box<BuiltChild>),
}

impl CiteItem {
    fn bounds(&self) -> Bounds {
        match self {
            Self::Leaf(l) => l.bounds,
            Self::Child(c) => c.raw_bounds,
        }
    }

    fn bra_delta(&self, table: Option<&crate::kernel::table::PhaseTable>) -> BraDelta {
        match self {
            Self::Leaf(l) => leaf_bra_delta(table, l),
            Self::Child(c) => c.bra_delta,
        }
    }
}

struct CiteSection {
    items: Vec<CiteItem>,
    head_pos: Option<usize>,
}

fn split_leaf_at_semis(
    store: &TextStore,
    holes: crate::text::HoleSlice<'_>,
    leaf: WalkLeaf,
    out: &mut Vec<CiteItem>,
) {
    if !matches!(leaf.tag, RecTag::CONTENT | RecTag::LITERAL) || leaf.text.is_some() {
        out.push(CiteItem::Leaf(leaf));
        return;
    }
    let mut cur = store.cursor_in_with_holes(leaf.bounds, holes);
    let mut part_start = leaf.bounds.start;
    let mut saw_semi = false;
    while let Some(b) = cur.peek() {
        if b == b';' {
            saw_semi = true;
            let at = cur.pos();
            if part_start < at {
                out.push(CiteItem::Leaf(WalkLeaf {
                    bounds: Bounds::new(part_start, at),
                    tag: leaf.tag,
                    flag: leaf.flag,
                    rule_or_depth: leaf.rule_or_depth,
                    text: None,
                }));
            }
            cur.step(1);
            let after = cur.pos();
            out.push(CiteItem::Leaf(WalkLeaf {
                bounds: Bounds::new(at, after),
                tag: leaf.tag,
                flag: leaf.flag,
                rule_or_depth: leaf.rule_or_depth,
                text: None,
            }));
            part_start = after;
        } else {
            cur.step(1);
        }
    }
    if !saw_semi {
        out.push(CiteItem::Leaf(leaf));
    } else if part_start < leaf.bounds.end {
        out.push(CiteItem::Leaf(WalkLeaf {
            bounds: Bounds::new(part_start, leaf.bounds.end),
            tag: leaf.tag,
            flag: leaf.flag,
            rule_or_depth: leaf.rule_or_depth,
            text: None,
        }));
    }
}

fn is_bare_cite_key_child(child: &BuiltChild) -> bool {
    child.rule == RuleId::CITATION_INLINE && (child.state.flag & 0xFF) < 4
}

fn extract_key_from_child(child: &mut BuiltChild) -> Option<(String, Mode, Bounds)> {
    let action = child.inline_action.as_ref()?;
    let InlineNodeAction::Node(cite_node) = action else {
        return None;
    };
    let Kind::Cite { citations } = &cite_node.kind else {
        return None;
    };
    let first = citations.first()?;
    let Kind::Citation {
        referent: Referent::Bib { key, mode },
        ..
    } = &first.kind
    else {
        return None;
    };
    let resolved_mode = if *mode == Mode::SuppressAuthor {
        Mode::SuppressAuthor
    } else {
        Mode::Normal
    };
    Some((key.clone(), resolved_mode, first.span))
}

#[inline]
const fn is_unescaped_part_ws(byte: u8, after_slash: bool) -> bool {
    byte == b'\t' || (byte == b' ' && !after_slash)
}

fn is_trim_part_item(item: &CiteItem) -> bool {
    match item {
        CiteItem::Leaf(l) => {
            l.tag == RecTag::PREFIX
                || l.tag == RecTag::SPACE
                || l.tag
                    .as_delimiter()
                    .is_some_and(|(_, st)| st == MarkState::Paired)
        }
        CiteItem::Child(c) => {
            matches!(c.inline_action, Some(InlineNodeAction::SpaceHardBreak(_)))
        }
    }
}

fn prev_lit_slash_end(store: &TextStore, items: &[CiteItem], idx: usize) -> Option<usize> {
    let prev_idx = idx.checked_sub(1)?;
    match &items[prev_idx] {
        CiteItem::Leaf(pl)
            if pl.text.is_none()
                && pl.bounds.start < pl.bounds.end
                && store.byte_at(pl.bounds.end - 1) == Some(b'\\') =>
        {
            Some(pl.bounds.end)
        }
        _ => None,
    }
}

fn trim_part_items(
    store: &TextStore,
    holes: crate::text::HoleSlice<'_>,
    mut part: Vec<CiteItem>,
) -> (Vec<CiteItem>, Option<Bounds>) {
    // Trim leading boundary whitespace (`PREFIX`, `SPACE`, paired marks, `SpaceHardBreak`,
    // and unescaped `' '`/`'\t'`), while preserving explicit `EscapeHardBreak`.
    let mut start_idx = 0usize;
    while start_idx < part.len() {
        if is_trim_part_item(&part[start_idx]) {
            start_idx += 1;
            continue;
        }
        let prev_end_slash = prev_lit_slash_end(store, &part, start_idx);
        match &mut part[start_idx] {
            CiteItem::Leaf(l) if l.text.is_none() => {
                let prev_lit_slash = prev_end_slash == Some(l.bounds.start);
                let mut cur = store.cursor_in_with_holes(l.bounds, holes);
                let mut first_at = true;
                while let Some(b) = cur.peek() {
                    if is_unescaped_part_ws(b, first_at && prev_lit_slash) {
                        cur.step(1);
                        first_at = false;
                    } else {
                        break;
                    }
                }
                let trimmed_start = cur.pos();
                if trimmed_start >= l.bounds.end {
                    start_idx += 1;
                } else {
                    l.bounds.start = trimmed_start;
                    break;
                }
            }
            _ => break,
        }
    }
    if start_idx > 0 {
        part.drain(0..start_idx);
    }

    // Trim trailing boundary whitespace under the exact same `is_trim_part_item` +
    // `is_unescaped_part_ws` rule, keeping `EscapeHardBreak` (and any Pandoc `\ ` space).
    while !part.is_empty() {
        let len = part.len();
        let keep_for_hard_escape = len >= 2
            && matches!(&part[len - 1], CiteItem::Leaf(l) if l.tag == RecTag::SPACE && l.flag == 1)
            && matches!(&part[len - 2], CiteItem::Child(c) if matches!(c.inline_action, Some(InlineNodeAction::EscapeHardBreak(_))));
        if keep_for_hard_escape {
            break;
        }
        let prev_end_slash = prev_lit_slash_end(store, &part, len - 1);
        if let CiteItem::Child(c) = &part[len - 1] {
            if matches!(c.inline_action, Some(InlineNodeAction::SpaceHardBreak(_)))
                && prev_end_slash == Some(c.raw_bounds.start)
                && c.raw_bounds.start < c.raw_bounds.end
                && store.byte_at(c.raw_bounds.start) == Some(b' ')
            {
                let s = c.raw_bounds.start;
                part[len - 1] = CiteItem::Leaf(WalkLeaf {
                    bounds: Bounds::new(s, s + 1),
                    tag: RecTag::CONTENT,
                    flag: 0,
                    rule_or_depth: 0,
                    text: None,
                });
                break;
            }
        }
        if is_trim_part_item(&part[len - 1]) {
            part.pop();
            continue;
        }
        match &mut part[len - 1] {
            CiteItem::Leaf(l) if l.text.is_none() => {
                let prev_lit_slash = prev_end_slash == Some(l.bounds.start);
                let mut cur = store.cursor_in_with_holes(l.bounds, holes);
                let mut last_non_ws_end: Option<usize> = None;
                let mut prev_b: Option<u8> = prev_lit_slash.then_some(b'\\');
                while let Some(b) = cur.peek() {
                    cur.step(1);
                    let after = cur.pos();
                    if !is_unescaped_part_ws(b, prev_b == Some(b'\\')) {
                        last_non_ws_end = Some(after);
                    }
                    prev_b = Some(b);
                }
                if let Some(cut_end) = last_non_ws_end {
                    l.bounds.end = cut_end;
                    break;
                }
                part.pop();
            }
            _ => break,
        }
    }

    let bounds = match (part.first(), part.last()) {
        (Some(f), Some(l)) => Some(Bounds::new(f.bounds().start, l.bounds().end)),
        _ => None,
    };
    (part, bounds)
}

fn assemble_part_nodes(view: &LowerView<'_>, items: Vec<CiteItem>) -> Vec<Node> {
    if items.is_empty() {
        return Vec::new();
    }
    let mut leaves = Vec::new();
    let mut children = Vec::new();
    for it in items {
        match it {
            CiteItem::Leaf(l) => leaves.push(l),
            CiteItem::Child(c) => children.push(*c),
        }
    }
    view.assemble_inlines_from(&leaves, children, false)
}

#[allow(clippy::too_many_lines)]
fn lower_inline(
    view: &LowerView<'_>,
    state: ElemState,
    children: Vec<BuiltChild>,
    block_anc: Option<String>,
    block_attrs: Attributes,
) -> InlineNodeAction {
    let mode_code = state.flag & 0xFF;
    if mode_code < 4 {
        let mut node = Node::new(lower(view, state, Vec::new()), view.bounds);
        attach_attrs_to_node(&mut node, block_anc, block_attrs);
        return InlineNodeAction::Node(node);
    }

    // `CiteGroup` (`5`) or `CiteTail` (`6`): partition inner leaves & children into sections at depth-0 `;`.
    let mut open_end = view.bounds.start;
    let mut close_start = view.bounds.end;
    let mut saw_open = false;
    for l in view.leaves {
        if !saw_open {
            if l.tag
                .as_delimiter()
                .is_some_and(|(r, st)| r == MarkRole::Open && st == MarkState::Paired)
            {
                open_end = l.bounds.end;
                saw_open = true;
            }
        } else if l.tag.as_delimiter().is_some_and(|(r, st)| {
            matches!(r, MarkRole::Close | MarkRole::Open) && st == MarkState::Paired
        }) && l.bounds.end == view.raw_bounds.end
        {
            close_start = l.bounds.start;
        }
    }

    let mut merged: Vec<CiteItem> = Vec::with_capacity(view.leaves.len() + children.len());
    let mut l_idx = 0usize;
    for c in children {
        while l_idx < view.leaves.len() && view.leaves[l_idx].bounds.end <= c.raw_bounds.start {
            let lf = &view.leaves[l_idx];
            if lf.bounds.start >= open_end && lf.bounds.end <= close_start {
                split_leaf_at_semis(view.text, view.holes, lf.clone(), &mut merged);
            }
            l_idx += 1;
        }
        if c.raw_bounds.start >= open_end && c.raw_bounds.end <= close_start {
            merged.push(CiteItem::Child(Box::new(c)));
        }
    }
    while l_idx < view.leaves.len() {
        let lf = &view.leaves[l_idx];
        if lf.bounds.start >= open_end && lf.bounds.end <= close_start {
            split_leaf_at_semis(view.text, view.holes, lf.clone(), &mut merged);
        }
        l_idx += 1;
    }

    // Single shared bracket-depth pass across leaves and transparent delimiter children:
    // splits sections at depth-0 `;` and records each section's first depth-0 bare citation key.
    let mut sections: Vec<CiteSection> = vec![CiteSection {
        items: Vec::new(),
        head_pos: None,
    }];
    let mut bra_depth = 0usize;
    for item in merged {
        if bra_depth == 0 {
            match &item {
                CiteItem::Leaf(lf)
                    if lf.tag.as_delimiter().is_none()
                        && lf.text.is_none()
                        && lf.bounds.end == lf.bounds.start + 1
                        && view.text.byte_at(lf.bounds.start) == Some(b';') =>
                {
                    sections.push(CiteSection {
                        items: Vec::new(),
                        head_pos: None,
                    });
                    continue;
                }
                CiteItem::Child(c) if is_bare_cite_key_child(c) => {
                    if let Some(cur_sec) = sections.last_mut() {
                        if cur_sec.head_pos.is_none() {
                            cur_sec.head_pos = Some(cur_sec.items.len());
                        }
                    }
                }
                _ => {}
            }
        }
        bra_depth = item.bra_delta(view.table_opt).step_depth(bra_depth);
        if let Some(cur_sec) = sections.last_mut() {
            cur_sec.items.push(item);
        }
    }

    let is_suffix_tail = mode_code == 6 && ((state.flag >> 10) & 1) != 0;
    let mut citations: Vec<Node> = Vec::with_capacity(sections.len());
    for (sec_idx, sec) in sections.into_iter().enumerate() {
        if is_suffix_tail && sec_idx == 0 {
            let (trimmed, part_bounds) = trim_part_items(view.text, view.holes, sec.items);
            let suffix_nodes = assemble_part_nodes(view, trimmed);
            let span_end = part_bounds.map_or(open_end, |b| b.end);
            let span_start = part_bounds.map_or(open_end, |b| b.start);
            citations.push(Node::new(
                Kind::Citation {
                    referent: Referent::Bib {
                        key: String::new(),
                        mode: Mode::AuthorInText,
                    },
                    prefix: Vec::new(),
                    suffix: suffix_nodes,
                },
                view.leaf_span(span_start, span_end),
            ));
            continue;
        }

        let Some(k_idx) = sec.head_pos else {
            continue;
        };
        let mut after_items = sec.items;
        let mut key_and_after = after_items.split_off(k_idx);
        let CiteItem::Child(mut key_child) = key_and_after.remove(0) else {
            continue;
        };
        let Some((key_str, cite_mode, key_span)) = extract_key_from_child(&mut key_child) else {
            continue;
        };

        let (pre_trimmed, pre_bounds) = trim_part_items(view.text, view.holes, after_items);
        let (suf_trimmed, suf_bounds) = trim_part_items(view.text, view.holes, key_and_after);
        let prefix = assemble_part_nodes(view, pre_trimmed);
        let suffix = assemble_part_nodes(view, suf_trimmed);

        let cit_start = prefix
            .first()
            .map_or(key_span.start, |n| n.span.start.min(key_span.start));
        let cit_end = suf_bounds
            .map(|b| b.end)
            .or(Some(key_span.end))
            .or_else(|| pre_bounds.map(|b| b.end))
            .unwrap_or(key_span.end);
        citations.push(Node::new(
            Kind::Citation {
                referent: Referent::Bib {
                    key: key_str,
                    mode: cite_mode,
                },
                prefix,
                suffix,
            },
            view.leaf_span(cit_start, cit_end),
        ));
    }

    let mut node = Node::new(Kind::Cite { citations }, view.bounds);
    attach_attrs_to_node(&mut node, block_anc, block_attrs);
    InlineNodeAction::Node(node)
}

/// Fuses a Pandoc `CiteTail` (`@author [p. 4]`) into the preceding `@author` `Kind::Cite` node,
/// absorbing intervening spaces/tabs or a single soft line break.
fn coalesce_inline(
    state: ElemState,
    mut node: Node,
    nodes: &mut Vec<Node>,
    last_node_rule: &mut Option<RuleId>,
    draft: &mut Option<TextDraft>,
    holes: crate::text::HoleSlice<'_>,
) -> Option<Node> {
    if (state.flag & 0xFF) != 6 {
        return Some(node);
    }

    let draft_is_ws = draft
        .as_ref()
        .is_none_or(|d| d.literal.bytes().all(|b| matches!(b, b' ' | b'\t')));
    if !draft_is_ws {
        return Some(node);
    }

    let has_line_break = matches!(
        nodes.last().map(|n| &n.kind),
        Some(Kind::SoftBreak | Kind::LineBreak)
    );
    let author_idx = if has_line_break {
        nodes.len().checked_sub(2)
    } else {
        nodes.len().checked_sub(1)
    };
    let Some(a_idx) = author_idx else {
        return Some(node);
    };
    let is_one_author_cite = matches!(
        &nodes[a_idx].kind,
        Kind::Cite { citations }
            if citations.len() == 1
                && matches!(
                    citations[0].kind,
                    Kind::Citation {
                        referent: Referent::Bib { .. },
                        ref prefix,
                        ref suffix,
                    } if prefix.is_empty() && suffix.is_empty()
                )
    );
    if !is_one_author_cite {
        return Some(node);
    }

    // Drop intervening whitespace draft and optional single line break.
    *draft = None;
    if has_line_break {
        nodes.pop();
    }

    let Kind::Cite {
        citations: mut tail_cites,
    } = core::mem::replace(&mut node.kind, Kind::ThematicBreak)
    else {
        return None;
    };
    let is_suffix_tail = ((state.flag >> 10) & 1) != 0;
    let tail_end = node.span.end;
    if let Some(author_node) = nodes.last_mut() {
        author_node.span =
            crate::kernel::probe::leaf_span_around_holes(author_node.span.start, tail_end, holes);
        if let Kind::Cite { ref mut citations } = author_node.kind {
            if is_suffix_tail && !tail_cites.is_empty() {
                let mut first_tail = tail_cites.remove(0);
                let tail_sec_end = first_tail.span.end;
                if let Kind::Citation { ref mut suffix, .. } = first_tail.kind {
                    let taken_suf = core::mem::take(suffix);
                    if let Some(author_cit) = citations.first_mut() {
                        author_cit.span = crate::kernel::probe::leaf_span_around_holes(
                            author_cit.span.start,
                            tail_sec_end.max(author_cit.span.end),
                            holes,
                        );
                        if let Kind::Citation {
                            suffix: ref mut a_suf,
                            ..
                        } = author_cit.kind
                        {
                            *a_suf = taken_suf;
                        }
                    }
                }
            }
            citations.extend(tail_cites);
        }
    }
    *last_node_rule = Some(RuleId::CITATION_INLINE);
    None
}

fn lower(view: &LowerView<'_>, state: ElemState, _children: Vec<Node>) -> Kind {
    let key = view.aux_text(state.aux).unwrap_or("").to_string();
    let suppress = (state.flag & 1) != 0;
    let mode = if suppress {
        Mode::SuppressAuthor
    } else {
        Mode::AuthorInText
    };
    let citation = Node::new(
        Kind::Citation {
            referent: Referent::Bib { key, mode },
            prefix: Vec::new(),
            suffix: Vec::new(),
        },
        view.bounds,
    );
    Kind::Cite {
        citations: vec![citation],
    }
}
