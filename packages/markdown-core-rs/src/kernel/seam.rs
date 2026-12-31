//! Mode-exact seam-fusing closer monoids, coordinate-free stack-transfer
//! summaries, and multi-piece [`SeamTreeCtx`] (`SpanOps` engine) (`L2`).
//!
//! Zero Markdown construct grammar lives here: every monoid summarizes pure
//! byte transitions or coordinate-free `BraEntry` / `DelimEntry` stack
//! transfers over [`SumTree`], and [`SeamTreeCtx`] answers [`SpanOps`] queries
//! in `O(log P)` across arbitrary UTF-8 piece cuts.

use super::pair::{
    bra_label_at_top_depth, bra_stats, compose_bra_transfer, concat_delim, delim_stats,
    pop_scope_floors, push_idempotent_word_break, trim_lead_bra_span,
};
use super::probe::{
    BraEntry, BraFlow, BraState, ByteMask, DelimEntry, DelimFlow, DelimState, ElemState,
    EmailStats, Miss, OwnerId, SpanOps, UrlExtent,
};
use crate::ast::Bounds;
use crate::contract::MarkRole;
use crate::sum::{SumTree, TreeItem, TreeStats, View, Visit, Walk};
use crate::text::{CloserStats, HoleSlice, RopeCursor, TextStore};
use crate::util::classes::{classes, PUNCTUATION};
use crate::util::constant::RESOURCE_DESTINATION_BALANCE_MAX;
use crate::util::parts::{scan_str_delims_cur, StrMark};
use crate::util::row::RowScan;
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

impl EmailStats {
    pub const NON_EMAIL_WALL: Self = Self {
        all_email_chars: false,
        lead_email_len: 0,
        tail_email_len: 0,
        lead_has_at: false,
        tail_has_at: false,
        has_at: false,
    };

