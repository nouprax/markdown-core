//! Unified two-stage `L2` inline lexical, bracket, attention, and post-text
//! engine (`Stage A BraStack -> Stage B DelimStack -> Stage C PostText`).
//!
//! Zero Markdown construct `RuleId`s or construct-specific branches live in this
//! scheduler: all dispatch, pairing, bracket settling, unpaired prefix fallback,
//! and post-text scanning flow through [`PhaseTable`] and [`super::probe::InlineHooks`].

use super::pair::{
    bra_ctx_bits, bra_stats, concat_bra, concat_delim, delim_close_compat_masks, delim_stats,
    has_any_bra, in_label, match_delim_closer, push_bra, push_delim, push_idempotent_link_barrier,
    push_idempotent_word_break, split_last_bra, DELIM_MIN_TWO, PAIR_WALLS_LABEL,
};
use super::probe::{
    BarrenCache, BraFlow, BraItemInfo, BraState, ByteMask, DefLookup, DelimEntry, DelimFlow,
    DelimState, DraftEvent, ElemState, EmailStats, InlineOutcome, InlineProbe, InlineSink, Miss,
    PairCheck, PairToken, PairVerdict, PostTextHit, PostTextMode, SettledBra, SpanAhead, SpanOps,
    StackBra, StackDelim, UrlExtent,
};
use super::seam::{delim_prefix_item_count, BraTransfer, DelimTransfer, SliceAhead};
use super::table::PhaseTable;
use crate::ast::{Attributes, Bounds};
use crate::contract::{
    DefKey, MarkRole, MarkState, OwnerId, Phase, RecTag, RuleId, TapeAux, NONE_LINK,
};
use crate::sum::SumTree;
use crate::text::{HoleSlice, RopeCursor, TextStore};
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

