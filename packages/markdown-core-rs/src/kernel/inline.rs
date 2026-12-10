//! Unified two-stage `L2` inline lexical, bracket, attention, and decoded-email
//! engine (`Stage A BraStack -> Stage B DelimStack -> Stage C EmailStats`).

use super::pair::{
    bra_ctx_bits, bra_stats, concat_bra, concat_delim, delim_close_compat_masks, delim_stats,
    has_any_bra, in_label, match_delim_closer, push_bra, push_delim, push_idempotent_link_barrier,
    push_idempotent_word_break, push_scope_floor, split_last_bra, split_last_scope_floor,
    DELIM_MIN_TWO, DELIM_WORD_INNER, GROUP_SUPERSCRIPT,
};
use super::probe::{
    BarrenCache, BraFlow, BraState, DefLookup, DelimEntry, DelimFlow, DelimState, DraftEvent,
    ElemState, EmailStats, InlineOutcome, InlineProbe, InlineSink, Miss, PairCheck, PairToken,
    PairVerdict, SpanAhead, SpanOps, StackBra, StackDelim, UrlExtent,
};
use super::seam::{delim_prefix_item_count, BraTransfer, DelimTransfer, SliceAhead};
use super::table::PhaseTable;
use crate::ast::{Attributes, Bounds};
use crate::contract::{
    DefKey, Feature, MarkRole, MarkState, OwnerId, Phase, RecTag, RuleId, NONE_LINK,
};
use crate::sum::SumTree;
use crate::text::{RopeCursor, TextStore};
use crate::util::character_reference::decode_at;
use crate::util::classes::{classes, PUNCTUATION};
use crate::util::constant::RESOURCE_DESTINATION_BALANCE_MAX;
use std::collections::BTreeMap;

pub const RAW_CLOSE_HTML_COMMENT: u8 = 0;
pub const RAW_CLOSE_HTML_PI: u8 = 1;
pub const RAW_CLOSE_HTML_CDATA: u8 = 2;
pub const RAW_CLOSE_PERCENT: u8 = 3;

pub const ESC_MODE_FORMULA_ONE: u8 = 0;
pub const ESC_MODE_FORMULA_TWO: u8 = 1;
pub const ESC_MODE_FORMULA_PAREN: u8 = 2;
pub const ESC_MODE_QUOTE_DOUBLE: u8 = 3;
pub const ESC_MODE_QUOTE_ONE: u8 = 4;
pub const ESC_MODE_PAREN_CLOSE: u8 = 5;
pub const ESC_MODE_ATTR_BRACE: u8 = 6;
pub const ESC_MODE_FORMULA_SQUARE: u8 = 7;

pub const URL_FLAG_SHORT_DOMAIN: u8 = 1;

impl EmailStats {
    #[allow(clippy::cast_possible_truncation)]
    pub fn from_decoded(bytes: &[u8]) -> Self {
        if bytes.is_empty() {
            return Self {
                all_email_chars: true,
                lead_email_len: 0,
                tail_email_len: 0,
                lead_has_at: false,
                tail_has_at: false,
                has_at: false,
            };
        }
        let mut idx = 0usize;
        let mut lead_has_at = false;
        while idx < bytes.len() && is_email_run_byte(bytes[idx]) {
            if bytes[idx] == b'@' {
                lead_has_at = true;
            }
            idx += 1;
        }
        let lead_email_len = idx as u32;
        if idx == bytes.len() {
            return Self {
                all_email_chars: true,
                lead_email_len,
                tail_email_len: lead_email_len,
                lead_has_at,
                tail_has_at: lead_has_at,
                has_at: lead_has_at,
            };
        }
        let mut back = bytes.len();
        let mut tail_has_at = false;
        while back > 0 && is_email_run_byte(bytes[back - 1]) {
            if bytes[back - 1] == b'@' {
                tail_has_at = true;
            }
            back -= 1;
        }
        let tail_email_len = (bytes.len() - back) as u32;
        let has_at = lead_has_at || tail_has_at || bytes[idx..back].contains(&b'@');
        Self {
            all_email_chars: false,
            lead_email_len,
            tail_email_len,
            lead_has_at,
            tail_has_at,
            has_at,
        }
    }

    #[must_use]
    pub const fn combine(self, right: Self) -> Self {
        if self.all_email_chars && right.all_email_chars {
            let len = self.lead_email_len + right.lead_email_len;
            let at = self.has_at || right.has_at;
            return Self {
                all_email_chars: true,
                lead_email_len: len,
                tail_email_len: len,
                lead_has_at: at,
                tail_has_at: at,
                has_at: at,
            };
        }
        let lead_email_len = if self.all_email_chars {
            self.lead_email_len + right.lead_email_len
        } else {
            self.lead_email_len
        };
        let lead_has_at = if self.all_email_chars {
            self.lead_has_at || right.lead_has_at
        } else {
            self.lead_has_at
        };
        let tail_email_len = if right.all_email_chars {
            self.tail_email_len + right.tail_email_len
        } else {
            right.tail_email_len
        };
        let tail_has_at = if right.all_email_chars {
            self.tail_has_at || right.tail_has_at
        } else {
            right.tail_has_at
        };
        Self {
            all_email_chars: false,
            lead_email_len,
            tail_email_len,
            lead_has_at,
            tail_has_at,
            has_at: self.has_at || right.has_at,
        }
    }
}

#[inline]
pub const fn is_email_run_byte(byte: u8) -> bool {
    matches!(
        byte,
        b'+' | b'-' | b'.' | b'/' | b':' | b'@' | b'_' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z'
    )
}

#[inline]
pub const fn is_atext_byte(byte: u8) -> bool {
    matches!(
        byte,
        b'+' | b'-' | b'.' | b'_' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z'
    )
}

/// Direct zero-copy [`SpanOps`] implementation over [`TextStore`] for single-host
/// execution and baseline tests.
pub struct StoreAhead<'a> {
    store: &'a TextStore,
    bra_bounds: BTreeMap<(OwnerId, u32), Bounds>,
}

impl<'a> StoreAhead<'a> {
    pub fn new(store: &'a TextStore) -> Self {
        Self {
            store,
            bra_bounds: BTreeMap::new(),
        }
    }

    pub fn record_bra(&mut self, owner: OwnerId, ord: u32, bounds: Bounds) {
        self.bra_bounds.insert((owner, ord), bounds);
    }
}

impl SpanOps for StoreAhead<'_> {
    fn find_tick_run(&self, from: usize, open_ticks: usize, host_end: usize) -> Option<Bounds> {
        let mut cur = self.store.cursor_in(Bounds::new(from, host_end));
        while !cur.at_end() {
            if cur.peek() == Some(b'`') {
                let start = cur.pos();
                while cur.peek() == Some(b'`') {
                    cur.step(1);
                }
                let end = cur.pos();
                if end - start == open_ticks {
                    return Some(Bounds::new(start, end));
                }
            } else {
                cur.step(1);
            }
        }
        None
    }

    fn find_raw_close(&self, from: usize, kind: u8, host_end: usize) -> Option<Bounds> {
        let pat: &[u8] = match kind {
            RAW_CLOSE_HTML_COMMENT => b"-->",
            RAW_CLOSE_HTML_PI => b"?>",
            RAW_CLOSE_HTML_CDATA => b"]]>",
            RAW_CLOSE_PERCENT => b"%%",
            _ => return None,
        };
        let mut cur = self.store.cursor_in(Bounds::new(from, host_end));
        while cur.left() >= pat.len() {
            let pos = cur.pos();
            if cur.peek() == Some(pat[0]) && (1..pat.len()).all(|d| cur.peek_rel(d) == Some(pat[d]))
            {
                return Some(Bounds::new(pos, pos + pat.len()));
            }
            cur.step(1);
        }
        None
    }

    fn find_autolink_stop(&self, from: usize, host_end: usize) -> Option<(usize, u8)> {
        let mut cur = self.store.cursor_in(Bounds::new(from, host_end));
        while let Some(byte) = cur.peek() {
            if byte == b'>' || byte == b'<' || byte == b' ' || byte <= 0x1F || byte == 0x7F {
                return Some((cur.pos(), byte));
            }
            cur.step(1);
        }
        None
    }

    fn find_esc_close(
        &self,
        from: usize,
        mode: u8,
        entry_escaped: bool,
        host_end: usize,
    ) -> Option<Bounds> {
        let mut cur = self.store.cursor_in(Bounds::new(from, host_end));
        let mut escaped = entry_escaped;
        let mut line_breaks = 0usize;
        while let Some(byte) = cur.peek() {
            let pos = cur.pos();
            if escaped {
                escaped = false;
                cur.step(1);
                continue;
            }
            if byte == b'\\' {
                if mode == ESC_MODE_FORMULA_PAREN
                    && cur.peek_rel(1) == Some(b'\\')
                    && cur.peek_rel(2) == Some(b')')
                {
                    return Some(Bounds::new(pos, pos + 3));
                }
                if mode == ESC_MODE_FORMULA_SQUARE
                    && cur.peek_rel(1) == Some(b'\\')
                    && cur.peek_rel(2) == Some(b']')
                {
                    return Some(Bounds::new(pos, pos + 3));
                }
                if cur.peek_rel(1).is_some_and(|n| n.is_ascii_punctuation()) {
                    escaped = true;
                }
                cur.step(1);
                continue;
            }
            match mode {
                ESC_MODE_FORMULA_ONE if byte == b'$' => {
                    return Some(Bounds::new(pos, pos + 1));
                }
                ESC_MODE_FORMULA_TWO if byte == b'$' && cur.peek_rel(1) == Some(b'$') => {
                    return Some(Bounds::new(pos, pos + 2));
                }
                ESC_MODE_QUOTE_DOUBLE if byte == b'"' => {
                    return Some(Bounds::new(pos, pos + 1));
                }
                ESC_MODE_QUOTE_ONE if byte == b'\'' => {
                    return Some(Bounds::new(pos, pos + 1));
                }
                ESC_MODE_PAREN_CLOSE => {
                    if byte == b'(' {
                        return None;
                    }
                    if byte == b')' {
                        return Some(Bounds::new(pos, pos + 1));
                    }
                }
                ESC_MODE_ATTR_BRACE => {
                    if byte == b'\n' {
                        line_breaks += 1;
                        if line_breaks > 1 {
                            return None;
                        }
                    } else if byte == b'}' {
                        return Some(Bounds::new(pos, pos + 1));
                    }
                }
                _ => {}
            }
            cur.step(1);
        }
        None
    }

    fn find_raw_dest_stop(
        &self,
        from: usize,
        entry_escaped: bool,
        host_end: usize,
    ) -> Result<usize, Miss> {
        let mut cur = self.store.cursor_in(Bounds::new(from, host_end));
        let mut escaped = entry_escaped;
        let mut open_parens = 0usize;
        while let Some(byte) = cur.peek() {
            let pos = cur.pos();
            if escaped {
                escaped = false;
                if matches!(byte, b'(' | b')' | b'\\') {
                    cur.step(1);
                    continue;
                }
            }
            if open_parens == 0 && matches!(byte, b'\t' | b'\n' | b'\r' | b' ' | b')') {
                return Ok(pos);
            }
            if byte == b'(' {
                if open_parens >= RESOURCE_DESTINATION_BALANCE_MAX {
                    return Err(Miss::Refused { at: pos + 1 });
                }
                open_parens += 1;
                cur.step(1);
            } else if byte == b')' {
                open_parens -= 1;
                cur.step(1);
            } else if matches!(byte, 0x01..=0x1F | b' ' | 0x7F) {
                return Err(Miss::Refused { at: pos + 1 });
            } else if byte == b'\\' {
                escaped = true;
                cur.step(1);
            } else {
                cur.step(1);
            }
        }
        if open_parens == 0 {
            Ok(cur.pos())
        } else {
            Err(Miss::Exhausted { read_to: cur.pos() })
        }
    }

    fn find_url_extent(&self, from: usize, stop_on_ket: bool, host_end: usize) -> UrlExtent {
        scan_url_extent_in_store(self.store, from, stop_on_ket, host_end)
    }

    fn scan_colon_email(&self, after_colon: usize, limit: usize) -> (bool, usize) {
        scan_colon_email_in_store(self.store, after_colon, limit)
    }

    fn bra_open_bounds(&self, piece_owner: OwnerId, local_ord: u32) -> Option<Bounds> {
        self.bra_bounds.get(&(piece_owner, local_ord)).copied()
    }

    fn load_bra_state(&self, host: Bounds) -> (usize, BraState) {
        (host.start, BraState::default())
    }

    fn step_kept_bra_subtree(
        &self,
        _at: usize,
        _host_end: usize,
        _state: &mut BraState,
    ) -> Option<usize> {
        None
    }

    fn load_delim_state(&self, _host: Bounds, _from: usize) -> DelimState {
        DelimState::default()
    }

    fn step_kept_delim_subtree(
        &self,
        _at: usize,
        _host_end: usize,
        _state: &mut DelimState,
    ) -> Option<usize> {
        None
    }
}

/// Checks whether `after_colon..limit` begins with `1*atext '@' domain` matching
/// `autolink_literal::address`, returning `(matched, read_to)`.
pub fn scan_colon_email_in_store(
    store: &TextStore,
    after_colon: usize,
    limit: usize,
) -> (bool, usize) {
    let mut cur = store.cursor_in(Bounds::new(after_colon, limit));
    while let Some(b) = cur.peek() {
        if is_atext_byte(b) {
            cur.step(1);
        } else {
            break;
        }
    }
    let at_pos = cur.pos();
    if at_pos == after_colon || cur.peek() != Some(b'@') {
        return (false, (at_pos + 1).min(limit));
    }
    cur.step(1);
    let dom_start = cur.pos();
    let mut has_dot = false;
    let mut last_byte = 0u8;
    while let Some(b) = cur.peek() {
        match b {
            b'-' | b'_' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => {
                last_byte = b;
                cur.step(1);
            }
            b'.' if cur.peek_rel(1).is_some_and(|n| n.is_ascii_alphanumeric()) => {
                has_dot = true;
                last_byte = b;
                cur.step(1);
            }
            _ => break,
        }
    }
    let dom_end = cur.pos();
    let read_to = (dom_end + 1).min(limit);
    let ok =
        dom_end > dom_start && has_dot && matches!(last_byte, b'.' | b'A'..=b'Z' | b'a'..=b'z');
    (ok, read_to)
}