    pub fn from_decoded(bytes: &[u8]) -> Self {
        Self::from_decoded_with_mask(bytes, true)
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn from_decoded_with_mask(bytes: &[u8], has_at_in_slice: bool) -> Self {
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
        let has_at =
            lead_has_at || tail_has_at || (has_at_in_slice && bytes[idx..back].contains(&b'@'));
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

/// Direct zero-copy [`SpanOps`] implementation over [`TextStore`] (with hole-skipping
/// [`RopeCursor`]) for single-host execution and baseline tests.
pub struct StoreAhead<'a> {
    store: &'a TextStore,
    holes: HoleSlice<'a>,
    local_owner: Option<OwnerId>,
    local_bras: Vec<Option<Bounds>>,
    bra_bounds: BTreeMap<(OwnerId, u32), Bounds>,
}

impl<'a> StoreAhead<'a> {
    pub fn new(store: &'a TextStore) -> Self {
        Self::with_holes(store, HoleSlice::NONE)
    }

    pub fn with_holes(store: &'a TextStore, holes: HoleSlice<'a>) -> Self {
        Self {
            store,
            holes,
            local_owner: None,
            local_bras: Vec::new(),
            bra_bounds: BTreeMap::new(),
        }
    }

    #[inline]
    fn cursor(&self, bounds: Bounds) -> RopeCursor<'a> {
        self.store.cursor_in_with_holes(bounds, self.holes)
    }

    pub fn record_bra(&mut self, owner: OwnerId, ord: u32, bounds: Bounds) {
        let first_owner = if let Some(o) = self.local_owner {
            o
        } else {
            self.local_owner = Some(owner);
            owner
        };
        if owner == first_owner {
            let idx = ord as usize;
            if idx >= self.local_bras.len() {
                self.local_bras.resize(idx + 1, None);
            }
            self.local_bras[idx] = Some(bounds);
        } else {
            self.bra_bounds.insert((owner, ord), bounds);
        }
    }
}

impl SpanOps for StoreAhead<'_> {
    fn find_tick_run(&self, from: usize, open_ticks: usize, host_end: usize) -> Option<Bounds> {
        let mut cur = self.cursor(Bounds::new(from, host_end));
        while !cur.at_end() {
            if cur.peek() == Some(b'`') {
                let start = cur.pos();
                let mut count = 0usize;
                while cur.peek() == Some(b'`') {
                    cur.step(1);
                    count += 1;
                }
                let end = cur.pos();
                if count == open_ticks {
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
        let mut cur = self.cursor(Bounds::new(from, host_end));
        while cur.left() >= pat.len() {
            let pos = cur.pos();
            if cur.peek() == Some(pat[0]) && (1..pat.len()).all(|d| cur.peek_rel(d) == Some(pat[d]))
            {
                let mut end_cur = cur;
                end_cur.step(pat.len());
                return Some(Bounds::new(pos, end_cur.pos()));
            }
            cur.step(1);
        }
        None
    }

    fn find_autolink_stop(&self, from: usize, host_end: usize) -> Option<(usize, u8)> {
        let mut cur = self.cursor(Bounds::new(from, host_end));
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
        let mut cur = self.cursor(Bounds::new(from, host_end));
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
                    let mut end_cur = cur;
                    end_cur.step(3);
                    return Some(Bounds::new(pos, end_cur.pos()));
                }
                if mode == ESC_MODE_FORMULA_SQUARE
                    && cur.peek_rel(1) == Some(b'\\')
                    && cur.peek_rel(2) == Some(b']')
                {
                    let mut end_cur = cur;
                    end_cur.step(3);
                    return Some(Bounds::new(pos, end_cur.pos()));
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
                    let mut end_cur = cur;
                    end_cur.step(2);
                    return Some(Bounds::new(pos, end_cur.pos()));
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
        let mut cur = self.cursor(Bounds::new(from, host_end));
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
        scan_url_extent_in_store(self.store, self.holes, from, stop_on_ket, host_end)
    }

    fn scan_colon_email(&self, after_colon: usize, limit: usize) -> (bool, usize) {
        scan_colon_email_in_store(self.store, self.holes, after_colon, limit)
    }

    fn bra_open_bounds(&self, piece_owner: OwnerId, local_ord: u32) -> Option<Bounds> {
        if self.local_owner == Some(piece_owner) {
            return self.local_bras.get(local_ord as usize).copied().flatten();
        }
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
    holes: HoleSlice<'_>,
    after_colon: usize,
    limit: usize,
) -> (bool, usize) {
    let mut cur = store.cursor_in_with_holes(Bounds::new(after_colon, limit), holes);
    let start_pos = cur.pos();
    while let Some(b) = cur.peek() {
        if is_atext_byte(b) {
            cur.step(1);
        } else {
            break;
        }
    }
    let at_pos = cur.pos();
    if at_pos == start_pos || cur.peek() != Some(b'@') {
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
/// `short = false`) URL extent across `store` without copying the enclosing paragraph.
pub fn scan_url_extent_in_store(
    store: &TextStore,
    holes: HoleSlice<'_>,
    from: usize,
    stop_on_ket: bool,
    host_end: usize,
) -> UrlExtent {
    let mut cur = store.cursor_in_with_holes(Bounds::new(from, host_end), holes);
    let start_pos = cur.pos();
    if start_pos >= host_end {
        return UrlExtent {
            end: from,
            read_to: host_end,
            valid: false,
            hit_ket: false,
        };
    }
    let short = !(cur.left() >= 4
        && matches!(cur.peek(), Some(b'w' | b'W'))
        && matches!(cur.peek_rel(1), Some(b'w' | b'W'))
        && matches!(cur.peek_rel(2), Some(b'w' | b'W'))
        && cur.peek_rel(3) == Some(b'.'));

    if !short {
        let mut wcur = cur;
        wcur.step(4);
        while matches!(wcur.peek(), Some(b' ' | b'\t')) {
            wcur.step(1);
        }
        if wcur.at_end() {
            return UrlExtent {
                end: from,
                read_to: wcur.pos().min(host_end),
                valid: false,
                hit_ket: false,
            };
        }
    }

    let first_w = url_host_char_width(&cur);
    if first_w == 0 {
        return UrlExtent {
            end: from,
            read_to: (start_pos + 1).min(host_end),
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
    let mut ext = store.cursor_in_with_holes(Bounds::new(start_pos, host_end), holes);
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
    let trimmed = peel_url_trail(store, holes, start_pos, raw_end);
    UrlExtent {
        end: trimmed,
        read_to,
        valid: trimmed > start_pos,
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

fn peel_url_trail(store: &TextStore, holes: HoleSlice<'_>, start: usize, mut end: usize) -> usize {
    if end <= start {
        return start;
    }
    let mut open_parens = 0usize;
    let mut close_parens = 0usize;
    let mut cur = store.cursor_in_with_holes(Bounds::new(start, end), holes);
    while let Some(byte) = cur.peek() {
        if byte == b'(' {
            open_parens += 1;
        } else if byte == b')' {
            close_parens += 1;
        }
        cur.step(1);
    }

    let hcur = store.cursor_in_with_holes(Bounds::new(start, end), holes);
    while let Some((prev_pos, last)) = hcur.prev_pos_before(start, end) {
        match last {
            b')' if close_parens > open_parens => {
                close_parens -= 1;
                end = prev_pos;
            }
            b'?' | b'!' | b'.' | b',' | b':' | b'*' | b'_' | b'~' | b'\'' | b'"' => {
                end = prev_pos;
            }
            b';' => {
                let mut at = prev_pos;
                while let Some((ap, ab)) = hcur.prev_pos_before(start, at) {
                    if ab.is_ascii_alphabetic() {
                        at = ap;
                    } else {
                        break;
                    }
                }
                if at < prev_pos {
                    if let Some((amp_pos, b'&')) = hcur.prev_pos_before(start, at) {
                        end = amp_pos;
                        continue;
                    }
                }
                end = prev_pos;
            }
            _ => break,
        }
    }
    end
}

/// Associative maximal backtick-run summary separating unsealed border runs
/// (`lead_ticks`, `tail_ticks`, `all_ticks`) from strictly interior runs
/// (`inner_small` for `1..=64`, `inner_max_wide` for `> 64`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TickRunStats {
    pub is_non_vacant: bool,
    pub all_ticks: bool,
    pub lead_ticks: u32,
    pub tail_ticks: u32,
    pub inner_small: u64,
    pub inner_max_wide: u32,
}

impl TickRunStats {
    pub const VACANT: Self = Self {
        is_non_vacant: false,
        all_ticks: false,
        lead_ticks: 0,
        tail_ticks: 0,
        inner_small: 0,
        inner_max_wide: 0,
    };

    pub const NON_TICK_WALL: Self = Self {
        is_non_vacant: true,
        all_ticks: false,
        lead_ticks: 0,
        tail_ticks: 0,
        inner_small: 0,
        inner_max_wide: 0,
    };

    #[inline]
    const fn record_inner(mut small: u64, mut wide: u32, run: u32) -> (u64, u32) {
        if run > 0 && run <= 64 {
            small |= 1u64 << (run - 1);
        } else if run > 64 && run > wide {
            wide = run;
        }
        (small, wide)
    }

    #[inline]
    pub const fn has_inner_len(&self, need: usize) -> bool {
        if need == 0 {
            return false;
        }
        if need <= 64 {
            (self.inner_small & (1u64 << (need - 1))) != 0
        } else {
            (self.inner_max_wide as usize) >= need
        }
    }

    /// Scans `bytes`, returning `(TickRunStats, wide_runs)` where `wide_runs`
    /// records `(rel_start, len)` for runs `> 64`.
    pub fn from_slice(bytes: &[u8]) -> (Self, Vec<(usize, usize)>) {
        Self::from_slice_with_mask(bytes, ByteMask::ALL)
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn from_slice_with_mask(bytes: &[u8], mask: ByteMask) -> (Self, Vec<(usize, usize)>) {
        if bytes.is_empty() {
            return (Self::VACANT, Vec::new());
        }
        if !mask.has(b'`') {
            return (Self::NON_TICK_WALL, Vec::new());
        }
        let mut wide_runs = Vec::new();
        let mut lead = 0usize;
        while lead < bytes.len() && bytes[lead] == b'`' {
            lead += 1;
        }
        if lead == bytes.len() {
            return (
                Self {
                    is_non_vacant: true,
                    all_ticks: true,
                    lead_ticks: lead as u32,
                    tail_ticks: lead as u32,
                    inner_small: 0,
                    inner_max_wide: 0,
                },
                wide_runs,
            );
        }
        let mut tail = 0usize;
        while tail < bytes.len() && bytes[bytes.len() - 1 - tail] == b'`' {
            tail += 1;
        }
        let inner_end = bytes.len() - tail;
        let mut small = 0u64;
        let mut max_wide = 0u32;
        let mut idx = lead;
        while idx < inner_end {
            if bytes[idx] == b'`' {
                let start = idx;
                while idx < inner_end && bytes[idx] == b'`' {
                    idx += 1;
                }
                let run = idx - start;
                let (ns, nw) = Self::record_inner(small, max_wide, run as u32);
                small = ns;
                max_wide = nw;
                if run > 64 {
                    wide_runs.push((start, run));
                }
            } else {
                idx += 1;
            }
        }
        (
            Self {
                is_non_vacant: true,
                all_ticks: false,
                lead_ticks: lead as u32,
                tail_ticks: tail as u32,
                inner_small: small,
                inner_max_wide: max_wide,
            },
            wide_runs,
        )
    }
}

impl TreeStats for TickRunStats {
    type Flow = ();

    fn combine(&self, right: &Self) -> Self {
        if !self.is_non_vacant {
            return *right;
        }
        if !right.is_non_vacant {
            return *self;
        }
        let seam = self.tail_ticks.saturating_add(right.lead_ticks);
        if self.all_ticks && right.all_ticks {
            return Self {
                is_non_vacant: true,
                all_ticks: true,
                lead_ticks: seam,
                tail_ticks: seam,
                inner_small: 0,
                inner_max_wide: 0,
            };
        }
        if self.all_ticks {
            return Self {
                is_non_vacant: true,
                all_ticks: false,
                lead_ticks: seam,
                tail_ticks: right.tail_ticks,
                inner_small: right.inner_small,
                inner_max_wide: right.inner_max_wide,
            };
        }
        if right.all_ticks {
            return Self {
                is_non_vacant: true,
                all_ticks: false,
                lead_ticks: self.lead_ticks,
                tail_ticks: seam,
                inner_small: self.inner_small,
                inner_max_wide: self.inner_max_wide,
            };
        }
        let (inner_small, inner_max_wide) = Self::record_inner(
            self.inner_small | right.inner_small,
            self.inner_max_wide.max(right.inner_max_wide),
            seam,
        );
        Self {
            is_non_vacant: true,
            all_ticks: false,
            lead_ticks: self.lead_ticks,
            tail_ticks: right.tail_ticks,
            inner_small,
            inner_max_wide,
        }
    }

    fn flow(&self, (): ()) {}
}

/// Ordered index of maximal backtick runs of exact length `> 64` for `O(log B)` lookup.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WideTickIndex {
    per_len: BTreeMap<usize, Vec<Bounds>>,
}

impl WideTickIndex {
    #[inline]
    pub fn is_vacant(&self) -> bool {
        self.per_len.is_empty()
    }

    pub fn insert(&mut self, run_len: usize, bounds: Bounds) {
        if run_len > 64 {
            let list = self.per_len.entry(run_len).or_default();
            let pos = list.partition_point(|b| b.start < bounds.start);
            if list.get(pos) != Some(&bounds) {
                list.insert(pos, bounds);
            }
        }
    }

    pub fn find_in(&self, from: usize, run_len: usize, limit: usize) -> Option<Bounds> {
        let list = self.per_len.get(&run_len)?;
        let idx = list.partition_point(|b| b.start < from);
        let cand = *list.get(idx)?;
        (cand.end <= limit).then_some(cand)
    }
}

/// Associative escape-insensitive raw multi-byte closer summary (`-->`, `?>`, `]]>`, `%%`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RawUnescapedClose {
    pub len: u32,
    pub lead: [u8; 2],
    pub tail: [u8; 2],
    pub found_mask: u8,
}

impl RawUnescapedClose {
    #[inline]
    fn mask_of_window(bytes: &[u8]) -> u8 {
        let mut mask = 0u8;
        let mut i = 0usize;
        while i < bytes.len() {
            let rem = bytes.len() - i;
            if rem >= 3 && bytes[i] == b'-' && bytes[i + 1] == b'-' && bytes[i + 2] == b'>' {
                mask |= 1u8 << RAW_CLOSE_HTML_COMMENT;
            }
            if rem >= 2 && bytes[i] == b'?' && bytes[i + 1] == b'>' {
                mask |= 1u8 << RAW_CLOSE_HTML_PI;
            }
            if rem >= 3 && bytes[i] == b']' && bytes[i + 1] == b']' && bytes[i + 2] == b'>' {
                mask |= 1u8 << RAW_CLOSE_HTML_CDATA;
            }
            if rem >= 2 && bytes[i] == b'%' && bytes[i + 1] == b'%' {
                mask |= 1u8 << RAW_CLOSE_PERCENT;
            }
            i += 1;
        }
        mask
    }

    pub fn from_slice(bytes: &[u8]) -> Self {
        Self::from_slice_with_mask(bytes, ByteMask::ALL)
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn from_slice_with_mask(bytes: &[u8], mask: ByteMask) -> Self {
        const RAW_CLOSE_END_MASK: ByteMask = ByteMask::of(b">%");
        if bytes.is_empty() {
            return Self::default();
        }
        let mut lead = [0u8; 2];
        lead[0] = bytes[0];
        if bytes.len() >= 2 {
            lead[1] = bytes[1];
        }
        let mut tail = [0u8; 2];
        if bytes.len() == 1 {
            tail[0] = bytes[0];
        } else {
            tail[0] = bytes[bytes.len() - 2];
            tail[1] = bytes[bytes.len() - 1];
        }
        let found_mask = if mask.overlaps(RAW_CLOSE_END_MASK) {
            Self::mask_of_window(bytes)
        } else {
            0
        };
        Self {
            len: bytes.len().min(u32::MAX as usize) as u32,
            lead,
            tail,
            found_mask,
        }
    }
}

impl TreeStats for RawUnescapedClose {
    type Flow = ();

    #[allow(clippy::cast_possible_truncation)]
    fn combine(&self, right: &Self) -> Self {
        if self.len == 0 {
            return *right;
        }
        if right.len == 0 {
            return *self;
        }
        let mut seam_buf = [0u8; 4];
        let mut n = 0usize;
        if self.len == 1 {
            seam_buf[n] = self.tail[0];
            n += 1;
        } else {
            seam_buf[n] = self.tail[0];
            seam_buf[n + 1] = self.tail[1];
            n += 2;
        }
        if right.len == 1 {
            seam_buf[n] = right.lead[0];
            n += 1;
        } else {
            seam_buf[n] = right.lead[0];
            seam_buf[n + 1] = right.lead[1];
            n += 2;
        }
        let lead = if self.len >= 2 {
            self.lead
        } else {
            [self.lead[0], right.lead[0]]
        };
        let tail = if right.len >= 2 {
            right.tail
        } else if self.len == 1 {
            [self.tail[0], right.tail[0]]
        } else {
            [self.tail[1], right.tail[0]]
        };
        Self {
            len: self.len.saturating_add(right.len),
            lead,
            tail,
            found_mask: self.found_mask | right.found_mask | Self::mask_of_window(&seam_buf[..n]),
        }
    }

    fn flow(&self, (): ()) {}
}

/// Associative escape-insensitive angle-autolink stop summary (`>` vs forbidden `<`, `' '`, control).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AutolinkClose {
    pub is_non_vacant: bool,
    /// `0` = none, `1` = `>` came first, `2` = `<` / `' '` / ASCII control came first.
    pub first_stop: u8,
}

impl AutolinkClose {
    pub fn from_slice(bytes: &[u8]) -> Self {
        Self::from_slice_with_mask(bytes, ByteMask::ALL)
    }

    pub fn from_slice_with_mask(bytes: &[u8], mask: ByteMask) -> Self {
        const AUTOLINK_STOP_MASK: ByteMask =
            ByteMask::ASCII_CONTROLS_AND_SPACE.union(ByteMask::of(b"<>"));
        if bytes.is_empty() {
            return Self::default();
        }
        if !mask.overlaps(AUTOLINK_STOP_MASK) {
            return Self {
                is_non_vacant: true,
                first_stop: 0,
            };
        }
        for &b in bytes {
            if b == b'>' {
                return Self {
                    is_non_vacant: true,
                    first_stop: 1,
                };
            }
            if b == b'<' || b == b' ' || b <= 0x1F || b == 0x7F {
                return Self {
                    is_non_vacant: true,
                    first_stop: 2,
                };
            }
        }
        Self {
            is_non_vacant: true,
            first_stop: 0,
        }
    }
}

impl TreeStats for AutolinkClose {
    type Flow = ();

    fn combine(&self, right: &Self) -> Self {
        if !self.is_non_vacant {
            return *right;
        }
        if !right.is_non_vacant {
            return *self;
        }
        Self {
            is_non_vacant: true,
            first_stop: if self.first_stop != 0 {
                self.first_stop
            } else {
                right.first_stop
            },
        }
    }

    fn flow(&self, (): ()) {}
}

const ESC_FOUND: u8 = 254;
const ESC_ABORT: u8 = 255;

/// Associative 4-state transducer table across all 8 `ESC_MODE_*` modes (`33` bytes total).
///
/// For modes `0..=5, 7`: states `0..4` encode:
/// - `0`: normal
/// - `1`: after 1 unescaped `\`
/// - `2`: after `\\` (the 2nd `\` was escaped by the 1st `\`)
/// - `3`: after 1 unescaped `$`
///
/// For mode `6` (`ESC_MODE_ATTR_BRACE`): states `0..4` encode `(newlines in 0..2) * 2 + (after_slash in 0..2)`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EscCloseStats {
    pub is_non_vacant: bool,
    pub modes: [[u8; 4]; 8],
}

impl Default for EscCloseStats {
    fn default() -> Self {
        Self {
            is_non_vacant: false,
            modes: [[0, 1, 2, 3]; 8],
        }
    }
}

#[inline]
fn step_esc_byte(mode: u8, state: u8, byte: u8) -> u8 {
    if state >= 4 {
        return state;
    }
    if mode == ESC_MODE_ATTR_BRACE {
        let nl = state >> 1;
        let after_slash = (state & 1) != 0;
        if byte == b'\n' {
            return if nl == 0 { 2 } else { ESC_ABORT };
        }
        if after_slash && byte.is_ascii_punctuation() {
            return nl << 1;
        }
        if byte == b'\\' {
            return (nl << 1) | 1;
        }
        if byte == b'}' {
            return ESC_FOUND;
        }
        return nl << 1;
    }

    // Modes 0..=5, 7
    if state == 1 {
        if byte == b'\\' {
            return 2;
        }
        if byte.is_ascii_punctuation() {
            return 0;
        }
        // Preceding `\` was before non-punctuation, so `\` was literal and `byte` is unescaped!
    } else if state == 2 {
        if mode == ESC_MODE_FORMULA_PAREN && byte == b')' {
            return ESC_FOUND;
        }
        if mode == ESC_MODE_FORMULA_SQUARE && byte == b']' {
            return ESC_FOUND;
        }
    } else if state == 3 && mode == ESC_MODE_FORMULA_TWO && byte == b'$' {
        return ESC_FOUND;
    }

    if byte == b'\\' {
        return 1;
    }
    match mode {
        ESC_MODE_FORMULA_ONE if byte == b'$' => ESC_FOUND,
        ESC_MODE_FORMULA_TWO if byte == b'$' => 3,
        ESC_MODE_QUOTE_DOUBLE if byte == b'"' => ESC_FOUND,
        ESC_MODE_QUOTE_ONE if byte == b'\'' => ESC_FOUND,
        ESC_MODE_PAREN_CLOSE if byte == b'(' => ESC_ABORT,
        ESC_MODE_PAREN_CLOSE if byte == b')' => ESC_FOUND,
        _ => 0,
    }
}

impl EscCloseStats {
    pub fn from_slice(bytes: &[u8]) -> Self {
        Self::from_slice_with_mask(bytes, ByteMask::ALL)
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn from_slice_with_mask(bytes: &[u8], mask: ByteMask) -> Self {
        const ESC_ALL_ACTIVE_MASK: ByteMask = ByteMask::of(b"\n\\}$\"'()]");
        const ESC_MODE_ACTIVE_MASKS: [ByteMask; 8] = [
            ByteMask::of(b"\\$"),
            ByteMask::of(b"\\$"),
            ByteMask::of(b"\\)"),
            ByteMask::of(b"\\\""),
            ByteMask::of(b"\\'"),
            ByteMask::of(b"\\()"),
            ByteMask::of(b"\n\\}"),
            ByteMask::of(b"\\]"),
        ];
        const ESC_IDLE_MODES: [[u8; 4]; 8] = [
            [0, 0, 0, 0],
            [0, 0, 0, 0],
            [0, 0, 0, 0],
            [0, 0, 0, 0],
            [0, 0, 0, 0],
            [0, 0, 0, 0],
            [0, 0, 2, 2],
            [0, 0, 0, 0],
        ];
        if bytes.is_empty() {
            return Self::default();
        }
        if !mask.overlaps(ESC_ALL_ACTIVE_MASK) {
            return Self {
                is_non_vacant: true,
                modes: ESC_IDLE_MODES,
            };
        }
        let mut modes = ESC_IDLE_MODES;
        let mut m = 0usize;
        while m < 8 {
            if mask.overlaps(ESC_MODE_ACTIVE_MASKS[m]) {
                let mode = m as u8;
                let mut s = 0usize;
                while s < 4 {
                    let mut cur = s as u8;
                    for &b in bytes {
                        cur = step_esc_byte(mode, cur, b);
                        if cur >= 4 {
                            break;
                        }
                    }
                    modes[m][s] = cur;
                    s += 1;
                }
            }
            m += 1;
        }
        Self {
            is_non_vacant: true,
            modes,
        }
    }
}

impl TreeStats for EscCloseStats {
    type Flow = ();

    fn combine(&self, right: &Self) -> Self {
        if !self.is_non_vacant {
            return *right;
        }
        if !right.is_non_vacant {
            return *self;
        }
        let mut modes = [[0u8; 4]; 8];
        let mut m = 0usize;
        while m < 8 {
            let mut s = 0usize;
            while s < 4 {
                let mid = self.modes[m][s];
                modes[m][s] = if (mid as usize) < 4 {
                    right.modes[m][mid as usize]
                } else {
                    mid
                };
                s += 1;
            }
            m += 1;
        }
        Self {
            is_non_vacant: true,
            modes,
        }
    }

    fn flow(&self, (): ()) {}
}

const DEST_STATES: usize = (RESOURCE_DESTINATION_BALANCE_MAX + 1) * 2; // 66
const DEST_STOP_OK: u8 = 254;
const DEST_STOP_REFUSED: u8 = 255;

#[inline]
#[allow(clippy::cast_possible_truncation)]
fn step_raw_dest_byte(state: u8, byte: u8) -> u8 {
    if (state as usize) >= DEST_STATES {
        return state;
    }
    let stride = RESOURCE_DESTINATION_BALANCE_MAX + 1;
    let mut escaped = (state as usize) >= stride;
    let mut open_parens = (state as usize) % stride;

    if escaped {
        escaped = false;
        if matches!(byte, b'(' | b')' | b'\\') {
            return open_parens as u8;
        }
    }
    if open_parens == 0 && matches!(byte, b'\t' | b'\n' | b'\r' | b' ' | b')') {
        return DEST_STOP_OK;
    }
    if byte == b'(' {
        if open_parens >= RESOURCE_DESTINATION_BALANCE_MAX {
            return DEST_STOP_REFUSED;
        }
        open_parens += 1;
        return open_parens as u8;
    }
    if byte == b')' {
        open_parens -= 1;
        return open_parens as u8;
    }
    if matches!(byte, 0x01..=0x1F | b' ' | 0x7F) {
        return DEST_STOP_REFUSED;
    }
    if byte == b'\\' {
        return (stride + open_parens) as u8;
    }
    let _ = escaped;
    open_parens as u8
}

/// Associative 66-state raw link destination transducer enforcing
/// `RESOURCE_DESTINATION_BALANCE_MAX = 32` and cross-seam backslash parity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RawDestStats {
    pub is_non_vacant: bool,
    pub table: [u8; DEST_STATES],
}

impl Default for RawDestStats {
    #[allow(clippy::cast_possible_truncation)]
    fn default() -> Self {
        let mut table = [0u8; DEST_STATES];
        let mut i = 0usize;
        while i < DEST_STATES {
            table[i] = i as u8;
            i += 1;
        }
        Self {
            is_non_vacant: false,
            table,
        }
    }
}

impl RawDestStats {
    pub fn from_slice(bytes: &[u8]) -> Self {
        Self::from_slice_with_mask(bytes, ByteMask::ALL)
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn from_slice_with_mask(bytes: &[u8], mask: ByteMask) -> Self {
        const PAREN_OR_ESC_MASK: ByteMask = ByteMask::of(b"()\\");
        const RAW_DEST_ACTIVE_MASK: ByteMask =
            ByteMask::ASCII_NON_NUL_CONTROLS_AND_SPACE.union(PAREN_OR_ESC_MASK);
        if bytes.is_empty() {
            return Self::default();
        }
        let mut table = [0u8; DEST_STATES];
        let stride = RESOURCE_DESTINATION_BALANCE_MAX + 1;
        if !mask.overlaps(RAW_DEST_ACTIVE_MASK) {
            let mut idx = 0usize;
            while idx < stride {
                table[idx] = idx as u8;
                table[stride + idx] = idx as u8;
                idx += 1;
            }
            return Self {
                is_non_vacant: true,
                table,
            };
        }
        if !mask.overlaps(PAREN_OR_ESC_MASK) {
            let mut cur0 = 0u8;
            for &b in bytes {
                cur0 = step_raw_dest_byte(cur0, b);
                if (cur0 as usize) >= DEST_STATES {
                    break;
                }
            }
            let mut cur1 = 1u8;
            for &b in bytes {
                cur1 = step_raw_dest_byte(cur1, b);
                if (cur1 as usize) >= DEST_STATES {
                    break;
                }
            }
            table[0] = cur0;
            table[stride] = cur0;
            let mut idx = 1usize;
            while idx < stride {
                let mapped = if (cur1 as usize) >= DEST_STATES {
                    cur1
                } else {
                    idx as u8
                };
                table[idx] = mapped;
                table[stride + idx] = mapped;
                idx += 1;
            }
            return Self {
                is_non_vacant: true,
                table,
            };
        }
        let mut s = 0usize;
        while s < DEST_STATES {
            let mut cur = s as u8;
            for &b in bytes {
                cur = step_raw_dest_byte(cur, b);
                if (cur as usize) >= DEST_STATES {
                    break;
                }
            }
            table[s] = cur;
            s += 1;
        }
        Self {
            is_non_vacant: true,
            table,
        }
    }
}

impl TreeStats for RawDestStats {
    type Flow = ();

    fn combine(&self, right: &Self) -> Self {
        if !self.is_non_vacant {
            return *right;
        }
        if !right.is_non_vacant {
            return *self;
        }
        let mut table = [0u8; DEST_STATES];
        let mut s = 0usize;
        while s < DEST_STATES {
            let mid = self.table[s];
            table[s] = if (mid as usize) < DEST_STATES {
                right.table[mid as usize]
            } else {
                mid
            };
            s += 1;
        }
        Self {
            is_non_vacant: true,
            table,
        }
    }

    fn flow(&self, (): ()) {}
}

/// One entry-parity transition for GFM URL domain & extent scanning across piece seams.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct UrlTrans {
    pub all_domain: bool,
    pub dots: u32,
    pub first_under: bool,
    pub penult_under: bool,
    pub last_under: bool,
    pub dom_exit_slash: bool,
    pub has_ws_or_lt: bool,
    pub has_unesc_ket: bool,
    pub paren_open: u32,
    pub paren_close: u32,
    pub all_trail_punct: bool,
    pub path_exit_slash: bool,
}

/// Associative 2-state GFM protocol / `www.` URL extent summary (`[UrlTrans; 2]`).
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct UrlStats {
    pub is_non_vacant: bool,
    pub all_spaces_tabs: bool,
    pub lead_punct_not_lt: bool,
    pub lead_is_ws_or_lt: bool,
    pub trans: [UrlTrans; 2],
}

#[inline]
const fn is_one_url_trail_byte(byte: u8) -> bool {
    matches!(
        byte,
        b')' | b'?' | b'!' | b'.' | b',' | b':' | b'*' | b'_' | b'~' | b'\'' | b'"'
    )
}

fn url_domain_scalar_width(text: &str) -> usize {
    let Some(ch) = text.chars().next() else {
        return 0;
    };
    if matches!(ch, '\t' | '\n' | '\r' | ' ') {
        return 0;
    }
    if ch.is_ascii() {
        usize::from(!(ch as u8).is_ascii_punctuation())
    } else if (classes(ch) & PUNCTUATION) == 0 {
        ch.len_utf8()
    } else {
        0
    }
}

impl UrlStats {
    pub fn from_text(text: &str) -> Self {
        Self::from_text_with_mask(text, ByteMask::ALL)
    }

    pub fn from_text_with_mask(text: &str, mask: ByteMask) -> Self {
        const SPACE_TAB_MASK: ByteMask = ByteMask::of(b" \t");
        const ASCII_ALNUM_MASK: ByteMask =
            ByteMask::of(b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz");
        let bytes = text.as_bytes();
        if bytes.is_empty() {
            return Self::default();
        }
        if mask != ByteMask::ALL && mask.is_subset_of(ASCII_ALNUM_MASK) {
            let alnum_trans = UrlTrans {
                all_domain: true,
                ..UrlTrans::default()
            };
            return Self {
                is_non_vacant: true,
                all_spaces_tabs: false,
                lead_punct_not_lt: false,
                lead_is_ws_or_lt: false,
                trans: [alnum_trans, alnum_trans],
            };
        }
        let all_spaces_tabs = if mask == ByteMask::ALL {
            bytes.iter().all(|&b| matches!(b, b' ' | b'\t'))
        } else {
            mask.is_subset_of(SPACE_TAB_MASK)
        };
        let first = bytes[0];
        let lead_punct_not_lt = first.is_ascii_punctuation() && first != b'<';
        let lead_is_ws_or_lt = matches!(first, b'\t' | b'\n' | b'\r' | b' ' | b'<');
        let trans = [
            Self::build_trans(text, false),
            Self::build_trans(text, true),
        ];
        Self {
            is_non_vacant: true,
            all_spaces_tabs,
            lead_punct_not_lt,
            lead_is_ws_or_lt,
            trans,
        }
    }

    fn build_trans(text: &str, entry_escaped: bool) -> UrlTrans {
        let bytes = text.as_bytes();
        // 1. Domain scan under `entry_escaped` (`\` in domain escapes any non-EOF byte).
        let mut idx = 0usize;
        let mut dom_slash = entry_escaped && !matches!(bytes[0], b'\t' | b'\n' | b'\r' | b' ');
        let mut all_domain = true;
        let mut dots = 0u32;
        let mut first_under = false;
        let mut penult_under = false;
        let mut last_under = false;
        while idx < bytes.len() {
            if dom_slash {
                dom_slash = false;
            } else if bytes[idx] == b'\\' {
                if idx + 1 == bytes.len() {
                    dom_slash = true;
                    break;
                }
                idx += 1;
            }
            match bytes[idx] {
                b'_' => {
                    if dots == 0 {
                        first_under = true;
                    }
                    last_under = true;
                    idx += 1;
                }
                b'.' => {
                    penult_under = last_under;
                    last_under = false;
                    dots += 1;
                    idx += 1;
                }
                b'-' => {
                    idx += 1;
                }
                _ => {
                    let w = url_domain_scalar_width(&text[idx..]);
                    if w == 0 {
                        all_domain = false;
                        break;
                    }
                    idx += w;
                }
            }
        }

        // 2. Path / extent scan under `entry_escaped` (`\` escapes ASCII punct != `<`).
        let mut p = 0usize;
        let mut path_esc = entry_escaped && bytes[0].is_ascii_punctuation() && bytes[0] != b'<';
        let mut has_ws_or_lt = false;
        let mut has_unesc_ket = false;
        let mut paren_open = 0u32;
        let mut paren_close = 0u32;
        let mut all_trail_punct = true;
        let mut path_exit_slash = false;
        while p < bytes.len() {
            let b = bytes[p];
            if !is_one_url_trail_byte(b) {
                all_trail_punct = false;
            }
            if path_esc {
                path_esc = false;
                if b == b'(' {
                    paren_open += 1;
                } else if b == b')' {
                    paren_close += 1;
                }
                p += 1;
                continue;
            }
            if matches!(b, b'\t' | b'\n' | b'\r' | b' ' | b'<') {
                has_ws_or_lt = true;
                break;
            }
            if b == b']' {
                has_unesc_ket = true;
            } else if b == b'(' {
                paren_open += 1;
            } else if b == b')' {
                paren_close += 1;
            } else if b == b'\\' {
                if p + 1 == bytes.len() {
                    path_exit_slash = true;
                    break;
                }
                if bytes[p + 1].is_ascii_punctuation() && bytes[p + 1] != b'<' {
                    path_esc = true;
                }
            }
            p += 1;
        }

        UrlTrans {
            all_domain,
            dots,
            first_under,
            penult_under,
            last_under,
            dom_exit_slash: dom_slash,
            has_ws_or_lt,
            has_unesc_ket,
            paren_open,
            paren_close,
            all_trail_punct: !has_ws_or_lt && all_trail_punct,
            path_exit_slash,
        }
    }
}

impl TreeStats for UrlStats {
    type Flow = ();

    fn combine(&self, right: &Self) -> Self {
        if !self.is_non_vacant {
            return *right;
        }
        if !right.is_non_vacant {
            return *self;
        }
        let mut trans = [UrlTrans::default(); 2];
        for (s, out_slot) in trans.iter_mut().enumerate() {
            let l = self.trans[s];
            let dom_r_idx = usize::from(l.dom_exit_slash);
            let dr = right.trans[dom_r_idx];
            let (all_domain, dots, first_under, penult_under, last_under, dom_exit_slash) =
                if l.all_domain {
                    let seam_under = l.last_under || dr.first_under;
                    let c_dots = l.dots + dr.dots;
                    let c_first = if l.dots == 0 {
                        seam_under
                    } else {
                        l.first_under
                    };
                    let c_penult = if dr.dots == 0 {
                        l.penult_under
                    } else if dr.dots == 1 {
                        seam_under
                    } else {
                        dr.penult_under
                    };
                    let c_last = if dr.dots == 0 {
                        seam_under
                    } else {
                        dr.last_under
                    };
                    (
                        dr.all_domain,
                        c_dots,
                        c_first,
                        c_penult,
                        c_last,
                        dr.dom_exit_slash,
                    )
                } else {
                    (
                        false,
                        l.dots,
                        l.first_under,
                        l.penult_under,
                        l.last_under,
                        false,
                    )
                };

            let path_r_idx = usize::from(l.path_exit_slash && right.lead_punct_not_lt);
            let pr = right.trans[path_r_idx];
            let (
                has_ws_or_lt,
                has_unesc_ket,
                paren_open,
                paren_close,
                all_trail_punct,
                path_exit_slash,
            ) = if l.has_ws_or_lt {
                (
                    true,
                    l.has_unesc_ket,
                    l.paren_open,
                    l.paren_close,
                    false,
                    false,
                )
            } else {
                (
                    pr.has_ws_or_lt,
                    l.has_unesc_ket || pr.has_unesc_ket,
                    l.paren_open + pr.paren_open,
                    l.paren_close + pr.paren_close,
                    l.all_trail_punct && pr.all_trail_punct,
                    pr.path_exit_slash,
                )
            };

            *out_slot = UrlTrans {
                all_domain,
                dots,
                first_under,
                penult_under,
                last_under,
                dom_exit_slash,
                has_ws_or_lt,
                has_unesc_ket,
                paren_open,
                paren_close,
                all_trail_punct,
                path_exit_slash,
            };
        }
        Self {
            is_non_vacant: true,
            all_spaces_tabs: self.all_spaces_tabs && right.all_spaces_tabs,
            lead_punct_not_lt: self.lead_punct_not_lt,
            lead_is_ws_or_lt: self.lead_is_ws_or_lt,
            trans,
        }
    }

    fn flow(&self, (): ()) {}
}

impl TreeStats for EmailStats {
    type Flow = ();

    fn combine(&self, right: &Self) -> Self {
        (*self).combine(*right)
    }

    fn flow(&self, (): ()) {}
}

/// Associative right-wins cross-piece `FoldPrior` state summary.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PeerTail {
    pub state: Option<ElemState>,
}

impl PeerTail {
    pub const fn of(state: ElemState) -> Self {
        Self { state: Some(state) }
    }
}

impl TreeStats for PeerTail {
    type Flow = ();

    fn combine(&self, right: &Self) -> Self {
        if right.state.is_some() {
            *right
        } else {
            *self
        }
    }

    fn flow(&self, (): ()) {}
}

/// Compact sorted `(depth, want_label)` map storing up to 4 entries inline without heap allocation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DepthLabels {
    inline: [(u32, bool); 4],
    inline_len: u8,
    extra: Option<Box<[(u32, bool)]>>,
}

impl Default for DepthLabels {
    fn default() -> Self {
        Self::VACANT
    }
}

impl DepthLabels {
    pub const VACANT: Self = Self {
        inline: [(0, false); 4],
        inline_len: 0,
        extra: None,
    };

    #[inline]
    #[must_use]
    pub fn as_slice(&self) -> &[(u32, bool)] {
        if let Some(ref ex) = self.extra {
            ex
        } else {
            &self.inline[..usize::from(self.inline_len)]
        }
    }

    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.inline_len == 0 && self.extra.is_none()
    }

    #[inline]
    pub fn clear(&mut self) {
        self.inline_len = 0;
        self.extra = None;
    }

    pub fn insert(&mut self, depth: u32, want: bool) -> bool {
        let cur_slice = self.as_slice();
        let idx = cur_slice.partition_point(|&(d, _)| d < depth);
        if let Some(&(d, prev)) = cur_slice.get(idx) {
            if d == depth {
                return prev == want;
            }
        }
        let len = usize::from(self.inline_len);
        if self.extra.is_none() && len < 4 {
            let mut pos = len;
            while pos > idx {
                self.inline[pos] = self.inline[pos - 1];
                pos -= 1;
            }
            self.inline[idx] = (depth, want);
            self.inline_len += 1;
            true
        } else {
            let mut v = cur_slice.to_vec();
            v.insert(idx, (depth, want));
            self.inline_len = 0;
            self.extra = Some(v.into_boxed_slice());
            true
        }
    }
}

/// Coordinate-free Stage-A `(BraFlow, pushed_bras)` stack-transfer monoid.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BraTransfer {
    pub is_non_vacant: bool,
    pub flow: BraFlow,
    pub min_entry_bras: u32,
    pub max_entry_bras: u32,
    pub depth_labels: DepthLabels,
    pub pushed: SumTree<BraEntry>,
}

impl Default for BraTransfer {
    fn default() -> Self {
        Self {
            is_non_vacant: false,
            flow: BraFlow::default(),
            min_entry_bras: 0,
            max_entry_bras: u32::MAX,
            depth_labels: DepthLabels::VACANT,
            pushed: SumTree::default(),
        }
    }
}

fn pullback_n_bounds(
    l_min: u32,
    l_max: u32,
    p1: u32,
    c1: u32,
    r_min: u32,
    r_max: u32,
) -> (u32, u32) {
    if l_min > l_max || r_min > r_max {
        return (1, 0);
    }
    let shift = i64::from(p1) - i64::from(c1);
    let pb_min_i = (i64::from(r_min) + shift).max(0);
    let Ok(pb_min) = u32::try_from(pb_min_i) else {
        return (1, 0);
    };
    let pb_max = if r_max == u32::MAX {
        u32::MAX
    } else {
        let pb_max_i = i64::from(r_max) + shift;
        if pb_max_i < 0 {
            return (1, 0);
        }
        u32::try_from(pb_max_i).unwrap_or(u32::MAX)
    };
    let lo = l_min.max(pb_min);
    let hi = l_max.min(pb_max);
    if lo > hi {
        (1, 0)
    } else {
        (lo, hi)
    }
}

impl BraTransfer {
    pub fn compose_on(&self, below: &SumTree<BraEntry>) -> Option<SumTree<BraEntry>> {
        if !self.is_non_vacant {
            return Some(trim_lead_bra_span(below));
        }
        compose_bra_transfer(below, self.flow.popped_bras, &self.pushed)
            .map(|tree| trim_lead_bra_span(&tree))
    }

    pub fn matches_stack(&self, entries: &SumTree<BraEntry>) -> bool {
        let n = bra_stats(entries).bra_count;
        if n < self.min_entry_bras || n > self.max_entry_bras {
            return false;
        }
        for &(depth, want_label) in self.depth_labels.as_slice() {
            if bra_label_at_top_depth(entries, depth) != want_label {
                return false;
            }
        }
        true
    }

    pub fn record_ctx_probe(
        &mut self,
        cur_popped: u32,
        has_local_pushed_bra: bool,
        cur_in_bra: bool,
        cur_in_label: bool,
    ) {
        if has_local_pushed_bra {
            return;
        }
        if cur_in_bra {
            self.min_entry_bras = self.min_entry_bras.max(cur_popped.saturating_add(1));
        } else {
            self.max_entry_bras = self.max_entry_bras.min(cur_popped);
        }
        if !self.depth_labels.insert(cur_popped, cur_in_label) {
            self.min_entry_bras = 1;
            self.max_entry_bras = 0;
        }
        self.refresh_flow_ctx();
    }

    pub fn refresh_flow_ctx(&mut self) {
        if self.min_entry_bras > self.max_entry_bras {
            self.min_entry_bras = 1;
            self.max_entry_bras = 0;
            self.depth_labels.clear();
        }
        let constrained = self.min_entry_bras > 0
            || self.max_entry_bras < u32::MAX
            || !self.depth_labels.is_empty();
        self.flow.depends_on_bra_ctx = constrained;
        self.flow.recorded_bra_ctx = if !constrained {
            0
        } else if self.min_entry_bras > self.max_entry_bras {
            0xFF
        } else {
            let top_label = self
                .depth_labels
                .as_slice()
                .first()
                .is_some_and(|&(d, w)| d == 0 && w);
            u8::from(self.min_entry_bras > 0) | (u8::from(top_label) << 1)
        };
    }
}

impl TreeStats for BraTransfer {
    type Flow = ();

    fn combine(&self, right: &Self) -> Self {
        if !self.is_non_vacant {
            return right.clone();
        }
        if !right.is_non_vacant {
            return self.clone();
        }
        let ps1 = bra_stats(&self.pushed);
        let c1 = ps1.bra_count;
        let p1 = self.flow.popped_bras;
        let p2 = right.flow.popped_bras;
        let (popped_bras, pushed) = if p2 <= c1 {
            let merged = compose_bra_transfer(&self.pushed, p2, &right.pushed).unwrap_or_default();
            (p1, merged)
        } else {
            (p1 + (p2 - c1), right.pushed.clone())
        };
        let has_unmatched_ket_past_popped = self.flow.has_unmatched_ket_past_popped
            || (p2 >= c1 && right.flow.has_unmatched_ket_past_popped);
        let (mut min_entry_bras, mut max_entry_bras) = pullback_n_bounds(
            self.min_entry_bras,
            self.max_entry_bras,
            p1,
            c1,
            right.min_entry_bras,
            right.max_entry_bras,
        );
        let mut depth_labels = self.depth_labels.clone();
        let mut label_conflict = min_entry_bras > max_entry_bras;
        if !label_conflict {
            for &(d2, want_label) in right.depth_labels.as_slice() {
                if d2 < c1 {
                    if bra_label_at_top_depth(&self.pushed, d2) != want_label {
                        label_conflict = true;
                        break;
                    }
                } else {
                    let d1 = p1 + (d2 - c1);
                    if !depth_labels.insert(d1, want_label) {
                        label_conflict = true;
                        break;
                    }
                }
            }
        }
        if label_conflict {
            min_entry_bras = 1;
            max_entry_bras = 0;
            depth_labels.clear();
        }
        let mut out = Self {
            is_non_vacant: true,
            flow: BraFlow {
                text_entry_and_exit: self.flow.text_entry_and_exit
                    && right.flow.text_entry_and_exit,
                has_unmatched_ket_past_popped,
                depends_on_bra_ctx: false,
                recorded_bra_ctx: 0,
                popped_bras,
            },
            min_entry_bras,
            max_entry_bras,
            depth_labels,
            pushed,
        };
        out.refresh_flow_ctx();
        out
    }

    fn flow(&self, (): ()) {}
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct TopDelimCountView(u32);

impl View<super::pair::DelimStats> for TopDelimCountView {
    fn of(stats: &super::pair::DelimStats, (): ()) -> Self {
        Self(stats.top_delim_count)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0 + right.0)
    }
}

/// Returns the item index of the `(keep_delims + 1)`-th `Delim` above the rightmost
/// `ScopeFloor` in `tree`, or `tree.count()` when `keep_delims >= delim_stats(tree).top_delim_count`.
pub fn delim_prefix_item_count(tree: &SumTree<DelimEntry>, keep_delims: u32) -> usize {
    let root = delim_stats(tree);
    if keep_delims >= root.top_delim_count {
        return tree.count();
    }
    let (floor_offset, work_tree) = if root.has_floor {
        let mut floor_idx = None;
        tree.walk_back(tree.count(), &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if stats.has_floor {
                    Walk::Open
                } else {
                    Walk::Pass
                }
            }
            Visit::Item { item, index, .. } => match **item {
                DelimEntry::ScopeFloor { .. } => {
                    floor_idx = Some(index);
                    Walk::Stop
                }
                _ => Walk::Pass,
            },
        });
        if let Some(f_idx) = floor_idx {
            (f_idx + 1, tree.suffix(f_idx + 1))
        } else {
            (0, tree.clone())
        }
    } else {
        (0, tree.clone())
    };
    work_tree
        .seek::<TopDelimCountView>(|v| v.0 > keep_delims)
        .map_or(tree.count(), |p| floor_offset + p.index)
}

/// Checks whether any item in `tree[from_idx..]` sets `has_word_barrier` in `O(log K)` with zero allocation.
fn has_word_barrier_from(tree: &SumTree<DelimEntry>, from_idx: usize) -> bool {
    if from_idx >= tree.count() {
        return false;
    }
    let mut found = false;
    tree.walk(from_idx, &mut |visit| match visit {
        Visit::Tree { stats, first, .. } => {
            if !stats.has_word_barrier {
                Walk::Pass
            } else if first >= from_idx {
                found = true;
                Walk::Stop
            } else {
                Walk::Open
            }
        }
        Visit::Item { item, index, .. } => {
            if index >= from_idx && item.stats().has_word_barrier {
                found = true;
                Walk::Stop
            } else {
                Walk::Pass
            }
        }
    });
    found
}

/// Composes `below` (floor-free or above the rightmost `ScopeFloor`) with `(popped_delims, pushed_delims)`
/// in `O(log K)` with zero recursion, preserving `WordBreak` whenever a popped suffix contained a word barrier.
pub fn compose_delim_transfer(
    below: &SumTree<DelimEntry>,
    popped_delims: u32,
    pushed_delims: &SumTree<DelimEntry>,
) -> Option<SumTree<DelimEntry>> {
    if popped_delims == 0 {
        return Some(concat_delim(below, pushed_delims));
    }
    let root = delim_stats(below);
    if popped_delims > root.top_delim_count {
        return None;
    }
    let mut prefix_with_floor: Option<SumTree<DelimEntry>> = None;
    let work_tree = if root.has_floor {
        let mut floor_idx = None;
        below.walk_back(below.count(), &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if stats.has_floor {
                    Walk::Open
                } else {
                    Walk::Pass
                }
            }
            Visit::Item { item, index, .. } => match **item {
                DelimEntry::ScopeFloor { .. } => {
                    floor_idx = Some(index);
                    Walk::Stop
                }
                _ => Walk::Pass,
            },
        });
        if let Some(f_idx) = floor_idx {
            prefix_with_floor = Some(below.prefix(f_idx + 1));
            below.suffix(f_idx + 1)
        } else {
            below.clone()
        }
    } else {
        below.clone()
    };