#[derive(Clone, Debug)]
enum LexItem {
    Atom {
        bounds: Bounds,
        state: ElemState,
        events: Vec<DraftEvent>,
        has_word_break: bool,
        splits_section_scope: bool,
    },
    PlainText {
        bounds: Bounds,
        has_word_space: bool,
    },
    MarkerLeaf {
        bounds: Bounds,
        tag: RecTag,
        rule_or_depth: u16,
        has_word_space: bool,
    },
    LineBreak {
        bounds: Bounds,
        space_bounds: Option<(Bounds, RuleId)>,
    },
    BracketOpen {
        ord: u32,
        bounds: Bounds,
        rule: RuleId,
        token_flag: u16,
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
    lone_close: bool,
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

struct InlineCtx<'a> {
    text: &'a TextStore,
    table: &'a PhaseTable,
    piece_owner: OwnerId,
    host: Bounds,
    host_delim: Option<u8>,
    holes: HoleSlice<'a>,
    defs: DefLookup<'a>,
    barren: &'a mut BarrenCache,
}

struct LexPass {
    out: InlineHostOut,
    items: Vec<LexItem>,
    formed: Vec<FormedBracket>,
    unresolved_bits: Vec<bool>,
    unclosed_inner_bits: Vec<bool>,
    next_ord: u32,
    host: Bounds,
    host_delim: Option<u8>,
    is_root: bool,
}

#[inline]
fn set_ord_bit(bits: &mut Vec<bool>, ord: u32) {
    let idx = ord as usize;
    if idx >= bits.len() {
        bits.resize(idx + 1, false);
    }
    bits[idx] = true;
}

#[inline]
fn has_ord_bit(bits: &[bool], ord: u32) -> bool {
    bits.get(ord as usize).copied().unwrap_or(false)
}

struct HostWorkFrame {
    pass: LexPass,
    await_slot: Option<(usize, usize)>,
    scan_item_from: usize,
}

fn find_next_nested_host(
    items: &[LexItem],
    from_item: usize,
) -> Option<(usize, usize, Bounds, Option<u8>)> {
    for (offset, item) in items[from_item..].iter().enumerate() {
        if let LexItem::Atom { events, .. } = item {
            for (ev_idx, ev) in events.iter().enumerate() {
                if let DraftEvent::Host(sub_host) = ev {
                    return Some((
                        from_item + offset,
                        ev_idx,
                        sub_host.bounds,
                        sub_host.host_delim,
                    ));
                }
            }
        }
    }
    None
}

/// Executes the unified `L2` two-stage inline engine + Stage-C decoded post-text pass
/// over `host`, skipping any continuation container prefix `holes` zero-copy.
pub fn run_inline_host(
    text: &TextStore,
    table: &PhaseTable,
    piece_owner: OwnerId,
    (host, host_delim, holes): (Bounds, Option<u8>, HoleSlice<'_>),
    defs: DefLookup<'_>,
    ahead_opt: Option<SpanAhead<'_>>,
    barren: &mut BarrenCache,
) -> InlineHostOut {
    run_inline_host_with_cuts(
        text,
        table,
        piece_owner,
        (host, host_delim, holes),
        defs,
        (ahead_opt, None),
        barren,
    )
}

fn clamp_cuts_to_host(cuts: &[usize], host: Bounds) -> Vec<usize> {
    let lo = cuts.partition_point(|&c| c <= host.start);
    let hi = lo + cuts[lo..].partition_point(|&c| c < host.end);
    let mut out = Vec::with_capacity(hi.saturating_sub(lo) + 2);
    out.push(host.start);
    for &c in &cuts[lo..hi] {
        if out.last() != Some(&c) {
            out.push(c);
        }
    }
    if out.last() != Some(&host.end) {
        out.push(host.end);
    }
    out
}

/// Executes [`run_inline_host`] while partitioning `host` (and any nested inline sub-hosts)
/// across forced UTF-8 boundaries `cuts_opt` via hole-skipping [`SliceAhead`] (`SumTree<SeamPiece>`).
#[allow(clippy::cast_possible_truncation)]
pub fn run_inline_host_with_cuts(
    text: &TextStore,
    table: &PhaseTable,
    piece_owner: OwnerId,
    (host, host_delim, holes): (Bounds, Option<u8>, HoleSlice<'_>),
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

    let first_non_hole = text.cursor_in_with_holes(host, holes).pos();
    if first_non_hole >= host.end {
        return InlineHostOut {
            max_read_to: host.end,
            ..InlineHostOut::default()
        };
    }

    let work_cuts = cuts_opt.map(|cuts| clamp_cuts_to_host(cuts, host));
    let mut root_slice_ahead = work_cuts
        .as_ref()
        .filter(|wc| wc.len() >= 3)
        .map(|wc| SliceAhead::from_cuts_with_holes(text, wc, holes));

    let root_pass = {
        let mut local_store_ahead = StoreAhead::with_holes(text, holes);
        let mut ctx = InlineCtx {
            text,
            table,
            piece_owner,
            host,
            host_delim,
            holes,
            defs,
            barren,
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
        if let Some((item_idx, ev_idx, sub_bounds, sub_host_delim)) =
            find_next_nested_host(&work_frames[top_idx].pass.items, from_item)
        {
            work_frames[top_idx].scan_item_from = item_idx;
            work_frames[top_idx].await_slot = Some((item_idx, ev_idx));
            let mut sub_barren = BarrenCache::default();
            let mut sub_ahead = StoreAhead::with_holes(text, holes);
            let mut sub_ctx = InlineCtx {
                text,
                table,
                piece_owner,
                host: sub_bounds,
                host_delim: sub_host_delim,
                holes,
                defs,
                barren: &mut sub_barren,
            };
            let sub_cuts = work_cuts
                .as_ref()
                .map(|wc| clamp_cuts_to_host(wc, sub_bounds));
            let sub_pass = if let Some(sc) = sub_cuts.as_ref().filter(|sc| sc.len() >= 3) {
                let mut sub_sa = SliceAhead::from_cuts_with_holes(text, sc, holes);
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
        let done_ahead = StoreAhead::with_holes(text, holes);
        let mut done_barren = BarrenCache::default();
        let done_ctx = InlineCtx {
            text,
            table,
            piece_owner,
            host: done.pass.host,
            host_delim: done.pass.host_delim,
            holes,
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
                post_marks: Vec::new(),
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
    let work_cuts = clamp_cuts_to_host(cuts, host);
    let mut sa = SliceAhead::from_cuts(store, &work_cuts);
    let mut barren = BarrenCache::default();
    let pass = {
        let mut ctx = InlineCtx {
            text: store,
            table,
            piece_owner: OwnerId(1),
            host,
            host_delim: None,
            holes: HoleSlice::NONE,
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
        host_delim: None,
        holes: HoleSlice::NONE,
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

/// Checks whether a non-prose inline lexical token in `host` (skipping container `holes` zero-copy)
/// starts strictly before `cut` and ends strictly past `cut`, returning trailing `{attrs}`
/// at `cut` back to heading or callout title prose unless the token merely absorbed a
/// `peel_line_tail` attribute child starting at `cut`.
pub fn inline_crosses_cut(
    text: &TextStore,
    table: &PhaseTable,
    host: Bounds,
    holes: HoleSlice<'_>,
    cut: usize,
) -> bool {
    if cut <= host.start || cut >= host.end {
        return false;
    }
    let mut barren = BarrenCache::default();
    let mut store_ahead = StoreAhead::with_holes(text, holes);
    let mut ctx = InlineCtx {
        text,
        table,
        piece_owner: OwnerId(0),
        host,
        host_delim: None,
        holes,
        defs: DefLookup::none(),
        barren: &mut barren,
    };
    let pass = lex_inline_pass(&mut ctx, None, &mut store_ahead, true);
    for item in &pass.items {
        if let LexItem::Atom { bounds, events, .. } = item {
            if bounds.start < cut && bounds.end > cut {
                let took_tail_attrs_at_cut = events.iter().any(|ev| {
                    matches!(
                        ev,
                        DraftEvent::Enter { start, state: s }
                            if *start == cut
                                && table
                                    .spec_of(s.rule)
                                    .and_then(|sp| sp.inline)
                                    .is_some_and(|ih| ih.peel_line_tail.is_some())
                    )
                });
                if !took_tail_attrs_at_cut {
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
    let mut local_ahead = StoreAhead::with_holes(ctx.text, ctx.holes);
    lex_inline_pass_core(ctx, None, Some((sa, work_cuts)), &mut local_ahead, is_root)
}

#[inline]
const fn missed_rank(pos: usize, opened_end: Option<usize>, miss: Miss) -> (u8, usize) {
    match (opened_end, miss) {
        (Some(end), Miss::Exhausted { .. }) if end > pos => (2, end),
        (Some(end), Miss::Refused { .. }) if end > pos => (1, end),
        _ => (0, 0),
    }
}

fn clamp_before_eol(cur: &RopeCursor<'_>, aim_end: usize, next_hole_start: usize) -> usize {
    let lim = aim_end.min(next_hole_start).min(cur.limit());
    let mut mc = *cur;
    while mc.pos() < lim && !matches!(mc.peek(), None | Some(b'\n' | b'\r')) {
        mc.step(1);
    }
    mc.pos().min(lim)
}

fn update_plain_dollars_cur(mut cur: RopeCursor<'_>, end: usize, plain_dollars: &mut usize) {
    while cur.pos() < end {
        let Some(b) = cur.peek() else {
            break;
        };
        if b == b'$' {
            *plain_dollars += 1;
        } else {
            *plain_dollars = 0;
        }
        cur.step(1);
    }
}

fn plain_has_word_space_cur(
    mut cur: RopeCursor<'_>,
    end: usize,
    prev_slash_at_start: bool,
) -> bool {
    let mut prev_slash = prev_slash_at_start;
    while cur.pos() < end {
        let Some(b) = cur.peek() else {
            break;
        };
        if b == b'\t' || (b == b' ' && !prev_slash) {
            return true;
        }
        prev_slash = b == b'\\';
        cur.step(1);
    }
    false
}

#[inline]
fn is_plain_or_literal_ending_at(item: &LexItem, end_pos: usize) -> bool {
    matches!(
        item,
        LexItem::PlainText { bounds, .. } | LexItem::MarkerLeaf { bounds, .. }
            if bounds.end == end_pos
    )
}

struct LocalBraSlot {
    bra: StackBra,
    after_has_barrier: bool,
}

struct LocalBraStack {
    base: SumTree<super::probe::BraEntry>,
    base_tail_barrier: bool,
    local: Vec<LocalBraSlot>,
}

impl LocalBraStack {
    fn from_tree(base: SumTree<super::probe::BraEntry>) -> Self {
        Self {
            base,
            base_tail_barrier: false,
            local: Vec::new(),
        }
    }

    #[inline]
    fn has_bra(&self) -> bool {
        !self.local.is_empty() || has_any_bra(&self.base)
    }

    #[inline]
    fn in_label(&self) -> bool {
        if let Some(top) = self.local.last() {
            (top.bra.token.flag & PAIR_WALLS_LABEL) == 0
        } else {
            in_label(&self.base)
        }
    }

    #[inline]
    fn top_bra(&self) -> Option<StackBra> {
        if let Some(top) = self.local.last() {
            Some(top.bra)
        } else {
            split_last_bra(&self.base).map(|(_, open, _)| open)
        }
    }

    #[inline]
    fn push_bra(&mut self, bra: StackBra) {
        self.local.push(LocalBraSlot {
            bra,
            after_has_barrier: false,
        });
    }

    #[inline]
    fn push_barrier(&mut self) {
        let len = self.local.len();
        if len > 0 {
            self.local[len - 1].after_has_barrier = true;
        } else {
            self.base_tail_barrier = true;
        }
    }

    fn pop_last_bra(&mut self) -> Option<(StackBra, bool)> {
        if let Some(top) = self.local.pop() {
            return Some((top.bra, top.after_has_barrier));
        }
        if self.base_tail_barrier {
            self.base = push_idempotent_link_barrier(&self.base);
            self.base_tail_barrier = false;
        }
        let (before_bra, open, after_bra) = split_last_bra(&self.base)?;
        let has_inner_link = bra_stats(&after_bra).has_link_barrier;
        self.base = before_bra;
        Some((open, has_inner_link))
    }

    fn into_tree(mut self) -> SumTree<super::probe::BraEntry> {
        if self.base_tail_barrier {
            self.base = push_idempotent_link_barrier(&self.base);
        }
        if self.local.is_empty() {
            return self.base;
        }
        let mut tail_items = Vec::with_capacity(self.local.len() * 2);
        for slot in self.local {
            tail_items.push(std::sync::Arc::new(super::probe::BraEntry::Bra(slot.bra)));
            if slot.after_has_barrier {
                tail_items.push(std::sync::Arc::new(super::probe::BraEntry::LinkBarrier));
            }
        }
        self.base.concat(&SumTree::from_items(&tail_items))
    }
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
    let mut bra_lex_mode = entry_bras.lex_mode;
    let mut bra_stack = LocalBraStack::from_tree(entry_bras.entries);
    let mut popped_from_entry = 0u32;
    let mut open_above_entry = 0u32;
    let mut unmatched_ket = false;
    let mut depends_on_bra_ctx = false;

    let mut items: Vec<LexItem> = Vec::new();
    let mut formed: Vec<FormedBracket> = Vec::new();
    let mut shut_stack: Vec<(Bounds, Option<RuleId>)> = Vec::new();
    let mut forced_marks: BTreeMap<usize, (usize, RecTag, u16)> = BTreeMap::new();
    let mut plain_dollars = 0usize;
    let opaque_from = ctx.host.start;
    let mut unresolved_bits: Vec<bool> = Vec::new();
    let mut unclosed_inner_bits: Vec<bool> = Vec::new();
    let mut next_ord = 0u32;
    let mut sink = InlineSink::default();

    let stop_mask = ctx.table.inline_stop_mask();
    let bra_ctx_mask = ctx.table.bra_ctx_dep_mask();
    let mut cur = ctx.text.cursor_in_with_holes(ctx.host, ctx.holes);
    let mut hole_idx = ctx.holes.partition_end_le(ctx.host.start);

    let track_slice = slice_opt.is_some();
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
        let p_owner = if track_slice {
            OwnerId((p_idx + 1) as u64)
        } else {
            ctx.piece_owner
        };
        let text_entry = if track_slice {
            let piece_non_hole_start = ctx.text.cursor_in_with_holes(w_bounds, ctx.holes).pos();
            cur.pos() == w_bounds.start || cur.pos() == piece_non_hole_start
        } else {
            true
        };
        if text_entry && p_idx > 0 {
            if let Some((ref sa, _)) = slice_opt {
                let (_, loaded) = sa.load_bra_state(Bounds::new(w_bounds.start, ctx.host.end));
                bra_lex_mode = loaded.lex_mode;
                bra_stack = LocalBraStack::from_tree(loaded.entries);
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
            while forced_marks
                .first_key_value()
                .is_some_and(|(&m_start, _)| m_start < pos)
            {
                forced_marks.pop_first();
            }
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
            let next_forced_start = forced_marks
                .range((pos + 1)..)
                .next()
                .map_or(ctx.host.end, |(&k, _)| k);
            let plain_limit = next_hole_start.min(w_bounds.end).min(next_forced_start);

            let Some(byte) = cur.peek() else {
                break;
            };

            if !stop_mask.has(byte) {
                if let Some((m_end, m_tag, m_rule)) = forced_marks.remove(&pos) {
                    let end = clamp_before_eol(&cur, m_end, next_hole_start);
                    if end > pos {
                        let mb = Bounds::new(pos, end);
                        update_plain_dollars_cur(cur, end, &mut plain_dollars);
                        let prev_slash = items
                            .last()
                            .is_some_and(|it| is_plain_or_literal_ending_at(it, pos))
                            && cur
                                .prev_pos_before(ctx.host.start, pos)
                                .is_some_and(|(_, b)| b == b'\\');
                        let has_ws = plain_has_word_space_cur(cur, end, prev_slash);
                        items.push(LexItem::MarkerLeaf {
                            bounds: mb,
                            tag: m_tag,
                            rule_or_depth: m_rule,
                            has_word_space: has_ws,
                        });
                        cur.advance_to(end);
                        continue;
                    }
                }

                let run_start = pos;
                let mut prev_slash = items
                    .last()
                    .is_some_and(|it| is_plain_or_literal_ending_at(it, run_start))
                    && cur
                        .prev_pos_before(ctx.host.start, run_start)
                        .is_some_and(|(_, b)| b == b'\\');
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
                let mut end_cur = cur;
                if byte == b'\r' && cur.peek_rel(1) == Some(b'\n') {
                    end_cur.step(2);
                } else {
                    end_cur.step(1);
                }
                let end = end_cur.pos().min(ctx.host.end);
                let mut space_bounds: Option<(Bounds, RuleId)> = None;
                if let Some(hb_rule) = ctx.table.tail_space_break_rule() {
                    let mut space_count = 0usize;
                    let mut total_ws = 0usize;
                    let mut saw_tab = false;
                    let mut check_idx = items.len();
                    let mut expect_end = pos;
                    while check_idx > 0 {
                        if let LexItem::PlainText { bounds, .. } = items[check_idx - 1] {
                            if bounds.end == expect_end {
                                let mut scan_at = bounds.end;
                                while scan_at > bounds.start {
                                    match ctx.text.byte_at(scan_at - 1) {
                                        Some(b' ') => {
                                            if !saw_tab {
                                                space_count += 1;
                                            }
                                            total_ws += 1;
                                            scan_at -= 1;
                                        }
                                        Some(b'\t') => {
                                            saw_tab = true;
                                            total_ws += 1;
                                            scan_at -= 1;
                                        }
                                        _ => break,
                                    }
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
                        let trim_to = pos - total_ws;
                        while items.last().is_some_and(|it| {
                            matches!(it, LexItem::PlainText { bounds, .. } if bounds.start >= trim_to)
                        }) {
                            items.pop();
                        }
                        let prev_ends_at_last_start =
                            if let Some(LexItem::PlainText { bounds, .. }) = items.last() {
                                items.len() >= 2
                                    && is_plain_or_literal_ending_at(
                                        &items[items.len() - 2],
                                        bounds.start,
                                    )
                                    && cur
                                        .prev_pos_before(ctx.host.start, bounds.start)
                                        .is_some_and(|(_, b)| b == b'\\')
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
                                    ctx.holes,
                                    *bounds,
                                    prev_ends_at_last_start,
                                );
                            }
                        }
                        space_bounds = Some((Bounds::new(trim_to, pos), hb_rule));
                    }
                }
                items.push(LexItem::LineBreak {
                    bounds: Bounds::new(pos, end),
                    space_bounds,
                });
                cur.advance_to(end);
                continue;
            }

            let cur_in_label = bra_stack.in_label();
            let cur_in_bra = bra_stack.has_bra();

            if bra_ctx_mask.has(byte) {
                if open_above_entry == 0 {
                    depends_on_bra_ctx = true;
                }
                if track_slice {
                    p_bra_tr.record_ctx_probe(p_popped, &p_pushed, cur_in_bra, cur_in_label);
                }
            }

            let prev_scalar = cur.prev_char_at(ctx.host.start, pos);
            let (prev_atom, prev_atom_state) = match items.last() {
                Some(LexItem::Atom { bounds, state, .. }) if bounds.end == pos => {
                    (Some(state.rule), Some(*state))
                }
                Some(LexItem::BracketClose { ord, .. }) => formed
                    .last()
                    .filter(|fb| fb.close_ord == *ord && fb.suffix_end == pos)
                    .map_or((None, None), |fb| (Some(fb.state.rule), Some(fb.state))),
                _ => (None, None),
            };
            let prev_attaches_attrs = prev_atom_state.is_some_and(|st| {
                ctx.table
                    .spec_of(st.rule)
                    .and_then(|s| s.inline)
                    .is_some_and(|ih| (ih.attaches_inline_attrs)(st))
            });
            let prev_is_escape = matches!(items.last(), Some(LexItem::Atom { bounds, .. }) if {
                bounds.end == pos
                    && ctx.text.byte_at(bounds.start) == Some(b'\\')
                    && prev_atom_state.is_some_and(|st| {
                        ctx.table
                            .spec_of(st.rule)
                            .and_then(|s| s.inline)
                            .is_some_and(|ih| (ih.post_text_mode)(st) == PostTextMode::DecodedInline)
                    })
            });

            let after_note_open = match items.last() {
                Some(LexItem::BracketOpen {
                    bounds, token_flag, ..
                }) => (*token_flag & PAIR_WALLS_LABEL) != 0 && bounds.end == pos,
                None if cur_in_bra => bra_stack.top_bra().is_some_and(|open| {
                    (open.token.flag & PAIR_WALLS_LABEL) != 0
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
                }),
                _ => false,
            };

            let mut matched_step = false;
            let mut best_missed: Option<(u8, usize, RuleId)> = None;

            let record_missed = |best: &mut Option<(u8, usize, RuleId)>,
                                 marks: &mut BTreeMap<usize, (usize, RecTag, u16)>,
                                 rule: RuleId,
                                 opened_end: Option<usize>,
                                 miss: Miss| {
                let (n_tier, n_end) = missed_rank(pos, opened_end, miss);
                if let Some((k_tier, k_end, _)) = *best {
                    let stands = (k_tier, k_end) >= (n_tier, n_end);
                    if n_tier > 0 {
                        let (first_end, other_end) = if stands {
                            (k_end, n_end)
                        } else {
                            (n_end, k_end)
                        };
                        if byte.is_ascii_punctuation() && first_end < other_end {
                            marks.insert(first_end, (other_end, RecTag::LITERAL, 0));
                        }
                    }
                    if !stands {
                        *best = Some((n_tier, n_end, rule));
                    }
                } else if n_tier > 0 {
                    *best = Some((n_tier, n_end, rule));
                }
            };

            for phase in [Phase::InlineLexical, Phase::Bracket, Phase::Delimiter] {
                let (specs, cand_indices) = ctx.table.candidates_at(phase, byte);
                for &spec_idx in cand_indices {
                    let spec = &specs[spec_idx as usize];
                    let Some(hooks) = spec.inline else {
                        continue;
                    };
                    if let Some((cached_miss, cached_opened)) = ctx.barren.lookup(spec.id, pos) {
                        if let Miss::Exhausted { read_to } = cached_miss {
                            out.max_read_to = out.max_read_to.max(read_to);
                        }
                        record_missed(
                            &mut best_missed,
                            &mut forced_marks,
                            spec.id,
                            cached_opened,
                            cached_miss,
                        );
                        continue;
                    }

                    sink.clear();
                    let (outcome, opened_end) = {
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
                            host_delim: ctx.host_delim,
                            in_label: cur_in_label,
                            in_bracket: cur_in_bra,
                            after_note_open,
                            prev_attaches_attrs,
                            prev_is_escape,
                            prev_scalar,
                            prev_atom,
                            prev_plain_dollars: plain_dollars,
                            opened_end: None,
                            ahead,
                            defs: ctx.defs,
                            barren: ctx.barren,
                            sink: &mut sink,
                        };
                        let res = (hooks.scan)(&mut probe);
                        (res, probe.opened_end)
                    };

                    match outcome {
                        InlineOutcome::Miss(miss) => {
                            if let Miss::Exhausted { read_to } = miss {
                                out.max_read_to = out.max_read_to.max(read_to);
                            }
                            ctx.barren.insert(spec.id, pos, miss, opened_end);
                            record_missed(
                                &mut best_missed,
                                &mut forced_marks,
                                spec.id,
                                opened_end,
                                miss,
                            );
                        }
                        InlineOutcome::Plain { next_pos, read_to } => {
                            out.max_read_to = out.max_read_to.max(read_to);
                            let pb = Bounds::new(pos, next_pos);
                            update_plain_dollars_cur(cur, next_pos, &mut plain_dollars);
                            let prev_slash = items
                                .last()
                                .is_some_and(|it| is_plain_or_literal_ending_at(it, pos))
                                && cur
                                    .prev_pos_before(ctx.host.start, pos)
                                    .is_some_and(|(_, b)| b == b'\\');
                            let has_ws = plain_has_word_space_cur(cur, next_pos, prev_slash);
                            items.push(LexItem::PlainText {
                                bounds: pb,
                                has_word_space: has_ws,
                            });
                            cur.advance_to(next_pos);
                            matched_step = true;
                            break;
                        }
                        InlineOutcome::Atom {
                            next_pos,
                            read_to,
                            mut state,
                        } => {
                            out.max_read_to = out.max_read_to.max(read_to);
                            let events = remap_sink_slots(
                                &mut state,
                                &mut sink,
                                &mut out.texts,
                                &mut out.attrs,
                            );
                            let atom_hooks = ctx.table.spec_of(state.rule).and_then(|sp| sp.inline);
                            let is_break = atom_hooks.is_some_and(|ih| ih.is_word_break);
                            let splits_sec = atom_hooks.is_some_and(|ih| ih.splits_section_scope);
                            let is_tail_space = atom_hooks.is_some_and(|ih| ih.is_tail_space_break);
                            if !is_tail_space {
                                shut_stack.push((Bounds::new(pos, next_pos), Some(state.rule)));
                            }
                            items.push(LexItem::Atom {
                                bounds: Bounds::new(pos, next_pos),
                                state,
                                events,
                                has_word_break: is_break,
                                splits_section_scope: splits_sec,
                            });
                            plain_dollars = 0;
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
                                    let mut advance_end = next_pos;
                                    items.push(LexItem::BracketClose {
                                        ord,
                                        bounds: cand_bounds,
                                        rule: spec.id,
                                    });
                                    if let Some((open, has_inner_link)) = bra_stack.pop_last_bra() {
                                        if open_above_entry > 0 {
                                            open_above_entry -= 1;
                                        } else {
                                            popped_from_entry += 1;
                                        }
                                        let p_c = if track_slice {
                                            bra_stats(&p_pushed).bra_count
                                        } else {
                                            0
                                        };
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
                                                table_opt: Some(ctx.table),
                                                cursor: ctx.text.cursor_in_with_holes(
                                                    Bounds::new(next_pos, ctx.host.end),
                                                    ctx.holes,
                                                ),
                                                host_bounds: ctx.host,
                                                open_bounds,
                                                close_bounds: cand_bounds,
                                                has_inner_link,
                                                opaque_spans: &shut_stack,
                                                opaque_from,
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
                                                forms_link,
                                                lone_close,
                                                ..
                                            } => {
                                                out.max_read_to = out.max_read_to.max(pair_read);
                                                let rule_forms_link = forms_link
                                                    || ctx
                                                        .table
                                                        .spec_of(state.rule)
                                                        .and_then(|sp| sp.inline)
                                                        .is_some_and(|ih| ih.forms_link);
                                                let walls_label =
                                                    (open.token.flag & PAIR_WALLS_LABEL) != 0;
                                                let want_barrier = rule_forms_link
                                                    || (!walls_label && has_inner_link);
                                                if want_barrier {
                                                    bra_stack.push_barrier();
                                                }
                                                if track_slice {
                                                    if p_c > 0 {
                                                        if let Some((mut pb, _, _)) =
                                                            split_last_bra(&p_pushed)
                                                        {
                                                            if want_barrier {
                                                                pb = push_idempotent_link_barrier(
                                                                    &pb,
                                                                );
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
                                                }
                                                let resume_at = suffix_end.unwrap_or(next_pos);
                                                for (mb, mark_code, mrule) in
                                                    sink.post_marks.drain(..)
                                                {
                                                    if mb.start >= resume_at {
                                                        forced_marks.insert(
                                                            mb.start,
                                                            (mb.end, mark_code, mrule),
                                                        );
                                                    }
                                                }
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
                                                        None,
                                                    ));
                                                    formed.push(FormedBracket {
                                                        open_ord: open.local_ord,
                                                        close_ord: ord,
                                                        open_bounds: ob,
                                                        open_take,
                                                        close_bounds: cand_bounds,
                                                        suffix_end: resume_at,
                                                        state,
                                                        lone_close,
                                                        suffix_events,
                                                    });
                                                }
                                                cur.advance_to(resume_at);
                                                matched_step = true;
                                                break;
                                            }
                                            PairVerdict::UnclosedSuffix {
                                                extra_close_len,
                                                quote_marks,
                                                read_to: pair_read,
                                            } => {
                                                out.max_read_to = out.max_read_to.max(pair_read);
                                                set_ord_bit(&mut unclosed_inner_bits, ord);
                                                if extra_close_len > 0 {
                                                    let mut ec = cur;
                                                    ec.advance_to(next_pos);
                                                    ec.step(extra_close_len);
                                                    let ext_end = ec.pos().min(ctx.host.end);
                                                    if let Some(LexItem::BracketClose {
                                                        bounds: cb,
                                                        ..
                                                    }) = items.last_mut()
                                                    {
                                                        cb.end = ext_end;
                                                    }
                                                    advance_end = ext_end;
                                                }
                                                for q_at in quote_marks {
                                                    forced_marks.insert(
                                                        q_at,
                                                        (
                                                            q_at + 1,
                                                            RecTag::delimiter(
                                                                MarkRole::Inner,
                                                                MarkState::Unclosed,
                                                            ),
                                                            0,
                                                        ),
                                                    );
                                                }
                                                if let Some(ob) = open_bounds {
                                                    let cut =
                                                        shut_stack.partition_point(|(b, _)| {
                                                            b.start < ob.start
                                                        });
                                                    shut_stack.truncate(cut);
                                                    shut_stack.push((
                                                        Bounds::new(ob.start, next_pos),
                                                        None,
                                                    ));
                                                }
                                                if has_inner_link {
                                                    bra_stack.push_barrier();
                                                }
                                                if track_slice {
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
                                            PairVerdict::Unresolved {
                                                probed_def,
                                                literal_marks,
                                                read_to: pair_read,
                                            } => {
                                                out.max_read_to = out.max_read_to.max(pair_read);
                                                if let Some(def_pair) = probed_def {
                                                    out.unresolved_defs.push(def_pair);
                                                }
                                                if track_slice
                                                    || open.piece_owner == ctx.piece_owner
                                                {
                                                    set_ord_bit(
                                                        &mut unresolved_bits,
                                                        open.local_ord,
                                                    );
                                                }
                                                set_ord_bit(&mut unresolved_bits, ord);
                                                for l_at in literal_marks {
                                                    forced_marks.insert(
                                                        l_at,
                                                        (l_at + 1, RecTag::LITERAL, 0),
                                                    );
                                                }
                                                if let Some(ob) = open_bounds {
                                                    let cut =
                                                        shut_stack.partition_point(|(b, _)| {
                                                            b.start < ob.start
                                                        });
                                                    shut_stack.truncate(cut);
                                                    shut_stack.push((
                                                        Bounds::new(ob.start, next_pos),
                                                        None,
                                                    ));
                                                }
                                                if has_inner_link {
                                                    bra_stack.push_barrier();
                                                }
                                                if track_slice {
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
                                            PairVerdict::Pass => {
                                                if track_slice
                                                    || open.piece_owner == ctx.piece_owner
                                                {
                                                    set_ord_bit(
                                                        &mut unresolved_bits,
                                                        open.local_ord,
                                                    );
                                                }
                                                set_ord_bit(&mut unresolved_bits, ord);
                                                if let Some(ob) = open_bounds {
                                                    let cut =
                                                        shut_stack.partition_point(|(b, _)| {
                                                            b.start < ob.start
                                                        });
                                                    shut_stack.truncate(cut);
                                                    shut_stack.push((
                                                        Bounds::new(ob.start, next_pos),
                                                        None,
                                                    ));
                                                }
                                                if has_inner_link {
                                                    bra_stack.push_barrier();
                                                }
                                                if track_slice {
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
                                        }
                                    } else {
                                        unmatched_ket = true;
                                        p_unmatched_ket = true;
                                    }
                                    cur.advance_to(advance_end);
                                    matched_step = true;
                                    break;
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
                                        token_flag: token.flag,
                                    });
                                    let sb = StackBra {
                                        piece_owner: p_owner,
                                        local_ord: ord,
                                        rule: spec.id,
                                        token,
                                    };
                                    bra_stack.push_bra(sb);
                                    if track_slice {
                                        p_pushed = push_bra(&p_pushed, sb);
                                    }
                                    open_above_entry += 1;
                                    cur.advance_to(next_pos);
                                    matched_step = true;
                                    break;
                                }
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
                let marker_choice = forced_marks.remove(&pos).or_else(|| {
                    if !byte.is_ascii_punctuation() {
                        return None;
                    }
                    best_missed.and_then(|(tier, m_end, m_rule)| match tier {
                        2 => Some((
                            m_end,
                            RecTag::delimiter(MarkRole::Open, MarkState::Unclosed),
                            m_rule.0,
                        )),
                        1 => Some((m_end, RecTag::LITERAL, m_rule.0)),
                        _ => None,
                    })
                });

                if let Some((m_end, m_tag, m_rule)) = marker_choice {
                    let end = clamp_before_eol(&cur, m_end, next_hole_start);
                    if end > pos {
                        let mb = Bounds::new(pos, end);
                        update_plain_dollars_cur(cur, end, &mut plain_dollars);
                        let prev_slash = items
                            .last()
                            .is_some_and(|it| is_plain_or_literal_ending_at(it, pos))
                            && cur
                                .prev_pos_before(ctx.host.start, pos)
                                .is_some_and(|(_, b)| b == b'\\');
                        let has_ws = plain_has_word_space_cur(cur, end, prev_slash);
                        items.push(LexItem::MarkerLeaf {
                            bounds: mb,
                            tag: m_tag,
                            rule_or_depth: m_rule,
                            has_word_space: has_ws,
                        });
                        cur.advance_to(end);
                        continue;
                    }
                }

                if byte == b'$' {
                    plain_dollars += 1;
                } else {
                    plain_dollars = 0;
                }
                let step = cur.peek_char().map_or(1, char::len_utf8);
                let mut sc = cur;
                sc.step(step);
                let end = sc.pos().min(ctx.host.end);
                let has_space = byte == b'\t'
                    || (byte == b' '
                        && !(items
                            .last()
                            .is_some_and(|it| is_plain_or_literal_ending_at(it, pos))
                            && cur
                                .prev_pos_before(ctx.host.start, pos)
                                .is_some_and(|(_, b)| b == b'\\')));
                if end <= w_bounds.end && end <= next_hole_start {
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
            let piece_after_start = ctx
                .text
                .cursor_in_with_holes(Bounds::new(w_bounds.end, ctx.host.end), ctx.holes)
                .pos();
            let text_exit = cur.pos() == w_bounds.end || cur.pos() == piece_after_start;
            p_bra_tr.flow.text_entry_and_exit = text_entry && text_exit;
            p_bra_tr.flow.has_unmatched_ket_past_popped = p_unmatched_ket;
            p_bra_tr.flow.popped_bras = p_popped;
            p_bra_tr.pushed = p_pushed;
            p_bra_tr.refresh_flow_ctx();
            sa.set_piece_transfers(p_idx, Some(p_bra_tr), None, None);
        }
    }

    out.bra_flow = BraFlow {
        text_entry_and_exit: bra_lex_mode == 0,
        has_unmatched_ket_past_popped: unmatched_ket,
        depends_on_bra_ctx,
        recorded_bra_ctx: entry_bra_ctx,
        popped_bras: popped_from_entry,
    };
    out.exit_bras = BraState {
        lex_mode: bra_lex_mode,
        entries: bra_stack.into_tree(),
    };

    LexPass {
        out,
        items,
        formed,
        unresolved_bits,
        unclosed_inner_bits,
        next_ord,
        host: ctx.host,
        host_delim: ctx.host_delim,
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

struct ActiveScope {
    outer_stack: SumTree<DelimEntry>,
    splits_on_semi: bool,
    seen_sec_key: bool,
    unpaired_bra_depth: usize,
}

fn scan_unpaired_suffix_as_delim(
    ctx: &InlineCtx<'_>,
    rem_bounds: Bounds,
    next_ord: &mut u32,
    sink: &mut InlineSink,
) -> LexItem {
    let cur = ctx.text.cursor_in_with_holes(rem_bounds, ctx.holes);
    if let Some(byte) = cur.peek() {
        let (specs, cand_indices) = ctx.table.candidates_at(Phase::Delimiter, byte);
        let local_ahead = StoreAhead::with_holes(ctx.text, ctx.holes);
        let ahead = SpanAhead::of(&local_ahead);
        let prev_scalar = ctx
            .text
            .cursor_in_with_holes(ctx.host, ctx.holes)
            .prev_char_at(ctx.host.start, rem_bounds.start);
        for &spec_idx in cand_indices {
            let spec = &specs[spec_idx as usize];
            let Some(hooks) = spec.inline else {
                continue;
            };
            sink.clear();
            let mut barren = BarrenCache::default();
            let mut probe = InlineProbe {
                rule: spec.id,
                features: ctx.table.features_mask(),
                cursor: ctx
                    .text
                    .cursor_in_with_holes(Bounds::new(rem_bounds.start, ctx.host.end), ctx.holes),
                host_bounds: ctx.host,
                host_delim: ctx.host_delim,
                in_label: false,
                in_bracket: false,
                after_note_open: false,
                prev_attaches_attrs: false,
                prev_is_escape: false,
                prev_scalar,
                prev_atom: None,
                prev_plain_dollars: 0,
                opened_end: None,
                ahead,
                defs: ctx.defs,
                barren: &mut barren,
                sink,
            };
            if let InlineOutcome::Candidate {
                next_pos, token, ..
            } = (hooks.scan)(&mut probe)
            {
                if next_pos == rem_bounds.end {
                    let ord = *next_ord;
                    *next_ord += 1;
                    return LexItem::DelimRun {
                        ord,
                        bounds: rem_bounds,
                        token,
                    };
                }
            }
        }
    }
    LexItem::PlainText {
        bounds: rem_bounds,
        has_word_space: false,
    }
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
    let mut unresolved_bits = pass.unresolved_bits;
    let unclosed_inner_bits = pass.unclosed_inner_bits;
    let mut next_ord = pass.next_ord;
    let mut sink = InlineSink::default();

    // Dispatch post-Stage-A nested bracket settling hooks registered on active elements.
    if formed.len() >= 2 {
        let mut settle_fns = Vec::new();
        for phase in [Phase::InlineLexical, Phase::Bracket] {
            for spec in ctx.table.rules_in(phase) {
                if let Some(f) = spec.inline.and_then(|ih| ih.settle_brackets) {
                    settle_fns.push(f);
                }
            }
        }
        if !settle_fns.is_empty() {
            let summaries: Vec<BraItemInfo> = items
                .iter()
                .map(|it| match it {
                    LexItem::BracketOpen { ord, bounds, .. } => BraItemInfo {
                        bounds: *bounds,
                        open_ord: Some(*ord),
                        close_ord: None,
                        atom_rule: None,
                        is_plain_text: false,
                    },
                    LexItem::BracketClose { ord, bounds, .. } => BraItemInfo {
                        bounds: *bounds,
                        open_ord: None,
                        close_ord: Some(*ord),
                        atom_rule: None,
                        is_plain_text: false,
                    },
                    LexItem::Atom { bounds, state, .. } => BraItemInfo {
                        bounds: *bounds,
                        open_ord: None,
                        close_ord: None,
                        atom_rule: Some(state.rule),
                        is_plain_text: false,
                    },
                    LexItem::PlainText { bounds, .. } | LexItem::MarkerLeaf { bounds, .. } => {
                        BraItemInfo {
                            bounds: *bounds,
                            open_ord: None,
                            close_ord: None,
                            atom_rule: None,
                            is_plain_text: true,
                        }
                    }
                    LexItem::LineBreak { bounds, .. } | LexItem::DelimRun { bounds, .. } => {
                        BraItemInfo {
                            bounds: *bounds,
                            open_ord: None,
                            close_ord: None,
                            atom_rule: None,
                            is_plain_text: false,
                        }
                    }
                })
                .collect();
            let mut settled: Vec<SettledBra> = formed
                .iter()
                .map(|fb| SettledBra {
                    open_ord: fb.open_ord,
                    close_ord: fb.close_ord,
                    open_bounds: fb.open_bounds,
                    close_bounds: fb.close_bounds,
                    suffix_end: fb.suffix_end,
                    state: fb.state,
                    lone_close: fb.lone_close,
                    alive: true,
                })
                .collect();
            for settle_fn in settle_fns {
                settle_fn(ctx.text, ctx.holes, &summaries, &mut settled);
            }
            let mut retained = Vec::with_capacity(formed.len());
            for (mut fb, sb) in formed.into_iter().zip(settled) {
                if sb.alive {
                    fb.state = sb.state;
                    fb.lone_close = sb.lone_close;
                    retained.push(fb);
                } else {
                    set_ord_bit(&mut unresolved_bits, sb.open_ord);
                    set_ord_bit(&mut unresolved_bits, sb.close_ord);
                }
            }
            formed = retained;
        }
    }

    // Index confirmed `FormedBracket`s by `open_ord` and `close_ord`, and check whether any
    // formed bracket splits attention scopes on `;`.
    let ord_slots = next_ord as usize;
    let mut formed_at_open: Vec<usize> = if formed.is_empty() {
        Vec::new()
    } else {
        vec![usize::MAX; ord_slots]
    };
    let mut formed_at_close: Vec<usize> = if formed.is_empty() {
        Vec::new()
    } else {
        vec![usize::MAX; ord_slots]
    };
    let mut any_splits_on_semi = false;
    for (idx, fb) in formed.iter().enumerate() {
        let open_pos = fb.open_ord as usize;
        if open_pos < formed_at_open.len() {
            formed_at_open[open_pos] = idx;
        }
        let close_pos = fb.close_ord as usize;
        if close_pos < formed_at_close.len() {
            formed_at_close[close_pos] = idx;
        }
        if !any_splits_on_semi
            && ctx
                .table
                .spec_of(fb.state.rule)
                .and_then(|sp| sp.inline)
                .and_then(|ih| ih.splits_scope_on_semi)
                .is_some_and(|pred| pred(fb.state))
        {
            any_splits_on_semi = true;
        }
    }

    // Expand any `unpaired_prefix_len > 0` bracket opener that did not pair as its own rule
    // (e.g. `[^` -> `[` + `^` re-probed through `Phase::Delimiter`) and split `;` when active.
    let host_cur = ctx.text.cursor_in_with_holes(ctx.host, ctx.holes);
    let mut expanded_items: Vec<LexItem> = Vec::with_capacity(items.len() + 2);
    for item in items {
        if let LexItem::BracketOpen {
            ord,
            bounds,
            rule,
            token_flag,
        } = item
        {
            let prefix_len = ctx
                .table
                .spec_of(rule)
                .and_then(|sp| sp.inline)
                .map_or(0, |ih| usize::from(ih.unpaired_prefix_len));
            if prefix_len > 0 && bounds.end > bounds.start + prefix_len {
                let open_idx = formed_at_open
                    .get(ord as usize)
                    .copied()
                    .filter(|&i| i != usize::MAX);
                let paired_as_self = open_idx.is_some_and(|idx| formed[idx].state.rule == rule);
                if !paired_as_self {
                    let mut pcur = ctx.text.cursor_in_with_holes(bounds, ctx.holes);
                    pcur.step(prefix_len);
                    let split_pos = pcur.pos().min(bounds.end);
                    let ket_start = Bounds::new(bounds.start, split_pos);
                    let rem_bounds = Bounds::new(split_pos, bounds.end);
                    if let Some(idx) = open_idx {
                        formed[idx].open_bounds = ket_start;
                    }
                    expanded_items.push(LexItem::BracketOpen {
                        ord,
                        bounds: ket_start,
                        rule,
                        token_flag,
                    });
                    if rem_bounds.start < rem_bounds.end {
                        let rem_item = scan_unpaired_suffix_as_delim(
                            ctx,
                            rem_bounds,
                            &mut next_ord,
                            &mut sink,
                        );
                        expanded_items.push(rem_item);
                    }
                    continue;
                }
            }
        }
        if any_splits_on_semi {
            if let LexItem::PlainText { bounds, .. } = item {
                let mut c = ctx.text.cursor_in_with_holes(bounds, ctx.holes);
                let mut has_semi = false;
                while let Some(b) = c.peek() {
                    if b == b';' {
                        has_semi = true;
                        break;
                    }
                    c.step(1);
                }
                if has_semi {
                    let prev_slash_at_start = expanded_items
                        .last()
                        .is_some_and(|it| is_plain_or_literal_ending_at(it, bounds.start))
                        && host_cur
                            .prev_pos_before(ctx.host.start, bounds.start)
                            .is_some_and(|(_, b)| b == b'\\');
                    let mut part_start = bounds.start;
                    let mut pcur = ctx.text.cursor_in_with_holes(bounds, ctx.holes);
                    while let Some(b) = pcur.peek() {
                        let p = pcur.pos();
                        if b == b';' {
                            if part_start < p {
                                let sb = Bounds::new(part_start, p);
                                let lead_slash = part_start == bounds.start && prev_slash_at_start;
                                expanded_items.push(LexItem::PlainText {
                                    bounds: sb,
                                    has_word_space: plain_range_has_word_space(
                                        ctx.text, ctx.holes, sb, lead_slash,
                                    ),
                                });
                            }
                            expanded_items.push(LexItem::PlainText {
                                bounds: Bounds::new(p, p + 1),
                                has_word_space: false,
                            });
                            pcur.step(1);
                            part_start = pcur.pos();
                        } else {
                            pcur.step(1);
                        }
                    }
                    if part_start < bounds.end {
                        let sb = Bounds::new(part_start, bounds.end);
                        let lead_slash = part_start == bounds.start && prev_slash_at_start;
                        expanded_items.push(LexItem::PlainText {
                            bounds: sb,
                            has_word_space: plain_range_has_word_space(
                                ctx.text, ctx.holes, sb, lead_slash,
                            ),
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

    let mut delim_uses: Vec<DelimUse> = Vec::new();
    let mut next_pair_id = 0usize;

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
        let item_bounds = lex_item_bounds(item);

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
                        .is_some_and(|s| s.splits_on_semi && s.unpaired_bra_depth == 0)
                {
                    delim_state.entries = reset_top_scope(&delim_state.entries);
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
            LexItem::MarkerLeaf { has_word_space, .. } => {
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
            LexItem::LineBreak { .. } => {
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
            LexItem::Atom {
                has_word_break,
                splits_section_scope,
                ..
            } => {
                if *splits_section_scope
                    && active_scopes.last().is_some_and(|s| {
                        s.splits_on_semi && s.unpaired_bra_depth == 0 && !s.seen_sec_key
                    })
                {
                    delim_state.entries = reset_top_scope(&delim_state.entries);
                    if let Some(top) = active_scopes.last_mut() {
                        top.seen_sec_key = true;
                    }
                }
                if *has_word_break {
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
                if let Some(f_idx) = formed_at_open
                    .get(*ord as usize)
                    .copied()
                    .filter(|&i| i != usize::MAX)
                {
                    let f_state = formed[f_idx].state;
                    let splits_on_semi = ctx
                        .table
                        .spec_of(f_state.rule)
                        .and_then(|sp| sp.inline)
                        .and_then(|ih| ih.splits_scope_on_semi)
                        .is_some_and(|pred| pred(f_state));
                    let outer_stack = core::mem::take(&mut delim_state.entries);
                    scope_depth += 1;
                    active_scopes.push(ActiveScope {
                        outer_stack,
                        splits_on_semi,
                        seen_sec_key: false,
                        unpaired_bra_depth: 0,
                    });
                } else if let Some(top) = active_scopes.last_mut() {
                    top.unpaired_bra_depth += 1;
                }
            }
            LexItem::BracketClose { ord, .. } => {
                if let Some(f_idx) = formed_at_close
                    .get(*ord as usize)
                    .copied()
                    .filter(|&i| i != usize::MAX)
                {
                    last_item_end = last_item_end.max(formed[f_idx].suffix_end);
                    let had_wb = delim_stats(&delim_state.entries).has_word_barrier;
                    scope_depth = scope_depth.saturating_sub(1);
                    delim_state.entries = active_scopes
                        .pop()
                        .map_or_else(SumTree::default, |popped| popped.outer_stack);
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

    // Assemble ordered `DraftEvent` stream from Stage A + Stage B pairs, then run Stage C post-text pass.
    let mut uses_per_ord: Vec<Vec<DelimUse>> = if delim_uses.is_empty() {
        Vec::new()
    } else {
        vec![Vec::new(); next_ord as usize]
    };
    for u in delim_uses {
        let idx = u.delim_ord as usize;
        if idx >= uses_per_ord.len() {
            uses_per_ord.resize_with(idx + 1, Vec::new);
        }
        uses_per_ord[idx].push(u);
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
            LexItem::MarkerLeaf {
                bounds,
                tag,
                rule_or_depth,
                ..
            } => {
                out.events.push(DraftEvent::Leaf {
                    bounds,
                    tag,
                    flag: 0,
                    rule_or_depth,
                    text_slot: NONE_LINK,
                });
            }
            LexItem::LineBreak {
                bounds,
                space_bounds,
            } => {
                if let Some((hb_bounds, hb_rule)) = space_bounds {
                    out.events.push(DraftEvent::Enter {
                        start: hb_bounds.start,
                        state: ElemState {
                            rule: hb_rule,
                            ..ElemState::default()
                        },
                    });
                    out.events.push(DraftEvent::Leaf {
                        bounds: hb_bounds,
                        tag: RecTag::delimiter(MarkRole::Open, MarkState::Paired),
                        flag: 0,
                        rule_or_depth: hb_rule.0,
                        text_slot: NONE_LINK,
                    });
                    out.events.push(DraftEvent::Exit {
                        end: hb_bounds.end,
                        rule: hb_rule,
                    });
                }
                out.events.push(DraftEvent::Leaf {
                    bounds,
                    tag: RecTag::SPACE,
                    flag: 1,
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
            LexItem::BracketOpen {
                ord, bounds, rule, ..
            } => {
                if let Some(fb_idx) = formed_at_open
                    .get(ord as usize)
                    .copied()
                    .filter(|&i| i != usize::MAX)
                {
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
                            tag: RecTag::LITERAL,
                            flag: 0,
                            rule_or_depth: rule.0,
                            text_slot: NONE_LINK,
                        });
                    }
                    out.events.push(DraftEvent::Enter {
                        start: pair_open_start,
                        state: fb.state,
                    });
                    if take >= 2 {
                        let mid = if bounds.end.saturating_sub(pair_open_start) == take {
                            pair_open_start + 1
                        } else {
                            let mut oc = ctx.text.cursor_in_with_holes(
                                Bounds::new(pair_open_start, bounds.end),
                                ctx.holes,
                            );
                            oc.step(1);
                            oc.pos()
                        };
                        out.events.push(DraftEvent::Leaf {
                            bounds: Bounds::new(pair_open_start, mid),
                            tag: RecTag::delimiter(MarkRole::Open, MarkState::Paired),
                            flag: 0,
                            rule_or_depth: fb.state.rule.0,
                            text_slot: NONE_LINK,
                        });
                        if mid < bounds.end {
                            out.events.push(DraftEvent::Leaf {
                                bounds: Bounds::new(mid, bounds.end),
                                tag: RecTag::delimiter(MarkRole::Inner, MarkState::Paired),
                                flag: 0,
                                rule_or_depth: fb.state.rule.0,
                                text_slot: NONE_LINK,
                            });
                        }
                    } else {
                        out.events.push(DraftEvent::Leaf {
                            bounds: Bounds::new(pair_open_start, bounds.end),
                            tag: RecTag::delimiter(MarkRole::Open, MarkState::Paired),
                            flag: 0,
                            rule_or_depth: fb.state.rule.0,
                            text_slot: NONE_LINK,
                        });
                    }
                } else {
                    let state = if has_ord_bit(&unresolved_bits, ord) {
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
                if let Some(fb_idx) = formed_at_close
                    .get(ord as usize)
                    .copied()
                    .filter(|&i| i != usize::MAX)
                {
                    let fb = &formed[fb_idx];
                    let has_direct_suffix_delim = {
                        let mut depth = 0usize;
                        fb.suffix_events.iter().any(|ev| match ev {
                            DraftEvent::Enter { .. } => {
                                depth += 1;
                                false
                            }
                            DraftEvent::Exit { .. } => {
                                depth = depth.saturating_sub(1);
                                false
                            }
                            DraftEvent::Leaf { tag, .. } => {
                                depth == 0 && tag.as_delimiter().is_some()
                            }
                            DraftEvent::Host(_) => false,
                        })
                    };
                    let role = if has_direct_suffix_delim {
                        MarkRole::Inner
                    } else if fb.lone_close {
                        MarkRole::Open
                    } else {
                        MarkRole::Close
                    };
                    out.events.push(DraftEvent::Leaf {
                        bounds,
                        tag: RecTag::delimiter(role, MarkState::Paired),
                        flag: 1,
                        rule_or_depth: fb.state.rule.0,
                        text_slot: NONE_LINK,
                    });
                    out.events.extend(fb.suffix_events.iter().cloned());
                    out.events.push(DraftEvent::Exit {
                        end: fb.suffix_end,
                        rule: fb.state.rule,
                    });
                } else if has_ord_bit(&unclosed_inner_bits, ord) {
                    out.events.push(DraftEvent::Leaf {
                        bounds,
                        tag: RecTag::delimiter(MarkRole::Inner, MarkState::Unclosed),
                        flag: 0,
                        rule_or_depth: rule.0,
                        text_slot: NONE_LINK,
                    });
                } else {
                    let state = if has_ord_bit(&unresolved_bits, ord) {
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

    // Stage C: Decoded post-text pass driven by active `Phase::PostText` rules.
    let post_specs = ctx.table.rules_in(Phase::PostText);
    if !post_specs.is_empty() {
        let at_mask = ByteMask::of(b"@");
        let all_at_starters = post_specs.iter().all(|sp| sp.starts == at_mask);
        if let Some((ref mut sa, wc)) = slice_opt {
            let piece_stats = compute_piece_decoded_email_stats(
                ctx.text,
                ctx.table,
                ctx.holes,
                &out.events,
                &out.texts,
                &out.attrs,
                wc,
            );
            for (p_idx, e_stats) in piece_stats.into_iter().enumerate() {
                sa.set_piece_transfers(p_idx, None, None, Some(e_stats));
            }
            let has_starter = !all_at_starters || sa.tree().stats().is_some_and(|s| s.email.has_at);
            if has_starter {
                out.email_stats = resolve_post_text(
                    ctx.text,
                    ctx.table,
                    ctx.holes,
                    &mut out.events,
                    &mut out.texts,
                    &out.attrs,
                );
            } else {
                out.email_stats = sa.tree().stats().map(|s| s.email).unwrap_or_default();
            }
        } else {
            out.email_stats = resolve_post_text(
                ctx.text,
                ctx.table,
                ctx.holes,
                &mut out.events,
                &mut out.texts,
                &out.attrs,
            );
        }
    }

    let _ = formed.first().map(|f| (f.open_bounds, f.close_bounds));
    (out, saw_word_break)
}

#[inline]
fn state_post_text_mode(table: &PhaseTable, state: ElemState) -> PostTextMode {
    table
        .spec_of(state.rule)
        .and_then(|sp| sp.inline)
        .map_or(PostTextMode::Opaque, |ih| (ih.post_text_mode)(state))
}

#[inline]
fn is_decoded_inline_rule(table: &PhaseTable, rule: RuleId) -> bool {
    table
        .spec_of(rule)
        .and_then(|sp| sp.inline)
        .is_some_and(|ih| ih.decode_for_post_text.is_some())
}

fn compute_piece_decoded_email_stats(
    store: &TextStore,
    table: &PhaseTable,
    holes: HoleSlice<'_>,
    events: &[DraftEvent],
    texts: &[Box<str>],
    attrs: &[Attributes],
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

    let temp_aux = TapeAux {
        states: Box::new([]),
        mates: Box::new([]),
        texts: texts.to_vec().into_boxed_slice(),
        attrs: attrs.to_vec().into_boxed_slice(),
    };

    let mut opaque_depth = 0usize;
    let mut opaque_stack: Vec<(RuleId, PostTextMode, bool)> = Vec::new();
    let mut idx = 0usize;

    while idx < events.len() {
        match &events[idx] {
            DraftEvent::Enter { start, state } => {
                let mode = state_post_text_mode(table, *state);
                if mode != PostTextMode::DecodedInline {
                    let is_opaque = mode == PostTextMode::Opaque;
                    if is_opaque {
                        opaque_depth += 1;
                    }
                    opaque_stack.push((state.rule, mode, is_opaque));
                    let p_idx = piece_of(*start);
                    per_piece[p_idx] = per_piece[p_idx].combine(EmailStats::from_decoded(b" "));
                    idx += 1;
                    continue;
                }
            }
            DraftEvent::Exit { end, rule } if !is_decoded_inline_rule(table, *rule) => {
                let popped = if opaque_stack.last().is_some_and(|(r, _, _)| r == rule) {
                    opaque_stack.pop()
                } else {
                    opaque_stack
                        .iter()
                        .rposition(|(r, _, _)| r == rule)
                        .map(|pos| opaque_stack.remove(pos))
                };
                if let Some((_, _, true)) = popped {
                    opaque_depth = opaque_depth.saturating_sub(1);
                }
                let p_idx = piece_of(end.saturating_sub(1));
                per_piece[p_idx] = per_piece[p_idx].combine(EmailStats::from_decoded(b" "));
                idx += 1;
                continue;
            }
            DraftEvent::Leaf {
                bounds,
                tag,
                flag,
                rule_or_depth,
                ..
            } if tag.as_delimiter().is_some_and(|(role, st)| {
                st == MarkState::Paired && (*flag == 1 || role == MarkRole::Close)
            }) && opaque_stack.last().is_some_and(|(r, mode, _)| {
                r.0 == *rule_or_depth && *mode == PostTextMode::OpaqueAfterInner
            }) =>
            {
                if let Some((_, _, ref mut was_opaque)) = opaque_stack.last_mut() {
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
            if let Some((pieces, decoded, next_idx)) =
                collect_post_text_run(store, table, holes, events, &temp_aux, idx)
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
                    table_opt: Some(ctx.table),
                    cursor: ctx
                        .text
                        .cursor_in_with_holes(Bounds::new(ctx.host.end, ctx.host.end), ctx.holes),
                    host_bounds: ctx.host,
                    open_bounds: None,
                    close_bounds: Bounds::new(ctx.host.end, ctx.host.end),
                    has_inner_link: false,
                    opaque_spans: &[],
                    opaque_from: ctx.host.end,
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
    uses_per_ord: &mut [Vec<DelimUse>],
    out: &mut Vec<DraftEvent>,
) {
    let ord_idx = ord as usize;
    let uses_opt = if ord_idx < uses_per_ord.len() && !uses_per_ord[ord_idx].is_empty() {
        Some(core::mem::take(&mut uses_per_ord[ord_idx]))
    } else {
        None
    };
    let Some(mut uses) = uses_opt else {
        emit_leftover_delim(bounds, token, out);
        return;
    };

    let mut closers: Vec<DelimUse> = uses.iter().copied().filter(|u| !u.is_open).collect();
    let mut openers: Vec<DelimUse> = uses.drain(..).filter(|u| u.is_open).collect();
    closers.sort_by_key(|u| u.pair_id);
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

fn plain_range_has_word_space(
    store: &TextStore,
    holes: HoleSlice<'_>,
    bounds: Bounds,
    prev_slash_at_start: bool,
) -> bool {
    plain_has_word_space_cur(
        store.cursor_in_with_holes(bounds, holes),
        bounds.end,
        prev_slash_at_start,
    )
}

#[derive(Clone, Debug)]
struct PostTextPiece {
    event_start: usize,
    event_end: usize,
    bounds: Bounds,
    decoded_start: usize,
    is_plain_data: bool,
}

fn reset_top_scope(tree: &SumTree<DelimEntry>) -> SumTree<DelimEntry> {
    if delim_stats(tree).has_word_barrier {
        one_word_break()
    } else {
        SumTree::default()
    }
}

/// Decodes post-Stage-B data and [`PostTextMode::DecodedInline`] runs outside opaque constructs,
/// computes [`EmailStats`], and dispatches active `Phase::PostText` [`super::probe::InlineHooks::scan_post_text`]
/// callbacks in topological order.
#[allow(clippy::cast_possible_truncation)]
fn resolve_post_text(
    store: &TextStore,
    table: &PhaseTable,
    holes: HoleSlice<'_>,
    events: &mut Vec<DraftEvent>,
    out_texts: &mut Vec<Box<str>>,
    attrs: &[Attributes],
) -> EmailStats {
    let temp_aux = TapeAux {
        states: Box::new([]),
        mates: Box::new([]),
        texts: out_texts.clone().into_boxed_slice(),
        attrs: attrs.to_vec().into_boxed_slice(),
    };

    let at_mask = ByteMask::of(b"@");
    let post_specs = table.rules_in(Phase::PostText);
    let features = table.features_mask();

    let mut stats = EmailStats {
        all_email_chars: true,
        ..EmailStats::default()
    };
    let mut out: Vec<DraftEvent> = Vec::with_capacity(events.len());
    let mut opaque_depth = 0usize;
    let mut opaque_stack: Vec<(RuleId, PostTextMode, bool)> = Vec::new();
    let mut hits: Vec<(RuleId, PostTextHit)> = Vec::new();
    let mut rule_hits: Vec<PostTextHit> = Vec::new();
    let mut idx = 0usize;

    while idx < events.len() {
        match &events[idx] {
            DraftEvent::Enter { state, .. } => {
                let mode = state_post_text_mode(table, *state);
                if mode != PostTextMode::DecodedInline {
                    let is_opaque = mode == PostTextMode::Opaque;
                    if is_opaque {
                        opaque_depth += 1;
                    }
                    opaque_stack.push((state.rule, mode, is_opaque));
                    stats = stats.combine(EmailStats::from_decoded(b" "));
                    out.push(events[idx].clone());
                    idx += 1;
                    continue;
                }
            }
            DraftEvent::Exit { rule, .. } if !is_decoded_inline_rule(table, *rule) => {
                let popped = if opaque_stack.last().is_some_and(|(r, _, _)| r == rule) {
                    opaque_stack.pop()
                } else {
                    opaque_stack
                        .iter()
                        .rposition(|(r, _, _)| r == rule)
                        .map(|pos| opaque_stack.remove(pos))
                };
                if let Some((_, _, true)) = popped {
                    opaque_depth = opaque_depth.saturating_sub(1);
                }
                stats = stats.combine(EmailStats::from_decoded(b" "));
                out.push(events[idx].clone());
                idx += 1;
                continue;
            }
            DraftEvent::Leaf {
                tag,
                flag,
                rule_or_depth,
                ..
            } if tag.as_delimiter().is_some_and(|(role, st)| {
                st == MarkState::Paired && (*flag == 1 || role == MarkRole::Close)
            }) && opaque_stack.last().is_some_and(|(r, mode, _)| {
                r.0 == *rule_or_depth && *mode == PostTextMode::OpaqueAfterInner
            }) =>
            {
                if let Some((_, _, ref mut was_opaque)) = opaque_stack.last_mut() {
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
                collect_post_text_run(store, table, holes, events, &temp_aux, idx)
            {
                let run_stats = EmailStats::from_decoded(&decoded);
                stats = stats.combine(run_stats);
                hits.clear();
                for spec in post_specs {
                    let Some(scan_fn) = spec.inline.and_then(|ih| ih.scan_post_text) else {
                        continue;
                    };
                    let can_match = if spec.starts == at_mask {
                        run_stats.has_at
                    } else {
                        decoded.iter().any(|&b| spec.starts.has(b))
                    };
                    if !can_match {
                        continue;
                    }
                    rule_hits.clear();
                    scan_fn(features, &decoded, &mut rule_hits);
                    for hit in rule_hits.drain(..) {
                        if hit.decoded_bounds.start < hit.decoded_bounds.end
                            && hit.decoded_bounds.end <= decoded.len()
                            && !hits.iter().any(|(_, prev)| {
                                hit.decoded_bounds.start < prev.decoded_bounds.end
                                    && prev.decoded_bounds.start < hit.decoded_bounds.end
                            })
                        {
                            hits.push((spec.id, hit));
                        }
                    }
                }
                if !hits.is_empty() {
                    hits.sort_by_key(|(_, h)| h.decoded_bounds.start);
                    splice_post_text_hits(
                        (store, holes),
                        events,
                        out_texts,
                        &pieces,
                        &decoded,
                        &hits,
                        &mut out,
                    );
                    idx = next_idx;
                    continue;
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

fn collect_post_text_run(
    store: &TextStore,
    table: &PhaseTable,
    holes: HoleSlice<'_>,
    events: &[DraftEvent],
    aux: &TapeAux,
    start_idx: usize,
) -> Option<(Vec<PostTextPiece>, Vec<u8>, usize)> {
    let doc_len = store.len_bytes();
    let mut read_cur: Option<RopeCursor<'_>> = None;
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
                    let cur = match read_cur {
                        Some(ref mut c) if bounds.start >= c.pos() => c,
                        _ => read_cur.insert(
                            store.cursor_in_with_holes(Bounds::new(bounds.start, doc_len), holes),
                        ),
                    };
                    cur.advance_to(bounds.start);
                    cur.read_into(*bounds, &mut decoded);
                    pieces.push(PostTextPiece {
                        event_start: idx,
                        event_end: idx + 1,
                        bounds: *bounds,
                        decoded_start: dec_at,
                        is_plain_data: true,
                    });
                } else {
                    if let Some(val) = aux.texts.get(*text_slot as usize) {
                        decoded.extend_from_slice(val.as_bytes());
                    }
                    pieces.push(PostTextPiece {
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
                if state_post_text_mode(table, *state) == PostTextMode::DecodedInline =>
            {
                let Some(decode_fn) = table
                    .spec_of(state.rule)
                    .and_then(|sp| sp.inline)
                    .and_then(|ih| ih.decode_for_post_text)
                else {
                    break;
                };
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
                decode_fn(store, aux, *state, bounds, &mut decoded);
                pieces.push(PostTextPiece {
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

#[allow(clippy::cast_possible_truncation)]
fn splice_post_text_hits(
    (store, holes): (&TextStore, HoleSlice<'_>),
    events: &[DraftEvent],
    out_texts: &mut Vec<Box<str>>,
    pieces: &[PostTextPiece],
    decoded: &[u8],
    hits: &[(RuleId, PostTextHit)],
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

    let map_rel = |bounds: Bounds, rel: usize| -> usize {
        let mut cur = store.cursor_in_with_holes(bounds, holes);
        cur.step(rel);
        cur.pos()
    };

    let mut cuts: Vec<(usize, bool, RuleId, u16, u32)> = Vec::with_capacity(hits.len() * 2);
    for (hit_rule, hit) in hits {
        let dec_start = hit.decoded_bounds.start;
        let dec_end = hit.decoded_bounds.end;
        let head = &pieces[owner_of[dec_start]];
        let tail = &pieces[owner_of[dec_end - 1]];
        let src_from = if head.is_plain_data {
            map_rel(head.bounds, dec_start - head.decoded_start)
        } else {
            head.bounds.start
        };
        let src_to = if tail.is_plain_data {
            map_rel(tail.bounds, dec_end - tail.decoded_start)
        } else {
            tail.bounds.end
        };
        let aux_slot = if let Some(ref text) = hit.aux_text {
            let slot = out_texts.len() as u32;
            out_texts.push(text.clone());
            slot
        } else {
            NONE_LINK
        };
        cuts.push((src_from, true, *hit_rule, hit.flag, aux_slot));
        cuts.push((src_to, false, *hit_rule, hit.flag, aux_slot));
    }

    let mut cut_idx = 0usize;
    let mut open_posts = 0usize;

    for piece in pieces {
        let mut cur_src = piece.bounds.start;
        while cut_idx < cuts.len() && cuts[cut_idx].0 <= piece.bounds.end {
            let (place, is_enter, hit_rule, hit_flag, aux_slot) = cuts[cut_idx];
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
                    let emit_tag = if open_posts > 0 { RecTag::CONTENT } else { tag };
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
                open_posts += 1;
                out.push(DraftEvent::Enter {
                    start: place,
                    state: ElemState {
                        rule: hit_rule,
                        flag: hit_flag,
                        word_a: 0,
                        word_b: 0,
                        aux: aux_slot,
                    },
                });
            } else {
                open_posts = open_posts.saturating_sub(1);
                out.push(DraftEvent::Exit {
                    end: place,
                    rule: hit_rule,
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
                    let emit_tag = if open_posts > 0 { RecTag::CONTENT } else { tag };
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
        let (place, is_enter, hit_rule, hit_flag, aux_slot) = cuts[cut_idx];
        if is_enter {
            out.push(DraftEvent::Enter {
                start: place,
                state: ElemState {
                    rule: hit_rule,
                    flag: hit_flag,
                    word_a: 0,
                    word_b: 0,
                    aux: aux_slot,
                },
            });
        } else {
            out.push(DraftEvent::Exit {
                end: place,
                rule: hit_rule,
            });
        }
        cut_idx += 1;
    }
}

const fn lex_item_bounds(item: &LexItem) -> Bounds {
    match item {
        LexItem::PlainText { bounds, .. }
        | LexItem::MarkerLeaf { bounds, .. }
        | LexItem::LineBreak { bounds, .. }
        | LexItem::Atom { bounds, .. }
        | LexItem::BracketOpen { bounds, .. }
        | LexItem::BracketClose { bounds, .. }
        | LexItem::DelimRun { bounds, .. } => *bounds,
    }
}
