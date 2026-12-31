//! Shared `L1` lexical part scanners over [`RopeCursor`]: tab-aware virtual
//! columns, attributes, directive headers, link labels/destinations/titles,
//! HTML open/close tags, and autolink classification.
//!
//! Pure `L1` utilities shared across multiple syntax elements: reaches only
//! `L0` (`ast`, `contract`) and `L1` (`text`, `util`).

use crate::ast::{Attributes, Bounds, Record};
use crate::contract::{MarkRole, MarkState, Miss};
use crate::sum::Walk;
use crate::text::{CloserMask, RopeCursor, TextStore};
use crate::util::character_reference::decode_at;
use crate::util::constant::{
    AUTOLINK_DOMAIN_SIZE_MAX, AUTOLINK_SCHEME_SIZE_MAX, LINK_REFERENCE_SIZE_MAX,
    RESOURCE_DESTINATION_BALANCE_MAX, TAB_SIZE,
};

/// Tab-stop-aware cursor position on a single line, tracking `0..=3` virtual
/// spaces left over when a container prefix consumes part of a `\t` byte.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LinePos {
    pub pos: usize,
    pub col: usize,
    pub virt_spaces: u8,
}

impl LinePos {
    pub const fn new(pos: usize, col: usize, virt_spaces: u8) -> Self {
        Self {
            pos,
            col,
            virt_spaces,
        }
    }
}

/// Scans leading spaces and tabs from `start` on `line`, returning
/// `(indent_cols, first_non_blank_line_pos)`.
pub fn scan_indent_at(store: &TextStore, line_end: usize, start: LinePos) -> (usize, LinePos) {
    let mut cols = start.virt_spaces as usize;
    let mut col = start.col + cols;
    let mut cur = store.cursor_in(Bounds::new(start.pos, line_end));
    while let Some(byte) = cur.peek() {
        if byte == b' ' {
            cols += 1;
            col += 1;
            cur.step(1);
        } else if byte == b'\t' {
            let step = TAB_SIZE - ((col - 1) % TAB_SIZE);
            cols += step;
            col += step;
            cur.step(1);
        } else {
            break;
        }
    }
    (cols, LinePos::new(cur.pos(), col, 0))
}

/// Consumes between `min_cols` and `max_cols` columns of `' '` / `'\t'` (plus
/// any incoming `start.virt_spaces`), splitting a `\t` cleanly into remaining
/// `virt_spaces` when `max_cols` stops mid-tab.
#[allow(clippy::cast_possible_truncation)]
pub fn consume_indent_cols(
    store: &TextStore,
    line_end: usize,
    start: LinePos,
    min_cols: usize,
    max_cols: usize,
) -> Option<(usize, LinePos)> {
    let mut taken = 0usize;
    let mut col = start.col;
    let mut rem_virt = start.virt_spaces as usize;

    if rem_virt > 0 {
        let use_virt = rem_virt.min(max_cols);
        taken += use_virt;
        col += use_virt;
        rem_virt -= use_virt;
        if taken == max_cols || rem_virt > 0 {
            return (taken >= min_cols)
                .then_some((taken, LinePos::new(start.pos, col, rem_virt as u8)));
        }
    }

    let mut cur = store.cursor_in(Bounds::new(start.pos, line_end));
    while taken < max_cols {
        match cur.peek() {
            Some(b' ') => {
                taken += 1;
                col += 1;
                cur.step(1);
            }
            Some(b'\t') => {
                let width = TAB_SIZE - ((col - 1) % TAB_SIZE);
                let need = max_cols - taken;
                cur.step(1);
                if width <= need {
                    taken += width;
                    col += width;
                } else {
                    taken += need;
                    col += need;
                    let leftover = (width - need) as u8;
                    return (taken >= min_cols)
                        .then_some((taken, LinePos::new(cur.pos(), col, leftover)));
                }
            }
            _ => break,
        }
    }
    (taken >= min_cols).then_some((taken, LinePos::new(cur.pos(), col, 0)))
}

/// Checks whether `[from, line_end)` holds zero non-whitespace bytes.
pub fn is_blank_range(store: &TextStore, from: usize, line_end: usize) -> bool {
    if from >= line_end {
        return true;
    }
    let mut cur = store.cursor_in(Bounds::new(from, line_end));
    while let Some(byte) = cur.peek() {
        if !matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
            return false;
        }
        cur.step(1);
    }
    true
}

/// Strips trailing `\n`, `\r\n`, or `\r` from `bounds`.
pub fn strip_line_end(store: &TextStore, bounds: Bounds) -> usize {
    let mut end = bounds.end;
    if end > bounds.start && store.byte_at(end - 1) == Some(b'\n') {
        end -= 1;
        if end > bounds.start && store.byte_at(end - 1) == Some(b'\r') {
            end -= 1;
        }
    } else if end > bounds.start && store.byte_at(end - 1) == Some(b'\r') {
        end -= 1;
    }
    end
}

/// Advances past `' '` and `'\t'` inside `[at, end)` starting at `at`.
pub fn skip_spaces_tabs(store: &TextStore, mut at: usize, end: usize) -> usize {
    if at >= end {
        return end;
    }
    let mut cur = store.cursor_in(Bounds::new(at, end));
    while matches!(cur.peek(), Some(b' ' | b'\t')) {
        cur.step(1);
        at = cur.pos();
    }
    at
}

/// Trims trailing `' '` and `'\t'` inside `[start, end)` in `O(trimmed + log n)`.
pub fn trim_end_spaces_tabs(store: &TextStore, start: usize, end: usize) -> usize {
    let doc_len = store.len_bytes();
    if end <= start || end > doc_len {
        return end;
    }
    let mut pos = end;
    while pos > start {
        let (leaf, base) = store.leaf_at(pos - 1);
        let hi = (pos - base).min(leaf.len());
        let lo = start.saturating_sub(base).min(hi);
        let slice = &leaf[lo..hi];
        let mut idx = slice.len();
        while idx > 0 && matches!(slice[idx - 1], b' ' | b'\t') {
            idx -= 1;
        }
        pos = base + lo + idx;
        if idx > 0 {
            break;
        }
    }
    pos
}

/// Trims trailing occurrences of `code` inside `[start, end)` in `O(trimmed + log n)`.
pub fn trim_end_char_code(store: &TextStore, start: usize, end: usize, code: u8) -> usize {
    let doc_len = store.len_bytes();
    if end <= start || end > doc_len {
        return end;
    }
    let mut pos = end;
    while pos > start {
        let (leaf, base) = store.leaf_at(pos - 1);
        let hi = (pos - base).min(leaf.len());
        let lo = start.saturating_sub(base).min(hi);
        let slice = &leaf[lo..hi];
        let mut idx = slice.len();
        while idx > 0 && slice[idx - 1] == code {
            idx -= 1;
        }
        pos = base + lo + idx;
        if idx > 0 {
            break;
        }
    }
    pos
}

/// Decodes character references (`&amp;`, `&#123;`, `&#x1F;`) and optionally
/// `\ + ascii_punctuation` escapes in `text`.
pub fn decode_escaped_str(text: &str, unescape_punct: bool) -> String {
    decode_string_inner(text, unescape_punct, true, false)
}