    let work_root = delim_stats(&work_tree);
    if popped_delims > work_root.top_delim_count {
        return None;
    }
    let aim_nth = work_root.top_delim_count - popped_delims + 1;
    let place = work_tree.seek::<TopDelimCountView>(|v| v.0 >= aim_nth)?;
    let mut kept = work_tree.prefix(place.index);
    if has_word_barrier_from(&work_tree, place.index + 1) {
        kept = push_idempotent_word_break(&kept);
    }
    let tail = concat_delim(&kept, pushed_delims);
    Some(if let Some(ref floor_prefix) = prefix_with_floor {
        concat_delim(floor_prefix, &tail)
    } else {
        tail
    })
}

/// Coordinate-free Stage-B `(DelimFlow, pushed_delims)` stack-transfer monoid across
/// arbitrary nested [`DelimEntry::ScopeFloor`] bracket scopes.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
pub struct DelimTransfer {
    pub is_non_vacant: bool,
    pub mutates_floor_meta: bool,
    pub probes_floor_meta: bool,
    pub popped_floors: u32,
    pub lead_wb: bool,
    pub had_wb: bool,
    pub flow: DelimFlow,
    pub pushed: SumTree<DelimEntry>,
}

impl DelimTransfer {
    pub fn compose_on(&self, below: &SumTree<DelimEntry>) -> Option<SumTree<DelimEntry>> {
        if !self.is_non_vacant {
            return Some(below.clone());
        }
        let (mut base, inner_wb) = pop_scope_floors(below, self.popped_floors)?;
        if (self.popped_floors > 0 && inner_wb) || self.lead_wb {
            base = push_idempotent_word_break(&base);
        }
        compose_delim_transfer(&base, self.flow.popped_delims, &self.pushed)
    }
}

impl TreeStats for DelimTransfer {
    type Flow = ();

    fn combine(&self, right: &Self) -> Self {
        if !self.is_non_vacant {
            return right.clone();
        }
        if !right.is_non_vacant {
            return self.clone();
        }
        let mutates_floor_meta = self.mutates_floor_meta || right.mutates_floor_meta;
        let probes_floor_meta =
            mutates_floor_meta || self.probes_floor_meta || right.probes_floor_meta;
        let l_stats = delim_stats(&self.pushed);
        let r_stats = delim_stats(&right.pushed);
        let self_wb = self.had_wb || self.lead_wb || l_stats.has_word_barrier;
        let right_wb = right.had_wb || right.lead_wb || r_stats.has_word_barrier;
        let had_wb = self_wb || right_wb;

        let f1 = l_stats.floor_count;
        let pf2 = right.popped_floors;
        let p2 = right.flow.popped_delims;

        if pf2 == 0 {
            let mut work_pushed = self.pushed.clone();
            if right.lead_wb {
                work_pushed = push_idempotent_word_break(&work_pushed);
            }
            let w_stats = delim_stats(&work_pushed);
            let c1 = w_stats.top_delim_count;
            let (popped_delims, lead_wb, pushed) = if p2 <= c1 {
                let merged =
                    compose_delim_transfer(&work_pushed, p2, &right.pushed).unwrap_or_default();
                (self.flow.popped_delims, self.lead_wb, merged)
            } else {
                let base = if w_stats.has_word_barrier {
                    let wb = push_idempotent_word_break(&SumTree::default());
                    concat_delim(&wb, &right.pushed)
                } else {
                    right.pushed.clone()
                };
                (
                    self.flow.popped_delims + (p2 - c1),
                    self.lead_wb || (self.flow.popped_delims == 0 && right.lead_wb && c1 == 0),
                    base,
                )
            };
            let exposed_delim_close_mask = self.flow.exposed_delim_close_mask
                | if l_stats.has_floor {
                    0
                } else {
                    right.flow.exposed_delim_close_mask
                };
            let exposed_word_close_mask = self.flow.exposed_word_close_mask
                | if l_stats.has_floor || l_stats.has_word_barrier || self.lead_wb {
                    0
                } else {
                    right.flow.exposed_word_close_mask
                };
            let past_popped_delim_close_mask = self.flow.past_popped_delim_close_mask
                | if l_stats.has_floor {
                    0
                } else {
                    right.flow.past_popped_delim_close_mask
                };
            let past_popped_word_close_mask = self.flow.past_popped_word_close_mask
                | if l_stats.has_floor || l_stats.has_word_barrier || self.lead_wb {
                    0
                } else {
                    right.flow.past_popped_word_close_mask
                };
            let probes_top_delim = (p2 <= c1 && self.flow.probes_top_delim)
                || ((p2 > c1 || (p2 == c1 && !l_stats.has_floor)) && right.flow.probes_top_delim);
            return Self {
                is_non_vacant: true,
                mutates_floor_meta,
                probes_floor_meta,
                popped_floors: self.popped_floors,
                lead_wb,
                had_wb,
                flow: DelimFlow {
                    popped_delims,
                    probes_top_delim,
                    exposed_delim_close_mask,
                    exposed_word_close_mask,
                    past_popped_delim_close_mask,
                    past_popped_word_close_mask,
                },
                pushed,
            };
        }

        if pf2 <= f1 {
            let (mut rem_pushed, inner_wb) =
                pop_scope_floors(&self.pushed, pf2).unwrap_or_default();
            if inner_wb || right.lead_wb {
                rem_pushed = push_idempotent_word_break(&rem_pushed);
            }
            let rem_stats = delim_stats(&rem_pushed);
            let c_rem = rem_stats.top_delim_count;
            let (popped_delims, pushed) = if p2 <= c_rem {
                let merged =
                    compose_delim_transfer(&rem_pushed, p2, &right.pushed).unwrap_or_default();
                (self.flow.popped_delims, merged)
            } else {
                let base = if rem_stats.has_word_barrier {
                    let wb = push_idempotent_word_break(&SumTree::default());
                    concat_delim(&wb, &right.pushed)
                } else {
                    right.pushed.clone()
                };
                (self.flow.popped_delims + (p2 - c_rem), base)
            };
            let touches_entry = pf2 == f1;
            let probes_top_delim = (p2 <= c_rem && self.flow.probes_top_delim)
                || ((p2 > c_rem || (p2 == c_rem && touches_entry)) && right.flow.probes_top_delim);
            let exposed_delim_close_mask = self.flow.exposed_delim_close_mask
                | if touches_entry {
                    right.flow.exposed_delim_close_mask
                } else {
                    0
                };
            let exposed_word_close_mask = self.flow.exposed_word_close_mask
                | if touches_entry && !rem_stats.has_word_barrier && !self.lead_wb {
                    right.flow.exposed_word_close_mask
                } else {
                    0
                };
            let past_popped_delim_close_mask = self.flow.past_popped_delim_close_mask
                | if touches_entry {
                    right.flow.past_popped_delim_close_mask
                } else {
                    0
                };
            let past_popped_word_close_mask = self.flow.past_popped_word_close_mask
                | if touches_entry && !rem_stats.has_word_barrier && !self.lead_wb {
                    right.flow.past_popped_word_close_mask
                } else {
                    0
                };
            return Self {
                is_non_vacant: true,
                mutates_floor_meta,
                probes_floor_meta,
                popped_floors: self.popped_floors,
                lead_wb: self.lead_wb,
                had_wb,
                flow: DelimFlow {
                    popped_delims,
                    probes_top_delim,
                    exposed_delim_close_mask,
                    exposed_word_close_mask,
                    past_popped_delim_close_mask,
                    past_popped_word_close_mask,
                },
                pushed,
            };
        }

        // `pf2 > f1`: `right` pops all `f1` floors pushed by `self` plus `pf2 - f1` floors from `below`.
        Self {
            is_non_vacant: true,
            mutates_floor_meta,
            probes_floor_meta,
            popped_floors: self.popped_floors + (pf2 - f1),
            lead_wb: self_wb || right.lead_wb,
            had_wb,
            flow: DelimFlow {
                popped_delims: p2,
                probes_top_delim: right.flow.probes_top_delim,
                exposed_delim_close_mask: right.flow.exposed_delim_close_mask,
                exposed_word_close_mask: if self_wb {
                    0
                } else {
                    right.flow.exposed_word_close_mask
                },
                past_popped_delim_close_mask: right.flow.past_popped_delim_close_mask,
                past_popped_word_close_mask: if self_wb {
                    0
                } else {
                    right.flow.past_popped_word_close_mask
                },
            },
            pushed: right.pushed.clone(),
        }
    }

    fn flow(&self, (): ()) {}
}

const ATTR_STATES: usize = 15;
const ATTR_FOUND: u8 = 15;
const ATTR_ABORT: u8 = 16;
const ATTR_DEFER: u8 = 17;

#[inline]
const fn is_attr_ident_byte(byte: u8) -> bool {
    !matches!(
        byte,
        b'\t' | b'\n' | b'\r' | b' ' | b'{' | b'}' | b'"' | b'\'' | b'='
    )
}

#[inline]
fn step_attr_byte(state: u8, byte: u8) -> (u8, bool) {
    match state {
        // `WS_NO_EOL`
        0 => match byte {
            b' ' | b'\t' => (0, false),
            b'\n' => (1, false),
            b'\r' => (2, false),
            b'}' => (ATTR_FOUND, false),
            b'#' => (3, true),
            b'.' => (3, false),
            b'i' => (13, false),
            b if is_attr_ident_byte(b) => (4, false),
            _ => (ATTR_ABORT, false),
        },
        // `WS_SAW_EOL`
        1 => match byte {
            b' ' | b'\t' => (1, false),
            b'\n' | b'\r' => (ATTR_ABORT, false),
            b'}' => (ATTR_FOUND, false),
            b'#' => (3, true),
            b'.' => (3, false),
            b'i' => (13, false),
            b if is_attr_ident_byte(b) => (4, false),
            _ => (ATTR_ABORT, false),
        },
        // `WS_SAW_CR`
        2 => match byte {
            b'\n' | b' ' | b'\t' => (1, false),
            b'\r' => (ATTR_ABORT, false),
            b'}' => (ATTR_FOUND, false),
            b'#' => (3, true),
            b'.' => (3, false),
            b'i' => (13, false),
            b if is_attr_ident_byte(b) => (4, false),
            _ => (ATTR_ABORT, false),
        },
        // `NEED_IDENT` (immediately after `#` or `.`)
        3 => {
            if is_attr_ident_byte(byte) {
                (5, false)
            } else {
                (ATTR_ABORT, false)
            }
        }
        // `IN_NAME`
        4 => match byte {
            b'=' => (6, false),
            b' ' | b'\t' => (0, false),
            b'\n' => (1, false),
            b'\r' => (2, false),
            b'}' => (ATTR_FOUND, false),
            b if is_attr_ident_byte(b) => (4, false),
            _ => (ATTR_ABORT, false),
        },
        // `IN_HASH_OR_DOT`
        5 => match byte {
            b' ' | b'\t' => (0, false),
            b'\n' => (1, false),
            b'\r' => (2, false),
            b'}' => (ATTR_FOUND, false),
            b if is_attr_ident_byte(b) => (5, false),
            _ => (ATTR_ABORT, false),
        },
        // `AFTER_EQ`
        6 => match byte {
            b'"' => (9, false),
            b'\'' => (11, false),
            b'\\' => (8, false),
            b' ' | b'\t' => (0, false),
            b'\n' => (1, false),
            b'\r' => (2, false),
            b'}' => (ATTR_FOUND, false),
            _ => (7, false),
        },
        // `UNQUOTED`
        7 => match byte {
            b'\\' => (8, false),
            b' ' | b'\t' => (0, false),
            b'\n' => (1, false),
            b'\r' => (2, false),
            b'}' => (ATTR_FOUND, false),
            _ => (7, false),
        },
        // `UNQUOTED_ESC`
        8 => {
            if byte.is_ascii_punctuation() {
                (7, false)
            } else {
                match byte {
                    b' ' | b'\t' => (0, false),
                    b'\n' => (1, false),
                    b'\r' => (2, false),
                    b'}' => (ATTR_FOUND, false),
                    _ => (7, false),
                }
            }
        }
        // `DQUOTE`
        9 => match byte {
            b'"' => (0, false),
            b'\\' => (10, false),
            b'\n' | b'\r' => (ATTR_DEFER, false),
            _ => (9, false),
        },
        // `DQUOTE_ESC`
        10 => {
            if byte.is_ascii_punctuation() {
                (9, false)
            } else {
                match byte {
                    b'"' => (0, false),
                    b'\\' => (10, false),
                    b'\n' | b'\r' => (ATTR_DEFER, false),
                    _ => (9, false),
                }
            }
        }
        // `SQUOTE`
        11 => match byte {
            b'\'' => (0, false),
            b'\\' => (12, false),
            b'\n' | b'\r' => (ATTR_DEFER, false),
            _ => (11, false),
        },
        // `SQUOTE_ESC`
        12 => {
            if byte.is_ascii_punctuation() {
                (11, false)
            } else {
                match byte {
                    b'\'' => (0, false),
                    b'\\' => (12, false),
                    b'\n' | b'\r' => (ATTR_DEFER, false),
                    _ => (11, false),
                }
            }
        }
        // `NAME_I` (`i` immediately after start or whitespace)
        13 => match byte {
            b'd' => (14, false),
            b'=' => (6, false),
            b' ' | b'\t' => (0, false),
            b'\n' => (1, false),
            b'\r' => (2, false),
            b'}' => (ATTR_FOUND, false),
            b if is_attr_ident_byte(b) => (4, false),
            _ => (ATTR_ABORT, false),
        },
        // `NAME_ID` (`id` immediately after start or whitespace; valueless termination sets anchor)
        14 => match byte {
            b'=' => (6, false),
            b' ' | b'\t' => (0, true),
            b'\n' => (1, true),
            b'\r' => (2, true),
            b'}' => (ATTR_FOUND, true),
            b if is_attr_ident_byte(b) => (4, false),
            _ => (ATTR_ABORT, false),
        },
        other => (other, false),
    }
}