/// Scans a GFM protocol (`from` right after `://`, `short = true`) or `www.` (`from` at first `w`,
/// `short = false`) URL extent across `store` without copying the whole paragraph.
pub fn scan_url_extent_in_store(
    store: &TextStore,
    from: usize,
    stop_on_ket: bool,
    host_end: usize,
) -> UrlExtent {
    let mut cur = store.cursor_in(Bounds::new(from, host_end));
    let short = !(cur.left() >= 4
        && matches!(cur.peek(), Some(b'w' | b'W'))
        && matches!(cur.peek_rel(1), Some(b'w' | b'W'))
        && matches!(cur.peek_rel(2), Some(b'w' | b'W'))
        && cur.peek_rel(3) == Some(b'.'));

    if !short {
        let mut wp = from + 4;
        while wp < host_end && matches!(store.byte_at(wp), Some(b' ' | b'\t')) {
            wp += 1;
        }
        if wp >= host_end {
            return UrlExtent {
                end: from,
                read_to: wp.min(host_end),
                valid: false,
                hit_ket: false,
            };
        }
    }

    let first_w = url_host_char_width(&cur);
    if first_w == 0 {
        return UrlExtent {
            end: from,
            read_to: (from + 1).min(host_end),
            valid: false,
            hit_ket: false,
        };
    }
    cur.step(first_w);
    let mut dots = 0usize;
    let mut last_under = false;
    let mut penult_under = false;

    while !cur.at_end() {
        if cur.peek() == Some(b'\\') && cur.left() > 1 {
            cur.step(1);
        }
        match cur.peek() {
            Some(b'_') => {
                last_under = true;
                cur.step(1);
            }
            Some(b'.') => {
                penult_under = last_under;
                last_under = false;
                dots += 1;
                cur.step(1);
            }
            Some(b'-') => cur.step(1),
            _ => {
                let width = url_host_char_width(&cur);
                if width == 0 {
                    break;
                }
                cur.step(width);
            }
        }
    }

    let domain_stop = cur.pos();
    if last_under || penult_under || (!short && dots == 0) {
        return UrlExtent {
            end: from,
            read_to: (domain_stop + 1).min(host_end),
            valid: false,
            hit_ket: cur.peek() == Some(b']'),
        };
    }

    let mut hit_ket = false;
    let mut raw_end = domain_stop;
    let mut ext = store.cursor_in(Bounds::new(from, host_end));
    while !ext.at_end() {
        let pos = ext.pos();
        let Some(byte) = ext.peek() else {
            break;
        };
        if pos < domain_stop {
            if byte == b']' {
                hit_ket = true;
                if stop_on_ket {
                    raw_end = pos;
                    break;
                }
            }
            ext.step(1);
            raw_end = ext.pos();
            continue;
        }
        if matches!(byte, b'\t' | b'\n' | b'\r' | b' ' | b'<') {
            raw_end = pos;
            break;
        }
        if byte == b']' {
            hit_ket = true;
            if stop_on_ket {
                raw_end = pos;
                break;
            }
        }
        if byte == b'\\'
            && ext
                .peek_rel(1)
                .is_some_and(|next| next.is_ascii_punctuation() && next != b'<')
        {
            ext.step(2);
            raw_end = ext.pos();
            continue;
        }
        ext.step(1);
        raw_end = ext.pos();
    }

    let read_to = (raw_end + 1).min(host_end);
    let trimmed = peel_url_trail(store, from, raw_end);
    UrlExtent {
        end: trimmed,
        read_to,
        valid: trimmed > from,
        hit_ket,
    }
}

fn url_host_char_width(cur: &RopeCursor<'_>) -> usize {
    match cur.peek() {
        None | Some(b'\t' | b'\n' | b'\r' | b' ') => 0,
        Some(byte) if byte.is_ascii() => usize::from(!byte.is_ascii_punctuation()),
        Some(_) => cur
            .peek_char()
            .filter(|ch| (classes(*ch) & PUNCTUATION) == 0)
            .map_or(0, char::len_utf8),
    }
}

fn peel_url_trail(store: &TextStore, start: usize, mut end: usize) -> usize {
    if end <= start {
        return start;
    }
    let mut open_parens = 0usize;
    let mut close_parens = 0usize;
    let mut cur = store.cursor_in(Bounds::new(start, end));
    while let Some(byte) = cur.peek() {
        if byte == b'(' {
            open_parens += 1;
        } else if byte == b')' {
            close_parens += 1;
        }
        cur.step(1);
    }

    while end > start {
        let Some(last) = store.byte_at(end - 1) else {
            break;
        };
        match last {
            b')' if close_parens > open_parens => {
                close_parens -= 1;
                end -= 1;
            }
            b'?' | b'!' | b'.' | b',' | b':' | b'*' | b'_' | b'~' | b'\'' | b'"' => {
                end -= 1;
            }
            b';' => {
                let mut at = end - 1;
                while at > start
                    && store
                        .byte_at(at - 1)
                        .is_some_and(|b| b.is_ascii_alphabetic())
                {
                    at -= 1;
                }
                if at < end - 1 && at > start && store.byte_at(at - 1) == Some(b'&') {
                    end = at - 1;
                } else {
                    end -= 1;
                }
            }
            _ => break,
        }
    }
    end
}

#[derive(Clone, Debug)]
enum LexItem {
    Atom {
        bounds: Bounds,
        state: ElemState,
        events: Vec<DraftEvent>,
        has_word_break: bool,
    },
    PlainText {
        bounds: Bounds,
        has_word_space: bool,
    },
    BracketOpen {
        ord: u32,
        bounds: Bounds,
        rule: RuleId,
    },
    BracketClose {
        ord: u32,
        bounds: Bounds,
        rule: RuleId,
    },
    DelimRun {
        ord: u32,
        bounds: Bounds,
        token: PairToken,
    },
}

#[derive(Clone, Debug)]
struct FormedBracket {
    open_ord: u32,
    close_ord: u32,
    open_bounds: Bounds,
    open_take: usize,
    close_bounds: Bounds,
    suffix_end: usize,
    state: ElemState,
    suffix_events: Vec<DraftEvent>,
}

#[derive(Clone, Copy, Debug)]
struct DelimUse {
    delim_ord: u32,
    take: usize,
    is_open: bool,
    pair_id: usize,
    rule: RuleId,
    state: ElemState,
}

#[derive(Clone, Copy, Debug)]
struct CleanPiece {
    clean_start: usize,
    clean_end: usize,
    doc_start: usize,
}

fn build_clean_store(
    text: &TextStore,
    host: Bounds,
    holes: &[Bounds],
) -> (TextStore, Vec<CleanPiece>) {
    let mut clean_buf = String::with_capacity(host.end.saturating_sub(host.start));
    let mut pieces: Vec<CleanPiece> = Vec::new();
    let mut doc_cur = host.start;
    for h in holes {
        if h.end <= doc_cur {
            continue;
        }
        if h.start >= host.end {
            break;
        }
        let part_end = h.start.min(host.end);
        if doc_cur < part_end {
            let clean_start = clean_buf.len();
            clean_buf.push_str(&text.slice_str(Bounds::new(doc_cur, part_end)));
            let clean_end = clean_buf.len();
            pieces.push(CleanPiece {
                clean_start,
                clean_end,
                doc_start: doc_cur,
            });
        }
        doc_cur = h.end.min(host.end);
    }
    if doc_cur < host.end {
        let clean_start = clean_buf.len();
        clean_buf.push_str(&text.slice_str(Bounds::new(doc_cur, host.end)));
        let clean_end = clean_buf.len();
        pieces.push(CleanPiece {
            clean_start,
            clean_end,
            doc_start: doc_cur,
        });
    }
    (TextStore::from_text(&clean_buf), pieces)
}

fn map_clean_start(pos: usize, pieces: &[CleanPiece], host: Bounds) -> usize {
    let idx = pieces.partition_point(|p| p.clean_end <= pos);
    if let Some(p) = pieces.get(idx) {
        p.doc_start + pos.saturating_sub(p.clean_start)
    } else if let Some(last_p) = pieces.last() {
        last_p.doc_start + (last_p.clean_end - last_p.clean_start)
    } else {
        host.end
    }
}

fn map_clean_end(pos: usize, pieces: &[CleanPiece], host: Bounds) -> usize {
    if pos == 0 {
        return pieces.first().map_or(host.start, |p| p.doc_start);
    }
    let idx = pieces.partition_point(|p| p.clean_start < pos);
    if idx > 0 {
        let p = &pieces[idx - 1];
        p.doc_start + (pos.min(p.clean_end) - p.clean_start)
    } else {
        host.start
    }
}

fn map_clean_bounds(bounds: Bounds, pieces: &[CleanPiece], host: Bounds) -> Bounds {
    if bounds.start < bounds.end {
        let s = map_clean_start(bounds.start, pieces, host);
        let e = map_clean_end(bounds.end, pieces, host);
        Bounds::new(s, e.max(s))
    } else {
        let at = map_clean_start(bounds.start, pieces, host);
        Bounds::new(at, at)
    }
}

fn remap_clean_out(out: &mut InlineHostOut, pieces: &[CleanPiece], host: Bounds) {
    out.max_read_to = map_clean_end(out.max_read_to, pieces, host);
    for (_, lb) in &mut out.unresolved_defs {
        *lb = map_clean_bounds(*lb, pieces, host);
    }
    for ev in &mut out.events {
        match ev {
            DraftEvent::Enter { start, .. } => {
                *start = map_clean_start(*start, pieces, host);
            }
            DraftEvent::Exit { end, .. } => {
                *end = map_clean_end(*end, pieces, host);
            }
            DraftEvent::Leaf { bounds, .. } => {
                *bounds = map_clean_bounds(*bounds, pieces, host);
            }
            DraftEvent::Host(h) => {
                h.bounds = map_clean_bounds(h.bounds, pieces, host);
            }
        }
    }
}

/// Complete output of running [`run_inline_host`] on an inline host slice.
#[derive(Clone, Debug, Default)]
pub struct InlineHostOut {
    pub events: Vec<DraftEvent>,
    pub texts: Vec<Box<str>>,
    pub attrs: Vec<Attributes>,
    pub unresolved_defs: Vec<(DefKey, Bounds)>,
    pub bra_flow: BraFlow,
    pub delim_flow: DelimFlow,
    pub email_stats: EmailStats,
    pub exit_bras: BraState,
    pub exit_delims: DelimState,
    pub max_read_to: usize,
}

#[allow(clippy::struct_excessive_bools)]
struct InlineCtx<'a> {
    text: &'a TextStore,
    table: &'a PhaseTable,
    piece_owner: OwnerId,
    host: Bounds,
    in_cell: bool,
    holes: &'a [Bounds],
    defs: DefLookup<'a>,
    barren: &'a mut BarrenCache,
}

struct LexPass {
    out: InlineHostOut,
    items: Vec<LexItem>,
    formed: Vec<FormedBracket>,
    unresolved_ords: BTreeMap<u32, bool>,
    next_ord: u32,
    host: Bounds,
    in_cell: bool,
    is_root: bool,
}

struct HostWorkFrame {
    pass: LexPass,
    await_slot: Option<(usize, usize)>,
    scan_item_from: usize,
}

fn find_next_nested_host(
    items: &[LexItem],
    from_item: usize,
) -> Option<(usize, usize, Bounds, bool)> {
    for (offset, item) in items[from_item..].iter().enumerate() {
        if let LexItem::Atom { events, .. } = item {
            for (ev_idx, ev) in events.iter().enumerate() {
                if let DraftEvent::Host(sub_host) = ev {
                    return Some((
                        from_item + offset,
                        ev_idx,
                        sub_host.bounds,
                        sub_host.in_cell,
                    ));
                }
            }
        }
    }
    None
}

/// Executes the unified `L2` two-stage inline engine + Stage-C decoded email post-pass
/// over `host`, omitting any continuation container prefix `holes`.
pub fn run_inline_host(
    text: &TextStore,
    table: &PhaseTable,
    piece_owner: OwnerId,
    (host, in_cell, holes): (Bounds, bool, &[Bounds]),
    defs: DefLookup<'_>,
    ahead_opt: Option<SpanAhead<'_>>,
    barren: &mut BarrenCache,
) -> InlineHostOut {
    run_inline_host_with_cuts(
        text,
        table,
        piece_owner,
        (host, in_cell, holes),
        defs,
        (ahead_opt, None),
        barren,
    )
}

fn map_cuts_to_work_host(
    cuts: &[usize],
    work_host: Bounds,
    clean_pieces: Option<&[CleanPiece]>,
) -> Vec<usize> {
    let mut out = Vec::with_capacity(cuts.len() + 2);
    out.push(work_host.start);
    for &c in cuts {
        let mapped = if let Some(pieces) = clean_pieces {
            map_doc_to_clean(c, pieces)
        } else {
            c
        };
        if mapped > work_host.start && mapped < work_host.end && out.last() != Some(&mapped) {
            out.push(mapped);
        }
    }
    if out.last() != Some(&work_host.end) {
        out.push(work_host.end);
    }
    out
}