fn decode_string_inner(
    text: &str,
    unescape_punct: bool,
    decode_refs: bool,
    strip_line_indent: bool,
) -> String {
    let raw = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut idx = 0usize;
    let mut at_line_start = false;
    while idx < raw.len() {
        let byte = raw[idx];
        if at_line_start && strip_line_indent && matches!(byte, b' ' | b'\t') {
            idx += 1;
            continue;
        }
        at_line_start = false;
        if byte == b'\r' {
            out.push('\n');
            if raw.get(idx + 1) == Some(&b'\n') {
                idx += 2;
            } else {
                idx += 1;
            }
            at_line_start = true;
        } else if byte == b'\n' {
            out.push('\n');
            idx += 1;
            at_line_start = true;
        } else if unescape_punct
            && byte == b'\\'
            && raw.get(idx + 1).is_some_and(u8::is_ascii_punctuation)
        {
            out.push(char::from(raw[idx + 1]));
            idx += 2;
        } else if byte == b'&' && decode_refs {
            if let Some((val, next)) = decode_at(text, idx) {
                out.push_str(&val);
                idx = next;
            } else {
                out.push('&');
                idx += 1;
            }
        } else {
            let ch = text[idx..].chars().next().unwrap_or('\u{FFFD}');
            out.push(ch);
            idx += ch.len_utf8();
        }
    }
    out
}

/// Scans `Content::String` (`CharacterReference` and `CharacterEscape`) delimiter tokens
/// within `bounds` over a hole-aware [`RopeCursor`].
/// Sub-string delimiter token produced inside destinations, titles, labels, or fence info strings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StrMark {
    pub bounds: Bounds,
    pub role: MarkRole,
    pub state: MarkState,
    pub lone: bool,
}

pub fn scan_str_delims_cur(
    base_cur: &RopeCursor<'_>,
    bounds: Bounds,
    allow_esc: bool,
    allow_ref: bool,
) -> Vec<StrMark> {
    let mut out = Vec::new();
    if (!allow_esc && !allow_ref) || bounds.start >= bounds.end {
        return out;
    }
    let mut cur = base_cur.with_bounds(bounds);
    while let Some(b) = cur.peek() {
        let pos = cur.pos();
        if allow_esc && b == b'\\' {
            cur.step(1);
            let slash_end = cur.pos();
            let Some(next) = cur.peek() else {
                break;
            };
            if next.is_ascii_punctuation() {
                out.push(StrMark {
                    bounds: Bounds::new(pos, slash_end),
                    role: MarkRole::Open,
                    state: MarkState::Paired,
                    lone: true,
                });
                cur.step(1);
            }
            continue;
        }
        if allow_ref && b == b'&' {
            let mut look = cur;
            look.step(1);
            let amp_end = look.pos();
            let mut buf = [0u8; 40];
            buf[0] = b'&';
            let mut len = 1usize;
            let mut num_bounds: Option<Bounds> = None;
            let mut hex_bounds: Option<Bounds> = None;
            let mut semi_bounds: Option<Bounds> = None;
            let mut max_len = 31usize;
            let mut is_hex = false;
            let mut is_num = false;
            if look.peek() == Some(b'#') {
                is_num = true;
                max_len = 7;
                let h_start = look.pos();
                look.step(1);
                num_bounds = Some(Bounds::new(h_start, look.pos()));
                buf[len] = b'#';
                len += 1;
                if matches!(look.peek(), Some(b'x' | b'X')) {
                    is_hex = true;
                    max_len = 6;
                    let x_start = look.pos();
                    let xb = look.peek().unwrap_or(b'x');
                    look.step(1);
                    hex_bounds = Some(Bounds::new(x_start, look.pos()));
                    buf[len] = xb;
                    len += 1;
                }
            }
            let mut val_count = 0usize;
            while val_count <= max_len && len < buf.len() {
                let Some(cb) = look.peek() else {
                    break;
                };
                if cb == b';' && val_count > 0 {
                    let s_start = look.pos();
                    look.step(1);
                    semi_bounds = Some(Bounds::new(s_start, look.pos()));
                    buf[len] = b';';
                    len += 1;
                    break;
                }
                let ok_char = if is_hex {
                    cb.is_ascii_hexdigit() && val_count < max_len
                } else if is_num {
                    cb.is_ascii_digit() && val_count < max_len
                } else {
                    cb.is_ascii_alphanumeric() && val_count < max_len
                };
                if !ok_char {
                    break;
                }
                buf[len] = cb;
                len += 1;
                val_count += 1;
                look.step(1);
            }
            if let Some(sb) = semi_bounds {
                let valid = core::str::from_utf8(&buf[..len])
                    .ok()
                    .and_then(|s| decode_at(s, 0))
                    .is_some_and(|(_, taken)| taken == len);
                if valid {
                    out.push(StrMark {
                        bounds: Bounds::new(pos, amp_end),
                        role: MarkRole::Open,
                        state: MarkState::Paired,
                        lone: false,
                    });
                    if let Some(nb) = num_bounds {
                        out.push(StrMark {
                            bounds: nb,
                            role: MarkRole::Inner,
                            state: MarkState::Paired,
                            lone: false,
                        });
                    }
                    if let Some(xb) = hex_bounds {
                        out.push(StrMark {
                            bounds: xb,
                            role: MarkRole::Inner,
                            state: MarkState::Paired,
                            lone: false,
                        });
                    }
                    out.push(StrMark {
                        bounds: sb,
                        role: MarkRole::Close,
                        state: MarkState::Paired,
                        lone: false,
                    });
                    cur = look;
                    continue;
                }
            }
        }
        cur.step(1);
    }
    out
}

/// Parsed `{#id .class key="val"}` attribute block.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ParsedAttrs {
    pub anchor: Option<String>,
    pub attrs: Attributes,
    pub end_pos: usize,
    pub inner_marks: Vec<(usize, MarkRole, bool)>,
}

const fn is_attr_name_byte(byte: u8) -> bool {
    !matches!(
        byte,
        b'\t' | b'\n' | b'\r' | b' ' | b'{' | b'}' | b'"' | b'\'' | b'='
    )
}

const fn is_attr_unquoted_byte(byte: u8) -> bool {
    !matches!(byte, b'\t' | b'\n' | b'\r' | b' ' | b'}')
}

trait AttrScanSink {
    const COLLECT: bool;
    fn enter_top(&mut self, pos: usize) -> bool;
    fn allow_quote(&self, quote: u8, after_open: usize) -> bool;
    fn note_unclosed_quote(&mut self, quote: u8, after_open: usize);
    fn enter_unquoted(&mut self, val_pos: usize) -> bool;
    fn finish_unquoted(&mut self, val_pos: usize, end_pos: usize);
    fn push_mark(&mut self, pos: usize, role: MarkRole, lone: bool);
    fn push_id(&mut self, token: String);
    fn push_class(&mut self, token: String);
    fn push_named(&mut self, name: String, val: String);
}

#[derive(Default)]
struct BuildAttrsSink {
    anchor: Option<String>,
    classes: Vec<String>,
    records: Vec<Record>,
    inner_marks: Vec<(usize, MarkRole, bool)>,
}