/// Associative 15-state DFA transition summary for `{...}` inline attributes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AttrCloseStats {
    pub table: [u8; ATTR_STATES],
    pub anchor_mask: u16,
    pub has_eq_or_quote: bool,
}

impl Default for AttrCloseStats {
    fn default() -> Self {
        let mut table = [0u8; ATTR_STATES];
        let mut idx = 0usize;
        while idx < ATTR_STATES {
            #[allow(clippy::cast_possible_truncation)]
            {
                table[idx] = idx as u8;
            }
            idx += 1;
        }
        Self {
            table,
            anchor_mask: 0,
            has_eq_or_quote: false,
        }
    }
}

impl AttrCloseStats {
    pub fn from_slice(bytes: &[u8]) -> Self {
        Self::from_slice_with_mask(bytes, ByteMask::ALL)
    }

    pub fn from_slice_with_mask(bytes: &[u8], mask: ByteMask) -> Self {
        const ATTR_WS_MASK: ByteMask = ByteMask::of(b" \t");
        const ATTR_PUNCT_OR_EOL_MASK: ByteMask = ByteMask::of(b"\n\r{}\"'=#.\\id");
        const ATTR_ACTIVE_MASK: ByteMask = ATTR_WS_MASK.union(ATTR_PUNCT_OR_EOL_MASK);
        if bytes.is_empty() {
            return Self::default();
        }
        if !mask.overlaps(ATTR_ACTIVE_MASK) {
            return Self {
                table: [4, 4, 4, 5, 4, 5, 7, 7, 7, 9, 9, 11, 11, 4, 4],
                anchor_mask: 0,
                has_eq_or_quote: false,
            };
        }
        if mask != ByteMask::ALL && !mask.overlaps(ATTR_PUNCT_OR_EOL_MASK) {
            if mask.is_subset_of(ATTR_WS_MASK) {
                return Self {
                    table: [0, 1, 1, ATTR_ABORT, 0, 0, 0, 0, 0, 9, 9, 11, 11, 0, 0],
                    anchor_mask: 1u16 << 14,
                    has_eq_or_quote: false,
                };
            }
            let lead_ws = matches!(bytes[0], b' ' | b'\t');
            let end_st = if matches!(bytes[bytes.len() - 1], b' ' | b'\t') {
                0
            } else {
                4
            };
            let st3 = if lead_ws { ATTR_ABORT } else { end_st };
            return Self {
                table: [
                    end_st, end_st, end_st, st3, end_st, end_st, end_st, end_st, end_st, 9, 9, 11,
                    11, end_st, end_st,
                ],
                anchor_mask: if lead_ws { 1u16 << 14 } else { 0 },
                has_eq_or_quote: false,
            };
        }
        let mut out = Self::default();
        let mut idx = 0usize;
        while idx < bytes.len() {
            let b = bytes[idx];
            if matches!(b, b'=' | b'"' | b'\'') {
                out.has_eq_or_quote = true;
            }
            let mut s = 0usize;
            while s < ATTR_STATES {
                let cur = out.table[s];
                if (cur as usize) < ATTR_STATES {
                    let (next_st, marks_anc) = step_attr_byte(cur, b);
                    if marks_anc {
                        out.anchor_mask |= 1u16 << s;
                    }
                    out.table[s] = next_st;
                }
                s += 1;
            }
            idx += 1;
            if matches!(b, b' ' | b'\t') {
                while idx < bytes.len() && matches!(bytes[idx], b' ' | b'\t') {
                    idx += 1;
                }
            } else if !ATTR_ACTIVE_MASK.has(b) {
                while idx < bytes.len() && !ATTR_ACTIVE_MASK.has(bytes[idx]) {
                    idx += 1;
                }
            }
        }
        out
    }
}

impl TreeStats for AttrCloseStats {
    type Flow = ();

    fn combine(&self, right: &Self) -> Self {
        let mut table = [0u8; ATTR_STATES];
        let mut anchor_mask = self.anchor_mask;
        let mut s = 0usize;
        while s < ATTR_STATES {
            let mid = self.table[s];
            table[s] = if (mid as usize) < ATTR_STATES {
                if (right.anchor_mask & (1u16 << mid)) != 0 {
                    anchor_mask |= 1u16 << s;
                }
                right.table[mid as usize]
            } else {
                mid
            };
            s += 1;
        }
        Self {
            table,
            anchor_mask,
            has_eq_or_quote: self.has_eq_or_quote || right.has_eq_or_quote,
        }
    }

    fn flow(&self, (): ()) {}
}

/// Coordinate-free per-piece monoid payload stored in `PieceRecord` (`L4`).
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PieceSeam {
    pub byte_mask: ByteMask,
    pub ticks: TickRunStats,
    pub wide_lens: Box<[u32]>,
    pub raw_close: RawUnescapedClose,
    pub autolink: AutolinkClose,
    pub esc_close: EscCloseStats,
    pub raw_dest: RawDestStats,
    pub attr_close: AttrCloseStats,
    pub url: UrlStats,
    pub closer: CloserStats,
    pub row: RowScan,
    pub email: EmailStats,
    pub has_word_space: bool,
    pub has_esc_or_amp: bool,
    pub has_exhausted_inline: bool,
    pub has_veiled_lead: bool,
    pub has_veiled_tail: bool,
    pub has_holes: bool,
    pub bra: BraTransfer,
    pub delim: DelimTransfer,
}

impl PieceSeam {
    pub fn from_store_span(store: &TextStore, bounds: Bounds, rel_holes: &[Bounds]) -> Self {
        let raw_s = store.slice_str(bounds);
        let row = store.row(bounds);
        if rel_holes.is_empty() {
            return Self::from_text_and_row(&raw_s, row);
        }
        let closer = CloserStats::from_bytes(raw_s.as_bytes());
        let len = raw_s.len();
        let mut clean = String::with_capacity(len);
        let mut pos = 0usize;
        for h in rel_holes {
            let hs = h.start.min(len);
            let he = h.end.min(len);
            if pos < hs {
                clean.push_str(&raw_s[pos..hs]);
            }
            pos = pos.max(he);
        }
        if pos < len {
            clean.push_str(&raw_s[pos..len]);
        }
        let mut out = Self::from_text_and_row(&clean, row);
        out.closer = closer;
        out.has_holes = true;
        out
    }

    pub fn slot_space_and_email(
        store: &TextStore,
        bounds: Bounds,
        rel_holes: &[Bounds],
    ) -> (bool, EmailStats) {
        Self::slot_space_and_email_with_mask(store, bounds, rel_holes, ByteMask::ALL)
    }

    pub fn slot_space_and_email_with_mask(
        store: &TextStore,
        bounds: Bounds,
        rel_holes: &[Bounds],
        mask: ByteMask,
    ) -> (bool, EmailStats) {
        const WS_MASK: ByteMask = ByteMask::of(b" \t");
        if bounds.start >= bounds.end {
            return (false, EmailStats::default());
        }
        let mut buf = Vec::with_capacity(bounds.end - bounds.start);
        let mut chunks = store.raw_chunks(bounds.start, bounds.end);
        while let Some(chunk) = chunks.next_bytes() {
            buf.extend_from_slice(chunk);
        }
        let check_bytes = |bytes: &[u8]| -> (bool, EmailStats) {
            let has_ws = if mask != ByteMask::ALL && !mask.overlaps(WS_MASK) {
                false
            } else {
                let mut prev_slash = false;
                let mut found_ws = false;
                for &b in bytes {
                    if b == b'\t' || (b == b' ' && !prev_slash) {
                        found_ws = true;
                        break;
                    }
                    prev_slash = b == b'\\';
                }
                found_ws
            };
            (
                has_ws,
                EmailStats::from_decoded_with_mask(bytes, mask.has(b'@')),
            )
        };
        if rel_holes.is_empty() {
            return check_bytes(&buf);
        }
        let len = buf.len();
        let mut clean = Vec::with_capacity(len);
        let mut pos = 0usize;
        for h in rel_holes {
            let hs = h.start.min(len);
            let he = h.end.min(len);
            if pos < hs {
                clean.extend_from_slice(&buf[pos..hs]);
            }
            pos = pos.max(he);
        }
        if pos < len {
            clean.extend_from_slice(&buf[pos..len]);
        }
        check_bytes(&clean)
    }

    #[allow(clippy::cast_possible_truncation)]
    fn closer_from_slice_with_mask(slice: &[u8], mask: ByteMask) -> CloserStats {
        const CLOSER_SCAN_MASK: ByteMask = ByteMask::of(b"\r\n`~:$-.\\?%]>{\"'<");
        const SPACE_TAB_MASK: ByteMask = ByteMask::of(b" \t");
        if slice.is_empty() {
            return CloserStats::default();
        }
        if !mask.overlaps(CLOSER_SCAN_MASK) {
            let take_head = slice.len().min(9);
            let mut head_bytes = [0u8; 9];
            head_bytes[..take_head].copy_from_slice(&slice[..take_head]);
            let take_tail = slice.len().min(9);
            let mut tail_bytes = [0u8; 9];
            tail_bytes[..take_tail].copy_from_slice(&slice[slice.len() - take_tail..]);
            let is_blank = mask.is_subset_of(SPACE_TAB_MASK);
            return CloserStats {
                head_len: take_head as u8,
                head_bytes,
                tail_len: take_tail as u8,
                tail_bytes,
                bits: 0,
                has_break: false,
                starts_lf: false,
                ends_cr: false,
                head_blank: is_blank,
                tail_blank: is_blank,
                mid_blank: false,
            };
        }
        CloserStats::from_bytes(slice)
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn from_text_and_row(slice_s: &str, row: RowScan) -> Self {
        let bytes = slice_s.as_bytes();
        let byte_mask = ByteMask::of(bytes);
        let (ticks, wide_runs) = TickRunStats::from_slice_with_mask(bytes, byte_mask);
        let wide_lens: Box<[u32]> = if wide_runs.is_empty() {
            Box::new([])
        } else {
            let mut lens: Vec<u32> = wide_runs.into_iter().map(|(_, len)| len as u32).collect();
            lens.sort_unstable();
            lens.dedup();
            lens.into_boxed_slice()
        };
        let has_esc_or_amp = byte_mask.has(b'\\') || byte_mask.has(b'&');
        let has_word_space = if byte_mask.has(b'\t') {
            true
        } else if byte_mask.has(b' ') {
            if byte_mask.has(b'\\') {
                let mut prev_slash = false;
                let mut found = false;
                for &b in bytes {
                    if b == b' ' && !prev_slash {
                        found = true;
                        break;
                    }
                    prev_slash = b == b'\\';
                }
                found
            } else {
                true
            }
        } else {
            false
        };
        Self {
            byte_mask,
            ticks,
            wide_lens,
            raw_close: RawUnescapedClose::from_slice_with_mask(bytes, byte_mask),
            autolink: AutolinkClose::from_slice_with_mask(bytes, byte_mask),
            esc_close: EscCloseStats::from_slice_with_mask(bytes, byte_mask),
            raw_dest: RawDestStats::from_slice_with_mask(bytes, byte_mask),
            attr_close: AttrCloseStats::from_slice_with_mask(bytes, byte_mask),
            url: UrlStats::from_text_with_mask(slice_s, byte_mask),
            closer: Self::closer_from_slice_with_mask(bytes, byte_mask),
            row,
            email: EmailStats::from_decoded_with_mask(bytes, byte_mask.has(b'@')),
            has_word_space,
            has_esc_or_amp,
            has_exhausted_inline: false,
            has_veiled_lead: false,
            has_veiled_tail: false,
            has_holes: false,
            bra: BraTransfer::default(),
            delim: DelimTransfer::default(),
        }
    }

    pub fn to_seam_stats(&self, piece_bytes: usize) -> SeamStats {
        SeamStats {
            bytes: piece_bytes,
            pieces: 1,
            byte_mask: self.byte_mask,
            ticks: self.ticks,
            raw_close: self.raw_close,
            autolink: self.autolink,
            esc_close: self.esc_close,
            raw_dest: self.raw_dest,
            attr_close: self.attr_close,
            url: self.url,
            closer: self.closer,
            email: self.email,
            has_word_space: self.has_word_space,
            has_esc_or_amp: self.has_esc_or_amp,
            has_exhausted_inline: self.has_exhausted_inline,
            has_veiled_lead: self.has_veiled_lead,
            has_veiled_tail: self.has_veiled_tail,
            has_holes: self.has_holes,
            bra: self.bra.clone(),
            delim: self.delim.clone(),
        }
    }
}

/// Constant idempotent [`BraTransfer`] of an interior veiled-middle piece.
pub const VEILED_MID_BRA: BraTransfer = BraTransfer {
    is_non_vacant: true,
    flow: BraFlow {
        text_entry_and_exit: true,
        has_unmatched_ket_past_popped: false,
        depends_on_bra_ctx: false,
        recorded_bra_ctx: 0,
        popped_bras: 0,
    },
    min_entry_bras: 0,
    max_entry_bras: u32::MAX,
    depth_labels: DepthLabels::VACANT,
    pushed: SumTree::VACANT,
};

/// Constant idempotent [`DelimTransfer`] of an interior veiled-middle piece.
pub const VEILED_MID_DELIM: DelimTransfer = DelimTransfer {
    is_non_vacant: true,
    mutates_floor_meta: false,
    probes_floor_meta: false,
    popped_floors: 0,
    lead_wb: false,
    had_wb: false,
    flow: DelimFlow {
        popped_delims: 0,
        probes_top_delim: false,
        exposed_delim_close_mask: 0,
        exposed_word_close_mask: 0,
        past_popped_delim_close_mask: 0,
        past_popped_word_close_mask: 0,
    },
    pushed: SumTree::VACANT,
};

/// Trait implemented by `PieceRecord` (`L4`) so one generic
/// [`SeamTreeCtx`] executes all `O(log P)` [`SpanOps`] walks.
pub trait HasSeamPiece: TreeItem {
    fn piece_len(&self) -> usize;
    fn piece_seam(&self) -> &PieceSeam;
    fn piece_rel_holes(&self) -> &[Bounds] {
        &[]
    }
    fn piece_bra(&self, _tag: Self::Tag) -> &BraTransfer {
        &self.piece_seam().bra
    }
    fn piece_delim(&self, _tag: Self::Tag) -> &DelimTransfer {
        &self.piece_seam().delim
    }
    fn piece_has_exhausted_inline(&self, _tag: Self::Tag) -> bool {
        self.piece_seam().has_exhausted_inline
    }
    fn piece_has_veiled_lead(&self, _tag: Self::Tag) -> bool {
        self.piece_seam().has_veiled_lead
    }
    fn piece_has_veiled_tail(&self, _tag: Self::Tag) -> bool {
        self.piece_seam().has_veiled_tail
    }
}

/// Trait implemented by [`SeamStats`] (`L2`) and `TileStats` (`L4`).
pub trait HasSeamStats: TreeStats {
    fn seam_stats(&self) -> &SeamStats;
}

/// Combined [`TreeStats`] summary embedded inside `TileStats`.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SeamStats {
    pub bytes: usize,
    pub pieces: usize,
    pub byte_mask: ByteMask,
    pub ticks: TickRunStats,
    pub raw_close: RawUnescapedClose,
    pub autolink: AutolinkClose,
    pub esc_close: EscCloseStats,
    pub raw_dest: RawDestStats,
    pub attr_close: AttrCloseStats,
    pub url: UrlStats,
    pub closer: CloserStats,
    pub email: EmailStats,
    pub has_word_space: bool,
    pub has_esc_or_amp: bool,
    pub has_exhausted_inline: bool,
    pub has_veiled_lead: bool,
    pub has_veiled_tail: bool,
    pub has_holes: bool,
    pub bra: BraTransfer,
    pub delim: DelimTransfer,
}

impl HasSeamStats for SeamStats {
    #[inline]
    fn seam_stats(&self) -> &SeamStats {
        self
    }
}

impl TreeStats for SeamStats {
    type Flow = ();

    fn combine(&self, right: &Self) -> Self {
        if self.pieces == 0 {
            return right.clone();
        }
        if right.pieces == 0 {
            return self.clone();
        }
        Self {
            bytes: self.bytes + right.bytes,
            pieces: self.pieces + right.pieces,
            byte_mask: self.byte_mask.union(right.byte_mask),
            ticks: self.ticks.combine(&right.ticks),
            raw_close: self.raw_close.combine(&right.raw_close),
            autolink: self.autolink.combine(&right.autolink),
            esc_close: self.esc_close.combine(&right.esc_close),
            raw_dest: self.raw_dest.combine(&right.raw_dest),
            attr_close: self.attr_close.combine(&right.attr_close),
            url: self.url.combine(&right.url),
            closer: self.closer.combine(right.closer),
            email: self.email.combine(right.email),
            has_word_space: self.has_word_space || right.has_word_space,
            has_esc_or_amp: self.has_esc_or_amp || right.has_esc_or_amp,
            has_exhausted_inline: self.has_exhausted_inline || right.has_exhausted_inline,
            has_veiled_lead: self.has_veiled_lead || right.has_veiled_lead,
            has_veiled_tail: self.has_veiled_tail || right.has_veiled_tail,
            has_holes: self.has_holes || right.has_holes,
            bra: self.bra.combine(&right.bra),
            delim: self.delim.combine(&right.delim),
        }
    }