/// Executes [`run_inline_host`] while partitioning `host` (and any nested `:dir[...]` sub-hosts)
/// across forced UTF-8 boundaries `cuts_opt` via [`SliceAhead`] (`SumTree<SeamPiece>`).
#[allow(clippy::cast_possible_truncation)]
pub fn run_inline_host_with_cuts(
    text: &TextStore,
    table: &PhaseTable,
    piece_owner: OwnerId,
    (host, in_cell, holes): (Bounds, bool, &[Bounds]),
    defs: DefLookup<'_>,
    (ahead_opt, cuts_opt): (Option<SpanAhead<'_>>, Option<&[usize]>),
    barren: &mut BarrenCache,
) -> InlineHostOut {
    barren.clear();
    if host.start >= host.end {
        return InlineHostOut {
            max_read_to: host.end,
            ..InlineHostOut::default()
        };
    }

    let use_clean = !holes.is_empty() && ahead_opt.is_none();
    let clean_pair = use_clean.then(|| build_clean_store(text, host, holes));
    let mut clean_barren = BarrenCache::default();

    let (work_text, work_host, work_holes, work_barren): (
        &TextStore,
        Bounds,
        &[Bounds],
        &mut BarrenCache,
    ) = if let Some((ref c_store, _)) = clean_pair {
        (
            c_store,
            Bounds::new(0, c_store.len_bytes()),
            &[],
            &mut clean_barren,
        )
    } else {
        (text, host, holes, barren)
    };

    if work_host.start >= work_host.end {
        return InlineHostOut {
            max_read_to: host.end,
            ..InlineHostOut::default()
        };
    }

    let work_cuts = cuts_opt.map(|cuts| {
        map_cuts_to_work_host(
            cuts,
            work_host,
            clean_pair.as_ref().map(|(_, p)| p.as_slice()),
        )
    });

    let mut root_slice_ahead = work_cuts
        .as_ref()
        .filter(|wc| wc.len() >= 3)
        .map(|wc| SliceAhead::from_cuts(work_text, wc));

    let root_pass = {
        let mut local_store_ahead = StoreAhead::new(work_text);
        let mut ctx = InlineCtx {
            text: work_text,
            table,
            piece_owner,
            host: work_host,
            in_cell,
            holes: work_holes,
            defs,
            barren: work_barren,
        };
        if let (Some(ref mut sa), Some(ref wc)) = (&mut root_slice_ahead, &work_cuts) {
            lex_inline_pass_sliced(&mut ctx, sa, wc, true)
        } else {
            lex_inline_pass(&mut ctx, ahead_opt, &mut local_store_ahead, true)
        }
    };

    let mut work_frames: Vec<HostWorkFrame> = vec![HostWorkFrame {
        pass: root_pass,
        await_slot: None,
        scan_item_from: 0,
    }];

    let mut root_out = InlineHostOut::default();

    // Iteratively lex & resolve nested inline `DraftEvent::Host` spans in post-order
    // with zero recursion in the call graph so inner word breaks propagate to outer Stage B.
    while let Some(top_idx) = work_frames.len().checked_sub(1) {
        let from_item = work_frames[top_idx].scan_item_from;
        if let Some((item_idx, ev_idx, sub_bounds, sub_in_cell)) =
            find_next_nested_host(&work_frames[top_idx].pass.items, from_item)
        {
            work_frames[top_idx].scan_item_from = item_idx;
            work_frames[top_idx].await_slot = Some((item_idx, ev_idx));
            let mut sub_barren = BarrenCache::default();
            let mut sub_ahead = StoreAhead::new(work_text);
            let mut sub_ctx = InlineCtx {
                text: work_text,
                table,
                piece_owner,
                host: sub_bounds,
                in_cell: sub_in_cell,
                holes: work_holes,
                defs,
                barren: &mut sub_barren,
            };
            let sub_cuts = work_cuts
                .as_ref()
                .map(|wc| map_cuts_to_work_host(wc, sub_bounds, None));
            let sub_pass = if let Some(sc) = sub_cuts.as_ref().filter(|sc| sc.len() >= 3) {
                let mut sub_sa = SliceAhead::from_cuts(work_text, sc);
                lex_inline_pass_sliced(&mut sub_ctx, &mut sub_sa, sc, false)
            } else {
                lex_inline_pass(&mut sub_ctx, None, &mut sub_ahead, false)
            };
            work_frames.push(HostWorkFrame {
                pass: sub_pass,
                await_slot: None,
                scan_item_from: 0,
            });
            continue;
        }

        let done = work_frames.pop().expect("non-vacant work_frames");
        let done_ahead = StoreAhead::new(work_text);
        let mut done_barren = BarrenCache::default();
        let done_ctx = InlineCtx {
            text: work_text,
            table,
            piece_owner,
            host: done.pass.host,
            in_cell: done.pass.in_cell,
            holes: work_holes,
            defs,
            barren: &mut done_barren,
        };
        let is_root = done.pass.is_root;
        let (sub_out, sub_word_break) = if is_root {
            if let (Some(ref mut sa), Some(ref wc)) = (&mut root_slice_ahead, &work_cuts) {
                finish_inline_pass_with_slice(
                    &done_ctx,
                    Some((sa, wc.as_slice())),
                    &done_ahead,
                    done.pass,
                )
            } else {
                finish_inline_pass(&done_ctx, ahead_opt, &done_ahead, done.pass)
            }
        } else {
            finish_inline_pass(&done_ctx, None, &done_ahead, done.pass)
        };

        if let Some(parent) = work_frames.last_mut() {
            let (item_idx, ev_idx) = parent.await_slot.take().expect("await_slot");
            let mut sub_sink = InlineSink {
                events: sub_out.events,
                texts: sub_out.texts,
                attrs: sub_out.attrs,
                unresolved_defs: Vec::new(),
            };
            let mut stub_state = ElemState {
                aux: NONE_LINK,
                ..ElemState::default()
            };
            let mapped_events = remap_sink_slots(
                &mut stub_state,
                &mut sub_sink,
                &mut parent.pass.out.texts,
                &mut parent.pass.out.attrs,
            );
            parent.pass.out.max_read_to = parent.pass.out.max_read_to.max(sub_out.max_read_to);
            parent
                .pass
                .out
                .unresolved_defs
                .extend(sub_out.unresolved_defs);
            if let LexItem::Atom {
                events,
                has_word_break,
                ..
            } = &mut parent.pass.items[item_idx]
            {
                events.splice(ev_idx..=ev_idx, mapped_events);
                *has_word_break = *has_word_break || sub_word_break;
            }
        } else {
            root_out = sub_out;
            break;
        }
    }

    if let Some((_, ref pieces)) = clean_pair {
        remap_clean_out(&mut root_out, pieces, host);
    }

    root_out
}

/// Builds and populates a [`SliceAhead`] (`BraTransfer`, `DelimTransfer`, `EmailStats`)
/// across forced UTF-8 `cuts` on a single hole-free inline host `store` (`[0..store.len_bytes())`)
/// for Stage 3 subtree-skip tests (`step_kept_bra_subtree` & `step_kept_delim_subtree`).
pub fn build_host_slice_ahead<'a>(
    store: &'a TextStore,
    table: &PhaseTable,
    cuts: &[usize],
    defs: DefLookup<'_>,
) -> (SliceAhead<'a>, InlineHostOut) {
    let host = Bounds::new(0, store.len_bytes());
    let work_cuts = map_cuts_to_work_host(cuts, host, None);
    let mut sa = SliceAhead::from_cuts(store, &work_cuts);
    let mut barren = BarrenCache::default();
    let pass = {
        let mut ctx = InlineCtx {
            text: store,
            table,
            piece_owner: OwnerId(1),
            host,
            in_cell: false,
            holes: &[],
            defs,
            barren: &mut barren,
        };
        lex_inline_pass_sliced(&mut ctx, &mut sa, &work_cuts, true)
    };
    let done_ahead = StoreAhead::new(store);
    let mut done_barren = BarrenCache::default();
    let done_ctx = InlineCtx {
        text: store,
        table,
        piece_owner: OwnerId(1),
        host,
        in_cell: false,
        holes: &[],
        defs,
        barren: &mut done_barren,
    };
    let (out, _) = finish_inline_pass_with_slice(
        &done_ctx,
        Some((&mut sa, work_cuts.as_slice())),
        &done_ahead,
        pass,
    );
    (sa, out)
}

fn map_doc_to_clean(doc_pos: usize, pieces: &[CleanPiece]) -> usize {
    let idx = pieces.partition_point(|p| p.doc_start + (p.clean_end - p.clean_start) < doc_pos);
    if let Some(p) = pieces.get(idx) {
        if doc_pos <= p.doc_start {
            p.clean_start
        } else {
            p.clean_start + (doc_pos - p.doc_start)
        }
    } else {
        pieces.last().map_or(0, |p| p.clean_end)
    }
}

/// Checks whether a non-prose inline lexical token in `host` (with container `holes` removed)
/// starts strictly before `cut` and ends strictly past `cut`, returning trailing `{attrs}`
/// at `cut` back to heading or callout title prose (`construct/heading.rs`).
pub fn inline_crosses_cut(
    text: &TextStore,
    table: &PhaseTable,
    host: Bounds,
    holes: &[Bounds],
    cut: usize,
) -> bool {
    if cut <= host.start || cut >= host.end {
        return false;
    }
    let clean_pair = (!holes.is_empty()).then(|| build_clean_store(text, host, holes));
    let (work_text, work_host, clean_cut) = if let Some((ref c_store, ref pieces)) = clean_pair {
        (
            c_store,
            Bounds::new(0, c_store.len_bytes()),
            map_doc_to_clean(cut, pieces),
        )
    } else {
        (text, host, cut)
    };
    if clean_cut <= work_host.start || clean_cut >= work_host.end {
        return false;
    }
    let mut barren = BarrenCache::default();
    let mut store_ahead = StoreAhead::new(work_text);
    let mut ctx = InlineCtx {
        text: work_text,
        table,
        piece_owner: OwnerId(0),
        host: work_host,
        in_cell: false,
        holes: &[],
        defs: DefLookup::none(),
        barren: &mut barren,
    };
    let pass = lex_inline_pass(&mut ctx, None, &mut store_ahead, true);
    for item in &pass.items {
        if let LexItem::Atom {
            bounds,
            state,
            events,
            ..
        } = item
        {
            if bounds.start < clean_cut && bounds.end > clean_cut {
                if state.rule == RuleId::DIRECTIVE_INLINE {
                    let took_attrs_at_cut = events.iter().any(|ev| {
                        matches!(
                            ev,
                            DraftEvent::Enter { start, state: s }
                                if s.rule == RuleId::ATTRIBUTES_INLINE && *start == clean_cut
                        )
                    });
                    if !took_attrs_at_cut {
                        return true;
                    }
                } else {
                    return true;
                }
            }
        }
    }
    false
}

fn one_link_barrier() -> SumTree<super::probe::BraEntry> {
    push_idempotent_link_barrier(&SumTree::default())
}

fn one_word_break() -> SumTree<super::probe::DelimEntry> {
    push_idempotent_word_break(&SumTree::default())
}

fn lex_inline_pass(
    ctx: &mut InlineCtx<'_>,
    ahead_opt: Option<SpanAhead<'_>>,
    local_ahead: &mut StoreAhead<'_>,
    is_root: bool,
) -> LexPass {
    lex_inline_pass_core(ctx, ahead_opt, None, local_ahead, is_root)
}

fn lex_inline_pass_sliced(
    ctx: &mut InlineCtx<'_>,
    sa: &mut SliceAhead<'_>,
    work_cuts: &[usize],
    is_root: bool,
) -> LexPass {
    let mut local_ahead = StoreAhead::new(ctx.text);
    lex_inline_pass_core(ctx, None, Some((sa, work_cuts)), &mut local_ahead, is_root)
}