impl BuildAttrsSink {
    fn into_parsed(mut self, end_pos: usize) -> ParsedAttrs {
        if self.anchor.as_deref() == Some("") {
            self.anchor = None;
        }
        ParsedAttrs {
            anchor: self.anchor,
            attrs: Attributes {
                classes: self.classes,
                records: self.records,
            },
            end_pos,
            inner_marks: self.inner_marks,
        }
    }
}

impl AttrScanSink for BuildAttrsSink {
    const COLLECT: bool = true;

    #[inline]
    fn enter_top(&mut self, _pos: usize) -> bool {
        true
    }

    #[inline]
    fn allow_quote(&self, _quote: u8, _after_open: usize) -> bool {
        true
    }

    #[inline]
    fn note_unclosed_quote(&mut self, _quote: u8, _after_open: usize) {}

    #[inline]
    fn enter_unquoted(&mut self, _val_pos: usize) -> bool {
        true
    }

    #[inline]
    fn finish_unquoted(&mut self, _val_pos: usize, _end_pos: usize) {}

    #[inline]
    fn push_mark(&mut self, pos: usize, role: MarkRole, lone: bool) {
        self.inner_marks.push((pos, role, lone));
    }

    #[inline]
    fn push_id(&mut self, token: String) {
        self.anchor = Some(token);
    }

    #[inline]
    fn push_class(&mut self, token: String) {
        self.classes.push(token);
    }

    #[inline]
    fn push_named(&mut self, name: String, val: String) {
        if name == "id" {
            self.anchor = Some(val);
        } else if name == "class" {
            for cls in val.split([' ', '\t', '\n', '\u{c}', '\r']) {
                if !cls.is_empty() {
                    self.classes.push(cls.to_string());
                }
            }
        } else {
            self.records.push(Record { name, value: val });
        }
    }
}

fn run_attributes_cur<S: AttrScanSink>(
    base_cur: &RopeCursor<'_>,
    start: usize,
    limit: usize,
    one_line: bool,
    require_close_brace: bool,
    sink: &mut S,
) -> Result<usize, Miss> {
    let mut cur = base_cur.with_bounds(Bounds::new(start, limit));
    if require_close_brace {
        if cur.peek() != Some(b'{') {
            return Err(Miss::Refused { at: start });
        }
        cur.step(1);
    }

    loop {
        if !sink.enter_top(cur.pos()) {
            return Err(Miss::Refused { at: cur.pos() });
        }

        let mut saw_eol = one_line;
        while let Some(b) = cur.peek() {
            if matches!(b, b' ' | b'\t') {
                cur.step(1);
            } else if matches!(b, b'\n' | b'\r') && !saw_eol {
                saw_eol = true;
                if b == b'\r' && cur.peek_rel(1) == Some(b'\n') {
                    cur.step(2);
                } else {
                    cur.step(1);
                }
            } else {
                break;
            }
        }

        let Some(byte) = cur.peek() else {
            return if require_close_brace {
                Err(Miss::Exhausted { read_to: cur.pos() })
            } else {
                Ok(cur.pos())
            };
        };
        if byte == b'}' {
            return Ok(if require_close_brace {
                cur.pos() + 1
            } else {
                cur.pos()
            });
        }

        if byte == b'#' || byte == b'.' {
            let is_id = byte == b'#';
            cur.step(1);
            let val_start = cur.pos();
            match cur.peek() {
                None => return Err(Miss::Exhausted { read_to: cur.pos() }),
                Some(first) if is_attr_name_byte(first) => {}
                Some(_) => return Err(Miss::Refused { at: cur.pos() }),
            }
            let mut val_end = cur.pos();
            while cur.peek().is_some_and(is_attr_name_byte) {
                val_end = cur.pos() + 1;
                cur.step(1);
            }
            if S::COLLECT {
                let token = cur.slice_str(Bounds::new(val_start, val_end));
                if is_id {
                    sink.push_id(token);
                } else {
                    sink.push_class(token);
                }
            }
            continue;
        }

        if !is_attr_name_byte(byte) {
            return Err(Miss::Refused { at: cur.pos() });
        }
        let name_start = cur.pos();
        let mut name_end = name_start + 1;
        cur.step(1);
        while cur.peek().is_some_and(is_attr_name_byte) {
            name_end = cur.pos() + 1;
            cur.step(1);
        }
        let name = if S::COLLECT {
            cur.slice_str(Bounds::new(name_start, name_end))
        } else {
            String::new()
        };

        let val = match cur.peek() {
            None if !require_close_brace => {
                if S::COLLECT {
                    "true".to_string()
                } else {
                    String::new()
                }
            }
            None => return Err(Miss::Exhausted { read_to: cur.pos() }),
            Some(b'=') => {
                if S::COLLECT {
                    sink.push_mark(cur.pos(), MarkRole::Open, true);
                }
                cur.step(1);
                let val_pos = cur.pos();
                let mut matched_quote = false;
                let mut raw_val = String::new();
                if let Some(quote @ (b'"' | b'\'')) = cur.peek() {
                    if sink.allow_quote(quote, val_pos + 1) {
                        let mut q_cur = cur;
                        q_cur.step(1);
                        let q_start = q_cur.pos();
                        let mut part_start = q_start;
                        let mut close_quote_pos: Option<usize> = None;
                        let mut hit_eol = false;
                        while let Some(qb) = q_cur.peek() {
                            if qb == b'\\'
                                && q_cur.peek_rel(1).is_some_and(|n| n.is_ascii_punctuation())
                            {
                                if S::COLLECT {
                                    let part_str =
                                        q_cur.slice_str(Bounds::new(part_start, q_cur.pos()));
                                    raw_val.push_str(&decode_escaped_str(&part_str, false));
                                }
                                q_cur.step(1);
                                if let Some(esc) = q_cur.peek() {
                                    if S::COLLECT {
                                        raw_val.push(char::from(esc));
                                    }
                                    q_cur.step(1);
                                }
                                part_start = q_cur.pos();
                            } else if qb == quote {
                                if S::COLLECT {
                                    let tail =
                                        q_cur.slice_str(Bounds::new(part_start, q_cur.pos()));
                                    raw_val.push_str(&decode_escaped_str(&tail, false));
                                }
                                close_quote_pos = Some(q_cur.pos());
                                q_cur.step(1);
                                break;
                            } else if matches!(qb, b'\n' | b'\r') {
                                hit_eol = true;
                                if one_line {
                                    break;
                                }
                                if S::COLLECT {
                                    let tail =
                                        q_cur.slice_str(Bounds::new(part_start, q_cur.pos()));
                                    raw_val.push_str(&decode_escaped_str(&tail, false));
                                    raw_val.push(' ');
                                }
                                if qb == b'\r' && q_cur.peek_rel(1) == Some(b'\n') {
                                    q_cur.step(2);
                                } else {
                                    q_cur.step(1);
                                }
                                while matches!(q_cur.peek(), Some(b' ' | b'\t')) {
                                    q_cur.step(1);
                                }
                                if matches!(q_cur.peek(), Some(b'\n' | b'\r')) {
                                    break;
                                }
                                hit_eol = false;
                                part_start = q_cur.pos();
                            } else {
                                q_cur.step(1);
                            }
                        }
                        if let Some(cq_pos) = close_quote_pos {
                            if S::COLLECT {
                                sink.push_mark(val_pos, MarkRole::Open, false);
                                sink.push_mark(cq_pos, MarkRole::Close, false);
                            }
                            cur = q_cur;
                            matched_quote = true;
                        } else if one_line && !hit_eol {
                            sink.note_unclosed_quote(quote, q_start);
                        }
                    }
                }

                if matched_quote {
                    raw_val
                } else {
                    cur.advance_to(val_pos);
                    if !sink.enter_unquoted(val_pos) {
                        return Err(Miss::Refused { at: val_pos });
                    }
                    let u_start = cur.pos();
                    let mut u_end = u_start;
                    while cur.peek().is_some_and(is_attr_unquoted_byte) {
                        if cur.peek() == Some(b'\\')
                            && cur.peek_rel(1).is_some_and(|n| n.is_ascii_punctuation())
                        {
                            cur.step(1);
                            u_end = cur.pos() + 1;
                            cur.step(1);
                        } else {
                            u_end = cur.pos() + 1;
                            cur.step(1);
                        }
                    }
                    sink.finish_unquoted(val_pos, cur.pos());
                    if S::COLLECT {
                        let raw_u = cur.slice_str(Bounds::new(u_start, u_end));
                        decode_string_inner(&raw_u, true, false, false)
                    } else {
                        String::new()
                    }
                }
            }
            Some(b'\t' | b' ' | b'}') => {
                if S::COLLECT {
                    "true".to_string()
                } else {
                    String::new()
                }
            }
            Some(b'\n' | b'\r') if !one_line => {
                if S::COLLECT {
                    "true".to_string()
                } else {
                    String::new()
                }
            }
            Some(_) => return Err(Miss::Refused { at: cur.pos() }),
        };

        if S::COLLECT {
            sink.push_named(name, val);
        }
    }
}