    fn flow(&self, (): ()) {}
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SeamBytes(pub usize);

impl<S: HasSeamStats> View<S> for SeamBytes {
    fn of(stats: &S, _flow: S::Flow) -> Self {
        Self(stats.seam_stats().bytes)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0 + right.0)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct SeamTickView(TickRunStats);

impl<S: HasSeamStats> View<S> for SeamTickView {
    fn of(stats: &S, _flow: S::Flow) -> Self {
        Self(stats.seam_stats().ticks)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0.combine(&right.0))
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct SeamRawCloseView(RawUnescapedClose);

impl<S: HasSeamStats> View<S> for SeamRawCloseView {
    fn of(stats: &S, _flow: S::Flow) -> Self {
        Self(stats.seam_stats().raw_close)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0.combine(&right.0))
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct SeamAutolinkView(AutolinkClose);

impl<S: HasSeamStats> View<S> for SeamAutolinkView {
    fn of(stats: &S, _flow: S::Flow) -> Self {
        Self(stats.seam_stats().autolink)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0.combine(&right.0))
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct SeamEmailView(EmailStats);

impl<S: HasSeamStats> View<S> for SeamEmailView {
    fn of(stats: &S, _flow: S::Flow) -> Self {
        Self(stats.seam_stats().email)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0.combine(right.0))
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct SeamEscAmpView(bool);

impl<S: HasSeamStats> View<S> for SeamEscAmpView {
    fn of(stats: &S, _flow: S::Flow) -> Self {
        Self(stats.seam_stats().has_esc_or_amp)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0 || right.0)
    }
}

fn walk_flat_span<'a, T: TreeItem>(
    tree: &'a SumTree<T>,
    lo: usize,
    hi: usize,
    visit_fn: &mut impl FnMut(Visit<'a, T>) -> Walk,
) {
    if lo >= hi {
        return;
    }
    tree.walk(lo, &mut |visit| match visit {
        Visit::Tree { first, count, .. } => {
            if first >= hi {
                Walk::Stop
            } else if first + count > hi {
                Walk::Open
            } else {
                visit_fn(visit)
            }
        }
        Visit::Item { index, .. } => {
            if index >= hi {
                Walk::Stop
            } else {
                visit_fn(visit)
            }
        }
    });
}

fn find_tick_in_span<T>(
    tree: &SumTree<T>,
    lo: usize,
    hi: usize,
    open_ticks: usize,
    outer_after: TickRunStats,
    held_left: &mut TickRunStats,
    cur_base: &mut usize,
) -> Option<(usize, usize)>
where
    T: HasSeamPiece,
    T::Stats: HasSeamStats,
{
    let mut cand_hit: Option<(usize, usize)> = None;
    walk_flat_span(tree, lo, hi, &mut |visit| match visit {
        Visit::Tree {
            stats,
            first,
            count,
            ..
        } => {
            let ss = stats.seam_stats();
            let after_lead = tree
                .sum_range::<SeamTickView>(first + count, hi)
                .0
                .combine(&outer_after)
                .lead_ticks;
            let sub_rw = TickRunStats {
                is_non_vacant: true,
                all_ticks: false,
                lead_ticks: after_lead,
                tail_ticks: 0,
                inner_small: 0,
                inner_max_wide: 0,
            };
            if held_left
                .combine(&ss.ticks)
                .combine(&sub_rw)
                .has_inner_len(open_ticks)
            {
                Walk::Open
            } else {
                *held_left = held_left.combine(&ss.ticks);
                *cur_base += ss.bytes;
                Walk::Pass
            }
        }
        Visit::Item { item, index, .. } => {
            let ps = item.piece_seam();
            let after_ticks = tree
                .sum_range::<SeamTickView>(index + 1, hi)
                .0
                .combine(&outer_after);
            let after_lead = after_ticks.lead_ticks;
            let item_rw = TickRunStats {
                is_non_vacant: true,
                all_ticks: false,
                lead_ticks: after_lead,
                tail_ticks: 0,
                inner_small: 0,
                inner_max_wide: 0,
            };
            let exact_hit = if open_ticks <= 64 {
                held_left
                    .combine(&ps.ticks)
                    .combine(&item_rw)
                    .has_inner_len(open_ticks)
            } else {
                #[allow(clippy::cast_possible_truncation)]
                let want = open_ticks as u32;
                let border_hit = if ps.ticks.all_ticks {
                    held_left.tail_ticks + ps.ticks.lead_ticks + after_lead == want
                } else {
                    (held_left.tail_ticks + ps.ticks.lead_ticks == want)
                        || (ps.ticks.tail_ticks + after_lead == want)
                };
                border_hit || ps.wide_lens.binary_search(&want).is_ok()
            };
            if exact_hit {
                cand_hit = Some((*cur_base, held_left.tail_ticks as usize));
                Walk::Stop
            } else {
                *held_left = held_left.combine(&ps.ticks);
                *cur_base += item.piece_len();
                Walk::Pass
            }
        }
    });
    cand_hit
}

pub fn compose_bra_tree_span<T>(
    tree: &SumTree<T>,
    lo: usize,
    hi: usize,
    entries: &mut SumTree<BraEntry>,
) where
    T: HasSeamPiece,
    T::Stats: HasSeamStats,
{
    if lo >= hi {
        return;
    }
    let mut cur = entries.clone();
    let mut ok = true;
    walk_flat_span(tree, lo, hi, &mut |visit| match visit {
        Visit::Tree { stats, .. } => {
            if let Some(next) = stats.seam_stats().bra.compose_on(&cur) {
                cur = next;
                Walk::Pass
            } else {
                ok = false;
                Walk::Stop
            }
        }
        Visit::Item { item, tag, .. } => {
            if let Some(next) = item.piece_bra(tag).compose_on(&cur) {
                cur = next;
                Walk::Pass
            } else {
                ok = false;
                Walk::Stop
            }
        }
    });
    if ok {
        *entries = cur;
    }
}

pub fn compose_delim_tree_span<T>(
    tree: &SumTree<T>,
    lo: usize,
    hi: usize,
    entries: &mut SumTree<DelimEntry>,
) where
    T: HasSeamPiece,
    T::Stats: HasSeamStats,
{
    if lo >= hi {
        return;
    }
    let mut cur = entries.clone();
    let mut ok = true;
    walk_flat_span(tree, lo, hi, &mut |visit| match visit {
        Visit::Tree { stats, .. } => {
            if let Some(next) = stats.seam_stats().delim.compose_on(&cur) {
                cur = next;
                Walk::Pass
            } else {
                ok = false;
                Walk::Stop
            }
        }
        Visit::Item { item, tag, .. } => {
            if let Some(next) = item.piece_delim(tag).compose_on(&cur) {
                cur = next;
                Walk::Pass
            } else {
                ok = false;
                Walk::Stop
            }
        }
    });
    if ok {
        *entries = cur;
    }
}

macro_rules! seam_cur {
    ($this:expr, $bounds:expr, $slot:ident) => {{
        let win_b = $bounds;
        $slot = $this.holes_in_window(win_b);
        match $slot {
            Some(ref hl) => $this.store.cursor_in_with_holes(win_b, hl.as_slice()),
            None => $this.raw_cursor(win_b),
        }
    }};
}

/// Shared zero-allocation [`SpanOps`] query engine over any `SumTree<T>` where `T: HasSeamPiece`
/// and `T::Stats: HasSeamStats` (used by `TileTree` in `L4`).
pub struct SeamTreeCtx<'a, T: TreeItem> {
    pub store: &'a TextStore,
    pub holes: crate::text::HoleSlice<'a>,
    pub base: usize,
    pub tree: &'a SumTree<T>,
    pub wide_ticks: &'a WideTickIndex,
}

impl<'a, T> SeamTreeCtx<'a, T>
where
    T: TreeItem + HasSeamPiece,
    T::Stats: HasSeamStats,
{
    #[inline]
    fn raw_cursor(&self, bounds: Bounds) -> RopeCursor<'a> {
        self.store.cursor_in_with_holes(bounds, self.holes)
    }

    pub fn holes_in_window(&self, bounds: Bounds) -> Option<crate::text::HoleList> {
        if !self.holes.is_empty() || bounds.start >= bounds.end {
            return None;
        }
        if !self.tree.stats().is_some_and(|s| s.seam_stats().has_holes) {
            return None;
        }
        let (lo_idx, first_bounds, first_item) = self.piece_at_offset(bounds.start)?;
        let mut out = crate::text::HoleList::new();
        if bounds.end <= first_bounds.end {
            for rh in first_item.piece_rel_holes() {
                let s = (first_bounds.start + rh.start).max(bounds.start);
                let e = (first_bounds.start + rh.end).min(bounds.end);
                if s < e {
                    out.push_merged(Bounds::new(s, e));
                }
            }
            return (!out.is_empty()).then_some(out);
        }
        let hi_idx = self
            .piece_at_offset(bounds.end - 1)
            .map_or(lo_idx, |(i, _, _)| i);
        let mut cur_start = first_bounds.start;
        self.tree.walk(lo_idx, &mut |visit| match visit {
            Visit::Tree {
                stats,
                first,
                count,
                ..
            } => {
                if first > hi_idx {
                    Walk::Stop
                } else if !stats.seam_stats().has_holes && first + count <= hi_idx + 1 {
                    cur_start += stats.seam_stats().bytes;
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item { item, index, .. } => {
                if index > hi_idx {
                    return Walk::Stop;
                }
                let p_len = item.piece_len();
                for rh in item.piece_rel_holes() {
                    let s = (cur_start + rh.start).max(bounds.start);
                    let e = (cur_start + rh.end).min(bounds.end);
                    if s < e {
                        out.push_merged(Bounds::new(s, e));
                    }
                }
                cur_start += p_len;
                Walk::Pass
            }
        });
        (!out.is_empty()).then_some(out)
    }

    fn item_hole_slice<'b>(
        &'b self,
        item: &T,
        piece_start: usize,
        bounds: Bounds,
        scratch: &'b mut crate::text::HoleList,
    ) -> crate::text::HoleSlice<'b> {
        if !self.holes.is_empty() {
            return self.holes;
        }
        scratch.clear();
        if bounds.start < bounds.end {
            for rh in item.piece_rel_holes() {
                let s = (piece_start + rh.start).max(bounds.start);
                let e = (piece_start + rh.end).min(bounds.end);
                if s < e {
                    scratch.push_merged(Bounds::new(s, e));
                }
            }
        }
        scratch.as_slice()
    }

    pub fn prev_non_hole_pos_before(&self, floor: usize, at: usize) -> Option<(usize, u8)> {
        if at <= floor {
            return None;
        }
        if !self.holes.is_empty() || !self.tree.stats().is_some_and(|s| s.seam_stats().has_holes) {
            let cur = self
                .store
                .cursor_in_with_holes(Bounds::new(floor, at), self.holes);
            return cur.prev_pos_before(floor, at);
        }
        let (hi_idx, hi_bounds, first_item) = self.piece_at_offset(at - 1)?;
        let mut scratch = crate::text::HoleList::new();
        if floor >= hi_bounds.start {
            let span_b = Bounds::new(floor, at);
            let hs = self.item_hole_slice(first_item, hi_bounds.start, span_b, &mut scratch);
            return self
                .store
                .cursor_in_with_holes(span_b, hs)
                .prev_pos_before(floor, at);
        }
        let mut cur_end = hi_bounds.end;
        let mut found: Option<(usize, u8)> = None;
        self.tree.walk_back(hi_idx + 1, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if cur_end <= floor || found.is_some() {
                    return Walk::Stop;
                }
                let ss = stats.seam_stats();
                if ss.has_holes {
                    Walk::Open
                } else {
                    let sub_start = cur_end.saturating_sub(ss.bytes);
                    let lo = sub_start.max(floor);
                    let hi = cur_end.min(at);
                    if lo < hi {
                        let pc = self.store.cursor_in_with_holes(
                            Bounds::new(lo, hi),
                            crate::text::HoleSlice::NONE,
                        );
                        if let Some(hit) = pc.prev_pos_before(lo, hi) {
                            found = Some(hit);
                            return Walk::Stop;
                        }
                    }
                    cur_end = sub_start;
                    Walk::Pass
                }
            }
            Visit::Item { item, .. } => {
                if cur_end <= floor || found.is_some() {
                    return Walk::Stop;
                }
                let p_start = cur_end.saturating_sub(item.piece_len());
                let lo = p_start.max(floor);
                let hi = cur_end.min(at);
                if lo < hi {
                    let span_b = Bounds::new(lo, hi);
                    let hs = self.item_hole_slice(item, p_start, span_b, &mut scratch);
                    let pc = self.store.cursor_in_with_holes(span_b, hs);
                    if let Some(hit) = pc.prev_pos_before(lo, hi) {
                        found = Some(hit);
                        return Walk::Stop;
                    }
                }
                cur_end = p_start;
                Walk::Pass
            }
        });
        found
    }

    pub fn prev_non_hole_steps(&self, floor: usize, from: usize, steps: usize) -> usize {
        if steps == 0 || from <= floor {
            return from.max(floor);
        }
        if !self.holes.is_empty() || !self.tree.stats().is_some_and(|s| s.seam_stats().has_holes) {
            let cur = self
                .store
                .cursor_in_with_holes(Bounds::new(floor, from), self.holes);
            let mut at = from;
            let mut rem = steps;
            while rem > 0 {
                let Some((prev, _)) = cur.prev_pos_before(floor, at) else {
                    return floor;
                };
                at = prev;
                rem -= 1;
            }
            return at;
        }
        let Some((hi_idx, hi_bounds, _)) = self.piece_at_offset(from - 1) else {
            return floor;
        };
        let mut cur_end = hi_bounds.end;
        let mut at = from;
        let mut rem = steps;
        let mut scratch = crate::text::HoleList::new();
        self.tree.walk_back(hi_idx + 1, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if cur_end <= floor || rem == 0 {
                    return Walk::Stop;
                }
                let ss = stats.seam_stats();
                if ss.has_holes {
                    Walk::Open
                } else {
                    let sub_start = cur_end.saturating_sub(ss.bytes);
                    let lo = sub_start.max(floor);
                    let hi = cur_end.min(at);
                    if lo < hi {
                        let pc = self.store.cursor_in_with_holes(
                            Bounds::new(lo, hi),
                            crate::text::HoleSlice::NONE,
                        );
                        let mut cur_at = hi;
                        while rem > 0 {
                            if let Some((prev, _)) = pc.prev_pos_before(lo, cur_at) {
                                cur_at = prev;
                                at = prev;
                                rem -= 1;
                            } else {
                                break;
                            }
                        }
                    }
                    cur_end = sub_start;
                    if rem == 0 {
                        Walk::Stop
                    } else {
                        Walk::Pass
                    }
                }
            }
            Visit::Item { item, .. } => {
                if cur_end <= floor || rem == 0 {
                    return Walk::Stop;
                }
                let p_start = cur_end.saturating_sub(item.piece_len());
                let lo = p_start.max(floor);
                let hi = cur_end.min(at);
                if lo < hi {
                    let span_b = Bounds::new(lo, hi);
                    let hs = self.item_hole_slice(item, p_start, span_b, &mut scratch);
                    let pc = self.store.cursor_in_with_holes(span_b, hs);
                    let mut cur_at = hi;
                    while rem > 0 {
                        if let Some((prev, _)) = pc.prev_pos_before(lo, cur_at) {
                            cur_at = prev;
                            at = prev;
                            rem -= 1;
                        } else {
                            break;
                        }
                    }
                }
                cur_end = p_start;
                if rem == 0 {
                    Walk::Stop
                } else {
                    Walk::Pass
                }
            }
        });
        if rem > 0 {
            floor
        } else {
            at
        }
    }

    pub fn next_non_hole_bytes<const N: usize>(
        &self,
        from: usize,
        host_end: usize,
        buf: &mut [(usize, u8); N],
    ) -> usize {
        if N == 0 || from >= host_end {
            return 0;
        }
        if !self.holes.is_empty() || !self.tree.stats().is_some_and(|s| s.seam_stats().has_holes) {
            let mut cur = self
                .store
                .cursor_in_with_holes(Bounds::new(from, host_end), self.holes);
            let mut filled = 0usize;
            while filled < N {
                let Some(b) = cur.peek() else {
                    break;
                };
                buf[filled] = (cur.pos(), b);
                filled += 1;
                cur.step(1);
            }
            return filled;
        }
        let Some((lo_idx, first_bounds, first_item)) = self.piece_at_offset(from) else {
            return 0;
        };
        let mut scratch = crate::text::HoleList::new();
        let first_end = first_bounds.end.min(host_end);
        let first_b = Bounds::new(from, first_end);
        let first_hs = self.item_hole_slice(first_item, first_bounds.start, first_b, &mut scratch);
        let mut f_cur = self.store.cursor_in_with_holes(first_b, first_hs);
        let mut filled = 0usize;
        while filled < N {
            let Some(b) = f_cur.peek() else {
                break;
            };
            buf[filled] = (f_cur.pos(), b);
            filled += 1;
            f_cur.step(1);
        }
        if filled == N || first_end >= host_end {
            return filled;
        }
        let mut cur_start = first_bounds.end;
        self.tree.walk(lo_idx + 1, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if cur_start >= host_end || filled == N {
                    return Walk::Stop;
                }
                let ss = stats.seam_stats();
                if ss.has_holes {
                    Walk::Open
                } else {
                    let lim = (cur_start + ss.bytes).min(host_end);
                    let mut pc = self.store.cursor_in_with_holes(
                        Bounds::new(cur_start, lim),
                        crate::text::HoleSlice::NONE,
                    );
                    while filled < N {
                        let Some(b) = pc.peek() else {
                            break;
                        };
                        buf[filled] = (pc.pos(), b);
                        filled += 1;
                        pc.step(1);
                    }
                    cur_start += ss.bytes;
                    if filled == N || cur_start >= host_end {
                        Walk::Stop
                    } else {
                        Walk::Pass
                    }
                }
            }
            Visit::Item { item, .. } => {
                if cur_start >= host_end || filled == N {
                    return Walk::Stop;
                }
                let p_len = item.piece_len();
                let lim = (cur_start + p_len).min(host_end);
                let span_b = Bounds::new(cur_start, lim);
                let hs = self.item_hole_slice(item, cur_start, span_b, &mut scratch);
                let mut pc = self.store.cursor_in_with_holes(span_b, hs);
                while filled < N {
                    let Some(b) = pc.peek() else {
                        break;
                    };
                    buf[filled] = (pc.pos(), b);
                    filled += 1;
                    pc.step(1);
                }
                cur_start += p_len;
                if filled == N || cur_start >= host_end {
                    Walk::Stop
                } else {
                    Walk::Pass
                }
            }
        });
        filled
    }

    pub fn scan_lead_byte_run(
        &self,
        from: usize,
        host_end: usize,
        aim: u8,
    ) -> Option<(usize, usize, usize, usize)> {
        if from >= host_end {
            return None;
        }
        let mut first_pos: Option<usize> = None;
        let mut run_count = 0usize;
        let mut last_aim_end = from;
        let mut next_pos: Option<usize> = None;

        if !self.holes.is_empty() || !self.tree.stats().is_some_and(|s| s.seam_stats().has_holes) {
            let mut cur = self
                .store
                .cursor_in_with_holes(Bounds::new(from, host_end), self.holes);
            while let Some(b) = cur.peek() {
                let p = cur.pos();
                if first_pos.is_none() {
                    first_pos = Some(p);
                }
                if b == aim {
                    run_count += 1;
                    last_aim_end = p + 1;
                    cur.step(1);
                } else {
                    next_pos = Some(p);
                    break;
                }
            }
            let fp = first_pos?;
            return Some((fp, run_count, last_aim_end, next_pos.unwrap_or(host_end)));
        }

        let (lo_idx, first_bounds, first_item) = self.piece_at_offset(from)?;
        let mut scratch = crate::text::HoleList::new();
        let first_end = first_bounds.end.min(host_end);
        {
            let first_b = Bounds::new(from, first_end);
            let first_hs =
                self.item_hole_slice(first_item, first_bounds.start, first_b, &mut scratch);
            let mut f_cur = self.store.cursor_in_with_holes(first_b, first_hs);
            while let Some(b) = f_cur.peek() {
                let p = f_cur.pos();
                if first_pos.is_none() {
                    first_pos = Some(p);
                }
                if b == aim {
                    run_count += 1;
                    last_aim_end = p + 1;
                    f_cur.step(1);
                } else {
                    return Some((p.min(first_pos.unwrap_or(p)), run_count, last_aim_end, p));
                }
            }
        }
        if first_end < host_end {
            let mut cur_start = first_bounds.end;
            self.tree.walk(lo_idx + 1, &mut |visit| match visit {
                Visit::Tree { stats, .. } => {
                    if cur_start >= host_end || next_pos.is_some() {
                        return Walk::Stop;
                    }
                    let ss = stats.seam_stats();
                    if ss.has_holes {
                        Walk::Open
                    } else {
                        let lim = (cur_start + ss.bytes).min(host_end);
                        let mut pc = self.store.cursor_in_with_holes(
                            Bounds::new(cur_start, lim),
                            crate::text::HoleSlice::NONE,
                        );
                        while let Some(b) = pc.peek() {
                            let p = pc.pos();
                            if first_pos.is_none() {
                                first_pos = Some(p);
                            }
                            if b == aim {
                                run_count += 1;
                                last_aim_end = p + 1;
                                pc.step(1);
                            } else {
                                next_pos = Some(p);
                                return Walk::Stop;
                            }
                        }
                        cur_start += ss.bytes;
                        Walk::Pass
                    }
                }
                Visit::Item { item, .. } => {
                    if cur_start >= host_end || next_pos.is_some() {
                        return Walk::Stop;
                    }
                    let p_len = item.piece_len();
                    let lim = (cur_start + p_len).min(host_end);
                    let span_b = Bounds::new(cur_start, lim);
                    let hs = self.item_hole_slice(item, cur_start, span_b, &mut scratch);
                    let mut pc = self.store.cursor_in_with_holes(span_b, hs);
                    while let Some(b) = pc.peek() {
                        let p = pc.pos();
                        if first_pos.is_none() {
                            first_pos = Some(p);
                        }
                        if b == aim {
                            run_count += 1;
                            last_aim_end = p + 1;
                            pc.step(1);
                        } else {
                            next_pos = Some(p);
                            return Walk::Stop;
                        }
                    }
                    cur_start += p_len;
                    Walk::Pass
                }
            });
        }
        let fp = first_pos?;
        Some((fp, run_count, last_aim_end, next_pos.unwrap_or(host_end)))
    }

    pub fn find_exact_tick_run_from(
        &self,
        scan_from: usize,
        host_end: usize,
        open_ticks: usize,
    ) -> Option<Bounds> {
        if open_ticks == 0 || scan_from >= host_end {
            return None;
        }
        let (lo_idx, first_bounds, _) = self.piece_at_offset(scan_from)?;
        let mut cur_start = first_bounds.start;
        let mut cur_run_start = 0usize;
        let mut cur_run_len = 0usize;
        let mut cur_run_end = 0usize;
        let mut found: Option<Bounds> = None;
        let mut scratch = crate::text::HoleList::new();
        self.tree.walk(lo_idx, &mut |visit| match visit {
            Visit::Tree { .. } => {
                if cur_start >= host_end || found.is_some() {
                    Walk::Stop
                } else {
                    Walk::Open
                }
            }
            Visit::Item { item, .. } => {
                if cur_start >= host_end || found.is_some() {
                    return Walk::Stop;
                }
                let p_len = item.piece_len();
                let lo = cur_start.max(scan_from);
                let hi = (cur_start + p_len).min(host_end);
                if lo < hi {
                    let span_b = Bounds::new(lo, hi);
                    let hs = self.item_hole_slice(item, cur_start, span_b, &mut scratch);
                    let mut pc = self.store.cursor_in_with_holes(span_b, hs);
                    while let Some(b) = pc.peek() {
                        let p = pc.pos();
                        if b == b'`' {
                            if cur_run_len == 0 {
                                cur_run_start = p;
                            }
                            cur_run_len += 1;
                            cur_run_end = p + 1;
                            pc.step(1);
                        } else {
                            if cur_run_len == open_ticks {
                                found = Some(Bounds::new(cur_run_start, cur_run_end));
                                return Walk::Stop;
                            }
                            cur_run_len = 0;
                            pc.step(1);
                        }
                    }
                }
                cur_start += p_len;
                Walk::Pass
            }
        });
        if found.is_some() {
            found
        } else if cur_run_len == open_ticks {
            Some(Bounds::new(cur_run_start, cur_run_end))
        } else {
            None
        }
    }

    pub fn piece_at_offset_with_tag(
        &self,
        offset: usize,
    ) -> Option<(usize, Bounds, &'a T, T::Tag)> {
        if self.tree.is_vacant() || offset < self.base {
            return None;
        }
        let rel = offset - self.base;
        let total = self.tree.stats().map_or(0, |s| s.seam_stats().bytes);
        if rel >= total {
            return None;
        }
        let place = self.tree.seek::<SeamBytes>(|v| v.0 > rel)?;
        let start = self.base + place.before.0;
        Some((
            place.index,
            Bounds::new(start, start + place.item.piece_len()),
            place.item.as_ref(),
            place.tag,
        ))
    }

    /// Returns `(piece_index, piece_doc_bounds, &T)` for the piece containing `offset`.
    pub fn piece_at_offset(&self, offset: usize) -> Option<(usize, Bounds, &'a T)> {
        let (idx, bounds, item, _) = self.piece_at_offset_with_tag(offset)?;
        Some((idx, bounds, item))
    }

    #[inline]
    fn walk_span(&self, lo: usize, hi: usize, visit_fn: &mut impl FnMut(Visit<'a, T>) -> Walk) {
        walk_flat_span(self.tree, lo, hi, visit_fn);
    }

    /// Returns `(piece_doc_bounds, &T)` for piece `index` in `O(log P)`.
    pub fn piece_at_index(&self, index: usize) -> Option<(Bounds, &'a T)> {
        if index >= self.tree.count() {
            return None;
        }
        let item = self.tree.item(index)?;
        let before = self.tree.sum_range::<SeamBytes>(0, index).0;
        let start = self.base + before;
        Some((Bounds::new(start, start + item.piece_len()), item))
    }

    pub fn seam_word_has_at(&self, piece_index: usize) -> bool {
        let Some(piece) = self.tree.item(piece_index) else {
            return false;
        };
        let ps = piece.piece_seam();
        if ps.email.has_at {
            return true;
        }
        if ps.email.lead_email_len == 0 && ps.email.tail_email_len == 0 {
            return false;
        }
        if !self
            .tree
            .stats()
            .is_some_and(|s| s.seam_stats().email.has_at)
        {
            return false;
        }
        if ps.email.lead_email_len > 0 && piece_index > 0 {
            let left_email = self.tree.sum_range::<SeamEmailView>(0, piece_index).0;
            if left_email.tail_has_at {
                return true;
            }
        }
        let total_count = self.tree.count();
        if ps.email.tail_email_len > 0 && piece_index + 1 < total_count {
            let right_email = self
                .tree
                .sum_range::<SeamEmailView>(piece_index + 1, total_count)
                .0;
            if right_email.lead_has_at {
                return true;
            }
        }
        false
    }
}

