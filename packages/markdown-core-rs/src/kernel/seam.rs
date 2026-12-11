//! Mode-exact seam-fusing closer monoids, coordinate-free stack-transfer
//! summaries, and multi-piece [`SliceAhead`] (`impl SpanOps`) (`L2`).
//!
//! Zero Markdown construct grammar lives here: every monoid summarizes pure
//! byte transitions or coordinate-free `BraEntry` / `DelimEntry` stack
//! transfers over [`SumTree`], and [`SliceAhead`] answers [`SpanOps`] queries
//! in `O(log P)` across arbitrary UTF-8 piece cuts.

use super::inline::{
    is_atext_byte, is_email_run_byte, scan_colon_email_in_store, ESC_MODE_ATTR_BRACE,
    ESC_MODE_FORMULA_ONE, ESC_MODE_FORMULA_PAREN, ESC_MODE_FORMULA_SQUARE, ESC_MODE_FORMULA_TWO,
    ESC_MODE_PAREN_CLOSE, ESC_MODE_QUOTE_DOUBLE, ESC_MODE_QUOTE_ONE, RAW_CLOSE_HTML_CDATA,
    RAW_CLOSE_HTML_COMMENT, RAW_CLOSE_HTML_PI, RAW_CLOSE_PERCENT,
};
use super::pair::{
    bra_label_at_top_depth, bra_stats, compose_bra_transfer, concat_delim, delim_stats,
    push_idempotent_word_break,
};
use super::probe::{
    BraEntry, BraFlow, BraState, DelimEntry, DelimFlow, DelimState, ElemState, EmailStats, Miss,
    OwnerId, SpanOps, UrlExtent,
};
use crate::ast::Bounds;
use crate::sum::{SumTree, TreeItem, TreeStats, View, Visit, Walk};
use crate::text::{CloserStats, RopeCursor, TextStore};
use crate::util::classes::{classes, LETTER, NUMBER, PUNCTUATION};
use crate::util::constant::RESOURCE_DESTINATION_BALANCE_MAX;
use crate::util::row::RowScan;
use std::collections::BTreeMap;
use std::sync::Arc;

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
    #[allow(clippy::cast_possible_truncation)]
    pub fn from_slice(bytes: &[u8]) -> (Self, Vec<(usize, usize)>) {
        if bytes.is_empty() {
            return (Self::VACANT, Vec::new());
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

    #[allow(clippy::cast_possible_truncation)]
    pub fn from_slice(bytes: &[u8]) -> Self {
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
        Self {
            len: bytes.len().min(u32::MAX as usize) as u32,
            lead,
            tail,
            found_mask: Self::mask_of_window(bytes),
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
        if bytes.is_empty() {
            return Self::default();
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
    #[allow(clippy::cast_possible_truncation)]
    pub fn from_slice(bytes: &[u8]) -> Self {
        if bytes.is_empty() {
            return Self::default();
        }
        let mut modes = [[0, 1, 2, 3]; 8];
        let mut m = 0usize;
        while m < 8 {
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
    #[allow(clippy::cast_possible_truncation)]
    pub fn from_slice(bytes: &[u8]) -> Self {
        if bytes.is_empty() {
            return Self::default();
        }
        let mut table = [0u8; DEST_STATES];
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
        let bytes = text.as_bytes();
        if bytes.is_empty() {
            return Self::default();
        }
        let all_spaces_tabs = bytes.iter().all(|&b| matches!(b, b' ' | b'\t'));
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

/// Associative Pandoc citation section summary over bracket-interior tokens.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CiteScan {
    pub is_non_vacant: bool,
    pub has_non_blank: bool,
    pub has_semi: bool,
    pub first_has_key: bool,
    pub mid_has_key: bool,
    pub last_has_key: bool,
}

impl CiteScan {
    pub const VACANT: Self = Self {
        is_non_vacant: false,
        has_non_blank: false,
        has_semi: false,
        first_has_key: false,
        mid_has_key: true,
        last_has_key: false,
    };

    pub const KEY_TOKEN: Self = Self {
        is_non_vacant: true,
        has_non_blank: true,
        has_semi: false,
        first_has_key: true,
        mid_has_key: true,
        last_has_key: true,
    };

    pub const SEMI_TOKEN: Self = Self {
        is_non_vacant: true,
        has_non_blank: true,
        has_semi: true,
        first_has_key: false,
        mid_has_key: true,
        last_has_key: false,
    };

    pub const INK_TOKEN: Self = Self {
        is_non_vacant: true,
        has_non_blank: true,
        has_semi: false,
        first_has_key: false,
        mid_has_key: true,
        last_has_key: false,
    };

    pub const BLANK_TOKEN: Self = Self {
        is_non_vacant: true,
        has_non_blank: false,
        has_semi: false,
        first_has_key: false,
        mid_has_key: true,
        last_has_key: false,
    };

    #[inline]
    pub const fn is_cite_group(&self) -> bool {
        self.first_has_key && self.mid_has_key && (!self.has_semi || self.last_has_key)
    }

    #[inline]
    pub const fn is_cite_tail(&self) -> bool {
        !self.has_semi || (self.mid_has_key && self.last_has_key)
    }
}

impl TreeStats for CiteScan {
    type Flow = ();

    fn combine(&self, right: &Self) -> Self {
        if !self.is_non_vacant {
            return *right;
        }
        if !right.is_non_vacant {
            return *self;
        }
        let seam_key = self.last_has_key || right.first_has_key;
        match (self.has_semi, right.has_semi) {
            (false, false) => Self {
                is_non_vacant: true,
                has_non_blank: self.has_non_blank || right.has_non_blank,
                has_semi: false,
                first_has_key: seam_key,
                mid_has_key: true,
                last_has_key: seam_key,
            },
            (false, true) => Self {
                is_non_vacant: true,
                has_non_blank: self.has_non_blank || right.has_non_blank,
                has_semi: true,
                first_has_key: seam_key,
                mid_has_key: right.mid_has_key,
                last_has_key: right.last_has_key,
            },
            (true, false) => Self {
                is_non_vacant: true,
                has_non_blank: self.has_non_blank || right.has_non_blank,
                has_semi: true,
                first_has_key: self.first_has_key,
                mid_has_key: self.mid_has_key,
                last_has_key: seam_key,
            },
            (true, true) => Self {
                is_non_vacant: true,
                has_non_blank: self.has_non_blank || right.has_non_blank,
                has_semi: true,
                first_has_key: self.first_has_key,
                mid_has_key: self.mid_has_key && seam_key && right.mid_has_key,
                last_has_key: right.last_has_key,
            },
        }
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

/// Coordinate-free Stage-A `(BraFlow, pushed_bras)` stack-transfer monoid.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BraTransfer {
    pub is_non_vacant: bool,
    pub flow: BraFlow,
    pub min_entry_bras: u32,
    pub max_entry_bras: u32,
    pub depth_labels: Vec<(u32, bool)>,
    pub pushed: SumTree<BraEntry>,
}

impl Default for BraTransfer {
    fn default() -> Self {
        Self {
            is_non_vacant: false,
            flow: BraFlow::default(),
            min_entry_bras: 0,
            max_entry_bras: u32::MAX,
            depth_labels: Vec::new(),
            pushed: SumTree::default(),
        }
    }
}

fn insert_depth_label(slots: &mut Vec<(u32, bool)>, depth: u32, want: bool) -> bool {
    let idx = slots.partition_point(|&(d, _)| d < depth);
    if let Some(&(d, prev)) = slots.get(idx) {
        if d == depth {
            return prev == want;
        }
    }
    slots.insert(idx, (depth, want));
    true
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
            return Some(below.clone());
        }
        compose_bra_transfer(below, self.flow.popped_bras, &self.pushed)
    }

    pub fn matches_stack(&self, entries: &SumTree<BraEntry>) -> bool {
        let n = bra_stats(entries).bra_count;
        if n < self.min_entry_bras || n > self.max_entry_bras {
            return false;
        }
        for &(depth, want_label) in &self.depth_labels {
            if bra_label_at_top_depth(entries, depth) != want_label {
                return false;
            }
        }
        true
    }

    pub fn record_ctx_probe(
        &mut self,
        cur_popped: u32,
        local_pushed: &SumTree<BraEntry>,
        cur_in_bra: bool,
        cur_in_label: bool,
    ) {
        let lp = bra_stats(local_pushed);
        if lp.bra_count > 0 {
            return;
        }
        if cur_in_bra {
            self.min_entry_bras = self.min_entry_bras.max(cur_popped.saturating_add(1));
        } else {
            self.max_entry_bras = self.max_entry_bras.min(cur_popped);
        }
        if !insert_depth_label(&mut self.depth_labels, cur_popped, cur_in_label) {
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
            let top_label = self.depth_labels.first().is_some_and(|&(d, w)| d == 0 && w);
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
            for &(d2, want_label) in &right.depth_labels {
                if d2 < c1 {
                    if bra_label_at_top_depth(&self.pushed, d2) != want_label {
                        label_conflict = true;
                        break;
                    }
                } else {
                    let d1 = p1 + (d2 - c1);
                    if !insert_depth_label(&mut depth_labels, d1, want_label) {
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

/// Returns the item index of the `(keep_delims + 1)`-th `Delim` in floor-free `tree`,
/// or `tree.count()` when `keep_delims >= delim_stats(tree).top_delim_count`.
pub fn delim_prefix_item_count(tree: &SumTree<DelimEntry>, keep_delims: u32) -> usize {
    let total = delim_stats(tree).top_delim_count;
    if keep_delims >= total {
        return tree.count();
    }
    tree.seek::<TopDelimCountView>(|v| v.0 > keep_delims)
        .map_or(tree.count(), |p| p.index)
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
    if delim_stats(&work_tree.suffix(place.index + 1)).has_word_barrier {
        kept = push_idempotent_word_break(&kept);
    }
    let tail = concat_delim(&kept, pushed_delims);
    Some(if let Some(ref floor_prefix) = prefix_with_floor {
        concat_delim(floor_prefix, &tail)
    } else {
        tail
    })
}

/// Coordinate-free Stage-B `(DelimFlow, pushed_delims)` stack-transfer monoid (floor-free scope slice).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DelimTransfer {
    pub is_non_vacant: bool,
    pub flow: DelimFlow,
    pub pushed: SumTree<DelimEntry>,
}

impl DelimTransfer {
    pub fn compose_on(&self, below: &SumTree<DelimEntry>) -> Option<SumTree<DelimEntry>> {
        if !self.is_non_vacant {
            return Some(below.clone());
        }
        compose_delim_transfer(below, self.flow.popped_delims, &self.pushed)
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
        let l_stats = delim_stats(&self.pushed);
        let c1 = l_stats.top_delim_count;
        let p2 = right.flow.popped_delims;
        let (popped_delims, pushed) = if p2 <= c1 {
            let merged =
                compose_delim_transfer(&self.pushed, p2, &right.pushed).unwrap_or_default();
            (self.flow.popped_delims, merged)
        } else {
            let base = if l_stats.has_word_barrier {
                let wb = push_idempotent_word_break(&SumTree::default());
                concat_delim(&wb, &right.pushed)
            } else {
                right.pushed.clone()
            };
            (self.flow.popped_delims + (p2 - c1), base)
        };
        let exposed_delim_close_mask = self.flow.exposed_delim_close_mask
            | if l_stats.has_floor {
                0
            } else {
                right.flow.exposed_delim_close_mask
            };
        let exposed_word_close_mask = self.flow.exposed_word_close_mask
            | if l_stats.has_floor || l_stats.has_word_barrier {
                0
            } else {
                right.flow.exposed_word_close_mask
            };
        Self {
            is_non_vacant: true,
            flow: DelimFlow {
                popped_delims,
                exposed_delim_close_mask,
                exposed_word_close_mask,
            },
            pushed,
        }
    }

    fn flow(&self, (): ()) {}
}

/// Per-piece item stored inside [`SliceAhead`]'s [`SumTree<SeamPiece>`].
#[derive(Clone, Debug)]
pub struct SeamPiece {
    pub owner: OwnerId,
    pub bounds: Bounds,
    pub ticks: TickRunStats,
    pub raw_close: RawUnescapedClose,
    pub autolink: AutolinkClose,
    pub esc_close: EscCloseStats,
    pub raw_dest: RawDestStats,
    pub url: UrlStats,
    pub closer: CloserStats,
    pub row: RowScan,
    pub email: EmailStats,
    pub bra: BraTransfer,
    pub delim: DelimTransfer,
}

/// Combined [`TreeStats`] summary for [`SeamPiece`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SeamStats {
    pub bytes: usize,
    pub pieces: usize,
    pub ticks: TickRunStats,
    pub raw_close: RawUnescapedClose,
    pub autolink: AutolinkClose,
    pub esc_close: EscCloseStats,
    pub raw_dest: RawDestStats,
    pub url: UrlStats,
    pub closer: CloserStats,
    pub email: EmailStats,
    pub bra: BraTransfer,
    pub delim: DelimTransfer,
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
            ticks: self.ticks.combine(&right.ticks),
            raw_close: self.raw_close.combine(&right.raw_close),
            autolink: self.autolink.combine(&right.autolink),
            esc_close: self.esc_close.combine(&right.esc_close),
            raw_dest: self.raw_dest.combine(&right.raw_dest),
            url: self.url.combine(&right.url),
            closer: self.closer.combine(right.closer),
            email: self.email.combine(right.email),
            bra: self.bra.combine(&right.bra),
            delim: self.delim.combine(&right.delim),
        }
    }

    fn flow(&self, (): ()) {}
}

impl TreeItem for SeamPiece {
    type Stats = SeamStats;

    fn stats(&self) -> SeamStats {
        SeamStats {
            bytes: self.bounds.end.saturating_sub(self.bounds.start),
            pieces: 1,
            ticks: self.ticks,
            raw_close: self.raw_close,
            autolink: self.autolink,
            esc_close: self.esc_close,
            raw_dest: self.raw_dest,
            url: self.url,
            closer: self.closer,
            email: self.email,
            bra: self.bra.clone(),
            delim: self.delim.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct SeamBytes(usize);

impl View<SeamStats> for SeamBytes {
    fn of(stats: &SeamStats, (): ()) -> Self {
        Self(stats.bytes)
    }

    fn then(&self, right: &Self) -> Self {
        Self(self.0 + right.0)
    }
}

/// Multi-piece [`SpanOps`] implementation over a persistent [`SumTree<SeamPiece>`] (`L2`).
///
/// Used in Stage 3 forced-cut tests (`tests/piece_seams.rs`) across arbitrary UTF-8
/// piece boundaries so every inline closer, raw link destination, GFM URL extent,
/// bracket stack transfer, attention stack transfer, and decoded email summary is
/// exercised through the exact associative monoids before Stage 4 `TileTree` cutover.
pub struct SliceAhead<'a> {
    store: &'a TextStore,
    holes: crate::text::HoleSlice<'a>,
    base: usize,
    tree: SumTree<SeamPiece>,
    wide_ticks: WideTickIndex,
    bra_bounds: BTreeMap<(OwnerId, u32), Bounds>,
}

impl<'a> SliceAhead<'a> {
    /// Builds [`SliceAhead`] over hole-free `store` partitioned by monotonic UTF-8 boundaries `cuts`.
    pub fn from_cuts(store: &'a TextStore, cuts: &[usize]) -> Self {
        Self::from_cuts_with_holes(store, cuts, crate::text::HoleSlice::NONE)
    }

    /// Builds [`SliceAhead`] over `store` partitioned by monotonic UTF-8 boundaries `cuts`
    /// (`cuts.len() >= 2`, `cuts[0] <= ... <= cuts[cuts.len() - 1]`) while skipping `holes`
    /// zero-copy via [`RopeCursor`].
    pub fn from_cuts_with_holes(
        store: &'a TextStore,
        cuts: &[usize],
        holes: crate::text::HoleSlice<'a>,
    ) -> Self {
        let base = cuts.first().copied().unwrap_or(0);
        let mut wide_ticks = WideTickIndex::default();
        let mut items: Vec<Arc<SeamPiece>> = Vec::with_capacity(cuts.len().saturating_sub(1));
        for (idx, pair) in cuts.windows(2).enumerate() {
            let bounds = Bounds::new(pair[0], pair[1]);
            let slice_s = store.cursor_in_with_holes(bounds, holes).slice_str(bounds);
            let bytes = slice_s.as_bytes();
            let (ticks, _) = TickRunStats::from_slice(bytes);
            let piece = SeamPiece {
                owner: OwnerId((idx + 1) as u64),
                bounds,
                ticks,
                raw_close: RawUnescapedClose::from_slice(bytes),
                autolink: AutolinkClose::from_slice(bytes),
                esc_close: EscCloseStats::from_slice(bytes),
                raw_dest: RawDestStats::from_slice(bytes),
                url: UrlStats::from_text(&slice_s),
                closer: CloserStats::from_bytes(bytes),
                row: store.row(bounds),
                email: EmailStats::from_decoded(bytes),
                bra: BraTransfer::default(),
                delim: DelimTransfer::default(),
            };
            items.push(Arc::new(piece));
        }
        // Index all wide backtick runs (`> 64`), including cross-seam runs, in document offsets.
        let end = cuts.last().copied().unwrap_or(base);
        let mut cur = store.cursor_in_with_holes(Bounds::new(base, end), holes);
        while !cur.at_end() {
            if cur.peek() == Some(b'`') {
                let run_start = cur.pos();
                while cur.peek() == Some(b'`') {
                    cur.step(1);
                }
                let run_end = cur.pos();
                if run_end.saturating_sub(run_start) > 64 {
                    wide_ticks.insert(run_end - run_start, Bounds::new(run_start, run_end));
                }
            } else {
                cur.step(1);
            }
        }
        Self {
            store,
            holes,
            base,
            tree: SumTree::from_items(&items),
            wide_ticks,
            bra_bounds: BTreeMap::new(),
        }
    }

    #[inline]
    fn cursor(&self, bounds: Bounds) -> RopeCursor<'a> {
        self.store.cursor_in_with_holes(bounds, self.holes)
    }

    fn prev_non_hole_steps(&self, floor: usize, from: usize, steps: usize) -> usize {
        let cur = self.cursor(Bounds::new(floor, from));
        let mut at = from;
        let mut rem = steps;
        while rem > 0 {
            let Some((prev, _)) = cur.prev_pos_before(floor, at) else {
                return floor;
            };
            at = prev;
            rem -= 1;
        }
        at
    }

    pub fn tree(&self) -> &SumTree<SeamPiece> {
        &self.tree
    }

    pub fn record_bra(&mut self, owner: OwnerId, local_ord: u32, bounds: Bounds) {
        self.bra_bounds.insert((owner, local_ord), bounds);
    }

    pub fn set_piece_transfers(
        &mut self,
        piece_index: usize,
        bra: Option<BraTransfer>,
        delim: Option<DelimTransfer>,
        email: Option<EmailStats>,
    ) {
        if piece_index >= self.tree.count() {
            return;
        }
        let Some(old) = self.tree.item(piece_index).cloned() else {
            return;
        };
        let mut updated = (*old).clone();
        if let Some(b) = bra {
            updated.bra = b;
        }
        if let Some(d) = delim {
            updated.delim = d;
        }
        if let Some(e) = email {
            updated.email = e;
        }
        let left = self.tree.prefix(piece_index);
        let mid = SumTree::from_items(&[Arc::new(updated)]);
        let right = self.tree.suffix(piece_index + 1);
        self.tree = left.concat(&mid).concat(&right);
    }

    fn piece_index_at(&self, offset: usize) -> Option<usize> {
        if self.tree.is_vacant() || offset < self.base {
            return None;
        }
        let rel = offset - self.base;
        let total = self.tree.stats().map_or(0, |s| s.bytes);
        if rel >= total {
            return None;
        }
        self.tree.seek::<SeamBytes>(|v| v.0 > rel).map(|p| p.index)
    }

    /// Queries the associative [`EmailStats`] enclosing word around `at` in `O(log P)`
    /// to test whether an `@` exists in the unbroken email-character word touching `at`.
    pub fn seam_word_has_at(&self, piece_index: usize) -> bool {
        let Some(piece) = self.tree.item(piece_index) else {
            return false;
        };
        if piece.email.has_at {
            return true;
        }
        if piece.email.lead_email_len > 0 && piece_index > 0 {
            let left_stats = self
                .tree
                .prefix(piece_index)
                .stats()
                .map(|s| s.email)
                .unwrap_or_default();
            if left_stats.tail_has_at {
                return true;
            }
        }
        if piece.email.tail_email_len > 0 && piece_index + 1 < self.tree.count() {
            let right_stats = self
                .tree
                .suffix(piece_index + 1)
                .stats()
                .map(|s| s.email)
                .unwrap_or_default();
            if right_stats.lead_has_at {
                return true;
            }
        }
        false
    }
}

impl SpanOps for SliceAhead<'_> {
    #[allow(clippy::cast_possible_truncation, clippy::too_many_lines)]
    fn find_tick_run(&self, from: usize, open_ticks: usize, host_end: usize) -> Option<Bounds> {
        if open_ticks == 0 || from >= host_end {
            return None;
        }

        // 0. If `from` itself sits on a backtick, measure that single leading run first so
        //    `from_pos` afterward is guaranteed either `>= host_end` or at a non-backtick.
        let mut lead_cur = self.cursor(Bounds::new(from, host_end));
        let mut from_pos = lead_cur.pos();
        if from_pos >= host_end {
            return None;
        }
        if lead_cur.peek() == Some(b'`') {
            let lead_start = lead_cur.pos();
            while lead_cur.peek() == Some(b'`') {
                lead_cur.step(1);
            }
            let lead_end = lead_cur.pos();
            if lead_end - lead_start == open_ticks {
                return Some(Bounds::new(lead_start, lead_end));
            }
            from_pos = lead_end;
            if from_pos >= host_end {
                return None;
            }
        }

        // 1. Exact `O(log B)` path for wide backtick runs (`> 64`).
        if open_ticks > 64 {
            let hcur = self.cursor(Bounds::new(from_pos, host_end));
            if let Some(cand) = self.wide_ticks.find_in(from_pos, open_ticks, host_end) {
                let before_ok = hcur
                    .prev_pos_before(from_pos, cand.start)
                    .is_none_or(|(_, b)| b != b'`');
                let after_ok = cand.end >= host_end
                    || self.cursor(Bounds::new(cand.end, host_end)).peek() != Some(b'`');
                if before_ok && after_ok {
                    return Some(cand);
                }
            }
            // Check whether `host_end` truncates a wider run at the right border to exact `open_ticks`.
            if host_end - from_pos >= open_ticks {
                let cand_start = self.prev_non_hole_steps(from_pos, host_end, open_ticks);
                let mut tc = self.cursor(Bounds::new(cand_start, host_end));
                if hcur
                    .prev_pos_before(from_pos, cand_start)
                    .is_none_or(|(_, b)| b != b'`')
                    && tc.peek() == Some(b'`')
                {
                    let mut count = 0usize;
                    while tc.peek() == Some(b'`') {
                        tc.step(1);
                        count += 1;
                    }
                    if tc.pos() == host_end && count == open_ticks {
                        return Some(Bounds::new(cand_start, host_end));
                    }
                }
            }
            return None;
        }

        // 2. Partial start piece `[from_pos .. first_end)`.
        let start_idx = self.piece_index_at(from_pos)?;
        let first_piece = self.tree.item(start_idx)?;
        let first_end = first_piece.bounds.end.min(host_end);

        let mut cur = self.cursor(Bounds::new(from_pos, first_end));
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

        // 3. Subtree-pruning `SumTree` walk across full middle pieces `(start_idx + 1)..end_idx`.
        let next_piece_idx = start_idx + 1;
        let end_idx = self
            .piece_index_at(host_end.saturating_sub(1))
            .unwrap_or(self.tree.count());
        let mut held_left = TickRunStats {
            is_non_vacant: true,
            all_ticks: false,
            lead_ticks: 0,
            tail_ticks: held_ticks as u32,
            inner_small: 0,
            inner_max_wide: 0,
        };
        let tail_lead = self.tree.item(end_idx).map_or(0, |tp| {
            let lim = tp.bounds.end.min(host_end);
            let mut tc = self.cursor(Bounds::new(tp.bounds.start, lim));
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
            let mid_tree = self.tree.slice_range(next_piece_idx, end_idx);
            if let Some(mid_stats) = mid_tree.stats() {
                let sealed = held_left.combine(&mid_stats.ticks).combine(&right_wall);
                if sealed.has_inner_len(open_ticks) {
                    let mut cand_piece_start: Option<usize> = None;
                    mid_tree.walk(0, &mut |visit| match visit {
                        Visit::Tree { stats, first, .. } => {
                            let after_lead = mid_tree
                                .suffix(first + stats.pieces)
                                .stats()
                                .map_or(TickRunStats::VACANT, |s| s.ticks)
                                .combine(&right_wall)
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
                                .combine(&stats.ticks)
                                .combine(&sub_rw)
                                .has_inner_len(open_ticks)
                            {
                                Walk::Open
                            } else {
                                held_left = held_left.combine(&stats.ticks);
                                Walk::Pass
                            }
                        }
                        Visit::Item { item, index, .. } => {
                            let after_lead = mid_tree
                                .suffix(index + 1)
                                .stats()
                                .map_or(TickRunStats::VACANT, |s| s.ticks)
                                .combine(&right_wall)
                                .lead_ticks;
                            let item_rw = TickRunStats {
                                is_non_vacant: true,
                                all_ticks: false,
                                lead_ticks: after_lead,
                                tail_ticks: 0,
                                inner_small: 0,
                                inner_max_wide: 0,
                            };
                            if held_left
                                .combine(&item.ticks)
                                .combine(&item_rw)
                                .has_inner_len(open_ticks)
                            {
                                cand_piece_start = Some(self.prev_non_hole_steps(
                                    from_pos,
                                    item.bounds.start,
                                    held_left.tail_ticks as usize,
                                ));
                                Walk::Stop
                            } else {
                                held_left = held_left.combine(&item.ticks);
                                Walk::Pass
                            }
                        }
                    });
                    if let Some(scan_from) = cand_piece_start {
                        let mut sc = self.cursor(Bounds::new(scan_from, host_end));
                        while !sc.at_end() {
                            if sc.peek() == Some(b'`') {
                                let s = sc.pos();
                                let mut count = 0usize;
                                while sc.peek() == Some(b'`') {
                                    sc.step(1);
                                    count += 1;
                                }
                                if count == open_ticks {
                                    return Some(Bounds::new(s, sc.pos()));
                                }
                            } else {
                                sc.step(1);
                            }
                        }
                    }
                } else {
                    held_left = held_left.combine(&mid_stats.ticks);
                }
            }
        }

        // 4. Partial tail piece `end_idx` (fusing any trailing `held_left.tail_ticks`).
        if next_piece_idx <= end_idx {
            if let Some(tp) = self.tree.item(end_idx) {
                if tp.bounds.start < host_end {
                    let back_start = self.prev_non_hole_steps(
                        from_pos,
                        tp.bounds.start,
                        held_left.tail_ticks as usize,
                    );
                    let mut tc = self.cursor(Bounds::new(back_start, host_end));
                    while !tc.at_end() {
                        if tc.peek() == Some(b'`') {
                            let s = tc.pos();
                            let mut count = 0usize;
                            while tc.peek() == Some(b'`') {
                                tc.step(1);
                                count += 1;
                            }
                            if count == open_ticks {
                                return Some(Bounds::new(s, tc.pos()));
                            }
                        } else {
                            tc.step(1);
                        }
                    }
                }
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
        if from + pat.len() > host_end {
            return None;
        }
        let bit = 1u8 << kind;
        let start_idx = self.piece_index_at(from)?;
        let end_idx = self.piece_index_at(host_end - 1)?;

        // Fast `O(log P)` reject across `start_idx..=end_idx`.
        let range_mask = self
            .tree
            .slice_range(start_idx, end_idx + 1)
            .stats()
            .map_or(0, |s| s.raw_close.found_mask);
        if (range_mask & bit) == 0 {
            return None;
        }

        // 1. Check partial starting piece `[from .. first_end)` directly so any match before `from`
        //    in `start_idx` never taints `left_tail.found_mask`!
        let first_piece = self.tree.item(start_idx)?;
        let first_end = first_piece.bounds.end.min(host_end);
        let mut first_cur = self.cursor(Bounds::new(from, first_end));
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

        // Seed `left_tail` with at most the last 2 non-hole bytes of `[from .. first_end)` (`found_mask == 0`).
        let hcur = self.cursor(Bounds::new(from, first_end));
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

        let sub = self.tree.slice_range(start_idx + 1, end_idx + 1);
        let rem_total = sub
            .stats()
            .map_or(left_tail, |s| left_tail.combine(&s.raw_close));
        if (rem_total.found_mask & bit) == 0 {
            return None;
        }

        // 2. Descend `SumTree` in `O(log P)` carrying the clean 2-byte left seam tail!
        let mut hit_bounds: Option<Bounds> = None;
        sub.walk(0, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                let fused = left_tail.combine(&stats.raw_close);
                if (fused.found_mask & bit) != 0 {
                    Walk::Open
                } else {
                    left_tail = fused;
                    Walk::Pass
                }
            }
            Visit::Item { item, .. } => {
                let fused = left_tail.combine(&item.raw_close);
                if (fused.found_mask & bit) != 0 {
                    let win_start = self.prev_non_hole_steps(from, item.bounds.start, 2);
                    let win_end = item.bounds.end.min(host_end);
                    let mut cur = self.cursor(Bounds::new(win_start, win_end));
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
                    return Walk::Stop;
                }
                left_tail = fused;
                Walk::Pass
            }
        });
        hit_bounds
    }

    fn find_autolink_stop(&self, from: usize, host_end: usize) -> Option<(usize, u8)> {
        if from >= host_end {
            return None;
        }
        let start_idx = self.piece_index_at(from)?;
        let end_idx = self.piece_index_at(host_end - 1)?;
        let sub = self.tree.slice_range(start_idx, end_idx + 1);
        if sub.stats().is_none_or(|s| s.autolink.first_stop == 0) {
            return None;
        }
        let mut found: Option<(usize, u8)> = None;
        sub.walk(0, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if stats.autolink.first_stop != 0 {
                    Walk::Open
                } else {
                    Walk::Pass
                }
            }
            Visit::Item { item, .. } => {
                if item.autolink.first_stop != 0 {
                    let s = item.bounds.start.max(from);
                    let e = item.bounds.end.min(host_end);
                    let mut cur = self.cursor(Bounds::new(s, e));
                    while let Some(b) = cur.peek() {
                        if b == b'>' || b == b'<' || b == b' ' || b <= 0x1F || b == 0x7F {
                            found = Some((cur.pos(), b));
                            return Walk::Stop;
                        }
                        cur.step(1);
                    }
                }
                Walk::Pass
            }
        });
        found
    }

    fn find_esc_close(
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
        let start_idx = self.piece_index_at(from)?;
        let end_idx = self.piece_index_at(host_end - 1)?;

        let mut state: u8 = u8::from(entry_escaped);
        let first_piece = self.tree.item(start_idx)?;
        let first_end = first_piece.bounds.end.min(host_end);

        // Step partial starting piece `[from .. first_end)`.
        if from > first_piece.bounds.start || first_end == host_end {
            let mut cur = self.cursor(Bounds::new(from, first_end));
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

        let walk_from = if from > first_piece.bounds.start {
            start_idx + 1
        } else {
            start_idx
        };
        if walk_from > end_idx {
            return None;
        }

        // Walk `SumTree` across `walk_from..=end_idx` skipping whole subtrees in `O(log P)` via `EscCloseStats`!
        let sub = self.tree.slice_range(walk_from, end_idx + 1);
        let mut hit: Option<Option<Bounds>> = None;
        sub.walk(0, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if (state as usize) >= 4 {
                    return Walk::Stop;
                }
                let next = stats.esc_close.modes[m][state as usize];
                if next < 4 {
                    state = next;
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item { item, .. } => {
                let lim = item.bounds.end.min(host_end);
                if lim == item.bounds.end && (state as usize) < 4 {
                    let next = item.esc_close.modes[m][state as usize];
                    if next < 4 {
                        state = next;
                        return Walk::Pass;
                    }
                }
                let mut cur = self.cursor(Bounds::new(item.bounds.start, lim));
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
                Walk::Pass
            }
        });
        hit.flatten()
    }

    #[allow(clippy::cast_possible_truncation)]
    fn find_raw_dest_stop(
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
        let start_idx = self.piece_index_at(from).unwrap_or(0);
        let end_idx = self.piece_index_at(host_end - 1).unwrap_or(start_idx);

        let Some(first_piece) = self.tree.item(start_idx) else {
            return Ok(from);
        };
        let first_end = first_piece.bounds.end.min(host_end);
        if from > first_piece.bounds.start || first_end == host_end {
            let mut cur = self.cursor(Bounds::new(from, first_end));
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

        let walk_from = if from > first_piece.bounds.start {
            start_idx + 1
        } else {
            start_idx
        };
        if walk_from <= end_idx && walk_from < self.tree.count() {
            let sub = self
                .tree
                .slice_range(walk_from, end_idx.min(self.tree.count() - 1) + 1);
            let mut outcome: Option<Result<usize, Miss>> = None;
            sub.walk(0, &mut |visit| match visit {
                Visit::Tree { stats, .. } => {
                    if (state as usize) >= DEST_STATES {
                        return Walk::Stop;
                    }
                    let next = stats.raw_dest.table[state as usize];
                    if (next as usize) < DEST_STATES {
                        state = next;
                        Walk::Pass
                    } else {
                        Walk::Open
                    }
                }
                Visit::Item { item, .. } => {
                    let lim = item.bounds.end.min(host_end);
                    if lim == item.bounds.end && (state as usize) < DEST_STATES {
                        let next = item.raw_dest.table[state as usize];
                        if (next as usize) < DEST_STATES {
                            state = next;
                            return Walk::Pass;
                        }
                    }
                    let mut cur = self.cursor(Bounds::new(item.bounds.start, lim));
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

    #[allow(clippy::too_many_lines)]
    fn find_url_extent(&self, from: usize, stop_on_ket: bool, host_end: usize) -> UrlExtent {
        if from >= host_end {
            return UrlExtent {
                end: from,
                read_to: host_end,
                valid: false,
                hit_ket: false,
            };
        }
        let mut cur = self.cursor(Bounds::new(from, host_end));
        let short = !(cur.left() >= 4
            && matches!(cur.peek(), Some(b'w' | b'W'))
            && matches!(cur.peek_rel(1), Some(b'w' | b'W'))
            && matches!(cur.peek_rel(2), Some(b'w' | b'W'))
            && cur.peek_rel(3) == Some(b'.'));

        // 0. `WwwPrefixAfter`: skip spaces/tabs across `SumTree` via `UrlStats.all_spaces_tabs`!
        if !short {
            let mut wcur = cur;
            wcur.step(4);
            let mut wp = wcur.pos();
            if let Some(w_idx) = self.piece_index_at(wp) {
                let fp = self.tree.item(w_idx).expect("piece");
                let fp_lim = fp.bounds.end.min(host_end);
                let mut fcur = self.cursor(Bounds::new(wp, fp_lim));
                while matches!(fcur.peek(), Some(b' ' | b'\t')) {
                    fcur.step(1);
                }
                wp = fcur.pos();
                if wp == fp_lim && wp < host_end {
                    let end_idx = self.piece_index_at(host_end - 1).unwrap_or(w_idx);
                    if w_idx < end_idx {
                        let sub = self.tree.slice_range(w_idx + 1, end_idx + 1);
                        sub.walk(0, &mut |visit| match visit {
                            Visit::Tree { stats, .. } => {
                                if stats.url.all_spaces_tabs && wp + stats.bytes <= host_end {
                                    wp += stats.bytes;
                                    Walk::Pass
                                } else {
                                    Walk::Open
                                }
                            }
                            Visit::Item { item, .. } => {
                                let lim = item.bounds.end.min(host_end);
                                let mut ic = self.cursor(Bounds::new(item.bounds.start, lim));
                                while matches!(ic.peek(), Some(b' ' | b'\t')) {
                                    ic.step(1);
                                }
                                wp = ic.pos();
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

        // 1. Domain scan skipping full `all_domain` subtrees via `UrlStats.trans[esc]` in `O(log P)`!
        let first_w = url_cursor_host_width(&cur);
        if first_w == 0 {
            return UrlExtent {
                end: from,
                read_to: (from + 1).min(host_end),
                valid: false,
                hit_ket: false,
            };
        }
        cur.step(first_w);
        let mut dom_dots = 0u32;
        let mut penult_under = false;
        let mut last_under = false;
        let mut dom_slash = false;
        let after_first = cur.pos();

        if after_first < host_end {
            let s_idx = self.piece_index_at(after_first).unwrap_or(0);
            let e_idx = self.piece_index_at(host_end - 1).unwrap_or(s_idx);
            let fp = self.tree.item(s_idx).expect("piece");
            let fp_end = fp.bounds.end.min(host_end);
            let mut dcur = self.cursor(Bounds::new(after_first, fp_end));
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
                let sub = self.tree.slice_range(s_idx + 1, e_idx + 1);
                sub.walk(0, &mut |visit| match visit {
                    Visit::Tree { stats, .. } => {
                        let tr = stats.url.trans[usize::from(dom_slash)];
                        if tr.all_domain && domain_pos + stats.bytes < host_end {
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
                            domain_pos += stats.bytes;
                            Walk::Pass
                        } else {
                            Walk::Open
                        }
                    }
                    Visit::Item { item, .. } => {
                        let lim = item.bounds.end.min(host_end);
                        let tr = item.url.trans[usize::from(dom_slash)];
                        if tr.all_domain && lim == item.bounds.end && lim < host_end {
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
                            return Walk::Pass;
                        }
                        let mut ic = self.cursor(Bounds::new(item.bounds.start, lim));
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
                        if lim >= host_end {
                            Walk::Stop
                        } else {
                            Walk::Pass
                        }
                    }
                });
            }
            cur.advance_to(domain_pos);
        }
        // Trailing lone `\` at `host_end` was not followed by a byte, so step back 1 byte!
        let mut domain_stop = cur.pos();
        if dom_slash && domain_stop > from {
            domain_stop = self.prev_non_hole_steps(from, domain_stop, 1);
        }
        if last_under || penult_under || (!short && dom_dots == 0) {
            return UrlExtent {
                end: from,
                read_to: (domain_stop + 1).min(host_end),
                valid: false,
                hit_ket: self.cursor(Bounds::new(domain_stop, host_end)).peek() == Some(b']'),
            };
        }

        // 2. Extent scan from `from` through `domain_stop` to `raw_end`, skipping whole subtrees
        //    past `domain_stop` via `UrlStats.trans[esc]` while accumulating `(paren_open, paren_close)`!
        let mut hit_ket = false;
        let mut open_parens = 0u32;
        let mut close_parens = 0u32;
        let mut raw_end = from;
        let s0 = self.piece_index_at(from).unwrap_or(0);
        let e0 = self.piece_index_at(host_end - 1).unwrap_or(s0);
        let mut path_slash = false;
        let sub_all = self.tree.slice_range(s0, e0 + 1);
        sub_all.walk(0, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                let esc = usize::from(path_slash && stats.url.lead_punct_not_lt);
                let tr = stats.url.trans[esc];
                let can_skip = raw_end >= domain_stop
                    && !tr.has_ws_or_lt
                    && !(stop_on_ket && tr.has_unesc_ket)
                    && raw_end + stats.bytes < host_end;
                if can_skip {
                    hit_ket = hit_ket || tr.has_unesc_ket;
                    open_parens += tr.paren_open;
                    close_parens += tr.paren_close;
                    path_slash = tr.path_exit_slash;
                    raw_end += stats.bytes;
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item { item, .. } => {
                let p_start = item.bounds.start.max(from);
                let p_lim = item.bounds.end.min(host_end);
                if p_start == item.bounds.start
                    && p_lim == item.bounds.end
                    && raw_end >= domain_stop
                    && p_lim < host_end
                {
                    let esc = usize::from(path_slash && item.url.lead_punct_not_lt);
                    let tr = item.url.trans[esc];
                    if !(tr.has_ws_or_lt || (stop_on_ket && tr.has_unesc_ket)) {
                        hit_ket = hit_ket || tr.has_unesc_ket;
                        open_parens += tr.paren_open;
                        close_parens += tr.paren_close;
                        path_slash = tr.path_exit_slash;
                        raw_end = p_lim;
                        return Walk::Pass;
                    }
                }
                let mut pc = self.cursor(Bounds::new(p_start, p_lim));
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
                if p_lim >= host_end {
                    Walk::Stop
                } else {
                    Walk::Pass
                }
            }
        });

        // 3. Peel trailing `autolink_delim` using accumulated `(open_parens, close_parens)`!
        let read_to = (raw_end + 1).min(host_end);
        let hcur = self.cursor(Bounds::new(from, raw_end));
        let mut end = raw_end;
        while let Some((prev_pos, prev_b)) = hcur.prev_pos_before(from, end) {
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
                    while let Some((ap, ab)) = hcur.prev_pos_before(from, at) {
                        if ab.is_ascii_alphabetic() {
                            at = ap;
                        } else {
                            break;
                        }
                    }
                    if at < prev_pos {
                        if let Some((amp_pos, b'&')) = hcur.prev_pos_before(from, at) {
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

    fn scan_colon_email(&self, after_colon: usize, limit: usize) -> (bool, usize) {
        scan_colon_email_in_store(self.store, self.holes, after_colon, limit)
    }

    fn bra_open_bounds(&self, piece_owner: OwnerId, local_ord: u32) -> Option<Bounds> {
        self.bra_bounds.get(&(piece_owner, local_ord)).copied()
    }

    fn load_bra_state(&self, host: Bounds) -> (usize, BraState) {
        let Some(idx) = self.piece_index_at(host.start) else {
            return (host.start, BraState::default());
        };
        if idx == 0 {
            return (host.start, BraState::default());
        }
        let prefix = self.tree.prefix(idx);
        let entries = prefix
            .stats()
            .and_then(|s| s.bra.compose_on(&SumTree::default()))
            .unwrap_or_default();
        let start = self
            .tree
            .item(idx)
            .map_or(host.start, |p| p.bounds.start.max(host.start));
        (
            start,
            BraState {
                lex_mode: 0,
                entries,
            },
        )
    }

    fn step_kept_bra_subtree(
        &self,
        at: usize,
        host_end: usize,
        state: &mut BraState,
    ) -> Option<usize> {
        if state.lex_mode != 0 || at >= host_end {
            return None;
        }
        let idx = self.piece_index_at(at)?;
        let piece = self.tree.item(idx)?;
        if piece.bounds.start != at || piece.bounds.end > host_end || !piece.bra.is_non_vacant {
            return None;
        }
        let end_idx = self.piece_index_at(host_end - 1)?;
        let sub = self.tree.slice_range(idx, end_idx + 1);
        let mut cur_pos = at;
        sub.walk(0, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                let bt = &stats.bra;
                let bf = bt.flow;
                let n = bra_stats(&state.entries).bra_count;
                let ctx_ok = bt.matches_stack(&state.entries);
                let kets_ok = !(bf.has_unmatched_ket_past_popped && n > bf.popped_bras);
                if bt.is_non_vacant
                    && bf.text_entry_and_exit
                    && ctx_ok
                    && kets_ok
                    && bf.popped_bras <= n
                    && cur_pos + stats.bytes <= host_end
                {
                    if let Some(next_entries) = bt.compose_on(&state.entries) {
                        state.entries = next_entries;
                        cur_pos += stats.bytes;
                        return Walk::Pass;
                    }
                }
                Walk::Open
            }
            Visit::Item { item, .. } => {
                let bt = &item.bra;
                let bf = bt.flow;
                let n = bra_stats(&state.entries).bra_count;
                let ctx_ok = bt.matches_stack(&state.entries);
                let kets_ok = !(bf.has_unmatched_ket_past_popped && n > bf.popped_bras);
                if bt.is_non_vacant
                    && item.bounds.start == cur_pos
                    && item.bounds.end <= host_end
                    && bf.text_entry_and_exit
                    && ctx_ok
                    && kets_ok
                    && bf.popped_bras <= n
                {
                    if let Some(next_entries) = bt.compose_on(&state.entries) {
                        state.entries = next_entries;
                        cur_pos = item.bounds.end;
                        return Walk::Pass;
                    }
                }
                Walk::Stop
            }
        });
        (cur_pos > at).then_some(cur_pos)
    }

    fn load_delim_state(&self, host: Bounds, from: usize) -> DelimState {
        let start = from.max(host.start);
        let Some(idx) = self.piece_index_at(start) else {
            return DelimState::default();
        };
        if idx == 0 {
            return DelimState::default();
        }
        let prefix = self.tree.prefix(idx);
        let entries = prefix
            .stats()
            .and_then(|s| s.delim.compose_on(&SumTree::default()))
            .unwrap_or_default();
        DelimState { entries }
    }

    fn step_kept_delim_subtree(
        &self,
        at: usize,
        host_end: usize,
        state: &mut DelimState,
    ) -> Option<usize> {
        if at >= host_end {
            return None;
        }
        let idx = self.piece_index_at(at)?;
        let piece = self.tree.item(idx)?;
        if piece.bounds.start != at || piece.bounds.end > host_end || !piece.delim.is_non_vacant {
            return None;
        }
        let end_idx = self.piece_index_at(host_end - 1)?;
        let sub = self.tree.slice_range(idx, end_idx + 1);
        let mut cur_pos = at;
        sub.walk(0, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                let df = stats.delim.flow;
                let below = delim_stats(&state.entries);
                let no_exposed_pair = (below.top_open_mask & df.exposed_delim_close_mask) == 0
                    && (below.top_word_open_mask & df.exposed_word_close_mask) == 0;
                if stats.delim.is_non_vacant
                    && no_exposed_pair
                    && df.popped_delims <= below.top_delim_count
                    && cur_pos + stats.bytes <= host_end
                {
                    if let Some(next_entries) = stats.delim.compose_on(&state.entries) {
                        state.entries = next_entries;
                        cur_pos += stats.bytes;
                        return Walk::Pass;
                    }
                }
                Walk::Open
            }
            Visit::Item { item, .. } => {
                let df = item.delim.flow;
                let below = delim_stats(&state.entries);
                let no_exposed_pair = (below.top_open_mask & df.exposed_delim_close_mask) == 0
                    && (below.top_word_open_mask & df.exposed_word_close_mask) == 0;
                if item.delim.is_non_vacant
                    && item.bounds.start == cur_pos
                    && item.bounds.end <= host_end
                    && no_exposed_pair
                    && df.popped_delims <= below.top_delim_count
                {
                    if let Some(next_entries) = item.delim.compose_on(&state.entries) {
                        state.entries = next_entries;
                        cur_pos = item.bounds.end;
                        return Walk::Pass;
                    }
                }
                Walk::Stop
            }
        });
        (cur_pos > at).then_some(cur_pos)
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

/// Checks whether a scalar is a Pandoc citation key character (`_` or Unicode `LETTER | NUMBER`).
#[inline]
pub fn is_cite_key_scalar(ch: char) -> bool {
    ch == '_' || (classes(ch) & (LETTER | NUMBER)) != 0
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