/// Scans `{...}` attributes starting at `start` over a hole-aware [`RopeCursor`].
///
/// # Errors
///
/// Returns [`Miss`] when `{...}` is unclosed or malformed.
pub fn scan_attributes_cur(
    base_cur: &RopeCursor<'_>,
    start: usize,
    limit: usize,
    one_line: bool,
) -> Result<ParsedAttrs, Miss> {
    let mut sink = BuildAttrsSink::default();
    let end_pos = run_attributes_cur(base_cur, start, limit, one_line, true, &mut sink)?;
    Ok(sink.into_parsed(end_pos))
}

/// Scans a token-aligned interior slice `[start, limit)` of an attribute body without requiring
/// enclosing `{` / `}` braces, sharing the single [`run_attributes_cur`] parser.
///
/// # Errors
///
/// Returns [`Miss`] if any token in `[start, limit)` is malformed.
pub fn scan_attributes_slice_cur(
    base_cur: &RopeCursor<'_>,
    start: usize,
    limit: usize,
    one_line: bool,
) -> Result<ParsedAttrs, Miss> {
    let mut sink = BuildAttrsSink::default();
    let end_pos = run_attributes_cur(base_cur, start, limit, one_line, false, &mut sink)?;
    Ok(sink.into_parsed(end_pos))
}

/// Scans `{...}` attributes starting at `start` (`store.byte_at(start) == Some(b'{')`).
///
/// # Errors
///
/// Returns [`Miss`] when `{...}` is unclosed or malformed.
pub fn scan_attributes(
    store: &TextStore,
    start: usize,
    limit: usize,
    one_line: bool,
) -> Result<ParsedAttrs, Miss> {
    let cur = store.cursor_in(Bounds::new(start, limit));
    scan_attributes_cur(&cur, start, limit, one_line)
}

struct TailAttrMemo {
    base: usize,
    trim_e: usize,
    dead_top: Vec<u64>,
    dead_unq: Vec<u64>,
    no_dquote_from: usize,
    no_squote_from: usize,
    seen_top: Vec<usize>,
    seen_unq: Vec<(usize, usize)>,
}

impl TailAttrMemo {
    fn new(base: usize, trim_e: usize) -> Self {
        let span = trim_e.saturating_sub(base);
        let words_len = span.div_ceil(64);
        Self {
            base,
            trim_e,
            dead_top: vec![0u64; words_len],
            dead_unq: vec![0u64; words_len],
            no_dquote_from: trim_e,
            no_squote_from: trim_e,
            seen_top: Vec::new(),
            seen_unq: Vec::new(),
        }
    }

    #[inline]
    fn bit_is_set(words: &[u64], rel: usize) -> bool {
        let word_idx = rel >> 6;
        let bit_idx = rel & 63;
        words
            .get(word_idx)
            .is_some_and(|&w| (w & (1u64 << bit_idx)) != 0)
    }

    #[inline]
    fn set_bit(words: &mut [u64], rel: usize) {
        let word_idx = rel >> 6;
        let bit_idx = rel & 63;
        if let Some(slot) = words.get_mut(word_idx) {
            *slot |= 1u64 << bit_idx;
        }
    }

    fn record_dead(&mut self) {
        for &pos in &self.seen_top {
            if pos >= self.base && pos < self.trim_e {
                Self::set_bit(&mut self.dead_top, pos - self.base);
            }
        }
        let hi_cap = self.trim_e;
        let base = self.base;
        for &(u_lo, u_hi) in &self.seen_unq {
            let mut pos = u_lo.max(base);
            let lim = u_hi.min(hi_cap);
            while pos < lim {
                let rel = pos - base;
                if Self::bit_is_set(&self.dead_unq, rel) {
                    break;
                }
                Self::set_bit(&mut self.dead_unq, rel);
                pos += 1;
            }
        }
    }

    fn reaches_end(&mut self, base_cur: &RopeCursor<'_>, start: usize) -> bool {
        self.seen_top.clear();
        self.seen_unq.clear();
        if run_attributes_cur(base_cur, start, self.trim_e, true, true, self)
            .is_ok_and(|end_pos| end_pos == self.trim_e)
        {
            return true;
        }
        self.record_dead();
        false
    }
}

impl AttrScanSink for TailAttrMemo {
    const COLLECT: bool = false;

    #[inline]
    fn enter_top(&mut self, pos: usize) -> bool {
        if pos >= self.base
            && pos < self.trim_e
            && Self::bit_is_set(&self.dead_top, pos - self.base)
        {
            return false;
        }
        self.seen_top.push(pos);
        true
    }

    #[inline]
    fn allow_quote(&self, quote: u8, after_open: usize) -> bool {
        let no_quote_from = if quote == b'"' {
            self.no_dquote_from
        } else {
            self.no_squote_from
        };
        after_open < no_quote_from
    }

    #[inline]
    fn note_unclosed_quote(&mut self, quote: u8, after_open: usize) {
        if quote == b'"' {
            self.no_dquote_from = self.no_dquote_from.min(after_open);
        } else {
            self.no_squote_from = self.no_squote_from.min(after_open);
        }
    }