impl<T> SeamTreeCtx<'_, T>
where
    T: TreeItem + HasSeamPiece,
    T::Stats: HasSeamStats,
{
    #[allow(clippy::cast_possible_truncation, clippy::too_many_lines)]
    pub fn find_tick_run(&self, from: usize, open_ticks: usize, host_end: usize) -> Option<Bounds> {
        if open_ticks == 0 || from >= host_end {
            return None;
        }

        let (mut from_pos, lead_count, lead_end, after_lead) =
            self.scan_lead_byte_run(from, host_end, b'`')?;
        if from_pos >= host_end {
            return None;
        }
        if lead_count > 0 {
            if lead_count == open_ticks {
                return Some(Bounds::new(from_pos, lead_end));
            }
            from_pos = after_lead;
            if from_pos >= host_end {
                return None;
            }
        }

        if open_ticks > 64 && !self.wide_ticks.is_vacant() {
            if let Some(cand) = self.wide_ticks.find_in(from_pos, open_ticks, host_end) {
                let before_ok = self
                    .prev_non_hole_pos_before(from_pos, cand.start)
                    .is_none_or(|(_, b)| b != b'`');
                let after_ok = cand.end >= host_end || {
                    let mut one = [(0usize, 0u8); 1];
                    self.next_non_hole_bytes(cand.end, host_end, &mut one) == 0 || one[0].1 != b'`'
                };
                if before_ok && after_ok {
                    return Some(cand);
                }
            }
            if host_end - from_pos >= open_ticks {
                let cand_start = self.prev_non_hole_steps(from_pos, host_end, open_ticks);
                if self
                    .prev_non_hole_pos_before(from_pos, cand_start)
                    .is_none_or(|(_, b)| b != b'`')
                {
                    if let Some((_, count, _, end_after)) =
                        self.scan_lead_byte_run(cand_start, host_end, b'`')
                    {
                        if end_after == host_end && count == open_ticks {
                            return Some(Bounds::new(cand_start, host_end));
                        }
                    }
                }
            }
            return None;
        }

        let (start_idx, first_bounds, _) = self.piece_at_offset(from_pos)?;
        let first_end = first_bounds.end.min(host_end);

        let hl_first;
        let mut cur = seam_cur!(self, Bounds::new(from_pos, first_end), hl_first);
        let mut held_ticks = 0usize;
        while !cur.at_end() {
            if cur.peek() == Some(b'`') {
                let s = cur.pos();
                let mut count = 0usize;
                while cur.peek() == Some(b'`') {
                    cur.step(1);
                    count += 1;
                }
                let e = cur.pos();
                if e == first_end && first_end < host_end {
                    held_ticks = count;
                    break;
                }
                if count == open_ticks {
                    return Some(Bounds::new(s, e));
                }
            } else {
                cur.step(1);
            }
        }
        if first_end >= host_end {
            return None;
        }

        let next_piece_idx = start_idx + 1;
        let end_idx = self
            .piece_at_offset(host_end.saturating_sub(1))
            .map_or(self.tree.count(), |(idx, _, _)| idx);
        let mut held_left = TickRunStats {
            is_non_vacant: true,
            all_ticks: false,
            lead_ticks: 0,
            tail_ticks: held_ticks as u32,
            inner_small: 0,
            inner_max_wide: 0,
        };
        let tail_lead = self.piece_at_index(end_idx).map_or(0, |(tp_bounds, _)| {
            let lim = tp_bounds.end.min(host_end);
            let hl_tp;
            let mut tc = seam_cur!(self, Bounds::new(tp_bounds.start, lim), hl_tp);
            let mut n = 0u32;
            while tc.peek() == Some(b'`') {
                tc.step(1);
                n += 1;
            }
            n
        });
        let right_wall = TickRunStats {
            is_non_vacant: true,
            all_ticks: false,
            lead_ticks: tail_lead,
            tail_ticks: 0,
            inner_small: 0,
            inner_max_wide: 0,
        };

        if next_piece_idx < end_idx {
            let mid_ticks = self
                .tree
                .sum_range::<SeamTickView>(next_piece_idx, end_idx)
                .0;
            if mid_ticks.is_non_vacant {
                let sealed = held_left.combine(&mid_ticks).combine(&right_wall);
                if sealed.has_inner_len(open_ticks) {
                    let mut cur_base = first_bounds.end;
                    let cand_piece_start = find_tick_in_span(
                        self.tree,
                        next_piece_idx,
                        end_idx,
                        open_ticks,
                        right_wall,
                        &mut held_left,
                        &mut cur_base,
                    )
                    .map(|(hit_base, back_ticks)| {
                        self.prev_non_hole_steps(from_pos, hit_base, back_ticks)
                    });
                    if let Some(scan_from) = cand_piece_start {
                        if let Some(hit) =
                            self.find_exact_tick_run_from(scan_from, host_end, open_ticks)
                        {
                            return Some(hit);
                        }
                    }
                } else {
                    held_left = held_left.combine(&mid_ticks);
                }
            }
        }

        if next_piece_idx <= end_idx {
            if let Some((tp_bounds, _)) = self.piece_at_index(end_idx) {
                if tp_bounds.start < host_end {
                    let back_start = self.prev_non_hole_steps(
                        from_pos,
                        tp_bounds.start,
                        held_left.tail_ticks as usize,
                    );
                    if let Some(hit) =
                        self.find_exact_tick_run_from(back_start, host_end, open_ticks)
                    {
                        return Some(hit);
                    }
                }
            }
        }
        None
    }

    pub fn find_raw_close(&self, from: usize, kind: u8, host_end: usize) -> Option<Bounds> {
        let pat: &[u8] = match kind {
            RAW_CLOSE_HTML_COMMENT => b"-->",
            RAW_CLOSE_HTML_PI => b"?>",
            RAW_CLOSE_HTML_CDATA => b"]]>",
            RAW_CLOSE_PERCENT => b"%%",
            _ => return None,
        };
        if from + pat.len() > host_end {
            return None;
        }
        let bit = 1u8 << kind;
        let (start_idx, first_bounds, _) = self.piece_at_offset(from)?;
        let (end_idx, _, _) = self.piece_at_offset(host_end - 1)?;

        let span_mask = self
            .tree
            .sum_range::<SeamRawCloseView>(start_idx, end_idx + 1)
            .0
            .found_mask;
        if (span_mask & bit) == 0 {
            return None;
        }

        let first_end = first_bounds.end.min(host_end);
        let first_holes;
        let mut first_cur = seam_cur!(self, Bounds::new(from, first_end), first_holes);
        while first_cur.left() >= pat.len() {
            let p = first_cur.pos();
            if first_cur.peek() == Some(pat[0])
                && (1..pat.len()).all(|d| first_cur.peek_rel(d) == Some(pat[d]))
            {
                let mut end_cur = first_cur;
                end_cur.step(pat.len());
                return Some(Bounds::new(p, end_cur.pos()));
            }
            first_cur.step(1);
        }
        if first_end >= host_end || start_idx >= end_idx {
            return None;
        }

        let head_holes;
        let hcur = seam_cur!(self, Bounds::new(from, first_end), head_holes);
        let mut rev_tail = [0u8; 2];
        let mut tail_len = 0usize;
        let mut walk_pos = first_end;
        while tail_len < 2 {
            let Some((prev, b)) = hcur.prev_pos_before(from, walk_pos) else {
                break;
            };
            rev_tail[tail_len] = b;
            tail_len += 1;
            walk_pos = prev;
        }
        let tail_bytes = match tail_len {
            2 => [rev_tail[1], rev_tail[0]],
            1 => [rev_tail[0], 0],
            _ => [0, 0],
        };
        let mut left_tail = RawUnescapedClose {
            len: u32::try_from(tail_len).unwrap_or(0),
            lead: tail_bytes,
            tail: tail_bytes,
            found_mask: 0,
        };

        let rem_raw = self
            .tree
            .sum_range::<SeamRawCloseView>(start_idx + 1, end_idx + 1)
            .0;
        let rem_total = left_tail.combine(&rem_raw);
        if (rem_total.found_mask & bit) == 0 {
            return None;
        }

        let mut hit_bounds: Option<Bounds> = None;
        let mut cur_base = first_bounds.end;
        self.walk_span(start_idx + 1, end_idx + 1, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if cur_base >= host_end {
                    return Walk::Stop;
                }
                let ss = stats.seam_stats();
                let fused = left_tail.combine(&ss.raw_close);
                if (fused.found_mask & bit) != 0 {
                    Walk::Open
                } else {
                    left_tail = fused;
                    cur_base += ss.bytes;
                    Walk::Pass
                }
            }
            Visit::Item { item, .. } => {
                if cur_base >= host_end {
                    return Walk::Stop;
                }
                let ps = item.piece_seam();
                let item_end = cur_base + item.piece_len();
                let fused = left_tail.combine(&ps.raw_close);
                if (fused.found_mask & bit) != 0 {
                    let win_start = self.prev_non_hole_steps(from, cur_base, 2);
                    let win_end = item_end.min(host_end);
                    let hl_w;
                    let mut cur = seam_cur!(self, Bounds::new(win_start, win_end), hl_w);
                    while cur.left() >= pat.len() {
                        let p = cur.pos();
                        if cur.peek() == Some(pat[0])
                            && (1..pat.len()).all(|d| cur.peek_rel(d) == Some(pat[d]))
                        {
                            let mut end_cur = cur;
                            end_cur.step(pat.len());
                            hit_bounds = Some(Bounds::new(p, end_cur.pos()));
                            return Walk::Stop;
                        }
                        cur.step(1);
                    }
                    if item_end >= host_end {
                        return Walk::Stop;
                    }
                }
                left_tail = fused;
                cur_base = item_end;
                Walk::Pass
            }
        });
        hit_bounds
    }

    pub fn find_autolink_stop(&self, from: usize, host_end: usize) -> Option<(usize, u8)> {
        if from >= host_end {
            return None;
        }
        let (start_idx, first_bounds, _) = self.piece_at_offset(from)?;
        let (end_idx, _, _) = self.piece_at_offset(host_end - 1)?;
        if self
            .tree
            .sum_range::<SeamAutolinkView>(start_idx, end_idx + 1)
            .0
            .first_stop
            == 0
        {
            return None;
        }
        let mut found: Option<(usize, u8)> = None;
        let mut cur_base = first_bounds.start;
        self.walk_span(start_idx, end_idx + 1, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if cur_base >= host_end {
                    return Walk::Stop;
                }
                let ss = stats.seam_stats();
                if ss.autolink.first_stop != 0 {
                    Walk::Open
                } else {
                    cur_base += ss.bytes;
                    Walk::Pass
                }
            }
            Visit::Item { item, .. } => {
                if cur_base >= host_end {
                    return Walk::Stop;
                }
                let ps = item.piece_seam();
                let item_end = cur_base + item.piece_len();
                if ps.autolink.first_stop != 0 {
                    let s = cur_base.max(from);
                    let e = item_end.min(host_end);
                    let hl_al;
                    let mut cur = seam_cur!(self, Bounds::new(s, e), hl_al);
                    while let Some(b) = cur.peek() {
                        if b == b'>' || b == b'<' || b == b' ' || b <= 0x1F || b == 0x7F {
                            found = Some((cur.pos(), b));
                            return Walk::Stop;
                        }
                        cur.step(1);
                    }
                }
                cur_base = item_end;
                Walk::Pass
            }
        });
        found
    }

    pub fn find_esc_close(
        &self,
        from: usize,
        mode: u8,
        entry_escaped: bool,
        host_end: usize,
    ) -> Option<Bounds> {
        let m = mode as usize;
        if m >= 8 || from >= host_end {
            return None;
        }
        let (start_idx, first_bounds, _) = self.piece_at_offset(from)?;
        let (end_idx, _, _) = self.piece_at_offset(host_end - 1)?;

        let mut state: u8 = u8::from(entry_escaped);
        let first_end = first_bounds.end.min(host_end);

        if from > first_bounds.start || first_end == host_end {
            let first_holes;
            let mut cur = seam_cur!(self, Bounds::new(from, first_end), first_holes);
            while let Some(b) = cur.peek() {
                let pos = cur.pos();
                state = step_esc_byte(mode, state, b);
                if state == ESC_FOUND {
                    return Some(esc_close_bounds_ending_at(mode, pos));
                }
                if state == ESC_ABORT {
                    return None;
                }
                cur.step(1);
            }
            if first_end >= host_end {
                return None;
            }
        }

        let (walk_from, mut cur_base) = if from > first_bounds.start {
            (start_idx + 1, first_bounds.end)
        } else {
            (start_idx, first_bounds.start)
        };
        if walk_from > end_idx {
            return None;
        }

        let mut hit: Option<Option<Bounds>> = None;
        self.walk_span(walk_from, end_idx + 1, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if (state as usize) >= 4 || cur_base >= host_end {
                    return Walk::Stop;
                }
                let ss = stats.seam_stats();
                if cur_base + ss.bytes > host_end {
                    return Walk::Open;
                }
                let next = ss.esc_close.modes[m][state as usize];
                if next < 4 {
                    state = next;
                    cur_base += ss.bytes;
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item { item, .. } => {
                if cur_base >= host_end {
                    return Walk::Stop;
                }
                let ps = item.piece_seam();
                let item_end = cur_base + item.piece_len();
                let lim = item_end.min(host_end);
                if lim == item_end && (state as usize) < 4 {
                    let next = ps.esc_close.modes[m][state as usize];
                    if next < 4 {
                        state = next;
                        cur_base = item_end;
                        return Walk::Pass;
                    }
                }
                let inner_holes;
                let mut cur = seam_cur!(self, Bounds::new(cur_base, lim), inner_holes);
                while let Some(b) = cur.peek() {
                    let pos = cur.pos();
                    state = step_esc_byte(mode, state, b);
                    if state == ESC_FOUND {
                        hit = Some(Some(esc_close_bounds_ending_at(mode, pos)));
                        return Walk::Stop;
                    }
                    if state == ESC_ABORT {
                        hit = Some(None);
                        return Walk::Stop;
                    }
                    cur.step(1);
                }
                cur_base = item_end;
                Walk::Pass
            }
        });
        hit.flatten()
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn find_raw_dest_stop(
        &self,
        from: usize,
        entry_escaped: bool,
        host_end: usize,
    ) -> Result<usize, Miss> {
        let stride = RESOURCE_DESTINATION_BALANCE_MAX + 1;
        let mut state: u8 = if entry_escaped { stride as u8 } else { 0 };
        if from >= host_end {
            return Ok(from);
        }
        let Some((start_idx, first_bounds, _)) = self.piece_at_offset(from) else {
            return Ok(from);
        };
        let end_idx = self
            .piece_at_offset(host_end - 1)
            .map_or(start_idx, |(idx, _, _)| idx);

        let first_end = first_bounds.end.min(host_end);
        if from > first_bounds.start || first_end == host_end {
            let first_holes;
            let mut cur = seam_cur!(self, Bounds::new(from, first_end), first_holes);
            while let Some(b) = cur.peek() {
                let pos = cur.pos();
                state = step_raw_dest_byte(state, b);
                if state == DEST_STOP_OK {
                    return Ok(pos);
                }
                if state == DEST_STOP_REFUSED {
                    return Err(Miss::Refused { at: pos + 1 });
                }
                cur.step(1);
            }
            if first_end >= host_end {
                let open_parens = (state as usize) % stride;
                return if open_parens == 0 {
                    Ok(host_end)
                } else {
                    Err(Miss::Exhausted { read_to: host_end })
                };
            }
        }

        let (walk_from, mut cur_base) = if from > first_bounds.start {
            (start_idx + 1, first_bounds.end)
        } else {
            (start_idx, first_bounds.start)
        };
        if walk_from <= end_idx && walk_from < self.tree.count() {
            let walk_end = end_idx.min(self.tree.count() - 1) + 1;
            let mut outcome: Option<Result<usize, Miss>> = None;
            self.walk_span(walk_from, walk_end, &mut |visit| match visit {
                Visit::Tree { stats, .. } => {
                    if (state as usize) >= DEST_STATES || cur_base >= host_end {
                        return Walk::Stop;
                    }
                    let ss = stats.seam_stats();
                    if cur_base + ss.bytes > host_end {
                        return Walk::Open;
                    }
                    let next = ss.raw_dest.table[state as usize];
                    if (next as usize) < DEST_STATES {
                        state = next;
                        cur_base += ss.bytes;
                        Walk::Pass
                    } else {
                        Walk::Open
                    }
                }
                Visit::Item { item, .. } => {
                    if cur_base >= host_end {
                        return Walk::Stop;
                    }
                    let ps = item.piece_seam();
                    let item_end = cur_base + item.piece_len();
                    let lim = item_end.min(host_end);
                    if lim == item_end && (state as usize) < DEST_STATES {
                        let next = ps.raw_dest.table[state as usize];
                        if (next as usize) < DEST_STATES {
                            state = next;
                            cur_base = item_end;
                            return Walk::Pass;
                        }
                    }
                    let inner_holes;
                    let mut cur = seam_cur!(self, Bounds::new(cur_base, lim), inner_holes);
                    while let Some(b) = cur.peek() {
                        let pos = cur.pos();
                        state = step_raw_dest_byte(state, b);
                        if state == DEST_STOP_OK {
                            outcome = Some(Ok(pos));
                            return Walk::Stop;
                        }
                        if state == DEST_STOP_REFUSED {
                            outcome = Some(Err(Miss::Refused { at: pos + 1 }));
                            return Walk::Stop;
                        }
                        cur.step(1);
                    }
                    cur_base = item_end;
                    Walk::Pass
                }
            });
            if let Some(res) = outcome {
                return res;
            }
        }

        let open_parens = (state as usize) % stride;
        if open_parens == 0 {
            Ok(host_end)
        } else {
            Err(Miss::Exhausted { read_to: host_end })
        }
    }

    pub fn find_attr_close(
        &self,
        from: usize,
        host_end: usize,
    ) -> Option<Result<(usize, bool, bool), Miss>> {
        if from >= host_end {
            return Some(Err(Miss::Exhausted { read_to: host_end }));
        }
        let (start_idx, first_bounds, _) = self.piece_at_offset(from)?;
        let (end_idx, _, _) = self.piece_at_offset(host_end - 1)?;
        let mut state: u8 = 0;
        let mut has_eq_or_quote = false;
        let mut has_anchor = false;
        let first_end = first_bounds.end.min(host_end);

        if from > first_bounds.start || first_end == host_end {
            let first_holes;
            let mut cur = seam_cur!(self, Bounds::new(from, first_end), first_holes);
            while let Some(b) = cur.peek() {
                let pos = cur.pos();
                if matches!(b, b'=' | b'"' | b'\'') {
                    has_eq_or_quote = true;
                }
                let (next_st, marks_anc) = step_attr_byte(state, b);
                if marks_anc {
                    has_anchor = true;
                }
                state = next_st;
                if state == ATTR_FOUND {
                    return Some(Ok((pos + 1, has_eq_or_quote, has_anchor)));
                }
                if state == ATTR_ABORT {
                    return Some(Err(Miss::Refused { at: pos }));
                }
                if state == ATTR_DEFER {
                    return None;
                }
                cur.step(1);
            }
            if first_end >= host_end {
                return if matches!(state, 9..=12) {
                    None
                } else {
                    Some(Err(Miss::Exhausted { read_to: host_end }))
                };
            }
        }

        let (walk_from, mut cur_base) = if from > first_bounds.start {
            (start_idx + 1, first_bounds.end)
        } else {
            (start_idx, first_bounds.start)
        };
        if walk_from <= end_idx && walk_from < self.tree.count() {
            type AttrCloseRes = Option<Result<(usize, bool, bool), Miss>>;
            let walk_end = end_idx.min(self.tree.count() - 1) + 1;
            let mut outcome: Option<AttrCloseRes> = None;
            self.walk_span(walk_from, walk_end, &mut |visit| match visit {
                Visit::Tree { stats, .. } => {
                    if (state as usize) >= ATTR_STATES || cur_base >= host_end {
                        return Walk::Stop;
                    }
                    let ss = stats.seam_stats();
                    if cur_base + ss.bytes > host_end {
                        return Walk::Open;
                    }
                    let next = ss.attr_close.table[state as usize];
                    if (next as usize) < ATTR_STATES {
                        has_anchor =
                            has_anchor || (ss.attr_close.anchor_mask & (1u16 << state)) != 0;
                        state = next;
                        has_eq_or_quote = has_eq_or_quote || ss.attr_close.has_eq_or_quote;
                        cur_base += ss.bytes;
                        Walk::Pass
                    } else if next == ATTR_DEFER {
                        outcome = Some(None);
                        Walk::Stop
                    } else {
                        Walk::Open
                    }
                }
                Visit::Item { item, .. } => {
                    if cur_base >= host_end {
                        return Walk::Stop;
                    }
                    let ps = item.piece_seam();
                    let item_end = cur_base + item.piece_len();
                    let lim = item_end.min(host_end);
                    if lim == item_end && (state as usize) < ATTR_STATES {
                        let next = ps.attr_close.table[state as usize];
                        if (next as usize) < ATTR_STATES {
                            has_anchor =
                                has_anchor || (ps.attr_close.anchor_mask & (1u16 << state)) != 0;
                            state = next;
                            has_eq_or_quote = has_eq_or_quote || ps.attr_close.has_eq_or_quote;
                            cur_base = item_end;
                            return Walk::Pass;
                        }
                        if next == ATTR_DEFER {
                            outcome = Some(None);
                            return Walk::Stop;
                        }
                    }
                    let inner_holes;
                    let mut cur = seam_cur!(self, Bounds::new(cur_base, lim), inner_holes);
                    while let Some(b) = cur.peek() {
                        let pos = cur.pos();
                        if matches!(b, b'=' | b'"' | b'\'') {
                            has_eq_or_quote = true;
                        }
                        let (next_st, marks_anc) = step_attr_byte(state, b);
                        if marks_anc {
                            has_anchor = true;
                        }
                        state = next_st;
                        if state == ATTR_FOUND {
                            outcome = Some(Some(Ok((pos + 1, has_eq_or_quote, has_anchor))));
                            return Walk::Stop;
                        }
                        if state == ATTR_ABORT {
                            outcome = Some(Some(Err(Miss::Refused { at: pos })));
                            return Walk::Stop;
                        }
                        if state == ATTR_DEFER {
                            outcome = Some(None);
                            return Walk::Stop;
                        }
                        cur.step(1);
                    }
                    cur_base = item_end;
                    Walk::Pass
                }
            });
            if let Some(res) = outcome {
                return res;
            }
        }
        if matches!(state, 9..=12) {
            None
        } else {
            Some(Err(Miss::Exhausted { read_to: host_end }))
        }
    }

    /// Locates the piece span within `[from, host_end)` (`byte_at(host_end - 1) == Some(b'}')`)
    /// containing the rightmost `#id` or valueless `id` anchor in `O(log P)` via [`AttrCloseStats`].
    pub fn last_attr_anchor_span(&self, from: usize, host_end: usize) -> Option<Bounds> {
        let inner_hi = host_end.saturating_sub(1);
        if from >= inner_hi {
            return None;
        }
        let (start_idx, first_bounds, _) = self.piece_at_offset(from)?;
        let (end_idx, last_bounds, _) = self.piece_at_offset(host_end - 1)?;
        if start_idx == end_idx {
            return Some(Bounds::new(from, inner_hi));
        }

        let mut state: u8 = 0;
        let mut last_span: Option<Bounds> = None;
        let mut last_tree: Option<(usize, usize, usize, u8)> = None;

        let (walk_from, mut cur_base) = if from > first_bounds.start {
            let first_end = first_bounds.end.min(host_end);
            let first_holes;
            let mut cur = seam_cur!(self, Bounds::new(from, first_end), first_holes);
            while let Some(b) = cur.peek() {
                let (next_st, marks_anc) = step_attr_byte(state, b);
                if marks_anc {
                    last_span = Some(Bounds::new(from, first_end.min(inner_hi).max(from)));
                }
                state = next_st;
                if (state as usize) >= ATTR_STATES {
                    return last_span;
                }
                cur.step(1);
            }
            (start_idx + 1, first_bounds.end)
        } else {
            (start_idx, first_bounds.start)
        };

        if walk_from < end_idx && walk_from < self.tree.count() {
            let walk_hi = end_idx.min(self.tree.count());
            self.walk_span(walk_from, walk_hi, &mut |visit| match visit {
                Visit::Tree {
                    stats,
                    first,
                    count,
                    ..
                } => {
                    if (state as usize) >= ATTR_STATES {
                        return Walk::Stop;
                    }
                    let ss = stats.seam_stats();
                    let next = ss.attr_close.table[state as usize];
                    if (next as usize) < ATTR_STATES {
                        if (ss.attr_close.anchor_mask & (1u16 << state)) != 0 {
                            last_tree = Some((first, first + count, cur_base, state));
                        }
                        state = next;
                        cur_base += ss.bytes;
                        Walk::Pass
                    } else {
                        Walk::Open
                    }
                }
                Visit::Item { item, index, .. } => {
                    if (state as usize) >= ATTR_STATES {
                        return Walk::Stop;
                    }
                    let ps = item.piece_seam();
                    let next = ps.attr_close.table[state as usize];
                    if (next as usize) < ATTR_STATES {
                        if (ps.attr_close.anchor_mask & (1u16 << state)) != 0 {
                            last_tree = Some((index, index + 1, cur_base, state));
                        }
                        state = next;
                        cur_base += item.piece_len();
                        Walk::Pass
                    } else {
                        Walk::Stop
                    }
                }
            });
        }

        if (state as usize) < ATTR_STATES && end_idx >= walk_from {
            let last_lo = last_bounds.start.max(from);
            let last_holes;
            let mut cur = seam_cur!(self, Bounds::new(last_lo, host_end), last_holes);
            let mut hit_in_last = false;
            while let Some(b) = cur.peek() {
                let (next_st, marks_anc) = step_attr_byte(state, b);
                if marks_anc {
                    hit_in_last = true;
                }
                state = next_st;
                if (state as usize) >= ATTR_STATES {
                    break;
                }
                cur.step(1);
            }
            if hit_in_last {
                return Some(Bounds::new(last_lo, inner_hi.max(last_lo)));
            }
        }

        if let Some((mut sub_lo, mut sub_hi, mut sub_base, mut sub_st)) = last_tree {
            while sub_hi - sub_lo > 1 {
                let open_lo = sub_lo;
                let open_hi = sub_hi;
                let mut cur_b = sub_base;
                let mut cur_s = sub_st;
                let mut child_hit: Option<(usize, usize, usize, u8)> = None;
                self.walk_span(open_lo, open_hi, &mut |visit| match visit {
                    Visit::Tree {
                        stats,
                        first,
                        count,
                        ..
                    } => {
                        if first == open_lo && first + count == open_hi {
                            return Walk::Open;
                        }
                        let ss = stats.seam_stats();
                        let next = ss.attr_close.table[cur_s as usize];
                        if (next as usize) < ATTR_STATES {
                            if (ss.attr_close.anchor_mask & (1u16 << cur_s)) != 0 {
                                child_hit = Some((first, first + count, cur_b, cur_s));
                            }
                            cur_s = next;
                            cur_b += ss.bytes;
                            Walk::Pass
                        } else {
                            Walk::Open
                        }
                    }
                    Visit::Item { item, index, .. } => {
                        let ps = item.piece_seam();
                        let next = ps.attr_close.table[cur_s as usize];
                        if (next as usize) < ATTR_STATES {
                            if (ps.attr_close.anchor_mask & (1u16 << cur_s)) != 0 {
                                child_hit = Some((index, index + 1, cur_b, cur_s));
                            }
                            cur_s = next;
                            cur_b += item.piece_len();
                            Walk::Pass
                        } else {
                            Walk::Stop
                        }
                    }
                });
                let Some(hit) = child_hit else {
                    break;
                };
                (sub_lo, sub_hi, sub_base, sub_st) = hit;
            }
            let (_, piece_b, _) = self.piece_at_offset(sub_base)?;
            let lo = piece_b.start.max(from);
            return Some(Bounds::new(lo, piece_b.end.min(inner_hi).max(lo)));
        }

        last_span
    }

    pub fn has_esc_or_amp(&self, bounds: Bounds) -> Option<bool> {
        if bounds.start >= bounds.end {
            return Some(false);
        }
        let (start_idx, first_bounds, first_piece) = self.piece_at_offset(bounds.start)?;
        if bounds.end <= first_bounds.end {
            return Some(first_piece.piece_seam().has_esc_or_amp);
        }
        let (end_idx, _, _) = self.piece_at_offset(bounds.end - 1)?;
        Some(
            self.tree
                .sum_range::<SeamEscAmpView>(start_idx, end_idx + 1)
                .0,
        )
    }

    pub fn collect_str_delims(
        &self,
        bounds: Bounds,
        allow_esc: bool,
        allow_ref: bool,
    ) -> Option<Vec<StrMark>> {
        if (!allow_esc && !allow_ref) || bounds.start >= bounds.end {
            return Some(Vec::new());
        }
        let (start_idx, first_bounds, first_piece) = self.piece_at_offset(bounds.start)?;
        if bounds.end <= first_bounds.end {
            if !first_piece.piece_seam().has_esc_or_amp {
                return Some(Vec::new());
            }
            let hl_one;
            let local_cur = seam_cur!(self, bounds, hl_one);
            return Some(scan_str_delims_cur(
                &local_cur, bounds, allow_esc, allow_ref,
            ));
        }
        let (end_idx, _, _) = self.piece_at_offset(bounds.end - 1)?;
        if !self
            .tree
            .sum_range::<SeamEscAmpView>(start_idx, end_idx + 1)
            .0
        {
            return Some(Vec::new());
        }
        let mut out = Vec::new();
        let mut cur_base = first_bounds.start;
        let mut scan_until = bounds.start;
        self.walk_span(start_idx, end_idx + 1, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if cur_base >= bounds.end {
                    return Walk::Stop;
                }
                let ss = stats.seam_stats();
                if ss.has_esc_or_amp && cur_base + ss.bytes > bounds.start {
                    Walk::Open
                } else {
                    cur_base += ss.bytes;
                    Walk::Pass
                }
            }
            Visit::Item { item, .. } => {
                if cur_base >= bounds.end {
                    return Walk::Stop;
                }
                let ps = item.piece_seam();
                let item_end = cur_base + item.piece_len();
                if ps.has_esc_or_amp && item_end > scan_until {
                    let s = cur_base.max(bounds.start).max(scan_until);
                    // Extend up to 40 bytes past `item_end` so any `&CounterClockwiseContourIntegral;`
                    // or `\x` straddling the right seam of this piece is scanned completely in one shot.
                    let e = (item_end + 40).min(bounds.end);
                    if s < e {
                        let hl_sd;
                        let local_cur = seam_cur!(self, Bounds::new(s, e), hl_sd);
                        let found = scan_str_delims_cur(
                            &local_cur,
                            Bounds::new(s, e),
                            allow_esc,
                            allow_ref,
                        );
                        let mut stop_at = item_end.min(bounds.end);
                        let mut in_open_ref = false;
                        for entry in found {
                            if entry.bounds.start < item_end || in_open_ref {
                                in_open_ref = !entry.lone && entry.role != MarkRole::Close;
                                stop_at = stop_at.max(entry.bounds.end);
                                out.push(entry);
                            } else {
                                break;
                            }
                        }
                        scan_until = stop_at;
                    }
                }
                cur_base = item_end;
                Walk::Pass
            }
        });
        Some(out)
    }

    #[allow(clippy::too_many_lines)]
    pub fn find_url_extent(&self, from: usize, stop_on_ket: bool, host_end: usize) -> UrlExtent {
        if from >= host_end {
            return UrlExtent {
                end: from,
                read_to: host_end,
                valid: false,
                hit_ket: false,
            };
        }
        let mut head = [(0usize, 0u8); 5];
        let head_n = self.next_non_hole_bytes(from, host_end, &mut head);
        if head_n == 0 {
            return UrlExtent {
                end: from,
                read_to: (from + 1).min(host_end),
                valid: false,
                hit_ket: false,
            };
        }
        let short = !(head_n >= 4
            && matches!(head[0].1, b'w' | b'W')
            && matches!(head[1].1, b'w' | b'W')
            && matches!(head[2].1, b'w' | b'W')
            && head[3].1 == b'.');

        if !short {
            let mut wp = if head_n >= 5 { head[4].0 } else { host_end };
            if let Some((w_idx, fp_bounds, _)) = self.piece_at_offset(wp) {
                let fp_lim = fp_bounds.end.min(host_end);
                let hl_f;
                let mut fcur = seam_cur!(self, Bounds::new(wp, fp_lim), hl_f);
                while matches!(fcur.peek(), Some(b' ' | b'\t')) {
                    fcur.step(1);
                }
                wp = fcur.pos();
                if wp == fp_lim && wp < host_end {
                    let end_idx = self
                        .piece_at_offset(host_end - 1)
                        .map_or(w_idx, |(idx, _, _)| idx);
                    if w_idx < end_idx {
                        let mut cur_base = fp_bounds.end;
                        self.walk_span(w_idx + 1, end_idx + 1, &mut |visit| match visit {
                            Visit::Tree { stats, .. } => {
                                let ss = stats.seam_stats();
                                if ss.url.all_spaces_tabs && wp + ss.bytes <= host_end {
                                    wp += ss.bytes;
                                    cur_base += ss.bytes;
                                    Walk::Pass
                                } else {
                                    Walk::Open
                                }
                            }
                            Visit::Item { item, .. } => {
                                let item_end = cur_base + item.piece_len();
                                let lim = item_end.min(host_end);
                                let hl_i;
                                let mut ic = seam_cur!(self, Bounds::new(cur_base, lim), hl_i);
                                while matches!(ic.peek(), Some(b' ' | b'\t')) {
                                    ic.step(1);
                                }
                                wp = ic.pos();
                                cur_base = item_end;
                                if wp < lim || lim == host_end {
                                    Walk::Stop
                                } else {
                                    Walk::Pass
                                }
                            }
                        });
                    }
                }
            }
            if wp >= host_end {
                return UrlExtent {
                    end: from,
                    read_to: host_end,
                    valid: false,
                    hit_ket: false,
                };
            }
        }

        let first_pos = head[0].0;
        let first_lim = (first_pos + 4).min(host_end);
        let hl_fw;
        let f_cur = seam_cur!(self, Bounds::new(first_pos, first_lim), hl_fw);
        let first_w = url_cursor_host_width(&f_cur);
        if first_w == 0 {
            return UrlExtent {
                end: from,
                read_to: (from + 1).min(host_end),
                valid: false,
                hit_ket: false,
            };
        }
        let mut dom_dots = 0u32;
        let mut penult_under = false;
        let mut last_under = false;
        let mut dom_slash = false;
        let mut nxt = [(0usize, 0u8); 1];
        let after_first = if self.next_non_hole_bytes(first_pos + first_w, host_end, &mut nxt) == 1
        {
            nxt[0].0
        } else {
            host_end
        };
        let mut domain_stop = after_first;

        if after_first < host_end {
            if let Some((s_idx, fp_bounds, _)) = self.piece_at_offset(after_first) {
                let e_idx = self
                    .piece_at_offset(host_end - 1)
                    .map_or(s_idx, |(idx, _, _)| idx);
                let fp_end = fp_bounds.end.min(host_end);
                let hl_d;
                let mut dcur = seam_cur!(self, Bounds::new(after_first, fp_end), hl_d);
                let mut stopped = false;
                while !dcur.at_end() {
                    if dcur.peek() == Some(b'\\') {
                        if dcur.left() == 1 && fp_end < host_end {
                            dom_slash = true;
                            dcur.step(1);
                            break;
                        } else if dcur.left() > 1 {
                            dcur.step(1);
                        }
                    }
                    match dcur.peek() {
                        Some(b'_') => {
                            last_under = true;
                            dcur.step(1);
                        }
                        Some(b'.') => {
                            penult_under = last_under;
                            last_under = false;
                            dom_dots += 1;
                            dcur.step(1);
                        }
                        Some(b'-') => dcur.step(1),
                        _ => {
                            let w = url_cursor_host_width(&dcur);
                            if w == 0 {
                                stopped = true;
                                break;
                            }
                            dcur.step(w);
                        }
                    }
                }
                let mut domain_pos = dcur.pos();
                if !stopped && domain_pos < host_end && s_idx < e_idx {
                    let mut cur_base = fp_bounds.end;
                    self.walk_span(s_idx + 1, e_idx + 1, &mut |visit| match visit {
                        Visit::Tree { stats, .. } => {
                            let ss = stats.seam_stats();
                            let tr = ss.url.trans[usize::from(dom_slash)];
                            if tr.all_domain && domain_pos + ss.bytes < host_end {
                                let seam_u = last_under || tr.first_under;
                                penult_under = if tr.dots == 0 {
                                    penult_under
                                } else if tr.dots == 1 {
                                    seam_u
                                } else {
                                    tr.penult_under
                                };
                                last_under = if tr.dots == 0 { seam_u } else { tr.last_under };
                                dom_dots += tr.dots;
                                dom_slash = tr.dom_exit_slash;
                                domain_pos += ss.bytes;
                                cur_base += ss.bytes;
                                Walk::Pass
                            } else {
                                Walk::Open
                            }
                        }
                        Visit::Item { item, .. } => {
                            let ps = item.piece_seam();
                            let item_end = cur_base + item.piece_len();
                            let lim = item_end.min(host_end);
                            let tr = ps.url.trans[usize::from(dom_slash)];
                            if tr.all_domain && lim == item_end && lim < host_end {
                                let seam_u = last_under || tr.first_under;
                                penult_under = if tr.dots == 0 {
                                    penult_under
                                } else if tr.dots == 1 {
                                    seam_u
                                } else {
                                    tr.penult_under
                                };
                                last_under = if tr.dots == 0 { seam_u } else { tr.last_under };
                                dom_dots += tr.dots;
                                dom_slash = tr.dom_exit_slash;
                                domain_pos = lim;
                                cur_base = item_end;
                                return Walk::Pass;
                            }
                            let hl_ic;
                            let mut ic = seam_cur!(self, Bounds::new(cur_base, lim), hl_ic);
                            while !ic.at_end() {
                                if dom_slash {
                                    dom_slash = false;
                                } else if ic.peek() == Some(b'\\') {
                                    if ic.left() == 1 && lim < host_end {
                                        dom_slash = true;
                                        ic.step(1);
                                        break;
                                    } else if ic.left() > 1 {
                                        ic.step(1);
                                    }
                                }
                                match ic.peek() {
                                    Some(b'_') => {
                                        last_under = true;
                                        ic.step(1);
                                    }
                                    Some(b'.') => {
                                        penult_under = last_under;
                                        last_under = false;
                                        dom_dots += 1;
                                        ic.step(1);
                                    }
                                    Some(b'-') => ic.step(1),
                                    _ => {
                                        let w = url_cursor_host_width(&ic);
                                        if w == 0 {
                                            domain_pos = ic.pos();
                                            return Walk::Stop;
                                        }
                                        ic.step(w);
                                    }
                                }
                            }
                            domain_pos = ic.pos();
                            cur_base = item_end;
                            if lim >= host_end {
                                Walk::Stop
                            } else {
                                Walk::Pass
                            }
                        }
                    });
                }
                domain_stop = if self.next_non_hole_bytes(domain_pos, host_end, &mut nxt) == 1 {
                    nxt[0].0
                } else {
                    host_end
                };
            }
        }

        if dom_slash && domain_stop > from {
            domain_stop = self.prev_non_hole_steps(from, domain_stop, 1);
        }
        if last_under || penult_under || (!short && dom_dots == 0) {
            let mut ket_b = [(0usize, 0u8); 1];
            let hit_ket = self.next_non_hole_bytes(domain_stop, host_end, &mut ket_b) == 1
                && ket_b[0].1 == b']';
            return UrlExtent {
                end: from,
                read_to: (domain_stop + 1).min(host_end),
                valid: false,
                hit_ket,
            };
        }

        let mut hit_ket = false;
        let mut open_parens = 0u32;
        let mut close_parens = 0u32;
        let mut raw_end = from;
        if let Some((s0, s0_bounds, _)) = self.piece_at_offset(from) {
            let e0 = self
                .piece_at_offset(host_end - 1)
                .map_or(s0, |(idx, _, _)| idx);
            let mut path_slash = false;
            let mut cur_base = s0_bounds.start;
            self.walk_span(s0, e0 + 1, &mut |visit| match visit {
                Visit::Tree { stats, .. } => {
                    let ss = stats.seam_stats();
                    let esc = usize::from(path_slash && ss.url.lead_punct_not_lt);
                    let tr = ss.url.trans[esc];
                    let can_skip = raw_end >= domain_stop
                        && !tr.has_ws_or_lt
                        && !(stop_on_ket && tr.has_unesc_ket)
                        && raw_end + ss.bytes < host_end;
                    if can_skip {
                        hit_ket = hit_ket || tr.has_unesc_ket;
                        open_parens += tr.paren_open;
                        close_parens += tr.paren_close;
                        path_slash = tr.path_exit_slash;
                        raw_end += ss.bytes;
                        cur_base += ss.bytes;
                        Walk::Pass
                    } else {
                        Walk::Open
                    }
                }
                Visit::Item { item, .. } => {
                    let ps = item.piece_seam();
                    let item_end = cur_base + item.piece_len();
                    let p_start = cur_base.max(from);
                    let p_lim = item_end.min(host_end);
                    if p_start == cur_base
                        && p_lim == item_end
                        && raw_end >= domain_stop
                        && p_lim < host_end
                    {
                        let esc = usize::from(path_slash && ps.url.lead_punct_not_lt);
                        let tr = ps.url.trans[esc];
                        if !(tr.has_ws_or_lt || (stop_on_ket && tr.has_unesc_ket)) {
                            hit_ket = hit_ket || tr.has_unesc_ket;
                            open_parens += tr.paren_open;
                            close_parens += tr.paren_close;
                            path_slash = tr.path_exit_slash;
                            raw_end = p_lim;
                            cur_base = item_end;
                            return Walk::Pass;
                        }
                    }
                    let hl_p;
                    let mut pc = seam_cur!(self, Bounds::new(p_start, p_lim), hl_p);
                    while !pc.at_end() {
                        let pos = pc.pos();
                        let b = pc.peek().expect("not at end");
                        if pos < domain_stop {
                            if b == b']' {
                                hit_ket = true;
                                if stop_on_ket {
                                    raw_end = pos;
                                    return Walk::Stop;
                                }
                            }
                            if b == b'(' {
                                open_parens += 1;
                            } else if b == b')' {
                                close_parens += 1;
                            }
                            path_slash = false;
                            pc.step(1);
                            raw_end = pc.pos();
                            continue;
                        }
                        if path_slash {
                            path_slash = false;
                            if b.is_ascii_punctuation() && b != b'<' {
                                if b == b'(' {
                                    open_parens += 1;
                                } else if b == b')' {
                                    close_parens += 1;
                                }
                                pc.step(1);
                                raw_end = pc.pos();
                                continue;
                            }
                        }
                        if matches!(b, b'\t' | b'\n' | b'\r' | b' ' | b'<') {
                            raw_end = pos;
                            return Walk::Stop;
                        }
                        if b == b']' {
                            hit_ket = true;
                            if stop_on_ket {
                                raw_end = pos;
                                return Walk::Stop;
                            }
                        }
                        if b == b'(' {
                            open_parens += 1;
                        } else if b == b')' {
                            close_parens += 1;
                        } else if b == b'\\' {
                            if pc.left() == 1 && p_lim < host_end {
                                path_slash = true;
                                pc.step(1);
                                raw_end = pc.pos();
                                break;
                            } else if pc
                                .peek_rel(1)
                                .is_some_and(|n| n.is_ascii_punctuation() && n != b'<')
                            {
                                pc.step(1);
                                if let Some(nb) = pc.peek() {
                                    if nb == b'(' {
                                        open_parens += 1;
                                    } else if nb == b')' {
                                        close_parens += 1;
                                    }
                                }
                                pc.step(1);
                                raw_end = pc.pos();
                                continue;
                            }
                        }
                        pc.step(1);
                        raw_end = pc.pos();
                    }
                    cur_base = item_end;
                    if p_lim >= host_end {
                        Walk::Stop
                    } else {
                        Walk::Pass
                    }
                }
            });
        }

        let read_to = (raw_end + 1).min(host_end);
        let mut end = raw_end;
        while let Some((prev_pos, prev_b)) = self.prev_non_hole_pos_before(from, end) {
            match prev_b {
                b')' if close_parens > open_parens => {
                    close_parens -= 1;
                    end = prev_pos;
                }
                b'?' | b'!' | b'.' | b',' | b':' | b'*' | b'_' | b'~' | b'\'' | b'"' => {
                    end = prev_pos;
                }
                b';' => {
                    let mut at = prev_pos;
                    while let Some((ap, ab)) = self.prev_non_hole_pos_before(from, at) {
                        if ab.is_ascii_alphabetic() {
                            at = ap;
                        } else {
                            break;
                        }
                    }
                    if at < prev_pos {
                        if let Some((amp_pos, b'&')) = self.prev_non_hole_pos_before(from, at) {
                            end = amp_pos;
                            continue;
                        }
                    }
                    end = prev_pos;
                }
                _ => break,
            }
        }
        UrlExtent {
            end,
            read_to,
            valid: end > from,
            hit_ket,
        }
    }

    pub fn load_bra_state(&self, host: Bounds) -> (usize, BraState) {
        let Some((_, piece_bounds, _)) = self.piece_at_offset(host.start) else {
            return (host.start, BraState::default());
        };
        (piece_bounds.start.max(host.start), BraState::default())
    }

    pub fn step_kept_bra_subtree(
        &self,
        at: usize,
        host_end: usize,
        state: &mut BraState,
    ) -> Option<usize> {
        if state.lex_mode != 0 || at >= host_end {
            return None;
        }
        let (idx, piece_bounds, piece, piece_tag) = self.piece_at_offset_with_tag(at)?;
        if piece_bounds.start != at
            || piece_bounds.end > host_end
            || !piece.piece_bra(piece_tag).is_non_vacant
        {
            return None;
        }
        let (end_idx, _, _) = self.piece_at_offset(host_end - 1)?;
        let mut cur_pos = at;
        self.walk_span(idx, end_idx + 1, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                let ss = stats.seam_stats();
                let bt = &ss.bra;
                let bf = bt.flow;
                let n = bra_stats(&state.entries).bra_count;
                let ctx_ok = bt.matches_stack(&state.entries);
                let kets_ok = !(bf.has_unmatched_ket_past_popped && n > bf.popped_bras);
                if bt.is_non_vacant
                    && bf.text_entry_and_exit
                    && ctx_ok
                    && kets_ok
                    && bf.popped_bras <= n
                    && cur_pos + ss.bytes <= host_end
                {
                    if let Some(next_entries) = bt.compose_on(&state.entries) {
                        state.entries = next_entries;
                        cur_pos += ss.bytes;
                        return Walk::Pass;
                    }
                }
                Walk::Open
            }
            Visit::Item { item, tag, .. } => {
                let item_end = cur_pos + item.piece_len();
                let bt = item.piece_bra(tag);
                let bf = bt.flow;
                let n = bra_stats(&state.entries).bra_count;
                let ctx_ok = bt.matches_stack(&state.entries);
                let kets_ok = !(bf.has_unmatched_ket_past_popped && n > bf.popped_bras);
                if bt.is_non_vacant
                    && item_end <= host_end
                    && bf.text_entry_and_exit
                    && ctx_ok
                    && kets_ok
                    && bf.popped_bras <= n
                {
                    if let Some(next_entries) = bt.compose_on(&state.entries) {
                        state.entries = next_entries;
                        cur_pos = item_end;
                        return Walk::Pass;
                    }
                }
                Walk::Stop
            }
        });
        (cur_pos > at).then_some(cur_pos)
    }

    pub fn load_delim_state(&self, host: Bounds, from: usize) -> DelimState {
        let Some((host_idx, _, _)) = self.piece_at_offset(host.start) else {
            return DelimState::default();
        };
        let start = from.max(host.start);
        let Some((idx, _, _)) = self.piece_at_offset(start) else {
            return DelimState::default();
        };
        if idx <= host_idx {
            return DelimState::default();
        }
        let mut entries = SumTree::default();
        compose_delim_tree_span(self.tree, host_idx, idx, &mut entries);
        DelimState { entries }
    }

    pub fn step_kept_delim_subtree(
        &self,
        at: usize,
        host_end: usize,
        state: &mut DelimState,
    ) -> Option<usize> {
        if at >= host_end {
            return None;
        }
        let (idx, piece_bounds, piece, piece_tag) = self.piece_at_offset_with_tag(at)?;
        if piece_bounds.start != at
            || piece_bounds.end > host_end
            || !piece.piece_delim(piece_tag).is_non_vacant
        {
            return None;
        }
        let (end_idx, _, _) = self.piece_at_offset(host_end - 1)?;
        let mut cur_pos = at;
        self.walk_span(idx, end_idx + 1, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                let ss = stats.seam_stats();
                let df = ss.delim.flow;
                let below = delim_stats(&state.entries);
                let no_exposed_pair = (below.top_open_mask & df.exposed_delim_close_mask) == 0
                    && (below.top_word_open_mask & df.exposed_word_close_mask) == 0;
                if ss.delim.is_non_vacant
                    && !ss.delim.mutates_floor_meta
                    && !(below.has_floor && ss.delim.probes_floor_meta)
                    && ss.delim.popped_floors == 0
                    && no_exposed_pair
                    && !df.probes_top_delim
                    && df.popped_delims <= below.top_delim_count
                    && cur_pos + ss.bytes <= host_end
                {
                    if let Some(next_entries) = ss.delim.compose_on(&state.entries) {
                        state.entries = next_entries;
                        cur_pos += ss.bytes;
                        return Walk::Pass;
                    }
                }
                Walk::Open
            }
            Visit::Item { item, tag, .. } => {
                let pd = item.piece_delim(tag);
                let item_end = cur_pos + item.piece_len();
                let df = pd.flow;
                let below = delim_stats(&state.entries);
                let no_exposed_pair = (below.top_open_mask & df.exposed_delim_close_mask) == 0
                    && (below.top_word_open_mask & df.exposed_word_close_mask) == 0;
                if pd.is_non_vacant
                    && !pd.mutates_floor_meta
                    && !(below.has_floor && pd.probes_floor_meta)
                    && pd.popped_floors == 0
                    && item_end <= host_end
                    && no_exposed_pair
                    && !df.probes_top_delim
                    && df.popped_delims <= below.top_delim_count
                {
                    if let Some(next_entries) = pd.compose_on(&state.entries) {
                        state.entries = next_entries;
                        cur_pos = item_end;
                        return Walk::Pass;
                    }
                }
                Walk::Stop
            }
        });
        (cur_pos > at).then_some(cur_pos)
    }

    /// Advances `state` in `O(log P)` across clean subtrees in `from_idx..limit_idx` whose popped
    /// brackets stay within the untouched `common_bras` suffix pushed since the last re-lexed piece.
    pub fn step_unpopped_bra_subtree(
        &self,
        from_idx: usize,
        limit_idx: usize,
        state: &mut BraState,
        common_bras: &mut u32,
    ) -> Option<usize> {
        let hi = limit_idx.min(self.tree.count());
        if state.lex_mode != 0 || from_idx >= hi {
            return None;
        }
        let mut cur_idx = from_idx;
        self.tree.walk(from_idx, &mut |visit| match visit {
            Visit::Tree {
                stats,
                first,
                count,
                ..
            } => {
                if first >= hi {
                    return Walk::Stop;
                }
                if first == cur_idx && first + count <= hi {
                    let ss = stats.seam_stats();
                    let bt = &ss.bra;
                    let bf = bt.flow;
                    let n = bra_stats(&state.entries).bra_count;
                    let ctx_ok = bt.matches_stack(&state.entries);
                    let kets_ok = !(bf.has_unmatched_ket_past_popped && n > bf.popped_bras);
                    if bt.is_non_vacant
                        && !ss.has_veiled_lead
                        && bf.text_entry_and_exit
                        && bf.popped_bras <= *common_bras
                        && ctx_ok
                        && kets_ok
                    {
                        if let Some(next_entries) = bt.compose_on(&state.entries) {
                            let pushed_bras = bra_stats(&bt.pushed).bra_count;
                            *common_bras = (*common_bras - bf.popped_bras) + pushed_bras;
                            state.entries = next_entries;
                            cur_idx = first + count;
                            return Walk::Pass;
                        }
                    }
                }
                Walk::Open
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if index >= hi {
                    return Walk::Stop;
                }
                let bt = item.piece_bra(tag);
                let bf = bt.flow;
                let n = bra_stats(&state.entries).bra_count;
                let ctx_ok = bt.matches_stack(&state.entries);
                let kets_ok = !(bf.has_unmatched_ket_past_popped && n > bf.popped_bras);
                if bt.is_non_vacant
                    && !item.piece_has_veiled_lead(tag)
                    && bf.text_entry_and_exit
                    && bf.popped_bras <= *common_bras
                    && ctx_ok
                    && kets_ok
                {
                    if let Some(next_entries) = bt.compose_on(&state.entries) {
                        let pushed_bras = bra_stats(&bt.pushed).bra_count;
                        *common_bras = (*common_bras - bf.popped_bras) + pushed_bras;
                        state.entries = next_entries;
                        cur_idx = index + 1;
                        return Walk::Pass;
                    }
                }
                Walk::Stop
            }
        });
        (cur_idx > from_idx).then_some(cur_idx)
    }

    /// Advances `state` in `O(log P)` across clean subtrees in `from_idx..limit_idx` that either
    /// stay strictly above at least one untouched `ScopeFloor` in `common_floors` or pop at most
    /// `common_delims` untouched delimiters without exposing an unmatched closer past them.
    pub fn step_unpopped_delim_subtree(
        &self,
        from_idx: usize,
        limit_idx: usize,
        state: &mut DelimState,
        (common_floors, common_delims): (&mut u32, &mut u32),
    ) -> Option<usize> {
        fn compose_unpopped_delim(
            delim: &DelimTransfer,
            has_veiled_tail: bool,
            state: &mut DelimState,
            common_floors: &mut u32,
            common_delims: &mut u32,
        ) -> bool {
            let df = delim.flow;
            let can_skip = if *common_floors > 0 {
                delim.is_non_vacant
                    && !has_veiled_tail
                    && !delim.mutates_floor_meta
                    && !delim.probes_floor_meta
                    && delim.popped_floors < *common_floors
            } else {
                let below = delim_stats(&state.entries);
                let no_past_pair = (below.top_open_mask & df.past_popped_delim_close_mask) == 0
                    && (below.top_word_open_mask & df.past_popped_word_close_mask) == 0;
                let floor_probe_ok = !below.has_floor || !delim.probes_floor_meta;
                delim.is_non_vacant
                    && !has_veiled_tail
                    && !delim.mutates_floor_meta
                    && floor_probe_ok
                    && delim.popped_floors == 0
                    && df.popped_delims + u32::from(df.probes_top_delim) <= *common_delims
                    && no_past_pair
            };
            if !can_skip {
                return false;
            }
            let Some(next_entries) = delim.compose_on(&state.entries) else {
                return false;
            };
            let ps_pushed = delim_stats(&delim.pushed);
            if *common_floors > 0 {
                *common_floors = (*common_floors - delim.popped_floors) + ps_pushed.floor_count;
                *common_delims = ps_pushed.top_delim_count;
            } else if ps_pushed.floor_count > 0 {
                *common_floors = ps_pushed.floor_count;
                *common_delims = ps_pushed.top_delim_count;
            } else {
                *common_delims = (*common_delims - df.popped_delims) + ps_pushed.top_delim_count;
            }
            state.entries = next_entries;
            true
        }

        let hi = limit_idx.min(self.tree.count());
        if from_idx >= hi {
            return None;
        }
        let mut cur_idx = from_idx;
        self.tree.walk(from_idx, &mut |visit| match visit {
            Visit::Tree {
                stats,
                first,
                count,
                ..
            } => {
                if first >= hi {
                    return Walk::Stop;
                }
                if first == cur_idx && first + count <= hi {
                    let ss = stats.seam_stats();
                    if compose_unpopped_delim(
                        &ss.delim,
                        ss.has_veiled_tail,
                        state,
                        common_floors,
                        common_delims,
                    ) {
                        cur_idx = first + count;
                        return Walk::Pass;
                    }
                }
                Walk::Open
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if index >= hi {
                    return Walk::Stop;
                }
                if compose_unpopped_delim(
                    item.piece_delim(tag),
                    item.piece_has_veiled_tail(tag),
                    state,
                    common_floors,
                    common_delims,
                ) {
                    cur_idx = index + 1;
                    return Walk::Pass;
                }
                Walk::Stop
            }
        });
        (cur_idx > from_idx).then_some(cur_idx)
    }

    /// Collects indices of pieces inside `piece_range` whose `byte_mask` intersects `mask`,
    /// skipping pure-plain subtrees in `O(k log P)`.
    pub fn collect_masked_pieces(
        &self,
        piece_range: core::ops::Range<usize>,
        mask: ByteMask,
        out: &mut Vec<usize>,
    ) {
        let lo = piece_range.start.min(self.tree.count());
        let hi = piece_range.end.min(self.tree.count());
        if lo >= hi {
            return;
        }
        walk_flat_span(self.tree, lo, hi, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                let ss = stats.seam_stats();
                if ss.byte_mask.first_shared(&mask).is_some() || ss.has_veiled_lead {
                    Walk::Open
                } else {
                    Walk::Pass
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                let ps = item.piece_seam();
                if ps.byte_mask.first_shared(&mask).is_some() || item.piece_has_veiled_lead(tag) {
                    out.push(index);
                }
                Walk::Pass
            }
        });
    }

    /// Collects indices of pieces inside `piece_range` that have `has_exhausted_inline == true`,
    /// skipping unaffected subtrees in `O(k log P)`.
    pub fn collect_exhausted_inline_pieces(
        &self,
        piece_range: core::ops::Range<usize>,
        out: &mut Vec<usize>,
    ) {
        let lo = piece_range.start.min(self.tree.count());
        let hi = piece_range.end.min(self.tree.count());
        if lo >= hi {
            return;
        }
        walk_flat_span(self.tree, lo, hi, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if stats.seam_stats().has_exhausted_inline {
                    Walk::Open
                } else {
                    Walk::Pass
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if item.piece_has_exhausted_inline(tag) {
                    out.push(index);
                }
                Walk::Pass
            }
        });
    }

    /// Collects indices of pieces inside `piece_range` that carry explicit veil state
    /// (`has_veiled_lead == true`), skipping unaffected subtrees in `O(k log P)`.
    pub fn collect_veiled_pieces(
        &self,
        piece_range: core::ops::Range<usize>,
        out: &mut Vec<usize>,
    ) {
        let lo = piece_range.start.min(self.tree.count());
        let hi = piece_range.end.min(self.tree.count());
        if lo >= hi {
            return;
        }
        walk_flat_span(self.tree, lo, hi, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if stats.seam_stats().has_veiled_lead {
                    Walk::Open
                } else {
                    Walk::Pass
                }
            }
            Visit::Item {
                item, index, tag, ..
            } => {
                if item.piece_has_veiled_lead(tag) {
                    out.push(index);
                }
                Walk::Pass
            }
        });
    }
}