#[allow(clippy::cast_possible_truncation, clippy::too_many_lines)]
fn lex_inline_pass_core(
    ctx: &mut InlineCtx<'_>,
    ahead_opt: Option<SpanAhead<'_>>,
    mut slice_opt: Option<(&mut SliceAhead<'_>, &[usize])>,
    local_ahead: &mut StoreAhead<'_>,
    is_root: bool,
) -> LexPass {
    let mut out = InlineHostOut {
        max_read_to: ctx.host.end,
        ..InlineHostOut::default()
    };
    let entry_bras = if let Some(ahead) = ahead_opt {
        let (_, state) = ahead.load_bra_state(ctx.host);
        state
    } else {
        BraState::default()
    };
    let entry_bra_ctx = bra_ctx_bits(&entry_bras.entries);
    let mut bra_state = entry_bras;
    let mut popped_from_entry = 0u32;
    let mut open_above_entry = 0u32;
    let mut unmatched_ket = false;
    let mut depends_on_bra_ctx = false;

    let mut items: Vec<LexItem> = Vec::new();
    let mut formed: Vec<FormedBracket> = Vec::new();
    let mut shut_stack: Vec<(Bounds, bool)> = Vec::new();
    let mut plain_dollars = 0usize;
    let cite_from = ctx.host.start;
    let mut unresolved_ords: BTreeMap<u32, bool> = BTreeMap::new();
    let mut next_ord = 0u32;
    let mut sink = InlineSink::default();

    let stop_mask = ctx.table.inline_stop_mask();
    let mut cur = ctx.text.cursor_in(ctx.host);
    let mut hole_idx = ctx.holes.partition_point(|h| h.end <= ctx.host.start);

    let cuts_buf = [ctx.host.start, ctx.host.end];
    let piece_count = slice_opt
        .as_ref()
        .map_or(1, |(_, wc)| wc.len().saturating_sub(1));

    for p_idx in 0..piece_count {
        let w_bounds = if let Some((_, wc)) = slice_opt.as_ref() {
            Bounds::new(wc[p_idx], wc[p_idx + 1])
        } else {
            Bounds::new(cuts_buf[0], cuts_buf[1])
        };
        let p_owner = if slice_opt.is_some() {
            OwnerId((p_idx + 1) as u64)
        } else {
            ctx.piece_owner
        };
        let text_entry = cur.pos() == w_bounds.start;
        if text_entry && p_idx > 0 {
            if let Some((ref sa, _)) = slice_opt {
                let (_, loaded) = sa.load_bra_state(Bounds::new(w_bounds.start, ctx.host.end));
                bra_state = loaded;
            }
        }
        let mut p_popped = 0u32;
        let mut p_pushed: SumTree<super::probe::BraEntry> = SumTree::default();
        let mut p_unmatched_ket = false;
        let mut p_bra_tr = BraTransfer {
            is_non_vacant: true,
            ..BraTransfer::default()
        };

        while !cur.at_end() && cur.pos() < w_bounds.end {
            let pos = cur.pos();
            while let Some(hole) = ctx.holes.get(hole_idx) {
                if hole.end <= pos {
                    hole_idx += 1;
                } else {
                    break;
                }
            }
            if let Some(hole) = ctx.holes.get(hole_idx) {
                if hole.start <= pos && pos < hole.end {
                    cur.advance_to(hole.end);
                    continue;
                }
            }
            let next_hole_start = ctx
                .holes
                .get(hole_idx)
                .map_or(ctx.host.end, |h| h.start.min(ctx.host.end));
            let plain_limit = next_hole_start.min(w_bounds.end);

            let Some(byte) = cur.peek() else {
                break;
            };

            // Fast sweep across plain non-starter bytes before `plain_limit`.
            if !stop_mask.has(byte) {
                let run_start = pos;
                let mut prev_slash = run_start > ctx.host.start
                    && matches!(
                        items.last(),
                        Some(LexItem::PlainText { bounds, .. }) if bounds.end == run_start
                    )
                    && ctx.text.byte_at(run_start - 1) == Some(b'\\');
                let mut has_word_space = false;
                while cur.pos() < plain_limit {
                    let Some(b) = cur.peek() else {
                        break;
                    };
                    if stop_mask.has(b) {
                        break;
                    }
                    if b == b'\t' || (b == b' ' && !prev_slash) {
                        has_word_space = true;
                    }
                    if b == b'$' {
                        plain_dollars += 1;
                    } else {
                        plain_dollars = 0;
                    }
                    prev_slash = b == b'\\';
                    cur.step(1);
                }
                items.push(LexItem::PlainText {
                    bounds: Bounds::new(run_start, cur.pos()),
                    has_word_space,
                });
                continue;
            }

            // Line endings become Space leaves (`flag = 1`) and act as `WordBreak` in Stage B.
            if byte == b'\n' || byte == b'\r' {
                plain_dollars = 0;
                let step = if byte == b'\r' && cur.peek_rel(1) == Some(b'\n') {
                    2
                } else {
                    1
                };
                let end = (pos + step).min(ctx.host.end);
                let mut space_count = 0usize;
                if end < ctx.host.end {
                    let mut check_idx = items.len();
                    let mut expect_end = pos;
                    while check_idx > 0 {
                        if let LexItem::PlainText { bounds, .. } = items[check_idx - 1] {
                            if bounds.end == expect_end {
                                let mut scan_at = bounds.end;
                                while scan_at > bounds.start
                                    && ctx.text.byte_at(scan_at - 1) == Some(b' ')
                                {
                                    space_count += 1;
                                    scan_at -= 1;
                                }
                                if scan_at == bounds.start {
                                    expect_end = bounds.start;
                                    check_idx -= 1;
                                    continue;
                                }
                            }
                        }
                        break;
                    }
                    if space_count >= 2 {
                        let trim_to = pos - space_count;
                        while items
                            .last()
                            .is_some_and(|it| matches!(it, LexItem::PlainText { bounds, .. } if bounds.start >= trim_to))
                        {
                            items.pop();
                        }
                        let prev_ends_at_last_start = if let Some(LexItem::PlainText {
                            bounds,
                            ..
                        }) = items.last()
                        {
                            bounds.start > ctx.host.start
                                && items.len() >= 2
                                && matches!(
                                    items.get(items.len() - 2),
                                    Some(LexItem::PlainText { bounds: pb, .. }) if pb.end == bounds.start
                                )
                                && ctx.text.byte_at(bounds.start - 1) == Some(b'\\')
                        } else {
                            false
                        };
                        if let Some(LexItem::PlainText {
                            bounds,
                            has_word_space,
                        }) = items.last_mut()
                        {
                            if bounds.end > trim_to {
                                bounds.end = trim_to;
                                *has_word_space = plain_range_has_word_space(
                                    ctx.text,
                                    *bounds,
                                    prev_ends_at_last_start,
                                );
                            }
                        }
                    }
                }
                if space_count >= 2 {
                    let hb_bounds = Bounds::new(pos - space_count, pos);
                    items.push(LexItem::Atom {
                        bounds: hb_bounds,
                        state: ElemState {
                            rule: RuleId::HARD_BREAK_SPACE,
                            ..ElemState::default()
                        },
                        events: vec![DraftEvent::Leaf {
                            bounds: hb_bounds,
                            tag: RecTag::SPACE,
                            flag: 0,
                            rule_or_depth: RuleId::HARD_BREAK_SPACE.0,
                            text_slot: NONE_LINK,
                        }],
                        has_word_break: true,
                    });
                }
                items.push(LexItem::Atom {
                    bounds: Bounds::new(pos, end),
                    state: ElemState {
                        rule: RuleId::SOFT_BREAK,
                        ..ElemState::default()
                    },
                    events: vec![DraftEvent::Leaf {
                        bounds: Bounds::new(pos, end),
                        tag: RecTag::SPACE,
                        flag: 1,
                        rule_or_depth: 0,
                        text_slot: NONE_LINK,
                    }],
                    has_word_break: true,
                });
                cur.advance_to(end);
                continue;
            }

            let cur_in_label = in_label(&bra_state.entries);
            let cur_in_bra = has_any_bra(&bra_state.entries);

            // Record `depends_on_bra_ctx` unconditionally (even when `entry_bra_ctx == 0`)
            // whenever an autolink literal candidate is probed before a local deciding bracket!
            if ctx.table.has_rule(RuleId::AUTOLINK_LITERAL)
                && matches!(byte, b'h' | b'H' | b'f' | b'F' | b'w' | b'W')
            {
                if open_above_entry == 0 {
                    depends_on_bra_ctx = true;
                }
                p_bra_tr.record_ctx_probe(p_popped, &p_pushed, cur_in_bra, cur_in_label);
            }

            let prev_scalar = prev_inline_scalar(ctx.text, ctx.host.start, ctx.holes, pos);
            let prev_atom = match items.last() {
                Some(LexItem::Atom { bounds, state, .. }) if bounds.end == pos => Some(state.rule),
                Some(LexItem::BracketClose { ord, .. }) => formed
                    .last()
                    .filter(|fb| fb.close_ord == *ord && fb.suffix_end == pos)
                    .map(|fb| fb.state.rule),
                _ => None,
            };
            let after_note_open = match items.last() {
                Some(LexItem::BracketOpen { bounds, rule, .. }) => {
                    *rule == RuleId::INLINE_NOTE_START && bounds.end == pos
                }
                None if cur_in_bra => {
                    split_last_bra(&bra_state.entries).is_some_and(|(_, open, _)| {
                        open.rule == RuleId::INLINE_NOTE_START
                            && (if let Some((ref sa, _)) = slice_opt {
                                sa.bra_open_bounds(open.piece_owner, open.local_ord)
                            } else if open.piece_owner == ctx.piece_owner {
                                local_ahead.bra_open_bounds(open.piece_owner, open.local_ord)
                            } else if let Some(ahead) = ahead_opt {
                                ahead.bra_open_bounds(open.piece_owner, open.local_ord)
                            } else {
                                None
                            })
                            .is_some_and(|ob| ob.end == pos)
                    })
                }
                _ => false,
            };

            // Probe `Phase::InlineLexical`, `Phase::Bracket`, and `Phase::Delimiter` at `pos`.
            let mut matched_step = false;
            for phase in [Phase::InlineLexical, Phase::Bracket, Phase::Delimiter] {
                let (specs, cand_indices) = ctx.table.candidates_at(phase, byte);
                for &spec_idx in cand_indices {
                    let spec = &specs[spec_idx as usize];
                    let Some(hooks) = spec.inline else {
                        continue;
                    };
                    if let Some(cached) = ctx.barren.lookup(spec.id, pos) {
                        if let Miss::Exhausted { read_to } = cached {
                            out.max_read_to = out.max_read_to.max(read_to);
                        }
                        continue;
                    }

                    sink.clear();
                    let outcome = {
                        let ahead = if let Some((ref sa, _)) = slice_opt {
                            SpanAhead::of(&**sa)
                        } else {
                            ahead_opt.unwrap_or_else(|| SpanAhead::of(&*local_ahead))
                        };
                        let mut probe = InlineProbe {
                            rule: spec.id,
                            features: ctx.table.features_mask(),
                            cursor: cur,
                            host_bounds: ctx.host,
                            in_table_cell: ctx.in_cell,
                            in_label: cur_in_label,
                            in_bracket: cur_in_bra,
                            after_note_open,
                            prev_scalar,
                            prev_atom,
                            prev_plain_dollars: plain_dollars,
                            ahead,
                            defs: ctx.defs,
                            barren: ctx.barren,
                            sink: &mut sink,
                        };
                        (hooks.scan)(&mut probe)
                    };

                    match outcome {
                        InlineOutcome::Miss(miss) => {
                            if let Miss::Exhausted { read_to } = miss {
                                out.max_read_to = out.max_read_to.max(read_to);
                            }
                            ctx.barren.insert(spec.id, pos, miss);
                        }
                        InlineOutcome::Atom {
                            next_pos,
                            read_to,
                            mut state,
                        } => {
                            out.max_read_to = out.max_read_to.max(read_to);
                            if state.rule == RuleId::AUTOLINK_LITERAL && state.flag == 2 {
                                items.push(LexItem::PlainText {
                                    bounds: Bounds::new(pos, next_pos),
                                    has_word_space: false,
                                });
                                let mut tail_dollars = 0usize;
                                let mut scan_d = next_pos;
                                while scan_d > pos && ctx.text.byte_at(scan_d - 1) == Some(b'$') {
                                    tail_dollars += 1;
                                    scan_d -= 1;
                                }
                                plain_dollars = tail_dollars;
                            } else {
                                let events = remap_sink_slots(
                                    &mut state,
                                    &mut sink,
                                    &mut out.texts,
                                    &mut out.attrs,
                                );
                                let is_break = matches!(
                                    state.rule,
                                    RuleId::SOFT_BREAK
                                        | RuleId::HARD_BREAK_SPACE
                                        | RuleId::HARD_BREAK_ESCAPE
                                );
                                if !matches!(
                                    state.rule,
                                    RuleId::SOFT_BREAK | RuleId::HARD_BREAK_SPACE
                                ) {
                                    shut_stack.push((
                                        Bounds::new(pos, next_pos),
                                        state.rule == RuleId::CITATION_INLINE,
                                    ));
                                }
                                items.push(LexItem::Atom {
                                    bounds: Bounds::new(pos, next_pos),
                                    state,
                                    events,
                                    has_word_break: is_break,
                                });
                                plain_dollars = 0;
                            }
                            cur.advance_to(next_pos);
                            matched_step = true;
                            break;
                        }
                        InlineOutcome::Candidate {
                            next_pos,
                            read_to,
                            token,
                        } => {
                            plain_dollars = 0;
                            out.max_read_to = out.max_read_to.max(read_to);
                            let ord = next_ord;
                            next_ord += 1;
                            let cand_bounds = Bounds::new(pos, next_pos);
                            if phase == Phase::Bracket {
                                if token.can_close {
                                    items.push(LexItem::BracketClose {
                                        ord,
                                        bounds: cand_bounds,
                                        rule: spec.id,
                                    });
                                    if let Some((mut before_bra, open, after_bra)) =
                                        split_last_bra(&bra_state.entries)
                                    {
                                        let has_inner_link = bra_stats(&after_bra).has_link_barrier;
                                        if open_above_entry > 0 {
                                            open_above_entry -= 1;
                                        } else {
                                            popped_from_entry += 1;
                                        }
                                        let p_c = bra_stats(&p_pushed).bra_count;
                                        let open_bounds = if let Some((ref sa, _)) = slice_opt {
                                            sa.bra_open_bounds(open.piece_owner, open.local_ord)
                                        } else if open.piece_owner == ctx.piece_owner {
                                            local_ahead
                                                .bra_open_bounds(open.piece_owner, open.local_ord)
                                        } else if let Some(ahead) = ahead_opt {
                                            ahead.bra_open_bounds(open.piece_owner, open.local_ord)
                                        } else {
                                            None
                                        };

                                        sink.clear();
                                        let verdict = if let Some(pair_fn) = hooks.pair {
                                            let ahead = if let Some((ref sa, _)) = slice_opt {
                                                SpanAhead::of(&**sa)
                                            } else {
                                                ahead_opt
                                                    .unwrap_or_else(|| SpanAhead::of(&*local_ahead))
                                            };
                                            let mut check = PairCheck {
                                                features: ctx.table.features_mask(),
                                                cursor: ctx
                                                    .text
                                                    .cursor_in(Bounds::new(next_pos, ctx.host.end)),
                                                host_bounds: ctx.host,
                                                open_bounds,
                                                close_bounds: cand_bounds,
                                                has_inner_link,
                                                cite_spans: &shut_stack,
                                                cite_from,
                                                ahead,
                                                defs: ctx.defs,
                                                sink: &mut sink,
                                            };
                                            pair_fn(&mut check, open.token, token)
                                        } else {
                                            PairVerdict::Pass
                                        };

                                        match verdict {
                                            PairVerdict::Paired {
                                                mut state,
                                                open_take,
                                                suffix_end,
                                                read_to: pair_read,
                                                ..
                                            } => {
                                                out.max_read_to = out.max_read_to.max(pair_read);
                                                let want_barrier = is_link_rule(state.rule)
                                                    || (!is_inline_note_rule(open.rule)
                                                        && has_inner_link);
                                                if want_barrier {
                                                    before_bra =
                                                        push_idempotent_link_barrier(&before_bra);
                                                }
                                                bra_state.entries = before_bra;
                                                if p_c > 0 {
                                                    if let Some((mut pb, _, _)) =
                                                        split_last_bra(&p_pushed)
                                                    {
                                                        if want_barrier {
                                                            pb = push_idempotent_link_barrier(&pb);
                                                        }
                                                        p_pushed = pb;
                                                    }
                                                } else {
                                                    p_popped += 1;
                                                    p_pushed = if want_barrier {
                                                        one_link_barrier()
                                                    } else {
                                                        SumTree::default()
                                                    };
                                                }
                                                let resume_at = suffix_end.unwrap_or(next_pos);
                                                out.unresolved_defs
                                                    .append(&mut sink.unresolved_defs);
                                                let suffix_events = remap_sink_slots(
                                                    &mut state,
                                                    &mut sink,
                                                    &mut out.texts,
                                                    &mut out.attrs,
                                                );
                                                if let Some(ob) = open_bounds {
                                                    let cut =
                                                        shut_stack.partition_point(|(b, _)| {
                                                            b.start < ob.start
                                                        });
                                                    shut_stack.truncate(cut);
                                                    shut_stack.push((
                                                        Bounds::new(ob.start, resume_at),
                                                        false,
                                                    ));
                                                    formed.push(FormedBracket {
                                                        open_ord: open.local_ord,
                                                        close_ord: ord,
                                                        open_bounds: ob,
                                                        open_take,
                                                        close_bounds: cand_bounds,
                                                        suffix_end: resume_at,
                                                        state,
                                                        suffix_events,
                                                    });
                                                }
                                                cur.advance_to(resume_at);
                                                matched_step = true;
                                                break;
                                            }
                                            PairVerdict::Unresolved {
                                                probed_def,
                                                label_bounds,
                                                read_to: pair_read,
                                            } => {
                                                out.max_read_to = out.max_read_to.max(pair_read);
                                                out.unresolved_defs
                                                    .push((probed_def, label_bounds));
                                                unresolved_ords.insert(open.local_ord, true);
                                                unresolved_ords.insert(ord, true);
                                                if let Some(ob) = open_bounds {
                                                    let cut =
                                                        shut_stack.partition_point(|(b, _)| {
                                                            b.start < ob.start
                                                        });
                                                    shut_stack.truncate(cut);
                                                    shut_stack.push((
                                                        Bounds::new(ob.start, next_pos),
                                                        false,
                                                    ));
                                                }
                                                bra_state.entries =
                                                    concat_bra(&before_bra, &after_bra);
                                                if p_c > 0 {
                                                    if let Some((pb, _, pa)) =
                                                        split_last_bra(&p_pushed)
                                                    {
                                                        p_pushed = concat_bra(&pb, &pa);
                                                    }
                                                } else {
                                                    p_popped += 1;
                                                    p_pushed = if has_inner_link {
                                                        one_link_barrier()
                                                    } else {
                                                        SumTree::default()
                                                    };
                                                }
                                            }
                                            PairVerdict::Pass => {
                                                if let Some(ob) = open_bounds {
                                                    let cut =
                                                        shut_stack.partition_point(|(b, _)| {
                                                            b.start < ob.start
                                                        });
                                                    shut_stack.truncate(cut);
                                                    shut_stack.push((
                                                        Bounds::new(ob.start, next_pos),
                                                        false,
                                                    ));
                                                }
                                                bra_state.entries =
                                                    concat_bra(&before_bra, &after_bra);
                                                if p_c > 0 {
                                                    if let Some((pb, _, pa)) =
                                                        split_last_bra(&p_pushed)
                                                    {
                                                        p_pushed = concat_bra(&pb, &pa);
                                                    }
                                                } else {
                                                    p_popped += 1;
                                                    p_pushed = if has_inner_link {
                                                        one_link_barrier()
                                                    } else {
                                                        SumTree::default()
                                                    };
                                                }
                                            }
                                        }
                                    } else {
                                        unmatched_ket = true;
                                        p_unmatched_ket = true;
                                    }
                                } else if token.can_open {
                                    if let Some((ref mut sa, _)) = slice_opt {
                                        sa.record_bra(p_owner, ord, cand_bounds);
                                    } else {
                                        local_ahead.record_bra(p_owner, ord, cand_bounds);
                                    }
                                    items.push(LexItem::BracketOpen {
                                        ord,
                                        bounds: cand_bounds,
                                        rule: spec.id,
                                    });
                                    let sb = StackBra {
                                        piece_owner: p_owner,
                                        local_ord: ord,
                                        rule: spec.id,
                                        token,
                                    };
                                    bra_state.entries = push_bra(&bra_state.entries, sb);
                                    p_pushed = push_bra(&p_pushed, sb);
                                    open_above_entry += 1;
                                }
                                cur.advance_to(next_pos);
                                matched_step = true;
                                break;
                            }

                            items.push(LexItem::DelimRun {
                                ord,
                                bounds: cand_bounds,
                                token,
                            });
                            cur.advance_to(next_pos);
                            matched_step = true;
                            break;
                        }
                    }
                }
                if matched_step {
                    break;
                }
            }

            if !matched_step {
                if byte == b'$' {
                    plain_dollars += 1;
                } else {
                    plain_dollars = 0;
                }
                let step = cur.peek_char().map_or(1, char::len_utf8);
                let end = (pos + step).min(ctx.host.end);
                let prev_plain_slash = pos > ctx.host.start
                    && matches!(
                        items.last(),
                        Some(LexItem::PlainText { bounds, .. }) if bounds.end == pos
                    )
                    && ctx.text.byte_at(pos - 1) == Some(b'\\');
                let has_space = byte == b'\t' || (byte == b' ' && !prev_plain_slash);
                if end <= w_bounds.end {
                    if let Some(LexItem::PlainText {
                        bounds,
                        has_word_space,
                    }) = items.last_mut()
                    {
                        if bounds.end == pos && bounds.start >= w_bounds.start {
                            bounds.end = end;
                            *has_word_space = *has_word_space || has_space;
                            cur.advance_to(end);
                            continue;
                        }
                    }
                }
                items.push(LexItem::PlainText {
                    bounds: Bounds::new(pos, end),
                    has_word_space: has_space,
                });
                cur.advance_to(end);
            }
        }

        if let Some((ref mut sa, _)) = slice_opt {
            let text_exit = cur.pos() == w_bounds.end;
            p_bra_tr.flow.text_entry_and_exit = text_entry && text_exit;
            p_bra_tr.flow.has_unmatched_ket_past_popped = p_unmatched_ket;
            p_bra_tr.flow.popped_bras = p_popped;
            p_bra_tr.pushed = p_pushed;
            p_bra_tr.refresh_flow_ctx();
            sa.set_piece_transfers(p_idx, Some(p_bra_tr), None, None);
        }
    }

    out.bra_flow = BraFlow {
        text_entry_and_exit: bra_state.lex_mode == 0,
        has_unmatched_ket_past_popped: unmatched_ket,
        depends_on_bra_ctx,
        recorded_bra_ctx: entry_bra_ctx,
        popped_bras: popped_from_entry,
    };
    out.exit_bras = bra_state;

    LexPass {
        out,
        items,
        formed,
        unresolved_ords,
        next_ord,
        host: ctx.host,
        in_cell: ctx.in_cell,
        is_root,
    }
}

fn finish_inline_pass(
    ctx: &InlineCtx<'_>,
    ahead_opt: Option<SpanAhead<'_>>,
    local_ahead: &StoreAhead<'_>,
    pass: LexPass,
) -> (InlineHostOut, bool) {
    finish_inline_pass_core(ctx, ahead_opt, None, local_ahead, pass)
}

fn finish_inline_pass_with_slice(
    ctx: &InlineCtx<'_>,
    slice_opt: Option<(&mut SliceAhead<'_>, &[usize])>,
    local_ahead: &StoreAhead<'_>,
    pass: LexPass,
) -> (InlineHostOut, bool) {
    finish_inline_pass_core(ctx, None, slice_opt, local_ahead, pass)
}

#[derive(Clone, Copy)]
struct ActiveScope {
    is_cite_sec: bool,
    seen_sec_key: bool,
    unpaired_bra_depth: usize,
}

#[allow(clippy::cast_possible_truncation, clippy::too_many_lines)]
fn finish_inline_pass_core(
    ctx: &InlineCtx<'_>,
    ahead_opt: Option<SpanAhead<'_>>,
    mut slice_opt: Option<(&mut SliceAhead<'_>, &[usize])>,
    local_ahead: &StoreAhead<'_>,
    pass: LexPass,
) -> (InlineHostOut, bool) {
    let mut out = pass.out;
    let mut items = pass.items;
    let mut formed = pass.formed;
    let unresolved_ords = pass.unresolved_ords;
    let mut next_ord = pass.next_ord;
    let mut sink = InlineSink::default();

    // Settle `CiteTail` brackets (`[@author [p. 4]]` vs `[@a @author [p. 4]]`) before Stage B!
    if ctx.table.has_feature(Feature::Citations) && formed.len() >= 2 {
        settle_cite_tails(ctx.text, &items, &mut formed);
    }

    // Index confirmed `FormedBracket`s by `open_ord` and `close_ord`.
    let mut formed_at_open: BTreeMap<u32, usize> = BTreeMap::new();
    let mut formed_at_close: BTreeMap<u32, usize> = BTreeMap::new();
    for (idx, fb) in formed.iter().enumerate() {
        formed_at_open.insert(fb.open_ord, idx);
        formed_at_close.insert(fb.close_ord, idx);
    }

    // Any `FOOTNOTE_CALL_START` (`[^`) that did NOT form a `FootnoteCall` (loose/unresolved or
    // paired as `Link`, `Span`, or `Cite`) shrinks its bracket to `[` and exposes `^` to Stage B!
    let caret_enabled =
        ctx.table.has_feature(Feature::Superscripts) && ctx.table.has_rule(RuleId::ATTENTION);
    let mut expanded_items: Vec<LexItem> = Vec::with_capacity(items.len() + 2);
    for item in items {
        if let LexItem::BracketOpen { ord, bounds, rule } = item {
            if rule == RuleId::FOOTNOTE_CALL_START && bounds.end >= bounds.start + 2 {
                let is_fn_call = formed_at_open
                    .get(&ord)
                    .is_some_and(|&idx| formed[idx].state.rule == RuleId::FOOTNOTE_CALL_START);
                if !is_fn_call {
                    let ket_start = Bounds::new(bounds.start, bounds.start + 1);
                    let caret_bounds = Bounds::new(bounds.start + 1, bounds.end);
                    if let Some(&idx) = formed_at_open.get(&ord) {
                        formed[idx].open_bounds = ket_start;
                    }
                    expanded_items.push(LexItem::BracketOpen {
                        ord,
                        bounds: ket_start,
                        rule,
                    });
                    if caret_enabled {
                        let caret_ord = next_ord;
                        next_ord += 1;
                        expanded_items.push(LexItem::DelimRun {
                            ord: caret_ord,
                            bounds: caret_bounds,
                            token: PairToken {
                                rule: RuleId::ATTENTION,
                                group: GROUP_SUPERSCRIPT,
                                can_open: true,
                                can_close: true,
                                run_len: 1,
                                flag: DELIM_WORD_INNER,
                            },
                        });
                    } else {
                        expanded_items.push(LexItem::PlainText {
                            bounds: caret_bounds,
                            has_word_space: false,
                        });
                    }
                    continue;
                }
            }
        }
        if ctx.table.has_feature(Feature::Citations) && !formed.is_empty() {
            if let LexItem::PlainText { bounds, .. } = item {
                let mut has_semi = false;
                let mut check_p = bounds.start;
                while check_p < bounds.end {
                    if ctx.text.byte_at(check_p) == Some(b';') {
                        has_semi = true;
                        break;
                    }
                    check_p += 1;
                }
                if has_semi {
                    let prev_slash_at_start = bounds.start > ctx.host.start
                        && matches!(
                            expanded_items.last(),
                            Some(LexItem::PlainText { bounds: pb, .. }) if pb.end == bounds.start
                        )
                        && ctx.text.byte_at(bounds.start - 1) == Some(b'\\');
                    let mut part_start = bounds.start;
                    let mut p = part_start;
                    while p < bounds.end {
                        if ctx.text.byte_at(p) == Some(b';') {
                            if part_start < p {
                                let sb = Bounds::new(part_start, p);
                                let lead_slash = part_start == bounds.start && prev_slash_at_start;
                                expanded_items.push(LexItem::PlainText {
                                    bounds: sb,
                                    has_word_space: plain_range_has_word_space(
                                        ctx.text, sb, lead_slash,
                                    ),
                                });
                            }
                            expanded_items.push(LexItem::PlainText {
                                bounds: Bounds::new(p, p + 1),
                                has_word_space: false,
                            });
                            part_start = p + 1;
                        }
                        p += 1;
                    }
                    if part_start < bounds.end {
                        let sb = Bounds::new(part_start, bounds.end);
                        let lead_slash = part_start == bounds.start && prev_slash_at_start;
                        expanded_items.push(LexItem::PlainText {
                            bounds: sb,
                            has_word_space: plain_range_has_word_space(ctx.text, sb, lead_slash),
                        });
                    }
                    continue;
                }
            }
        }
        expanded_items.push(item);
    }
    items = expanded_items;

    // Stage B: Confirmed-scope online attention pairing (`SumTree<DelimEntry>`, zero deferred closers!).
    let mut delim_state = if let Some(ahead) = ahead_opt {
        ahead.load_delim_state(ctx.host, ctx.host.start)
    } else {
        DelimState::default()
    };
    let mut scope_depth = 0usize;
    let mut active_scopes: Vec<ActiveScope> = Vec::new();
    let mut popped_delims_from_entry = 0u32;
    let mut local_delims_above_entry = 0u32;
    let mut exposed_delim_mask = 0u32;
    let mut exposed_word_mask = 0u32;
    let mut word_broken_since_entry = false;
    let mut saw_word_break = false;

    let mut delim_rem: BTreeMap<u32, usize> = BTreeMap::new();
    let mut delim_uses: Vec<DelimUse> = Vec::new();
    let mut next_pair_id = 0usize;

    // Per-piece `DelimTransfer` trackers when `slice_opt` is active.
    let mut cur_p_idx = 0usize;
    let mut p_clean_entry = true;
    let mut all_prefix_clean = true;
    let mut p_entry_stack = delim_state.entries.clone();
    let mut p_entry_delims = delim_stats(&p_entry_stack).top_delim_count;
    let mut p_untouched_delims = p_entry_delims;
    let mut p_exposed_delim = 0u32;
    let mut p_exposed_word = 0u32;
    let mut p_word_broken = false;
    let mut p_lead_word_break = false;
    let mut last_item_end = ctx.host.start;

    for item in &items {
        let item_bounds = match item {
            LexItem::PlainText { bounds, .. }
            | LexItem::Atom { bounds, .. }
            | LexItem::BracketOpen { bounds, .. }
            | LexItem::BracketClose { bounds, .. }
            | LexItem::DelimRun { bounds, .. } => *bounds,
        };

        if let Some((ref mut sa, wc)) = slice_opt {
            while cur_p_idx + 1 < wc.len().saturating_sub(1)
                && item_bounds.start >= wc[cur_p_idx + 1]
            {
                let seam_pos = wc[cur_p_idx + 1];
                let clean_exit = p_clean_entry && scope_depth == 0 && last_item_end <= seam_pos;
                if clean_exit {
                    let p_popped = p_entry_delims.saturating_sub(p_untouched_delims);
                    let cut_idx = if p_popped == 0 {
                        p_entry_stack.count()
                    } else {
                        delim_prefix_item_count(&p_entry_stack, p_untouched_delims)
                    };
                    let mut p_pushed = delim_state.entries.suffix(cut_idx);
                    if p_lead_word_break {
                        p_pushed = concat_delim(&one_word_break(), &p_pushed);
                    }
                    let d_tr = DelimTransfer {
                        is_non_vacant: true,
                        flow: DelimFlow {
                            popped_delims: p_popped,
                            exposed_delim_close_mask: p_exposed_delim,
                            exposed_word_close_mask: p_exposed_word,
                        },
                        pushed: p_pushed,
                    };
                    sa.set_piece_transfers(cur_p_idx, None, Some(d_tr), None);
                } else {
                    all_prefix_clean = false;
                }

                cur_p_idx += 1;
                p_clean_entry = scope_depth == 0 && last_item_end <= seam_pos;
                if p_clean_entry && all_prefix_clean {
                    delim_state = sa.load_delim_state(ctx.host, seam_pos);
                }
                p_entry_stack = delim_state.entries.clone();
                p_entry_delims = delim_stats(&p_entry_stack).top_delim_count;
                p_untouched_delims = p_entry_delims;
                p_exposed_delim = 0;
                p_exposed_word = 0;
                p_word_broken = false;
                p_lead_word_break = false;
            }
        }

        let item_owner = if slice_opt.is_some() {
            OwnerId((cur_p_idx + 1) as u64)
        } else {
            ctx.piece_owner
        };

        match item {
            LexItem::PlainText {
                bounds,
                has_word_space,
            } => {
                if bounds.end == bounds.start + 1
                    && ctx.text.byte_at(bounds.start) == Some(b';')
                    && active_scopes
                        .last()
                        .is_some_and(|s| s.is_cite_sec && s.unpaired_bra_depth == 0)
                {
                    delim_state.entries = reset_top_scope_floor(&delim_state.entries);
                    if let Some(top) = active_scopes.last_mut() {
                        top.seen_sec_key = false;
                    }
                }
                if *has_word_space {
                    delim_state.entries = push_idempotent_word_break(&delim_state.entries);
                    saw_word_break = true;
                    if scope_depth == 0 {
                        word_broken_since_entry = true;
                        p_word_broken = true;
                        if delim_stats(&delim_state.entries).top_delim_count == p_untouched_delims {
                            p_lead_word_break = true;
                        }
                    }
                }
            }
            LexItem::Atom {
                state,
                has_word_break,
                ..
            } => {
                if state.rule == RuleId::CITATION_INLINE
                    && (state.flag & 0xFF) < 5
                    && active_scopes.last().is_some_and(|s| {
                        s.is_cite_sec && s.unpaired_bra_depth == 0 && !s.seen_sec_key
                    })
                {
                    delim_state.entries = reset_top_scope_floor(&delim_state.entries);
                    if let Some(top) = active_scopes.last_mut() {
                        top.seen_sec_key = true;
                    }
                }
                if *has_word_break
                    || state.rule == RuleId::SOFT_BREAK
                    || state.rule == RuleId::HARD_BREAK_SPACE
                    || state.rule == RuleId::HARD_BREAK_ESCAPE
                {
                    delim_state.entries = push_idempotent_word_break(&delim_state.entries);
                    saw_word_break = true;
                    if scope_depth == 0 {
                        word_broken_since_entry = true;
                        p_word_broken = true;
                        if delim_stats(&delim_state.entries).top_delim_count == p_untouched_delims {
                            p_lead_word_break = true;
                        }
                    }
                }
            }
            LexItem::BracketOpen { ord, .. } => {
                if let Some(&f_idx) = formed_at_open.get(ord) {
                    let f_state = formed[f_idx].state;
                    let is_cite_sec = f_state.rule == RuleId::CITATION_INLINE
                        && matches!(f_state.flag & 0xFF, 5 | 6);
                    delim_state.entries = push_scope_floor(&delim_state.entries, item_owner, *ord);
                    scope_depth += 1;
                    active_scopes.push(ActiveScope {
                        is_cite_sec,
                        seen_sec_key: false,
                        unpaired_bra_depth: 0,
                    });
                } else if let Some(top) = active_scopes.last_mut() {
                    top.unpaired_bra_depth += 1;
                }
            }
            LexItem::BracketClose { ord, .. } => {
                if let Some(&f_idx) = formed_at_close.get(ord) {
                    last_item_end = last_item_end.max(formed[f_idx].suffix_end);
                    let mut had_wb = false;
                    if let Some((before_floor, _, _, inner_wb)) =
                        split_last_scope_floor(&delim_state.entries)
                    {
                        delim_state.entries = before_floor;
                        had_wb = inner_wb;
                    }
                    scope_depth = scope_depth.saturating_sub(1);
                    let _ = active_scopes.pop();
                    if had_wb {
                        delim_state.entries = push_idempotent_word_break(&delim_state.entries);
                        saw_word_break = true;
                        if scope_depth == 0 {
                            word_broken_since_entry = true;
                            p_word_broken = true;
                            if delim_stats(&delim_state.entries).top_delim_count
                                == p_untouched_delims
                            {
                                p_lead_word_break = true;
                            }
                        }
                    }
                } else if let Some(top) = active_scopes.last_mut() {
                    top.unpaired_bra_depth = top.unpaired_bra_depth.saturating_sub(1);
                }
            }
            LexItem::DelimRun { ord, token, .. } => {
                let mut rem = token.run_len;
                let min_take = if (token.flag & DELIM_MIN_TWO) != 0 {
                    2
                } else {
                    1
                };
                if token.can_close && scope_depth == 0 && local_delims_above_entry == 0 {
                    let (want_open, want_word) = delim_close_compat_masks(*token);
                    exposed_delim_mask |= want_open;
                    if !word_broken_since_entry {
                        exposed_word_mask |= want_word;
                    }
                }

                while token.can_close && rem >= min_take {
                    if let Some(matched) = match_delim_closer(&delim_state.entries, *token, rem) {
                        let open = matched.open;
                        let take = matched.take;
                        rem -= take;
                        let open_left = open.rem_len - take;
                        delim_rem.insert(open.local_ord, open_left);

                        if scope_depth == 0 {
                            let before_count = delim_stats(&matched.before_open).top_delim_count;
                            if before_count < p_untouched_delims {
                                let (want_open, want_word) = delim_close_compat_masks(*token);
                                p_exposed_delim |= want_open;
                                if !p_word_broken {
                                    p_exposed_word |= want_word;
                                }
                                p_untouched_delims = before_count;
                            }
                        }

                        let pair_ahead = if let Some((ref sa, _)) = slice_opt {
                            Some(SpanAhead::of(&**sa))
                        } else {
                            ahead_opt
                        };
                        let pair_state = resolve_delim_pair_state(
                            ctx,
                            pair_ahead,
                            local_ahead,
                            open.token,
                            *token,
                            take,
                            &mut sink,
                        );
                        let pair_id = next_pair_id;
                        next_pair_id += 1;
                        delim_uses.push(DelimUse {
                            delim_ord: open.local_ord,
                            take,
                            is_open: true,
                            pair_id,
                            rule: pair_state.rule,
                            state: pair_state,
                        });
                        delim_uses.push(DelimUse {
                            delim_ord: *ord,
                            take,
                            is_open: false,
                            pair_id,
                            rule: pair_state.rule,
                            state: pair_state,
                        });

                        let mut next_tree = matched.before_open;
                        let touched_piece_entry = scope_depth == 0
                            && delim_stats(&next_tree).top_delim_count < p_entry_delims;
                        if open_left >= min_take && open.token.can_open {
                            next_tree = push_delim(
                                &next_tree,
                                StackDelim {
                                    rem_len: open_left,
                                    ..open
                                },
                            );
                        } else if scope_depth == 0 {
                            if local_delims_above_entry > 0 {
                                local_delims_above_entry -= 1;
                            } else {
                                popped_delims_from_entry += 1;
                            }
                        }
                        if matched.inner_had_word_break {
                            next_tree = push_idempotent_word_break(&next_tree);
                            saw_word_break = true;
                            if scope_depth == 0 {
                                word_broken_since_entry = true;
                                if !touched_piece_entry {
                                    p_word_broken = true;
                                    if delim_stats(&next_tree).top_delim_count == p_untouched_delims
                                    {
                                        p_lead_word_break = true;
                                    }
                                }
                            }
                        }
                        delim_state.entries = next_tree;
                    } else {
                        if scope_depth == 0 {
                            let (want_open, want_word) = delim_close_compat_masks(*token);
                            exposed_delim_mask |= want_open;
                            if !word_broken_since_entry {
                                exposed_word_mask |= want_word;
                            }
                            p_exposed_delim |= want_open;
                            if !p_word_broken {
                                p_exposed_word |= want_word;
                            }
                        }
                        break;
                    }
                }

                delim_rem.insert(*ord, rem);
                if token.can_open && rem >= min_take {
                    delim_state.entries = push_delim(
                        &delim_state.entries,
                        StackDelim {
                            piece_owner: item_owner,
                            local_ord: *ord,
                            rem_len: rem,
                            token: *token,
                        },
                    );
                    if scope_depth == 0 {
                        local_delims_above_entry += 1;
                    }
                }
            }
        }
        last_item_end = last_item_end.max(item_bounds.end);
    }

    // Finalize trailing piece(s) in `slice_opt` after the last `LexItem`.
    if let Some((ref mut sa, wc)) = slice_opt {
        while cur_p_idx < wc.len().saturating_sub(1) {
            let seam_pos = wc[cur_p_idx + 1];
            let clean_exit = p_clean_entry && scope_depth == 0 && last_item_end <= seam_pos;
            if clean_exit {
                let p_popped = p_entry_delims.saturating_sub(p_untouched_delims);
                let cut_idx = if p_popped == 0 {
                    p_entry_stack.count()
                } else {
                    delim_prefix_item_count(&p_entry_stack, p_untouched_delims)
                };
                let mut p_pushed = delim_state.entries.suffix(cut_idx);
                if p_lead_word_break {
                    p_pushed = concat_delim(&one_word_break(), &p_pushed);
                }
                let d_tr = DelimTransfer {
                    is_non_vacant: true,
                    flow: DelimFlow {
                        popped_delims: p_popped,
                        exposed_delim_close_mask: p_exposed_delim,
                        exposed_word_close_mask: p_exposed_word,
                    },
                    pushed: p_pushed,
                };
                sa.set_piece_transfers(cur_p_idx, None, Some(d_tr), None);
            } else {
                all_prefix_clean = false;
            }

            cur_p_idx += 1;
            if cur_p_idx < wc.len().saturating_sub(1) {
                p_clean_entry = scope_depth == 0 && last_item_end <= seam_pos;
                if p_clean_entry && all_prefix_clean {
                    delim_state = sa.load_delim_state(ctx.host, seam_pos);
                }
                p_entry_stack = delim_state.entries.clone();
                p_entry_delims = delim_stats(&p_entry_stack).top_delim_count;
                p_untouched_delims = p_entry_delims;
                p_exposed_delim = 0;
                p_exposed_word = 0;
                p_lead_word_break = false;
            }
        }
    }

    out.delim_flow = DelimFlow {
        popped_delims: popped_delims_from_entry,
        exposed_delim_close_mask: exposed_delim_mask,
        exposed_word_close_mask: exposed_word_mask,
    };
    out.exit_delims = delim_state;

    // Assemble ordered `DraftEvent` stream from Stage A + Stage B pairs, then run Stage C email scan.
    let mut uses_per_ord: BTreeMap<u32, Vec<DelimUse>> = BTreeMap::new();
    for u in delim_uses {
        uses_per_ord.entry(u.delim_ord).or_default().push(u);
    }

    for item in items {
        match item {
            LexItem::PlainText { bounds, .. } => {
                out.events.push(DraftEvent::Leaf {
                    bounds,
                    tag: RecTag::CONTENT,
                    flag: 0,
                    rule_or_depth: 0,
                    text_slot: NONE_LINK,
                });
            }
            LexItem::Atom {
                bounds,
                state,
                events,
                ..
            } => {
                if state.rule == RuleId::SOFT_BREAK {
                    out.events.extend(events);
                } else {
                    out.events.push(DraftEvent::Enter {
                        start: bounds.start,
                        state,
                    });
                    out.events.extend(events);
                    out.events.push(DraftEvent::Exit {
                        end: bounds.end,
                        rule: state.rule,
                    });
                }
            }
            LexItem::BracketOpen {
                ord, bounds, rule, ..
            } => {
                if let Some(&fb_idx) = formed_at_open.get(&ord) {
                    let fb = &formed[fb_idx];
                    let open_len = bounds.end.saturating_sub(bounds.start);
                    let take = if fb.open_take == 0 || fb.open_take > open_len {
                        open_len
                    } else {
                        fb.open_take
                    };
                    let pair_open_start = bounds.end - take;
                    if bounds.start < pair_open_start {
                        out.events.push(DraftEvent::Leaf {
                            bounds: Bounds::new(bounds.start, pair_open_start),
                            tag: RecTag::CONTENT,
                            flag: 0,
                            rule_or_depth: rule.0,
                            text_slot: NONE_LINK,
                        });
                    }
                    out.events.push(DraftEvent::Enter {
                        start: pair_open_start,
                        state: fb.state,
                    });
                    out.events.push(DraftEvent::Leaf {
                        bounds: Bounds::new(pair_open_start, bounds.end),
                        tag: RecTag::delimiter(MarkRole::Open, MarkState::Paired),
                        flag: 0,
                        rule_or_depth: fb.state.rule.0,
                        text_slot: NONE_LINK,
                    });
                } else {
                    let state = if unresolved_ords.contains_key(&ord) {
                        MarkState::Unresolved
                    } else {
                        MarkState::Unclosed
                    };
                    out.events.push(DraftEvent::Leaf {
                        bounds,
                        tag: RecTag::delimiter(MarkRole::Open, state),
                        flag: 0,
                        rule_or_depth: rule.0,
                        text_slot: NONE_LINK,
                    });
                }
            }
            LexItem::BracketClose {
                ord, bounds, rule, ..
            } => {
                if let Some(&fb_idx) = formed_at_close.get(&ord) {
                    let fb = &formed[fb_idx];
                    let role = if fb.suffix_end > bounds.end {
                        MarkRole::Inner
                    } else {
                        MarkRole::Close
                    };
                    out.events.push(DraftEvent::Leaf {
                        bounds,
                        tag: RecTag::delimiter(role, MarkState::Paired),
                        flag: 0,
                        rule_or_depth: fb.state.rule.0,
                        text_slot: NONE_LINK,
                    });
                    out.events.extend(fb.suffix_events.iter().cloned());
                    out.events.push(DraftEvent::Exit {
                        end: fb.suffix_end,
                        rule: fb.state.rule,
                    });
                } else {
                    let state = if unresolved_ords.contains_key(&ord) {
                        MarkState::Unresolved
                    } else {
                        MarkState::Unmatched
                    };
                    out.events.push(DraftEvent::Leaf {
                        bounds,
                        tag: RecTag::delimiter(MarkRole::Close, state),
                        flag: 0,
                        rule_or_depth: rule.0,
                        text_slot: NONE_LINK,
                    });
                }
            }
            LexItem::DelimRun { ord, bounds, token } => {
                emit_resolved_delim_run(ord, bounds, token, &mut uses_per_ord, &mut out.events);
            }
        }
    }

    // Stage C: Decoded `EmailStats`-bounded email autolink post-pass outside formed `Link`s.
    if ctx.table.has_feature(Feature::AutolinkLiteral) && ctx.table.has_rule(RuleId::TEXT_POST) {
        if let Some((ref mut sa, wc)) = slice_opt {
            let piece_stats =
                compute_piece_decoded_email_stats(ctx.text, &out.events, &out.texts, wc);
            for (p_idx, e_stats) in piece_stats.into_iter().enumerate() {
                sa.set_piece_transfers(p_idx, None, None, Some(e_stats));
            }
            let has_any_decoded_at = sa.tree().stats().is_some_and(|s| s.email.has_at);
            if has_any_decoded_at {
                out.email_stats =
                    resolve_email_autolinks(ctx.text, &mut out.events, &mut out.texts);
            } else {
                out.email_stats = sa.tree().stats().map(|s| s.email).unwrap_or_default();
            }
        } else {
            out.email_stats = resolve_email_autolinks(ctx.text, &mut out.events, &mut out.texts);
        }
    }

    let _ = formed.first().map(|f| (f.open_bounds, f.close_bounds));
    (out, saw_word_break)
}

fn compute_piece_decoded_email_stats(
    store: &TextStore,
    events: &[DraftEvent],
    texts: &[Box<str>],
    work_cuts: &[usize],
) -> Vec<EmailStats> {
    let piece_count = work_cuts.len().saturating_sub(1);
    let mut per_piece = vec![
        EmailStats {
            all_email_chars: true,
            ..EmailStats::default()
        };
        piece_count
    ];
    if piece_count == 0 {
        return per_piece;
    }

    let piece_of = |offset: usize| -> usize {
        let idx = work_cuts.partition_point(|&c| c <= offset);
        idx.saturating_sub(1).min(piece_count - 1)
    };

    let mut opaque_depth = 0usize;
    let mut opaque_stack: Vec<(RuleId, bool)> = Vec::new();
    let mut idx = 0usize;

    while idx < events.len() {
        match &events[idx] {
            DraftEvent::Enter { start, state }
                if !matches!(state.rule, RuleId::CHAR_ESCAPE | RuleId::CHAR_REFERENCE) =>
            {
                let is_opaque = is_opaque_email_state(*state);
                if is_opaque {
                    opaque_depth += 1;
                }
                opaque_stack.push((state.rule, is_opaque));
                let p_idx = piece_of(*start);
                per_piece[p_idx] = per_piece[p_idx].combine(EmailStats::from_decoded(b" "));
                idx += 1;
                continue;
            }
            DraftEvent::Exit { end, rule }
                if !matches!(*rule, RuleId::CHAR_ESCAPE | RuleId::CHAR_REFERENCE) =>
            {
                if let Some(pos) = opaque_stack.iter().rposition(|(r, _)| r == rule) {
                    let (_, was_opaque) = opaque_stack.remove(pos);
                    if was_opaque {
                        opaque_depth = opaque_depth.saturating_sub(1);
                    }
                }
                let p_idx = piece_of(end.saturating_sub(1));
                per_piece[p_idx] = per_piece[p_idx].combine(EmailStats::from_decoded(b" "));
                idx += 1;
                continue;
            }
            DraftEvent::Leaf {
                bounds,
                tag,
                rule_or_depth,
                ..
            } if is_embed_label_end(*tag, *rule_or_depth) => {
                if let Some((_, ref mut was_opaque)) = opaque_stack
                    .iter_mut()
                    .rev()
                    .find(|(r, _)| *r == RuleId::IMAGE_START)
                {
                    if !*was_opaque {
                        *was_opaque = true;
                        opaque_depth += 1;
                    }
                }
                let p_idx = piece_of(bounds.start);
                per_piece[p_idx] = per_piece[p_idx].combine(EmailStats::from_decoded(b" "));
                idx += 1;
                continue;
            }
            _ => {}
        }

        if opaque_depth == 0 {
            if let Some((pieces, decoded, next_idx)) = collect_email_run(store, events, texts, idx)
            {
                for (k, ep) in pieces.iter().enumerate() {
                    let dec_end = pieces.get(k + 1).map_or(decoded.len(), |n| n.decoded_start);
                    let p_idx = piece_of(ep.bounds.start);
                    let chunk_stats = EmailStats::from_decoded(&decoded[ep.decoded_start..dec_end]);
                    per_piece[p_idx] = per_piece[p_idx].combine(chunk_stats);
                }
                idx = next_idx;
                continue;
            }
        }

        let ev_pos = match &events[idx] {
            DraftEvent::Enter { start, .. } => *start,
            DraftEvent::Exit { end, .. } => end.saturating_sub(1),
            DraftEvent::Leaf { bounds, .. } => bounds.start,
            DraftEvent::Host(h) => h.bounds.start,
        };
        let p_idx = piece_of(ev_pos);
        per_piece[p_idx] = per_piece[p_idx].combine(EmailStats::from_decoded(b" "));
        idx += 1;
    }

    per_piece
}

fn resolve_delim_pair_state(
    ctx: &InlineCtx<'_>,
    ahead_opt: Option<SpanAhead<'_>>,
    local_ahead: &StoreAhead<'_>,
    open_tok: PairToken,
    close_tok: PairToken,
    take: usize,
    sink: &mut InlineSink,
) -> ElemState {
    if let Some(spec) = ctx.table.spec_of(open_tok.rule) {
        if let Some(hooks) = spec.inline {
            if let Some(pair_fn) = hooks.pair {
                sink.clear();
                let ahead = ahead_opt.unwrap_or_else(|| SpanAhead::of(local_ahead));
                let mut open_in = open_tok;
                let mut close_in = close_tok;
                open_in.run_len = take;
                close_in.run_len = take;
                let mut check = PairCheck {
                    features: ctx.table.features_mask(),
                    cursor: ctx.text.cursor_in(Bounds::new(ctx.host.end, ctx.host.end)),
                    host_bounds: ctx.host,
                    open_bounds: None,
                    close_bounds: Bounds::new(ctx.host.end, ctx.host.end),
                    has_inner_link: false,
                    cite_spans: &[],
                    cite_from: ctx.host.end,
                    ahead,
                    defs: ctx.defs,
                    sink,
                };
                if let PairVerdict::Paired { state, .. } = pair_fn(&mut check, open_in, close_in) {
                    return state;
                }
            }
        }
    }
    ElemState {
        rule: open_tok.rule,
        flag: u16::try_from(take).unwrap_or(1),
        word_a: u32::from(open_tok.group),
        word_b: 0,
        aux: NONE_LINK,
    }
}

fn emit_resolved_delim_run(
    ord: u32,
    bounds: Bounds,
    token: PairToken,
    uses_per_ord: &mut BTreeMap<u32, Vec<DelimUse>>,
    out: &mut Vec<DraftEvent>,
) {
    let Some(mut uses) = uses_per_ord.remove(&ord) else {
        emit_leftover_delim(bounds, token, out);
        return;
    };

    // Closing slices consume from left-to-right (inner edge of closer), sorted in pair creation order;
    // opening slices consume from right-to-left (inner edge of opener), so earlier pairs sit innermost
    // on the right and later pairs wrap them on the left!
    let mut closers: Vec<DelimUse> = uses.iter().copied().filter(|u| !u.is_open).collect();
    let mut openers: Vec<DelimUse> = uses.drain(..).filter(|u| u.is_open).collect();
    closers.sort_by_key(|u| u.pair_id);
    // Outermost opener (highest `pair_id`) sits farthest left in the byte range!
    openers.sort_by_key(|b| core::cmp::Reverse(b.pair_id));

    let mut left_pos = bounds.start;
    for c in closers {
        let end = (left_pos + c.take).min(bounds.end);
        out.push(DraftEvent::Leaf {
            bounds: Bounds::new(left_pos, end),
            tag: RecTag::delimiter(MarkRole::Close, MarkState::Paired),
            flag: 0,
            rule_or_depth: c.rule.0,
            text_slot: NONE_LINK,
        });
        out.push(DraftEvent::Exit { end, rule: c.rule });
        left_pos = end;
    }

    let total_open_take: usize = openers.iter().map(|o| o.take).sum();
    let open_start = bounds.end.saturating_sub(total_open_take).max(left_pos);
    if left_pos < open_start {
        emit_leftover_delim(Bounds::new(left_pos, open_start), token, out);
    }

    let mut cur_open = open_start;
    for o in openers {
        let end = (cur_open + o.take).min(bounds.end);
        out.push(DraftEvent::Enter {
            start: cur_open,
            state: o.state,
        });
        out.push(DraftEvent::Leaf {
            bounds: Bounds::new(cur_open, end),
            tag: RecTag::delimiter(MarkRole::Open, MarkState::Paired),
            flag: 0,
            rule_or_depth: o.rule.0,
            text_slot: NONE_LINK,
        });
        cur_open = end;
    }
}

fn emit_leftover_delim(bounds: Bounds, token: PairToken, out: &mut Vec<DraftEvent>) {
    if bounds.start >= bounds.end {
        return;
    }
    let min_take = if (token.flag & DELIM_MIN_TWO) != 0 {
        2
    } else {
        1
    };
    let rem = bounds.end - bounds.start;
    let tag = if rem >= min_take && token.can_open {
        RecTag::delimiter(MarkRole::Open, MarkState::Unclosed)
    } else if rem >= min_take && token.can_close {
        RecTag::delimiter(MarkRole::Close, MarkState::Unmatched)
    } else {
        RecTag::LITERAL
    };
    out.push(DraftEvent::Leaf {
        bounds,
        tag,
        flag: 0,
        rule_or_depth: token.rule.0,
        text_slot: NONE_LINK,
    });
}

#[inline]
fn shift_aux_slot(aux: u32, text_base: u32, attr_base: u32) -> u32 {
    if aux == NONE_LINK {
        NONE_LINK
    } else if (aux & (1u32 << 31)) != 0 {
        let raw = aux & !(1u32 << 31);
        (1u32 << 31) | (attr_base + raw)
    } else {
        aux + text_base
    }
}

#[allow(clippy::cast_possible_truncation)]
fn remap_sink_slots(
    outer_state: &mut ElemState,
    sink: &mut InlineSink,
    out_texts: &mut Vec<Box<str>>,
    out_attrs: &mut Vec<Attributes>,
) -> Vec<DraftEvent> {
    let text_base = out_texts.len() as u32;
    let attr_base = out_attrs.len() as u32;
    out_texts.append(&mut sink.texts);
    out_attrs.append(&mut sink.attrs);
    outer_state.aux = shift_aux_slot(outer_state.aux, text_base, attr_base);

    let mut mapped = core::mem::take(&mut sink.events);
    for ev in &mut mapped {
        match ev {
            DraftEvent::Enter { state, .. } => {
                state.aux = shift_aux_slot(state.aux, text_base, attr_base);
            }
            DraftEvent::Leaf { text_slot, .. } if *text_slot != NONE_LINK => {
                *text_slot += text_base;
            }
            _ => {}
        }
    }
    mapped
}

fn prev_inline_scalar(
    text: &TextStore,
    host_start: usize,
    holes: &[Bounds],
    pos: usize,
) -> Option<char> {
    if pos <= host_start {
        return None;
    }
    let mut probe_end = pos;
    let idx = holes.partition_point(|h| h.end < probe_end);
    if let Some(hole) = holes.get(idx) {
        if hole.end == probe_end {
            probe_end = hole.start;
        }
    }
    if probe_end <= host_start {
        return None;
    }
    let cur = text.cursor_in(Bounds::new(host_start, probe_end));
    cur.prev_char_at(host_start, probe_end)
}

fn plain_range_has_word_space(
    store: &TextStore,
    bounds: Bounds,
    prev_slash_at_start: bool,
) -> bool {
    let mut prev_slash = prev_slash_at_start;
    let mut p = bounds.start;
    while p < bounds.end {
        let b = store.byte_at(p).unwrap_or(0);
        if b == b'\t' || (b == b' ' && !prev_slash) {
            return true;
        }
        prev_slash = b == b'\\';
        p += 1;
    }
    false
}

const fn is_link_rule(rule: RuleId) -> bool {
    matches!(
        rule,
        RuleId::LINK_START
            | RuleId::AUTOLINK
            | RuleId::AUTOLINK_LITERAL
            | RuleId::CROSS_LINK
            | RuleId::EMAIL_AUTOLINK
    )
}

const fn is_inline_note_rule(rule: RuleId) -> bool {
    rule.0 == RuleId::INLINE_NOTE_START.0
}

#[derive(Clone, Debug)]
struct EmailPiece {
    event_start: usize,
    event_end: usize,
    bounds: Bounds,
    decoded_start: usize,
    is_plain_data: bool,
}

fn is_opaque_email_state(state: ElemState) -> bool {
    matches!(
        state.rule,
        RuleId::LINK_START
            | RuleId::AUTOLINK
            | RuleId::AUTOLINK_LITERAL
            | RuleId::EMAIL_AUTOLINK
            | RuleId::CODE_INLINE
            | RuleId::FORMULA_INLINE
            | RuleId::FORMULA_ESCAPE
            | RuleId::HTML_INLINE
            | RuleId::COMMENT_INLINE
            | RuleId::CROSS_LINK
            | RuleId::ATTRIBUTES_INLINE
            | RuleId::FOOTNOTE_CALL_START
            | RuleId::DIRECTIVE_INLINE
            | RuleId::TOPIC_INLINE
    ) || (state.rule == RuleId::CITATION_INLINE && (state.flag & 0xFF) < 5)
}

fn reset_top_scope_floor(tree: &SumTree<DelimEntry>) -> SumTree<DelimEntry> {
    if let Some((before_floor, owner, ord, inner_wb)) = split_last_scope_floor(tree) {
        let reset = push_scope_floor(&before_floor, owner, ord);
        if inner_wb {
            push_idempotent_word_break(&reset)
        } else {
            reset
        }
    } else {
        tree.clone()
    }
}

fn is_embed_label_end(tag: RecTag, rule_or_depth: u16) -> bool {
    rule_or_depth == RuleId::IMAGE_START.0
        && matches!(
            tag.as_delimiter(),
            Some((MarkRole::Inner | MarkRole::Close, MarkState::Paired))
        )
}

/// Decodes post-Stage-B `{Content, Literal/Unclosed/Unmatched Delimiter, CharEscape, CharReference}`
/// runs outside formed `Link`s and non-prose inline atoms, computes [`EmailStats`], and wraps valid
/// GFM email addresses in `RuleId::EMAIL_AUTOLINK` without mutating unrelated tokens.
#[allow(clippy::cast_possible_truncation)]
fn resolve_email_autolinks(
    store: &TextStore,
    events: &mut Vec<DraftEvent>,
    out_texts: &mut Vec<Box<str>>,
) -> EmailStats {
    let mut stats = EmailStats {
        all_email_chars: true,
        ..EmailStats::default()
    };
    let mut out: Vec<DraftEvent> = Vec::with_capacity(events.len());
    let mut opaque_depth = 0usize;
    let mut opaque_stack: Vec<(RuleId, bool)> = Vec::new();
    let mut idx = 0usize;

    while idx < events.len() {
        match &events[idx] {
            DraftEvent::Enter { state, .. }
                if !matches!(state.rule, RuleId::CHAR_ESCAPE | RuleId::CHAR_REFERENCE) =>
            {
                let is_opaque = is_opaque_email_state(*state);
                if is_opaque {
                    opaque_depth += 1;
                }
                opaque_stack.push((state.rule, is_opaque));
                stats = stats.combine(EmailStats::from_decoded(b" "));
                out.push(events[idx].clone());
                idx += 1;
                continue;
            }
            DraftEvent::Exit { rule, .. }
                if !matches!(*rule, RuleId::CHAR_ESCAPE | RuleId::CHAR_REFERENCE) =>
            {
                if let Some(pos) = opaque_stack.iter().rposition(|(r, _)| r == rule) {
                    let (_, was_opaque) = opaque_stack.remove(pos);
                    if was_opaque {
                        opaque_depth = opaque_depth.saturating_sub(1);
                    }
                }
                stats = stats.combine(EmailStats::from_decoded(b" "));
                out.push(events[idx].clone());
                idx += 1;
                continue;
            }
            DraftEvent::Leaf {
                tag, rule_or_depth, ..
            } if is_embed_label_end(*tag, *rule_or_depth) => {
                if let Some((_, ref mut was_opaque)) = opaque_stack
                    .iter_mut()
                    .rev()
                    .find(|(r, _)| *r == RuleId::IMAGE_START)
                {
                    if !*was_opaque {
                        *was_opaque = true;
                        opaque_depth += 1;
                    }
                }
                stats = stats.combine(EmailStats::from_decoded(b" "));
                out.push(events[idx].clone());
                idx += 1;
                continue;
            }
            _ => {}
        }

        if opaque_depth == 0 {
            if let Some((pieces, decoded, next_idx)) =
                collect_email_run(store, events, out_texts, idx)
            {
                let run_stats = EmailStats::from_decoded(&decoded);
                stats = stats.combine(run_stats);
                if run_stats.has_at {
                    let found = find_decoded_emails(&decoded);
                    if !found.is_empty() {
                        splice_found_emails(
                            store, events, out_texts, &pieces, &decoded, &found, &mut out,
                        );
                        idx = next_idx;
                        continue;
                    }
                }
                out.extend_from_slice(&events[idx..next_idx]);
                idx = next_idx;
                continue;
            }
        }

        stats = stats.combine(EmailStats::from_decoded(b" "));
        out.push(events[idx].clone());
        idx += 1;
    }

    *events = out;
    stats
}

fn collect_email_run(
    store: &TextStore,
    events: &[DraftEvent],
    texts: &[Box<str>],
    start_idx: usize,
) -> Option<(Vec<EmailPiece>, Vec<u8>, usize)> {
    let mut pieces = Vec::new();
    let mut decoded = Vec::new();
    let mut idx = start_idx;

    while idx < events.len() {
        match &events[idx] {
            DraftEvent::Leaf {
                bounds,
                tag,
                text_slot,
                ..
            } => {
                let is_data = *tag == RecTag::CONTENT
                    || *tag == RecTag::LITERAL
                    || tag
                        .as_delimiter()
                        .is_some_and(|(_, st)| st != MarkState::Paired);
                if !is_data {
                    break;
                }
                let dec_at = decoded.len();
                if *text_slot == NONE_LINK {
                    store.read_into(*bounds, &mut decoded);
                    pieces.push(EmailPiece {
                        event_start: idx,
                        event_end: idx + 1,
                        bounds: *bounds,
                        decoded_start: dec_at,
                        is_plain_data: true,
                    });
                } else {
                    if let Some(val) = texts.get(*text_slot as usize) {
                        decoded.extend_from_slice(val.as_bytes());
                    }
                    pieces.push(EmailPiece {
                        event_start: idx,
                        event_end: idx + 1,
                        bounds: *bounds,
                        decoded_start: dec_at,
                        is_plain_data: false,
                    });
                }
                idx += 1;
            }
            DraftEvent::Enter { state, .. }
                if matches!(state.rule, RuleId::CHAR_ESCAPE | RuleId::CHAR_REFERENCE) =>
            {
                let rule = state.rule;
                let mut close_idx = idx + 1;
                let mut span_start = usize::MAX;
                let mut span_end = 0usize;
                while close_idx < events.len() {
                    match &events[close_idx] {
                        DraftEvent::Leaf { bounds, .. } => {
                            span_start = span_start.min(bounds.start);
                            span_end = span_end.max(bounds.end);
                        }
                        DraftEvent::Exit { rule: r, end } if *r == rule => {
                            span_end = span_end.max(*end);
                            break;
                        }
                        _ => {}
                    }
                    close_idx += 1;
                }
                if close_idx >= events.len() || span_start > span_end {
                    break;
                }
                let dec_at = decoded.len();
                let bounds = Bounds::new(span_start, span_end);
                if rule == RuleId::CHAR_ESCAPE {
                    if let Some(last) = store.byte_at(bounds.end.saturating_sub(1)) {
                        decoded.push(last);
                    }
                } else {
                    let raw = store.slice_str(bounds);
                    if let Some((val, _)) = decode_at(&raw, 0) {
                        decoded.extend_from_slice(val.as_bytes());
                    } else {
                        decoded.extend_from_slice(raw.as_bytes());
                    }
                }
                pieces.push(EmailPiece {
                    event_start: idx,
                    event_end: close_idx + 1,
                    bounds,
                    decoded_start: dec_at,
                    is_plain_data: false,
                });
                idx = close_idx + 1;
            }
            _ => break,
        }
    }

    if pieces.is_empty() {
        None
    } else {
        Some((pieces, decoded, idx))
    }
}

/// `(start_in_decoded, end_in_decoded, proto_flag)` where `proto_flag`: `0 = mailto_implicit`,
/// `1 = mailto_explicit`, `2 = xmpp_explicit`.
fn find_decoded_emails(bytes: &[u8]) -> Vec<(usize, usize, u16)> {
    let mut spans = Vec::new();
    let mut at = 0usize;
    let mut floor = 0usize;

    while at < bytes.len() {
        if bytes[at] == b'@' {
            let mut user_start = at;
            while user_start > floor && is_atext_byte(bytes[user_start - 1]) {
                user_start -= 1;
            }
            if user_start < at {
                let (full_start, proto_flag) = scan_email_proto(bytes, floor, user_start);
                if let Some(end) = scan_email_domain(bytes, at + 1, proto_flag == 2) {
                    spans.push((full_start, end, proto_flag));
                    at = end;
                    floor = end;
                    continue;
                }
            }
        }
        at += 1;
    }
    spans
}

fn scan_email_proto(bytes: &[u8], floor: usize, user_start: usize) -> (usize, u16) {
    if user_start > floor && bytes[user_start - 1] == b':' {
        let mut p = user_start - 1;
        while p > floor && bytes[p - 1].is_ascii_alphanumeric() {
            p -= 1;
        }
        let scheme = &bytes[p..user_start - 1];
        if scheme == b"xmpp" {
            return (p, 2);
        }
        if scheme == b"mailto" {
            return (p, 1);
        }
    }
    (user_start, 0)
}

fn scan_email_domain(bytes: &[u8], start: usize, is_xmpp: bool) -> Option<usize> {
    let mut idx = start;
    let mut has_dot = false;
    while idx < bytes.len() {
        match bytes[idx] {
            b'-' | b'_' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => {}
            b'/' if is_xmpp => {}
            b'.' if idx + 1 < bytes.len() && bytes[idx + 1].is_ascii_alphanumeric() => {
                has_dot = true;
            }
            _ => break,
        }
        idx += 1;
    }
    if idx > start
        && has_dot
        && matches!(bytes[idx - 1], b'.' | b'A'..=b'Z' | b'a'..=b'z')
        && bytes.get(idx) != Some(&b'@')
    {
        Some(idx)
    } else {
        None
    }
}

#[allow(clippy::cast_possible_truncation)]
fn splice_found_emails(
    _store: &TextStore,
    events: &[DraftEvent],
    out_texts: &mut Vec<Box<str>>,
    pieces: &[EmailPiece],
    decoded: &[u8],
    found: &[(usize, usize, u16)],
    out: &mut Vec<DraftEvent>,
) {
    let mut owner_of = vec![0usize; decoded.len()];
    for (p_idx, p) in pieces.iter().enumerate() {
        let next_dec = pieces
            .get(p_idx + 1)
            .map_or(decoded.len(), |n| n.decoded_start);
        for slot in &mut owner_of[p.decoded_start..next_dec] {
            *slot = p_idx;
        }
    }

    let mut cuts: Vec<(usize, bool, u16, u32)> = Vec::with_capacity(found.len() * 2);
    for &(dec_start, dec_end, proto_flag) in found {
        let head = &pieces[owner_of[dec_start]];
        let tail = &pieces[owner_of[dec_end - 1]];
        let src_from = if head.is_plain_data {
            head.bounds.start + (dec_start - head.decoded_start)
        } else {
            head.bounds.start
        };
        let src_to = if tail.is_plain_data {
            tail.bounds.start + (dec_end - tail.decoded_start)
        } else {
            tail.bounds.end
        };
        let addr_str = core::str::from_utf8(&decoded[dec_start..dec_end]).unwrap_or("");
        let dest = if proto_flag == 0 {
            format!("mailto:{addr_str}")
        } else {
            addr_str.to_string()
        };
        let aux_slot = out_texts.len() as u32;
        out_texts.push(dest.into_boxed_str());
        cuts.push((src_from, true, proto_flag, aux_slot));
        cuts.push((src_to, false, proto_flag, aux_slot));
    }

    let mut cut_idx = 0usize;
    let mut open_emails = 0usize;

    for piece in pieces {
        let mut cur_src = piece.bounds.start;
        while cut_idx < cuts.len() && cuts[cut_idx].0 <= piece.bounds.end {
            let (place, is_enter, proto_flag, aux_slot) = cuts[cut_idx];
            if !is_enter && place > cur_src && piece.is_plain_data && place <= piece.bounds.end {
                out.push(DraftEvent::Leaf {
                    bounds: Bounds::new(cur_src, place),
                    tag: RecTag::CONTENT,
                    flag: 0,
                    rule_or_depth: 0,
                    text_slot: NONE_LINK,
                });
                cur_src = place;
            } else if is_enter && place > cur_src && piece.is_plain_data {
                let prior_ev = &events[piece.event_start];
                if let DraftEvent::Leaf {
                    tag,
                    flag,
                    rule_or_depth,
                    ..
                } = *prior_ev
                {
                    let emit_tag = if open_emails > 0 {
                        RecTag::CONTENT
                    } else {
                        tag
                    };
                    out.push(DraftEvent::Leaf {
                        bounds: Bounds::new(cur_src, place),
                        tag: emit_tag,
                        flag,
                        rule_or_depth,
                        text_slot: NONE_LINK,
                    });
                }
                cur_src = place;
            }
            if !is_enter && !piece.is_plain_data && place == piece.bounds.end && cur_src < place {
                out.extend_from_slice(&events[piece.event_start..piece.event_end]);
                cur_src = place;
            }
            if is_enter && place == piece.bounds.end {
                break;
            }
            if is_enter {
                open_emails += 1;
                out.push(DraftEvent::Enter {
                    start: place,
                    state: ElemState {
                        rule: RuleId::EMAIL_AUTOLINK,
                        flag: proto_flag,
                        word_a: 0,
                        word_b: 0,
                        aux: aux_slot,
                    },
                });
            } else {
                open_emails = open_emails.saturating_sub(1);
                out.push(DraftEvent::Exit {
                    end: place,
                    rule: RuleId::EMAIL_AUTOLINK,
                });
            }
            cut_idx += 1;
        }

        if cur_src < piece.bounds.end {
            if piece.is_plain_data {
                let prior_ev = &events[piece.event_start];
                if let DraftEvent::Leaf {
                    tag,
                    flag,
                    rule_or_depth,
                    ..
                } = *prior_ev
                {
                    let emit_tag = if open_emails > 0 {
                        RecTag::CONTENT
                    } else {
                        tag
                    };
                    out.push(DraftEvent::Leaf {
                        bounds: Bounds::new(cur_src, piece.bounds.end),
                        tag: emit_tag,
                        flag,
                        rule_or_depth,
                        text_slot: NONE_LINK,
                    });
                }
            } else {
                out.extend_from_slice(&events[piece.event_start..piece.event_end]);
            }
        }
    }

    while cut_idx < cuts.len() {
        let (place, is_enter, proto_flag, aux_slot) = cuts[cut_idx];
        if is_enter {
            out.push(DraftEvent::Enter {
                start: place,
                state: ElemState {
                    rule: RuleId::EMAIL_AUTOLINK,
                    flag: proto_flag,
                    word_a: 0,
                    word_b: 0,
                    aux: aux_slot,
                },
            });
        } else {
            out.push(DraftEvent::Exit {
                end: place,
                rule: RuleId::EMAIL_AUTOLINK,
            });
        }
        cut_idx += 1;
    }
}

const fn lex_item_bounds(item: &LexItem) -> Bounds {
    match item {
        LexItem::PlainText { bounds, .. }
        | LexItem::Atom { bounds, .. }
        | LexItem::BracketOpen { bounds, .. }
        | LexItem::BracketClose { bounds, .. }
        | LexItem::DelimRun { bounds, .. } => *bounds,
    }
}

fn settle_cite_tails(text: &TextStore, items: &[LexItem], formed: &mut Vec<FormedBracket>) {
    let has_cite_outer = formed.iter().any(|fb| {
        fb.state.rule == RuleId::CITATION_INLINE && matches!(fb.state.flag & 0xFF, 5 | 6)
    });
    if !has_cite_outer {
        return;
    }

    let mut order: Vec<usize> = (0..formed.len()).collect();
    order.sort_by_key(|&idx| formed[idx].open_ord);
    let mut alive = vec![true; formed.len()];

    for pos_in_order in 0..order.len() {
        let outer_idx = order[pos_in_order];
        if !alive[outer_idx] {
            continue;
        }
        let outer_state = formed[outer_idx].state;
        let outer_kind = outer_state.flag & 0xFF;
        if outer_state.rule != RuleId::CITATION_INLINE || (outer_kind != 5 && outer_kind != 6) {
            continue;
        }

        let outer_open_end = formed[outer_idx].open_bounds.end;
        let outer_close_start = formed[outer_idx].close_bounds.start;
        let outer_is_suffix = ((outer_state.flag >> 10) & 1) != 0;
        let mut cite_count: usize = usize::from(outer_kind == 6 && outer_is_suffix);
        let mut raw_depth = 0usize;
        let mut item_idx = items.partition_point(|it| lex_item_bounds(it).end <= outer_open_end);

        while item_idx < items.len() {
            let item = &items[item_idx];
            let item_bounds = lex_item_bounds(item);
            if item_bounds.start >= outer_close_start {
                break;
            }

            match item {
                LexItem::BracketOpen { ord, .. } => {
                    let tail_order = &order[pos_in_order + 1..];
                    let rel = tail_order.partition_point(|&idx| formed[idx].open_ord < *ord);
                    let found_inner = tail_order
                        .get(rel)
                        .copied()
                        .filter(|&i| alive[i] && formed[i].open_ord == *ord);
                    if let Some(inner_idx) = found_inner {
                        let inner_state = formed[inner_idx].state;
                        let mut skip_to = None;
                        if raw_depth == 0
                            && inner_state.rule == RuleId::CITATION_INLINE
                            && (inner_state.flag & 0xFF) == 6
                            && cite_count == 1
                        {
                            let fb_code = (inner_state.flag >> 8) & 0x3;
                            if fb_code == 2 {
                                formed[inner_idx].state = ElemState {
                                    rule: RuleId::LINK_START,
                                    flag: 1,
                                    word_a: 0,
                                    word_b: 0,
                                    aux: inner_state.aux,
                                };
                                skip_to = Some(formed[inner_idx].suffix_end);
                            } else if fb_code == 1 {
                                formed[inner_idx].state = ElemState {
                                    rule: RuleId::CITATION_INLINE,
                                    flag: 5,
                                    word_a: 0,
                                    word_b: 0,
                                    aux: NONE_LINK,
                                };
                                skip_to = Some(formed[inner_idx].suffix_end);
                            } else {
                                alive[inner_idx] = false;
                                raw_depth += 1;
                            }
                        } else {
                            skip_to = Some(formed[inner_idx].suffix_end);
                        }
                        if let Some(skip_until) = skip_to {
                            let advance = items[item_idx + 1..]
                                .partition_point(|it| lex_item_bounds(it).start < skip_until);
                            item_idx += 1 + advance;
                            continue;
                        }
                    } else {
                        raw_depth += 1;
                    }
                }
                LexItem::BracketClose { .. } => {
                    raw_depth = raw_depth.saturating_sub(1);
                }
                LexItem::Atom { state, .. } => {
                    if raw_depth == 0 && state.rule == RuleId::CITATION_INLINE {
                        cite_count += 1;
                    }
                }
                LexItem::PlainText { bounds, .. } => {
                    if raw_depth == 0 {
                        let mut cur = text.cursor_in(*bounds);
                        while let Some(b) = cur.peek() {
                            if b == b';' {
                                cite_count = 0;
                            }
                            cur.step(1);
                        }
                    }
                }
                LexItem::DelimRun { .. } => {}
            }
            item_idx += 1;
        }
    }

    let mut keep_iter = alive.into_iter();
    formed.retain(|_| keep_iter.next().unwrap_or(true));
}