    #[inline]
    fn enter_unquoted(&mut self, val_pos: usize) -> bool {
        !(val_pos >= self.base
            && val_pos < self.trim_e
            && Self::bit_is_set(&self.dead_unq, val_pos - self.base))
    }

    #[inline]
    fn finish_unquoted(&mut self, val_pos: usize, end_pos: usize) {
        self.seen_unq.push((val_pos, end_pos));
    }

    #[inline]
    fn push_mark(&mut self, _pos: usize, _role: MarkRole, _lone: bool) {}

    #[inline]
    fn push_id(&mut self, _token: String) {}

    #[inline]
    fn push_class(&mut self, _token: String) {}

    #[inline]
    fn push_named(&mut self, _name: String, _val: String) {}
}

/// Locates the leftmost unescaped `{` in `[floor, line_no_eol)` that opens a valid single-line
/// `{...}` attribute block ending at `trimmed_end = trim_end_spaces_tabs(store, floor, line_no_eol)`.
///
/// Runs in `O(|tail| + log n)` sublinear time when the tail lacks quotes, and in strict
/// `O(trimmed_end - first_candidate)` worst-case linear time with zero candidate-count caps
/// across arbitrary quoted or unquoted `{` runs, sharing the single [`run_attributes_cur`] grammar.
#[must_use]
pub fn locate_tail_attributes(
    store: &TextStore,
    floor: usize,
    line_no_eol: usize,
) -> Option<(usize, usize)> {
    let trim_e = trim_end_spaces_tabs(store, floor, line_no_eol);
    if trim_e <= floor + 1 || store.byte_at(trim_e - 1) != Some(b'}') {
        return None;
    }

    let mut candidates: Vec<usize> = Vec::new();
    let mut saw_quote_in_tail = false;
    store.walk_leaves_back(
        floor,
        trim_e - 1,
        CloserMask(CloserMask::OPEN_BRACE),
        |chunk_start, slice, after_mask| {
            let mut saw_quote = saw_quote_in_tail || after_mask.has_bit(CloserMask::QUOTE_CHAR);
            let mut idx = slice.len();
            while idx > 0 {
                idx -= 1;
                let code = slice[idx];
                if code == b'{' {
                    let brace_pos = chunk_start + idx;
                    let mut sl_idx = idx;
                    while sl_idx > 0 && slice[sl_idx - 1] == b'\\' {
                        sl_idx -= 1;
                    }
                    let local_slashes = idx - sl_idx;
                    let odd_slashes = if sl_idx > 0 || chunk_start <= floor {
                        local_slashes % 2 == 1
                    } else {
                        let cross_start = trim_end_char_code(store, floor, chunk_start, b'\\');
                        (local_slashes + (chunk_start - cross_start)) % 2 == 1
                    };
                    if !odd_slashes {
                        candidates.push(brace_pos);
                        let after_ws_or_start = if brace_pos == floor {
                            true
                        } else if idx > 0 {
                            matches!(slice[idx - 1], b' ' | b'\t')
                        } else {
                            matches!(store.byte_at(brace_pos - 1), Some(b' ' | b'\t'))
                        };
                        if after_ws_or_start && !saw_quote {
                            return Walk::Stop;
                        }
                    }
                } else if matches!(code, b'"' | b'\'') {
                    saw_quote = true;
                }
            }
            saw_quote_in_tail = saw_quote;
            Walk::Pass
        },
    );

    let &base = candidates.last()?;
    let base_cur = store.cursor_in(Bounds::new(base, trim_e));
    let mut memo = TailAttrMemo::new(base, trim_e);
    for &cand in candidates.iter().rev() {
        if memo.reaches_end(&base_cur, cand) {
            return Some((cand, trim_e));
        }
    }
    None
}

const fn is_directive_name_end(byte: Option<u8>) -> bool {
    matches!(
        byte,
        None | Some(b'\t' | b'\n' | b'\r' | b' ' | b'[' | b'{' | b':')
    )
}

/// Scans a directive name (`1*(byte - whitespace - '[' - '{' - ':')`, matching `parts::directive`).
pub fn scan_directive_name(store: &TextStore, start: usize, limit: usize) -> Option<Bounds> {
    let mut cur = store.cursor_in(Bounds::new(start, limit));
    if is_directive_name_end(cur.peek()) {
        return None;
    }
    let mut end = cur.pos() + 1;
    cur.step(1);
    while !is_directive_name_end(cur.peek()) {
        end = cur.pos() + 1;
        cur.step(1);
    }
    Some(Bounds::new(start, end))
}

/// Maximum nested bracket depth inside a directive `[label]` (`parts::directive::LABEL_DEPTH_MAX`).
const DIRECTIVE_LABEL_DEPTH_MAX: usize = 32;

/// Scans a `[label]` on a directive over a hole-aware [`RopeCursor`].
///
/// # Errors
///
/// Returns [`Miss`] when `[label]` is unclosed or malformed.
pub fn scan_directive_label_cur(
    base_cur: &RopeCursor<'_>,
    start: usize,
    limit: usize,
    one_line: bool,
) -> Result<(Bounds, Bounds), Miss> {
    let mut cur = base_cur.with_bounds(Bounds::new(start, limit));
    if cur.peek() != Some(b'[') {
        return Err(Miss::Refused { at: start });
    }
    let inner_start = cur.pos() + 1;
    cur.step(1);
    let mut depth = 0usize;
    while let Some(b) = cur.peek() {
        if one_line && matches!(b, b'\n' | b'\r') {
            return Err(Miss::Refused { at: cur.pos() });
        }
        if b == b']' && depth == 0 {
            let inner_end = cur.pos();
            let outer_end = inner_end + 1;
            return Ok((
                Bounds::new(start, outer_end),
                Bounds::new(inner_start.min(inner_end), inner_end),
            ));
        }
        if b == b'\\' {
            cur.step(1);
            if !matches!(cur.peek(), None | Some(b'\n' | b'\r')) {
                cur.step(1);
            }
            continue;
        }
        if b == b'[' {
            if depth == DIRECTIVE_LABEL_DEPTH_MAX {
                return Err(Miss::Refused { at: cur.pos() });
            }
            depth += 1;
            cur.step(1);
        } else if b == b']' {
            depth -= 1;
            cur.step(1);
        } else {
            cur.step(1);
        }
    }
    Err(Miss::Exhausted { read_to: cur.pos() })
}