#[inline]
fn esc_close_bounds_ending_at(mode: u8, end_byte_pos: usize) -> Bounds {
    match mode {
        ESC_MODE_FORMULA_TWO => Bounds::new(end_byte_pos - 1, end_byte_pos + 1),
        ESC_MODE_FORMULA_PAREN | ESC_MODE_FORMULA_SQUARE => {
            Bounds::new(end_byte_pos - 2, end_byte_pos + 1)
        }
        _ => Bounds::new(end_byte_pos, end_byte_pos + 1),
    }
}

fn url_cursor_host_width(cur: &RopeCursor<'_>) -> usize {
    match cur.peek() {
        None | Some(b'\t' | b'\n' | b'\r' | b' ') => 0,
        Some(b) if b.is_ascii() => usize::from(!b.is_ascii_punctuation()),
        Some(_) => cur
            .peek_char()
            .filter(|ch| (classes(*ch) & PUNCTUATION) == 0)
            .map_or(0, char::len_utf8),
    }
}

/// Re-exported email helpers for Stage 3 monoid tests.
#[inline]
pub const fn email_run_byte(byte: u8) -> bool {
    is_email_run_byte(byte)
}

#[inline]
pub const fn email_atext_byte(byte: u8) -> bool {
    is_atext_byte(byte)
}