/// Scans a `[label]` for reference definitions or full references (`[text][label]`)
/// over a hole-aware [`RopeCursor`], enforcing `CommonMark`'s `LINK_REFERENCE_SIZE_MAX = 999`
/// Unicode scalar limit.
///
/// # Errors
///
/// Returns [`Miss`] when `[label]` is unclosed, empty, or exceeds 999 scalars.
pub fn scan_link_label_cur(
    base_cur: &RopeCursor<'_>,
    start: usize,
    limit: usize,
    require_non_blank: bool,
) -> Result<(Bounds, Bounds), Miss> {
    let mut cur = base_cur.with_bounds(Bounds::new(start, limit));
    if cur.peek() != Some(b'[') {
        return Err(Miss::Refused { at: start });
    }
    let inner_start = cur.pos() + 1;
    cur.step(1);
    let mut scalars = 0usize;
    let mut has_ink = false;
    let mut after_eol = false;

    while let Some(b) = cur.peek() {
        if after_eol {
            if matches!(b, b' ' | b'\t') {
                cur.step(1);
                continue;
            }
            after_eol = false;
        }
        if b == b']' {
            let inner_end = cur.pos();
            let outer_end = inner_end + 1;
            if require_non_blank && !has_ink {
                return Err(Miss::Refused { at: outer_end });
            }
            return Ok((
                Bounds::new(start, outer_end),
                Bounds::new(inner_start.min(inner_end), inner_end),
            ));
        }
        if b == b'[' {
            return Err(Miss::Refused { at: cur.pos() });
        }
        if matches!(b, b'\r' | b'\n') {
            if b == b'\r' && cur.peek_rel(1) == Some(b'\n') {
                cur.step(2);
            } else {
                cur.step(1);
            }
            after_eol = true;
            continue;
        }
        if b == b'\\' {
            has_ink = true;
            scalars += 1;
            if scalars > LINK_REFERENCE_SIZE_MAX {
                return Err(Miss::Refused { at: cur.pos() });
            }
            cur.step(1);
            if let Some(next) = cur.peek() {
                if matches!(next, b'[' | b']' | b'\\') {
                    scalars += 1;
                    if scalars > LINK_REFERENCE_SIZE_MAX {
                        return Err(Miss::Refused { at: cur.pos() });
                    }
                    cur.step(1);
                }
            }
            continue;
        }
        if !matches!(b, b' ' | b'\t') {
            has_ink = true;
        }
        if (b & 0xC0) != 0x80 {
            scalars += 1;
            if scalars > LINK_REFERENCE_SIZE_MAX {
                return Err(Miss::Refused { at: cur.pos() });
            }
        }
        cur.step(1);
    }
    Err(Miss::Exhausted { read_to: cur.pos() })
}

/// Scans a link/definition destination (`<...>` or balanced-paren raw destination)
/// over a hole-aware [`RopeCursor`].
///
/// # Errors
///
/// Returns [`Miss`] when the destination is unclosed, vacant (when `allow_vacant_raw == false`),
/// or contains invalid bytes.
pub fn scan_destination_cur(
    base_cur: &RopeCursor<'_>,
    start: usize,
    limit: usize,
    allow_vacant_raw: bool,
) -> Result<(String, usize), Miss> {
    let mut cur = base_cur.with_bounds(Bounds::new(start, limit));
    if cur.peek() == Some(b'<') {
        let inner_start = cur.pos() + 1;
        cur.step(1);
        while let Some(b) = cur.peek() {
            if b == b'\\' && cur.peek_rel(1).is_some_and(|n| n.is_ascii_punctuation()) {
                cur.step(2);
                continue;
            }
            if b == b'>' {
                let inner_end = cur.pos();
                let after_close = inner_end + 1;
                let raw = cur.slice_str(Bounds::new(inner_start.min(inner_end), inner_end));
                return Ok((decode_escaped_str(&raw, true), after_close));
            }
            if matches!(b, b'<' | b'\r' | b'\n') {
                return Err(Miss::Refused { at: cur.pos() });
            }
            cur.step(1);
        }
        return Err(Miss::Exhausted { read_to: cur.pos() });
    }

    let mut parens = 0usize;
    let mut end = cur.pos();
    while let Some(b) = cur.peek() {
        let pos = cur.pos();
        if b == b'\\' && cur.peek_rel(1).is_some_and(|n| n.is_ascii_punctuation()) {
            cur.step(1);
            end = cur.pos() + 1;
            cur.step(1);
            continue;
        }
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            if parens != 0 {
                return Err(Miss::Refused { at: pos });
            }
            break;
        }
        if matches!(b, 0x01..=0x1F | 0x7F) {
            return Err(Miss::Refused { at: pos });
        }
        if b == b'(' {
            if parens >= RESOURCE_DESTINATION_BALANCE_MAX {
                return Err(Miss::Refused { at: pos });
            }
            parens += 1;
            end = pos + 1;
            cur.step(1);
        } else if b == b')' {
            if parens == 0 {
                break;
            }
            parens -= 1;
            end = pos + 1;
            cur.step(1);
        } else {
            end = pos + 1;
            cur.step(1);
        }
    }
    if parens != 0 {
        return Err(Miss::Exhausted { read_to: cur.pos() });
    }
    if !allow_vacant_raw && end == start {
        return Err(Miss::Refused { at: start });
    }
    let raw = cur.slice_str(Bounds::new(start, end));
    Ok((decode_escaped_str(&raw, true), end))
}

/// Parsed title value, its closing byte offset, the furthest byte inspected (`read_to`),
/// and whether scanning reached `limit` before falling back to an escaped closing marker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParsedTitle {
    pub value: String,
    pub end_pos: usize,
    pub read_to: usize,
    pub exhausted: bool,
}

/// Scans a link/definition title (`"..."`, `'...'`, or `(...)`) over a hole-aware [`RopeCursor`],
/// including `cmark`'s exact fallback (`parts::title::rerun`) to the last escaped closing marker.
///
/// # Errors
///
/// Returns [`Miss`] when the title is unclosed or interrupted by a blank line.
pub fn scan_title_cur(
    base_cur: &RopeCursor<'_>,
    start: usize,
    limit: usize,
    allow_blank_line: bool,
) -> Result<ParsedTitle, Miss> {
    let mut cur = base_cur.with_bounds(Bounds::new(start, limit));
    let Some(open) = cur.peek() else {
        return Err(Miss::Exhausted { read_to: start });
    };
    let close = match open {
        b'"' => b'"',
        b'\'' => b'\'',
        b'(' => b')',
        _ => return Err(Miss::Refused { at: start }),
    };
    let inner_start = cur.pos() + 1;
    cur.step(1);
    let mut last_escaped_close: Option<usize> = None;

    while let Some(b) = cur.peek() {
        let pos = cur.pos();
        if b == b'\\' {
            if cur.peek_rel(1) == Some(close) {
                cur.step(1);
                last_escaped_close = Some(cur.pos());
                cur.step(1);
                continue;
            }
            if cur.peek_rel(1).is_some_and(|n| n.is_ascii_punctuation()) {
                cur.step(2);
                continue;
            }
        }
        if b == close {
            let raw = cur.slice_str(Bounds::new(inner_start.min(pos), pos));
            return Ok(ParsedTitle {
                value: decode_string_inner(&raw, true, true, true),
                end_pos: pos + 1,
                read_to: pos + 1,
                exhausted: false,
            });
        }
        if open == b'(' && b == b'(' {
            if let Some(esc_close_pos) = last_escaped_close {
                let raw = cur.slice_str(Bounds::new(inner_start.min(esc_close_pos), esc_close_pos));
                return Ok(ParsedTitle {
                    value: decode_string_inner(&raw, true, true, true),
                    end_pos: esc_close_pos + 1,
                    read_to: pos + 1,
                    exhausted: false,
                });
            }
            return Err(Miss::Refused { at: pos });
        }
        if !allow_blank_line && matches!(b, b'\r' | b'\n') {
            if b == b'\r' && cur.peek_rel(1) == Some(b'\n') {
                cur.step(2);
            } else {
                cur.step(1);
            }
            let mut look = cur;
            while matches!(look.peek(), Some(b' ' | b'\t')) {
                look.step(1);
            }
            if matches!(look.peek(), Some(b'\r' | b'\n')) {
                if let Some(esc_close_pos) = last_escaped_close {
                    let raw =
                        cur.slice_str(Bounds::new(inner_start.min(esc_close_pos), esc_close_pos));
                    return Ok(ParsedTitle {
                        value: decode_string_inner(&raw, true, true, true),
                        end_pos: esc_close_pos + 1,
                        read_to: look.pos(),
                        exhausted: false,
                    });
                }
                return Err(Miss::Refused { at: look.pos() });
            }
            continue;
        }
        cur.step(1);
    }

    if let Some(esc_close_pos) = last_escaped_close {
        let raw = cur.slice_str(Bounds::new(inner_start.min(esc_close_pos), esc_close_pos));
        return Ok(ParsedTitle {
            value: decode_string_inner(&raw, true, true, true),
            end_pos: esc_close_pos + 1,
            read_to: cur.pos(),
            exhausted: true,
        });
    }
    Err(Miss::Exhausted { read_to: cur.pos() })
}

/// Scans a single-line or multi-line HTML open/close tag starting at `<` (`start`)
/// over a hole-aware [`RopeCursor`], returning the byte offset immediately past `>`.
///
/// # Errors
///
/// Returns [`Miss`] when the HTML tag is unclosed or malformed.
pub fn scan_html_tag_alone_cur(
    base_cur: &RopeCursor<'_>,
    start: usize,
    limit: usize,
) -> Result<usize, Miss> {
    let mut cur = base_cur.with_bounds(Bounds::new(start, limit));
    if cur.peek() != Some(b'<') {
        return Err(Miss::Refused { at: start });
    }
    cur.step(1);
    let closing = cur.peek() == Some(b'/');
    if closing {
        cur.step(1);
    }
    let Some(first) = cur.peek() else {
        return Err(Miss::Exhausted { read_to: cur.pos() });
    };
    if !first.is_ascii_alphabetic() {
        return Err(Miss::Refused { at: cur.pos() });
    }
    cur.step(1);
    while cur
        .peek()
        .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        cur.step(1);
    }

    if closing {
        while matches!(cur.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            cur.step(1);
        }
        return match cur.peek() {
            None => Err(Miss::Exhausted { read_to: cur.pos() }),
            Some(b'>') => Ok(cur.pos() + 1),
            _ => Err(Miss::Refused { at: cur.pos() }),
        };
    }

    loop {
        let mut saw_ws = false;
        while matches!(cur.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            saw_ws = true;
            cur.step(1);
        }
        match cur.peek() {
            None => return Err(Miss::Exhausted { read_to: cur.pos() }),
            Some(b'>') => return Ok(cur.pos() + 1),
            Some(b'/') => {
                cur.step(1);
                return match cur.peek() {
                    None => Err(Miss::Exhausted { read_to: cur.pos() }),
                    Some(b'>') => Ok(cur.pos() + 1),
                    _ => Err(Miss::Refused { at: cur.pos() }),
                };
            }
            Some(nb) if saw_ws && (nb.is_ascii_alphabetic() || matches!(nb, b'_' | b':')) => {
                cur.step(1);
                while cur.peek().is_some_and(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'.' | b'-')
                }) {
                    cur.step(1);
                }
                let saved = cur;
                while matches!(cur.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                    cur.step(1);
                }
                if cur.peek() == Some(b'=') {
                    cur.step(1);
                    while matches!(cur.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                        cur.step(1);
                    }
                    match cur.peek() {
                        None => return Err(Miss::Exhausted { read_to: cur.pos() }),
                        Some(q @ (b'"' | b'\'')) => {
                            cur.step(1);
                            let mut closed = false;
                            while let Some(qb) = cur.peek() {
                                cur.step(1);
                                if qb == q {
                                    closed = true;
                                    break;
                                }
                            }
                            if !closed {
                                return Err(Miss::Exhausted { read_to: cur.pos() });
                            }
                        }
                        Some(b'=' | b'<' | b'>' | b'`') => {
                            return Err(Miss::Refused { at: cur.pos() });
                        }
                        Some(_) => {
                            while let Some(ub) = cur.peek() {
                                if matches!(
                                    ub,
                                    b' ' | b'\t'
                                        | b'\r'
                                        | b'\n'
                                        | b'"'
                                        | b'\''
                                        | b'='
                                        | b'<'
                                        | b'>'
                                        | b'`'
                                ) {
                                    break;
                                }
                                cur.step(1);
                            }
                        }
                    }
                } else {
                    cur = saved;
                }
            }
            _ => return Err(Miss::Refused { at: cur.pos() }),
        }
    }
}

/// How pipe characters separate trailing `|WxH` / `|W` dimensions on an embed label.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PipeMode {
    /// Cross-embed (`![[target|100x200]]`): `|` or `\|`.
    Cross,
    /// Image (`![alt|100x200](url)`): unescaped `|`.
    Image,
    /// Image inside a `|`-delimited host: `\|` is unescaped to `|` first.
    DelimitedHost,
}

fn parse_one_dimension(text: &str) -> Option<u32> {
    let first = text.as_bytes().first().copied()?;
    if !(b'1'..=b'9').contains(&first) || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<i32>()
        .ok()
        .and_then(|val| u32::try_from(val).ok())
}

/// Extracts trailing `|WxH` or `|W` (or whole-label `WxH` / `W`) dimensions from `label`
/// according to `mode`, returning `(label_before_pipe, pipe_sep_width, Dimensions)`.
pub fn extract_label_dimensions(
    label: &str,
    mode: PipeMode,
) -> Option<(&str, usize, crate::ast::Dimensions)> {
    let source = label.as_bytes();
    let mut tail = source.len();
    while tail > 0 && matches!(source[tail - 1], b'0'..=b'9' | b'x') {
        tail -= 1;
    }
    let cut = if tail == 0 {
        None
    } else if source[tail - 1] == b'|' {
        let pipe = tail - 1;
        let mut first = pipe;
        while first > 0 && source[first - 1] == b'\\' {
            first -= 1;
        }
        let slashes = pipe - first;
        let escaped = match mode {
            PipeMode::Image => slashes % 2 == 1,
            PipeMode::DelimitedHost => slashes > 0 && slashes.is_multiple_of(2),
            PipeMode::Cross => false,
        };
        if escaped {
            return None;
        }
        let contracted = mode != PipeMode::Image && slashes > 0;
        Some((if contracted { pipe - 1 } else { pipe }, tail))
    } else {
        return None;
    };
    let (rest, tail_str) = match cut {
        Some((before, after)) => (&label[..before], &label[after..]),
        None => ("", label),
    };
    let sep_width = cut.map_or(0, |(before, after)| after - before);
    if rest.ends_with([' ', '\t', '\n', '\r']) {
        return None;
    }
    let (across, height) = match tail_str.split_once('x') {
        Some((w, h)) => (parse_one_dimension(w)?, Some(parse_one_dimension(h)?)),
        None => (parse_one_dimension(tail_str)?, None),
    };
    Some((
        rest,
        sep_width,
        crate::ast::Dimensions {
            width: across,
            height,
        },
    ))
}

const fn is_email_atext(byte: u8) -> bool {
    matches!(
        byte,
        b'!'
            | b'#'..=b'\''
            | b'*'
            | b'+'
            | b'-'..=b'9'
            | b'='
            | b'?'
            | b'A'..=b'Z'
            | b'^'..=b'~'
    )
}

fn finish_email_tail(cur: &mut RopeCursor<'_>, host_end: usize) -> Result<usize, Miss> {
    loop {
        let Some(first) = cur.peek() else {
            return Err(Miss::Exhausted { read_to: host_end });
        };
        if !first.is_ascii_alphanumeric() {
            return Err(Miss::Refused {
                at: (cur.pos() + 1).min(host_end),
            });
        }
        cur.step(1);
        let mut size = 1usize;
        let mut last_was_dash = false;
        loop {
            let Some(b) = cur.peek() else {
                return Err(Miss::Exhausted { read_to: host_end });
            };
            if !last_was_dash && b == b'.' {
                cur.step(1);
                break;
            }
            if !last_was_dash && b == b'>' {
                return Ok(cur.pos());
            }
            if (b.is_ascii_alphanumeric() || b == b'-') && size < AUTOLINK_DOMAIN_SIZE_MAX {
                size += 1;
                last_was_dash = b == b'-';
                cur.step(1);
            } else {
                return Err(Miss::Refused {
                    at: (cur.pos() + 1).min(host_end),
                });
            }
        }
    }
}

/// Scans the inner payload of a URI or email `<...>` autolink starting right after `<`,
/// returning `Ok((close_chevron_pos, is_email))` with `cur` positioned at `>`.
pub fn scan_autolink_inner_cur(
    cur: &mut RopeCursor<'_>,
    host_end: usize,
    find_stop: impl FnOnce(usize, usize) -> Option<(usize, u8)>,
) -> Result<(usize, bool), Miss> {
    let Some(first) = cur.peek() else {
        return Err(Miss::Exhausted { read_to: host_end });
    };
    if first == b'@' {
        return Err(Miss::Refused {
            at: (cur.pos() + 1).min(host_end),
        });
    }
    if first.is_ascii_alphabetic() {
        cur.step(1);
        let mut scheme_len = 1usize;
        loop {
            let Some(b) = cur.peek() else {
                return Err(Miss::Exhausted { read_to: host_end });
            };
            if b == b':' && scheme_len >= 2 {
                cur.step(1);
                return match find_stop(cur.pos(), host_end) {
                    Some((stop_pos, b'>')) => {
                        cur.advance_to(stop_pos);
                        Ok((stop_pos, false))
                    }
                    Some((stop_pos, _)) => Err(Miss::Refused {
                        at: (stop_pos + 1).min(host_end),
                    }),
                    None => Err(Miss::Exhausted { read_to: host_end }),
                };
            }
            if (b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
                && scheme_len < AUTOLINK_SCHEME_SIZE_MAX
            {
                scheme_len += 1;
                cur.step(1);
            } else {
                break;
            }
        }
    } else if is_email_atext(first) {
        cur.step(1);
    } else {
        return Err(Miss::Refused {
            at: (cur.pos() + 1).min(host_end),
        });
    }

    loop {
        let Some(b) = cur.peek() else {
            return Err(Miss::Exhausted { read_to: host_end });
        };
        if b == b'@' {
            cur.step(1);
            let close_pos = finish_email_tail(cur, host_end)?;
            return Ok((close_pos, true));
        }
        if is_email_atext(b) {
            cur.step(1);
        } else {
            return Err(Miss::Refused {
                at: (cur.pos() + 1).min(host_end),
            });
        }
    }
}

/// True when `pos` lies inside a multi-byte HTML opener or closer (`<!--`, `-->`, `<?`, `?>`,
/// `<![CDATA[`, `]]>`, or `</name>`).
#[must_use]
pub fn veto_html_cut_at(store: &TextStore, from: usize, line_no_eol: usize, pos: usize) -> bool {
    if pos <= from || pos >= line_no_eol {
        return false;
    }
    let lo = pos.saturating_sub(11).max(from);
    let hi = (pos + 9).min(line_no_eol);
    let span = hi - lo;
    let mut win = [0u8; 20];
    let (leaf, base) = store.leaf_at(lo);
    let rel_lo = lo.saturating_sub(base);
    let slice: &[u8] = if rel_lo + span <= leaf.len() {
        &leaf[rel_lo..rel_lo + span]
    } else {
        let mut len = 0usize;
        let mut chunks = store.raw_chunks(lo, hi);
        while let Some(ch) = chunks.next_bytes() {
            win[len..len + ch.len()].copy_from_slice(ch);
            len += ch.len();
        }
        &win[..len]
    };
    let rel_pos = pos - lo;
    if rel_pos == 0 || rel_pos >= slice.len() {
        return false;
    }
    let prev1 = slice[rel_pos - 1];
    let cur_b = slice[rel_pos];
    let prev2 = if rel_pos >= 2 { slice[rel_pos - 2] } else { 0 };
    let prev3 = if rel_pos >= 3 { slice[rel_pos - 3] } else { 0 };
    let next1 = if rel_pos + 1 < slice.len() {
        slice[rel_pos + 1]
    } else {
        0
    };
    if (prev1 == b'<' && matches!(cur_b, b'!' | b'?' | b'/'))
        || (prev1 == b'?' && cur_b == b'>')
        || (cur_b == b'-'
            && ((prev2 == b'<' && prev1 == b'!' && next1 == b'-')
                || (prev3 == b'<' && prev2 == b'!' && prev1 == b'-')
                || (prev1 == b'-' && next1 == b'>')))
        || (cur_b == b'>' && ((prev2 == b'-' && prev1 == b'-') || (prev2 == b']' && prev1 == b']')))
        || (prev1 == b']' && cur_b == b']' && next1 == b'>')
    {
        return true;
    }
    let want_cdata = matches!(cur_b, b'!' | b'[' | b'C' | b'D' | b'A' | b'T');
    let want_close = cur_b.is_ascii_alphabetic() || cur_b == b'>';
    if (!want_cdata && !want_close) || !slice[..rel_pos].contains(&b'<') {
        return false;
    }
    if want_cdata && slice.len() >= 9 {
        let c_lo = rel_pos.saturating_sub(8);
        let c_hi = (rel_pos - 1).min(slice.len() - 9);
        let mut s = c_lo;
        while s <= c_hi {
            if &slice[s..s + 9] == b"<![CDATA[" {
                return true;
            }
            s += 1;
        }
    }
    if want_close && rel_pos >= 2 {
        let mut s = 0usize;
        while s + 1 < rel_pos && lo + s + 2 < line_no_eol {
            if slice[s] == b'<'
                && slice[s + 1] == b'/'
                && slice[s + 2..rel_pos].iter().all(u8::is_ascii_alphabetic)
            {
                return true;
            }
            s += 1;
        }
    }
    false
}
