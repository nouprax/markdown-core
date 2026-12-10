//! Shared `L1` lexical part scanners over [`RopeCursor`]: tab-aware virtual
//! columns, attributes, directive headers, link labels/destinations/titles,
//! block identifiers, and raw HTML tags/comments/declarations.
//!
//! Pure `L1` utilities: reaches only `L0` (`ast`, `contract`) and `L1` (`text`, `util`).

#![allow(dead_code)]

use crate::ast::{Attributes, Bounds, Node, Record};
use crate::contract::Miss;
use crate::text::TextStore;
use crate::util::character_reference::decode_at;
use crate::util::constant::{
    AUTOLINK_DOMAIN_SIZE_MAX, AUTOLINK_SCHEME_SIZE_MAX, HTML_BLOCK_NAMES, HTML_CDATA_PREFIX,
    HTML_RAW_NAMES, HTML_RAW_SIZE_MAX, LINK_REFERENCE_SIZE_MAX, RESOURCE_DESTINATION_BALANCE_MAX,
    TAB_SIZE,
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

/// Advances past `' '` and `'\t'` inside `bounds` starting at `at`.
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

/// Trims trailing `' '` and `'\t'` inside `[start, end)`.
pub fn trim_end_spaces_tabs(store: &TextStore, start: usize, mut end: usize) -> usize {
    while end > start && matches!(store.byte_at(end - 1), Some(b' ' | b'\t')) {
        end -= 1;
    }
    end
}

/// Decodes character references (`&amp;`, `&#123;`, `&#x1F;`) in `text`.
pub fn decode_refs_str(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut from = 0usize;
    let mut idx = 0usize;
    while let Some(rel) = text[idx..].find('&') {
        idx += rel;
        if let Some((val, next)) = decode_at(text, idx) {
            out.push_str(&text[from..idx]);
            out.push_str(&val);
            from = next;
            idx = next;
        } else {
            idx += 1;
        }
    }
    out.push_str(&text[from..]);
    out
}

/// Unescapes `\ + ascii_punctuation` and optionally character references,
/// normalizing `\r\n` / `\r` to `\n` and stripping line-initial spaces/tabs
/// when `strip_line_indent` is `true` (matching `to_ast::string`).
pub fn decode_string_content(text: &str, decode_refs: bool, strip_line_indent: bool) -> String {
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
        } else if byte == b'\\' && raw.get(idx + 1).is_some_and(u8::is_ascii_punctuation) {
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

/// Parsed `{#id .class key="val"}` attribute block.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ParsedAttrs {
    pub anchor: Option<String>,
    pub attrs: Attributes,
    pub end_pos: usize,
}

impl ParsedAttrs {
    pub fn attach_to(&self, node: &mut Node) {
        if let Some(ref anc) = self.anchor {
            if anc.is_empty() {
                node.anchor = None;
            } else {
                node.anchor = Some(anc.clone());
            }
        }
        node.attributes
            .classes
            .extend(self.attrs.classes.iter().cloned());
        node.attributes
            .records
            .extend(self.attrs.records.iter().cloned());
    }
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

/// Scans `{...}` attributes starting at `start` (`store.byte_at(start) == Some(b'{')`).
///
/// Matches `construct::parts::attributes` exactly:
/// - `one_line == true`: no line breaks permitted anywhere inside `{...}`.
/// - `one_line == false`: at most one line break per inter-member whitespace gap,
///   and multiline quoted values strip leading spaces/tabs on continuation lines
///   and normalize line breaks to `' '`.
/// - Unclosed quoted values fall back to unquoted values (`Step::Unquoted`).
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
    let mut cur = store.cursor_in(Bounds::new(start, limit));
    if cur.peek() != Some(b'{') {
        return Err(Miss::Refused { at: start });
    }
    cur.step(1);

    let mut anchor: Option<String> = None;
    let mut classes: Vec<String> = Vec::new();
    let mut records: Vec<Record> = Vec::new();

    loop {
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
            return Err(Miss::Exhausted { read_to: cur.pos() });
        };
        if byte == b'}' {
            cur.step(1);
            if anchor.as_deref() == Some("") {
                anchor = None;
            }
            return Ok(ParsedAttrs {
                anchor,
                attrs: Attributes { classes, records },
                end_pos: cur.pos(),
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
            while cur.peek().is_some_and(is_attr_name_byte) {
                cur.step(1);
            }
            let token = store.slice_str(Bounds::new(val_start, cur.pos()));
            if is_id {
                anchor = Some(token);
            } else {
                classes.push(token);
            }
            continue;
        }

        if !is_attr_name_byte(byte) {
            return Err(Miss::Refused { at: cur.pos() });
        }
        let name_start = cur.pos();
        cur.step(1);
        while cur.peek().is_some_and(is_attr_name_byte) {
            cur.step(1);
        }
        let name = store.slice_str(Bounds::new(name_start, cur.pos()));

        let val = match cur.peek() {
            None => return Err(Miss::Exhausted { read_to: cur.pos() }),
            Some(b'=') => {
                cur.step(1);
                let val_pos = cur.pos();
                let mut parsed_quoted: Option<String> = None;
                if let Some(quote @ (b'"' | b'\'')) = cur.peek() {
                    let mut q_cur = cur;
                    q_cur.step(1);
                    let mut raw_val = String::new();
                    let mut part_start = q_cur.pos();
                    let mut closed = false;
                    while let Some(qb) = q_cur.peek() {
                        if qb == b'\\'
                            && q_cur.peek_rel(1).is_some_and(|n| n.is_ascii_punctuation())
                        {
                            let part_str = store.slice_str(Bounds::new(part_start, q_cur.pos()));
                            raw_val.push_str(&decode_refs_str(&part_str));
                            q_cur.step(1);
                            if let Some(esc) = q_cur.peek() {
                                raw_val.push(char::from(esc));
                                q_cur.step(1);
                            }
                            part_start = q_cur.pos();
                        } else if qb == quote {
                            let tail = store.slice_str(Bounds::new(part_start, q_cur.pos()));
                            raw_val.push_str(&decode_refs_str(&tail));
                            q_cur.step(1);
                            closed = true;
                            break;
                        } else if matches!(qb, b'\n' | b'\r') {
                            if one_line {
                                break;
                            }
                            let tail = store.slice_str(Bounds::new(part_start, q_cur.pos()));
                            raw_val.push_str(&decode_refs_str(&tail));
                            raw_val.push(' ');
                            if qb == b'\r' && q_cur.peek_rel(1) == Some(b'\n') {
                                q_cur.step(2);
                            } else {
                                q_cur.step(1);
                            }
                            while matches!(q_cur.peek(), Some(b' ' | b'\t')) {
                                q_cur.step(1);
                            }
                            part_start = q_cur.pos();
                        } else {
                            q_cur.step(1);
                        }
                    }
                    if closed {
                        cur = q_cur;
                        parsed_quoted = Some(raw_val);
                    }
                }

                if let Some(qv) = parsed_quoted {
                    qv
                } else {
                    cur.advance_to(val_pos);
                    let u_start = cur.pos();
                    while cur.peek().is_some_and(is_attr_unquoted_byte) {
                        if cur.peek() == Some(b'\\')
                            && cur.peek_rel(1).is_some_and(|n| n.is_ascii_punctuation())
                        {
                            cur.step(2);
                        } else {
                            cur.step(1);
                        }
                    }
                    let raw_u = store.slice_str(Bounds::new(u_start, cur.pos()));
                    decode_string_content(&raw_u, false, false)
                }
            }
            Some(b'\t' | b' ' | b'}') => "true".to_string(),
            Some(b'\n' | b'\r') if !one_line => "true".to_string(),
            Some(_) => return Err(Miss::Refused { at: cur.pos() }),
        };

        if name == "id" {
            anchor = Some(val);
        } else if name == "class" {
            for cls in val.split([' ', '\t', '\n', '\u{c}', '\r']) {
                if !cls.is_empty() {
                    classes.push(cls.to_string());
                }
            }
        } else {
            records.push(Record { name, value: val });
        }
    }
}

/// Peels a trailing single-line `{...}` attribute list from `[content_start, line_end_no_eol)`,
/// returning `(trimmed_content_end, brace_pos, ParsedAttrs)`.
///
/// Mirrors `parts::attributes::line_tail`: the first unescaped `{` that starts valid
/// single-line attributes ending the line (modulo trailing spaces/tabs) wins.
pub fn peel_line_tail_attributes(
    store: &TextStore,
    content_start: usize,
    line_end_no_eol: usize,
) -> Option<(usize, usize, ParsedAttrs)> {
    let trimmed_end = trim_end_spaces_tabs(store, content_start, line_end_no_eol);
    if trimmed_end <= content_start || store.byte_at(trimmed_end - 1) != Some(b'}') {
        return None;
    }
    let mut cur = store.cursor_in(Bounds::new(content_start, trimmed_end));
    while let Some(b) = cur.peek() {
        let pos = cur.pos();
        if b == b'\\' && cur.peek_rel(1).is_some_and(|n| n.is_ascii_punctuation()) {
            cur.step(2);
            continue;
        }
        if b == b'{' {
            if let Ok(parsed) = scan_attributes(store, pos, trimmed_end, true) {
                if parsed.end_pos == trimmed_end {
                    let text_end = trim_end_spaces_tabs(store, content_start, pos);
                    return Some((text_end, pos, parsed));
                }
            }
        }
        cur.step(1);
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
    cur.step(1);
    while !is_directive_name_end(cur.peek()) {
        cur.step(1);
    }
    Some(Bounds::new(start, cur.pos()))
}

/// Maximum nested bracket depth inside a directive `[label]` (`parts::directive::LABEL_DEPTH_MAX`).
const DIRECTIVE_LABEL_DEPTH_MAX: usize = 32;

/// Scans a `[label]` on a directive (`one_line = true` for block directives,
/// `false` for inline `:dir[label]`). Returns `(outer_bounds, inner_bounds)`.
pub fn scan_directive_label(
    store: &TextStore,
    start: usize,
    limit: usize,
    one_line: bool,
) -> Result<(Bounds, Bounds), Miss> {
    let mut cur = store.cursor_in(Bounds::new(start, limit));
    if cur.peek() != Some(b'[') {
        return Err(Miss::Refused { at: start });
    }
    cur.step(1);
    let inner_start = cur.pos();
    let mut depth = 0usize;
    while let Some(b) = cur.peek() {
        if one_line && matches!(b, b'\n' | b'\r') {
            return Err(Miss::Refused { at: cur.pos() });
        }
        if b == b']' && depth == 0 {
            let inner_end = cur.pos();
            cur.step(1);
            return Ok((
                Bounds::new(start, cur.pos()),
                Bounds::new(inner_start, inner_end),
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

/// Scans a `[label]` for reference definitions or full references (`[text][label]`),
/// enforcing `CommonMark`'s `LINK_REFERENCE_SIZE_MAX = 999` Unicode scalar limit
/// (excluding line-break + leading-indent bytes, and rejecting unescaped `[`).
pub fn scan_link_label(
    store: &TextStore,
    start: usize,
    limit: usize,
    require_non_blank: bool,
) -> Result<(Bounds, Bounds), Miss> {
    let mut cur = store.cursor_in(Bounds::new(start, limit));
    if cur.peek() != Some(b'[') {
        return Err(Miss::Refused { at: start });
    }
    cur.step(1);
    let inner_start = cur.pos();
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
            cur.step(1);
            if require_non_blank && !has_ink {
                return Err(Miss::Refused { at: cur.pos() });
            }
            return Ok((
                Bounds::new(start, cur.pos()),
                Bounds::new(inner_start, inner_end),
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

/// Scans a link/definition destination (`<...>` or balanced-paren raw destination).
///
/// When `allow_vacant_raw` is `true` (inline `[a]()`), an empty raw destination before `)`
/// or whitespace succeeds; when `false` (reference definition `[id]:`), a raw destination
/// must consume at least 1 byte (though `<>` is always valid!).
pub fn scan_destination(
    store: &TextStore,
    start: usize,
    limit: usize,
    allow_vacant_raw: bool,
) -> Result<(String, usize), Miss> {
    let mut cur = store.cursor_in(Bounds::new(start, limit));
    if cur.peek() == Some(b'<') {
        cur.step(1);
        let inner_start = cur.pos();
        while let Some(b) = cur.peek() {
            if b == b'\\' && cur.peek_rel(1).is_some_and(|n| n.is_ascii_punctuation()) {
                cur.step(2);
                continue;
            }
            if b == b'>' {
                let inner_end = cur.pos();
                cur.step(1);
                let raw = store.slice_str(Bounds::new(inner_start, inner_end));
                return Ok((decode_string_content(&raw, true, false), cur.pos()));
            }
            if matches!(b, b'<' | b'\r' | b'\n') {
                return Err(Miss::Refused { at: cur.pos() });
            }
            cur.step(1);
        }
        return Err(Miss::Exhausted { read_to: cur.pos() });
    }

    let mut parens = 0usize;
    while let Some(b) = cur.peek() {
        let pos = cur.pos();
        if b == b'\\' && cur.peek_rel(1).is_some_and(|n| n.is_ascii_punctuation()) {
            cur.step(2);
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
            cur.step(1);
        } else if b == b')' {
            if parens == 0 {
                break;
            }
            parens -= 1;
            cur.step(1);
        } else {
            cur.step(1);
        }
    }
    if parens != 0 {
        return Err(Miss::Exhausted { read_to: cur.pos() });
    }
    let end = cur.pos();
    if !allow_vacant_raw && end == start {
        return Err(Miss::Refused { at: start });
    }
    let raw = store.slice_str(Bounds::new(start, end));
    Ok((decode_string_content(&raw, true, false), end))
}

/// Scans a link/definition title (`"..."`, `'...'`, or `(...)`), including `cmark`'s
/// exact fallback (`parts::title::rerun`) to the last escaped closing marker (`\"`, `\'`, `\)`)
/// when unclosed or hitting an unescaped `(`!
pub fn scan_title(
    store: &TextStore,
    start: usize,
    limit: usize,
    allow_blank_line: bool,
) -> Result<(String, usize), Miss> {
    let mut cur = store.cursor_in(Bounds::new(start, limit));
    let Some(open) = cur.peek() else {
        return Err(Miss::Exhausted { read_to: start });
    };
    let close = match open {
        b'"' => b'"',
        b'\'' => b'\'',
        b'(' => b')',
        _ => return Err(Miss::Refused { at: start }),
    };
    cur.step(1);
    let inner_start = cur.pos();
    let mut last_escaped_close: Option<usize> = None;

    while let Some(b) = cur.peek() {
        let pos = cur.pos();
        if b == b'\\' {
            if cur.peek_rel(1) == Some(close) {
                last_escaped_close = Some(pos + 1);
                cur.step(2);
                continue;
            }
            if cur.peek_rel(1).is_some_and(|n| n.is_ascii_punctuation()) {
                cur.step(2);
                continue;
            }
        }
        if b == close {
            let raw = store.slice_str(Bounds::new(inner_start, pos));
            return Ok((decode_string_content(&raw, true, true), pos + 1));
        }
        if open == b'(' && b == b'(' {
            if let Some(esc_close_pos) = last_escaped_close {
                let raw = store.slice_str(Bounds::new(inner_start, esc_close_pos));
                return Ok((decode_string_content(&raw, true, true), esc_close_pos + 1));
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
                    let raw = store.slice_str(Bounds::new(inner_start, esc_close_pos));
                    return Ok((decode_string_content(&raw, true, true), esc_close_pos + 1));
                }
                return Err(Miss::Refused { at: look.pos() });
            }
            continue;
        }
        cur.step(1);
    }

    if let Some(esc_close_pos) = last_escaped_close {
        let raw = store.slice_str(Bounds::new(inner_start, esc_close_pos));
        return Ok((decode_string_content(&raw, true, true), esc_close_pos + 1));
    }
    Err(Miss::Exhausted { read_to: cur.pos() })
}

pub const fn is_block_id_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-'
}

pub const fn is_block_id_start(byte: u8) -> bool {
    is_block_id_char(byte)
}

pub const fn is_block_id_cont(byte: u8) -> bool {
    is_block_id_char(byte)
}

/// Scans `#id#` followed only by optional `' '` / `'\t'` up to `line_end_no_eol`,
/// returning `(id_bounds, id_name)`.
pub fn scan_block_id_token(
    store: &TextStore,
    start: usize,
    line_end_no_eol: usize,
) -> Option<(Bounds, String)> {
    let mut cur = store.cursor_in(Bounds::new(start, line_end_no_eol));
    if cur.peek() != Some(b'#') {
        return None;
    }
    cur.step(1);
    let id_start = cur.pos();
    let first = cur.peek()?;
    if !is_block_id_start(first) {
        return None;
    }
    cur.step(1);
    while cur.peek().is_some_and(is_block_id_cont) {
        cur.step(1);
    }
    let id_end = cur.pos();
    if cur.peek() != Some(b'#') {
        return None;
    }
    cur.step(1);
    let token_end = cur.pos();
    if !is_blank_range(store, token_end, line_end_no_eol) {
        return None;
    }
    Some((
        Bounds::new(start, token_end),
        store.slice_str(Bounds::new(id_start, id_end)),
    ))
}

/// `CommonMark` HTML block kind (`1..=7`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum HtmlFlowKind {
    RawTag = 1,
    Comment = 2,
    Instruction = 3,
    Declaration = 4,
    Cdata = 5,
    BasicTag = 6,
    CompleteTag = 7,
}

impl HtmlFlowKind {
    pub const fn code(self) -> u8 {
        self as u8
    }

    pub const fn from_code(code: u8) -> Option<Self> {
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

    pub const fn can_interrupt_prose(self) -> bool {
        !matches!(self, Self::CompleteTag)
    }

    pub const fn closes_on_blank(self) -> bool {
        matches!(self, Self::BasicTag | Self::CompleteTag)
    }
}

/// Checks whether `[start, line_end_no_eol)` opens a `CommonMark` HTML block (`1..=7`),
/// returning `(kind, already_closed_on_open_line)`.
pub fn scan_html_flow_open(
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
            let after_open = start + 4;
            let closed = line_contains_bytes(store, start + 2, line_end_no_eol, b"-->");
            let _ = after_open;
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

    // Condition 1: `<pre`, `<script`, `<style`, `<textarea` (opening only!)
    if !closing
        && tag_len <= HTML_RAW_SIZE_MAX
        && HTML_RAW_NAMES.contains(&tag_str)
        && matches!(next, None | Some(b' ' | b'\t' | b'>'))
    {
        let closed = line_closes_html_raw(store, cur.pos(), line_end_no_eol);
        return Some((HtmlFlowKind::RawTag, closed));
    }

    // Condition 6: `<tag` or `</tag` in `HTML_BLOCK_NAMES` followed by space, tab, EOL, `>`, or `/>`
    if tag_len <= 16
        && HTML_BLOCK_NAMES.binary_search(&tag_str).is_ok()
        && (matches!(next, None | Some(b' ' | b'\t' | b'>'))
            || (next == Some(b'/') && cur.peek_rel(1) == Some(b'>')))
    {
        return Some((HtmlFlowKind::BasicTag, false));
    }

    // Condition 7: complete single-line open tag or close tag followed only by spaces/tabs
    if !prose_open {
        if let Ok(tag_end) = scan_html_tag_alone(store, start, line_end_no_eol) {
            if is_blank_range(store, tag_end, line_end_no_eol) {
                return Some((HtmlFlowKind::CompleteTag, false));
            }
        }
    }
    None
}

/// Checks whether a line `[from, line_end_no_eol)` closes an open HTML block of `kind`.
pub fn html_flow_closes_on_line(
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

/// Scans a single-line or multi-line HTML open/close tag starting at `<` (`start`),
/// returning the byte offset immediately past `>`.
pub fn scan_html_tag_alone(store: &TextStore, start: usize, limit: usize) -> Result<usize, Miss> {
    let mut cur = store.cursor_in(Bounds::new(start, limit));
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
            Some(b'>') => {
                cur.step(1);
                Ok(cur.pos())
            }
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
            Some(b'>') => {
                cur.step(1);
                return Ok(cur.pos());
            }
            Some(b'/') => {
                cur.step(1);
                return match cur.peek() {
                    None => Err(Miss::Exhausted { read_to: cur.pos() }),
                    Some(b'>') => {
                        cur.step(1);
                        Ok(cur.pos())
                    }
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

/// Checks if `text` is a single HTML comment `<!-- ... -->` surrounded only by
/// ASCII whitespace, returning the inner byte range `open_end..close_start`
/// (matching `html_flow::comment`).
pub fn sole_html_comment_body(text: &str) -> Option<Bounds> {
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

/// Reads `bounds` from `store` while omitting any overlapping ranges in sorted `holes`.
pub fn slice_without_holes(store: &TextStore, bounds: Bounds, holes: &[Bounds]) -> String {
    if bounds.start >= bounds.end {
        return String::new();
    }
    if holes.is_empty() {
        return store.slice_str(bounds);
    }
    let mut out = String::with_capacity(bounds.end - bounds.start);
    let mut pos = bounds.start;
    let first = holes.partition_point(|h| h.end <= pos);
    for hole in &holes[first..] {
        if hole.start >= bounds.end {
            break;
        }
        if pos < hole.start {
            out.push_str(&store.slice_str(Bounds::new(pos, hole.start.min(bounds.end))));
        }
        pos = pos.max(hole.end);
    }
    if pos < bounds.end {
        out.push_str(&store.slice_str(Bounds::new(pos, bounds.end)));
    }
    out
}

/// Scans `[ ]`, `[x]`, `[X]`, `[?]`, or `[-]` followed by `1+ (' ' | '\t')` inside `[start, line_end_no_eol)`,
/// returning `(status, bracket_bounds, after_spaces_pos)`.
pub fn scan_task_check_prefix(
    store: &TextStore,
    start: usize,
    line_end_no_eol: usize,
) -> Option<(crate::ast::Status, Bounds, usize)> {
    let mut cur = store.cursor_in(Bounds::new(start, line_end_no_eol));
    if cur.left() < 4 || cur.peek() != Some(b'[') || cur.peek_rel(2) != Some(b']') {
        return None;
    }
    let status = match cur.peek_rel(1)? {
        b' ' => crate::ast::Status::Open,
        b'x' | b'X' => crate::ast::Status::Done,
        b'?' => crate::ast::Status::Question,
        b'-' => crate::ast::Status::Cancelled,
        _ => return None,
    };
    if !matches!(cur.peek_rel(3), Some(b' ' | b'\t')) {
        return None;
    }
    let check_bounds = Bounds::new(start, start + 3);
    cur.step(4);
    while matches!(cur.peek(), Some(b' ' | b'\t')) {
        cur.step(1);
    }
    Some((status, check_bounds, cur.pos()))
}

/// Checks whether `[start, line_end_no_eol)` forms a thematic break (`3+` matching `*`, `-`, or `_`
/// interspersed exclusively with `' ' | '\t'`), returning `(marker_byte, marker_count)`.
pub fn is_thematic_break_line(
    store: &TextStore,
    start: usize,
    line_end_no_eol: usize,
) -> Option<(u8, usize)> {
    let mut cur = store.cursor_in(Bounds::new(start, line_end_no_eol));
    let marker = cur.peek()?;
    if !matches!(marker, b'*' | b'-' | b'_') {
        return None;
    }
    let mut count = 0usize;
    while let Some(b) = cur.peek() {
        if b == marker {
            count += 1;
            cur.step(1);
        } else if matches!(b, b' ' | b'\t') {
            cur.step(1);
        } else {
            return None;
        }
    }
    (count >= 3).then_some((marker, count))
}

/// Parsed link reference definition (`[label]: destination "title" {attrs}`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParsedRefDef {
    pub label_outer: Bounds,
    pub label_norm: String,
    pub destination: String,
    pub dest_bounds: Bounds,
    pub title: Option<(String, Bounds)>,
    pub attrs: Option<(ParsedAttrs, Bounds)>,
    pub next_pos: usize,
    pub read_to: usize,
}

fn step_line_end_and_holes(
    store: &TextStore,
    mut pos: usize,
    limit: usize,
    holes: &[Bounds],
) -> usize {
    if pos < limit {
        if store.byte_at(pos) == Some(b'\r') {
            pos += 1;
            if pos < limit && store.byte_at(pos) == Some(b'\n') {
                pos += 1;
            }
        } else if store.byte_at(pos) == Some(b'\n') {
            pos += 1;
        }
    }
    let idx = holes.partition_point(|h| h.end <= pos);
    for h in &holes[idx..] {
        if h.start <= pos && pos < h.end {
            pos = h.end.min(limit);
        } else {
            break;
        }
    }
    pos
}

fn skip_ws_max_one_eol(
    store: &TextStore,
    mut pos: usize,
    limit: usize,
    holes: &[Bounds],
) -> (usize, bool, bool) {
    let mut saw_ws = false;
    let mut saw_eol = false;
    while pos < limit {
        match store.byte_at(pos) {
            Some(b' ' | b'\t') => {
                saw_ws = true;
                pos += 1;
            }
            Some(b'\r' | b'\n') if !saw_eol => {
                saw_ws = true;
                saw_eol = true;
                pos = step_line_end_and_holes(store, pos, limit, holes);
            }
            _ => break,
        }
    }
    (pos, saw_ws, saw_eol)
}

fn at_line_end_or_limit(store: &TextStore, pos: usize, limit: usize) -> Option<usize> {
    let ws_end = skip_spaces_tabs(store, pos, limit);
    if ws_end >= limit {
        return Some(limit);
    }
    match store.byte_at(ws_end) {
        Some(b'\n') => Some((ws_end + 1).min(limit)),
        Some(b'\r') => {
            if ws_end + 1 < limit && store.byte_at(ws_end + 1) == Some(b'\n') {
                Some(ws_end + 2)
            } else {
                Some(ws_end + 1)
            }
        }
        _ => None,
    }
}

/// Scans a `CommonMark` link reference definition (`[label]: dest "title" {attrs}`) at `bounds.start`
/// within `bounds`, omitting container prefix `holes` across continuation lines and implementing
/// `CommonMark`'s exact backtrack to untitled/unattributed definition when a line-broken title or
/// attributes suffix is followed by non-blank trailing characters.
pub fn scan_reference_def(
    store: &TextStore,
    bounds: Bounds,
    holes: &[Bounds],
    allow_attrs: bool,
) -> Result<ParsedRefDef, Miss> {
    let limit = bounds.end;
    let mut pos = skip_spaces_tabs(store, bounds.start, limit);
    if store.byte_at(pos) != Some(b'[') {
        return Err(Miss::Refused { at: pos });
    }

    // Scan `[label]` skipping `holes` across line breaks while counting scalars <= 999.
    let label_start = pos;
    pos += 1;
    let inner_start = pos;
    let mut scalars = 0usize;
    let mut has_ink = false;
    let mut after_eol = false;
    let label_inner_end;

    loop {
        if pos >= limit {
            return Err(Miss::Exhausted { read_to: pos });
        }
        let idx = holes.partition_point(|h| h.end <= pos);
        if let Some(h) = holes.get(idx) {
            if h.start <= pos && pos < h.end {
                pos = h.end.min(limit);
                continue;
            }
        }
        let Some(b) = store.byte_at(pos) else {
            return Err(Miss::Exhausted { read_to: pos });
        };
        if after_eol {
            if matches!(b, b' ' | b'\t') {
                pos += 1;
                continue;
            }
            after_eol = false;
        }
        if b == b']' {
            label_inner_end = pos;
            pos += 1;
            break;
        }
        if b == b'[' {
            return Err(Miss::Refused { at: pos });
        }
        if matches!(b, b'\r' | b'\n') {
            pos = step_line_end_and_holes(store, pos, limit, holes);
            after_eol = true;
            continue;
        }
        if b == b'\\' {
            has_ink = true;
            scalars += 1;
            if scalars > LINK_REFERENCE_SIZE_MAX {
                return Err(Miss::Refused { at: pos });
            }
            pos += 1;
            if pos < limit && matches!(store.byte_at(pos), Some(b'[' | b']' | b'\\')) {
                scalars += 1;
                if scalars > LINK_REFERENCE_SIZE_MAX {
                    return Err(Miss::Refused { at: pos });
                }
                pos += 1;
            }
            continue;
        }
        if !matches!(b, b' ' | b'\t') {
            has_ink = true;
        }
        if (b & 0xC0) != 0x80 {
            scalars += 1;
            if scalars > LINK_REFERENCE_SIZE_MAX {
                return Err(Miss::Refused { at: pos });
            }
        }
        pos += 1;
    }

    if !has_ink {
        return Err(Miss::Refused { at: pos });
    }
    let label_outer = Bounds::new(label_start, pos);
    if store.byte_at(pos) != Some(b':') {
        return Err(Miss::Refused { at: pos });
    }
    pos += 1;

    let (dest_pos, _, _) = skip_ws_max_one_eol(store, pos, limit, holes);
    let dest_was_bracketed = store.byte_at(dest_pos) == Some(b'<');
    let (destination, after_dest) = scan_destination(store, dest_pos, limit, false)?;
    let dest_bounds = Bounds::new(dest_pos, after_dest);
    let mut max_read = after_dest;

    // Fallback checkpoint immediately after destination (valid iff destination ends the line).
    let dest_line_next = at_line_end_or_limit(store, after_dest, limit);

    let (after_dest_ws, saw_ws_after_dest, eol_before_title) =
        skip_ws_max_one_eol(store, after_dest, limit, holes);
    max_read = max_read.max(after_dest_ws);

    let mut chosen_title: Option<(String, Bounds)> = None;
    let mut pos_after_title = after_dest;
    let mut line_next_after_title: Option<usize> = None;

    if saw_ws_after_dest
        && after_dest_ws < limit
        && matches!(store.byte_at(after_dest_ws), Some(b'"' | b'\'' | b'('))
    {
        let title_limit = bound_until_blank_line(store, after_dest_ws, limit, holes);
        let has_hole = range_intersects_holes(Bounds::new(after_dest_ws, title_limit), holes);
        let parsed_title = if has_hole {
            let title_raw =
                slice_without_holes(store, Bounds::new(after_dest_ws, title_limit), holes);
            let temp_store = TextStore::from_text(&title_raw);
            scan_title(&temp_store, 0, title_raw.len(), false)
                .ok()
                .map(|(val, rel_end)| {
                    let abs_end = map_holeless_offset(
                        Bounds::new(after_dest_ws, title_limit),
                        holes,
                        rel_end,
                    );
                    (val, abs_end)
                })
        } else {
            scan_title(store, after_dest_ws, title_limit, false).ok()
        };
        if let Some((title_val, abs_end)) = parsed_title {
            max_read = max_read.max(abs_end);
            let direct_eol = at_line_end_or_limit(store, abs_end, limit);
            chosen_title = Some((title_val, Bounds::new(after_dest_ws, abs_end)));
            pos_after_title = abs_end;
            line_next_after_title = direct_eol;
        }
    }

    // Try optional `{attrs}` when `allow_attrs` is enabled.
    if allow_attrs {
        let probe_from = if chosen_title.is_some() {
            pos_after_title
        } else {
            after_dest
        };
        let (attr_ws_pos, saw_ws_for_attr, _) =
            skip_ws_max_one_eol(store, probe_from, limit, holes);
        max_read = max_read.max(attr_ws_pos);
        if (saw_ws_for_attr || chosen_title.is_some() || dest_was_bracketed)
            && store.byte_at(attr_ws_pos) == Some(b'{')
        {
            let attr_limit = bound_until_blank_line(store, attr_ws_pos, limit, holes);
            let has_hole = range_intersects_holes(Bounds::new(attr_ws_pos, attr_limit), holes);
            let cand_attr = if has_hole {
                let attr_raw =
                    slice_without_holes(store, Bounds::new(attr_ws_pos, attr_limit), holes);
                let temp_store = TextStore::from_text(&attr_raw);
                scan_attributes(&temp_store, 0, attr_raw.len(), false)
                    .ok()
                    .map(|mut pa| {
                        pa.end_pos = map_holeless_offset(
                            Bounds::new(attr_ws_pos, attr_limit),
                            holes,
                            pa.end_pos,
                        );
                        pa
                    })
            } else {
                scan_attributes(store, attr_ws_pos, attr_limit, false).ok()
            };
            if let Some(parsed_attr) = cand_attr {
                let abs_attr_end = parsed_attr.end_pos;
                max_read = max_read.max(abs_attr_end);
                if let Some(next_line) = at_line_end_or_limit(store, abs_attr_end, limit) {
                    let raw_label = slice_without_holes(
                        store,
                        Bounds::new(inner_start, label_inner_end),
                        holes,
                    );
                    return Ok(ParsedRefDef {
                        label_outer,
                        label_norm: crate::util::classes::normalize_label(&raw_label),
                        destination,
                        dest_bounds,
                        title: chosen_title,
                        attrs: Some((parsed_attr, Bounds::new(attr_ws_pos, abs_attr_end))),
                        next_pos: next_line,
                        read_to: max_read.max(next_line),
                    });
                }
            }
        }
    }

    if let (Some(title_pair), Some(next_line)) = (chosen_title.clone(), line_next_after_title) {
        let raw_label =
            slice_without_holes(store, Bounds::new(inner_start, label_inner_end), holes);
        return Ok(ParsedRefDef {
            label_outer,
            label_norm: crate::util::classes::normalize_label(&raw_label),
            destination,
            dest_bounds,
            title: Some(title_pair),
            attrs: None,
            next_pos: next_line,
            read_to: max_read.max(next_line),
        });
    }

    // If title failed to end at EOL (or failed to parse on a new line), fall back to untitled
    // definition iff destination itself ended at EOL/EOF (`eol_before_title || dest_line_next.is_some()`).
    if chosen_title.is_none() || eol_before_title {
        if let Some(next_line) = dest_line_next {
            let raw_label =
                slice_without_holes(store, Bounds::new(inner_start, label_inner_end), holes);
            return Ok(ParsedRefDef {
                label_outer,
                label_norm: crate::util::classes::normalize_label(&raw_label),
                destination,
                dest_bounds,
                title: None,
                attrs: None,
                next_pos: next_line,
                read_to: max_read.max(next_line),
            });
        }
    }

    Err(Miss::Refused {
        at: max_read.min(limit),
    })
}

fn range_intersects_holes(bounds: Bounds, holes: &[Bounds]) -> bool {
    let first = holes.partition_point(|h| h.end <= bounds.start);
    holes.get(first).is_some_and(|h| h.start < bounds.end)
}

fn bound_until_blank_line(
    store: &TextStore,
    start: usize,
    limit: usize,
    holes: &[Bounds],
) -> usize {
    let mut pos = start;
    while pos < limit {
        let next_eol = store.next_line_end(pos).min(limit);
        let content_start = {
            let idx = holes.partition_point(|h| h.end <= pos);
            let mut p = pos;
            for h in &holes[idx..] {
                if h.start <= p && p < h.end {
                    p = h.end.min(next_eol);
                } else {
                    break;
                }
            }
            p
        };
        if pos > start && is_blank_range(store, content_start, next_eol) {
            return pos;
        }
        if next_eol <= pos {
            break;
        }
        pos = next_eol;
    }
    limit
}

fn map_holeless_offset(bounds: Bounds, holes: &[Bounds], mut rel: usize) -> usize {
    if holes.is_empty() {
        return (bounds.start + rel).min(bounds.end);
    }
    let mut pos = bounds.start;
    let first = holes.partition_point(|h| h.end <= pos);
    for hole in &holes[first..] {
        if hole.start >= bounds.end {
            break;
        }
        let avail = hole.start.saturating_sub(pos);
        if rel < avail {
            return pos + rel;
        }
        rel -= avail;
        pos = pos.max(hole.end);
    }
    (pos + rel).min(bounds.end)
}

/// Simulates active container continuation (`BLOCK_QUOTE`, `LIST_ITEM`, `FOOTNOTE_DEF`,
/// `DIRECTIVE_CONTAINER`, `DEFINITION_BODY`) across `line` without mutating state.
///
/// Returns `Some(LinePos)` after all active containers' continuation prefixes if every
/// container in `containers` continues on `line` (and none closes via `:::`), or `None`
/// if any container fails to continue or closes on `line`.
pub fn continue_containers_on_line(
    store: &TextStore,
    line: Bounds,
    containers: &[crate::contract::ElemState],
) -> Option<LinePos> {
    use crate::contract::RuleId;
    let line_no_eol = strip_line_end(store, line);
    let mut lp = LinePos::new(line.start, 1, 0);
    for frame in containers {
        match frame.rule {
            RuleId::BLOCK_QUOTE => {
                let (indent, non_blank) = scan_indent_at(store, line_no_eol, lp);
                if indent >= TAB_SIZE || store.byte_at(non_blank.pos) != Some(b'>') {
                    return None;
                }
                let after_ket = LinePos::new(non_blank.pos + 1, non_blank.col + 1, 0);
                let (_, next_lp) = consume_indent_cols(store, line_no_eol, after_ket, 0, 1)
                    .unwrap_or((0, after_ket));
                lp = next_lp;
            }
            RuleId::LIST_ITEM => {
                let need = frame.word_a as usize;
                let blank_initial = (frame.flag & 1) != 0;
                if is_blank_range(store, lp.pos, line_no_eol) {
                    if blank_initial {
                        return None;
                    }
                    let (_, next_lp) =
                        consume_indent_cols(store, line_no_eol, lp, 0, need).unwrap_or((0, lp));
                    lp = next_lp;
                } else {
                    let (_, next_lp) = consume_indent_cols(store, line_no_eol, lp, need, need)?;
                    lp = next_lp;
                }
            }
            RuleId::FOOTNOTE_DEF => {
                if is_blank_range(store, lp.pos, line_no_eol) {
                    let (_, next_lp) =
                        consume_indent_cols(store, line_no_eol, lp, 0, TAB_SIZE).unwrap_or((0, lp));
                    lp = next_lp;
                } else {
                    let (_, next_lp) =
                        consume_indent_cols(store, line_no_eol, lp, TAB_SIZE, TAB_SIZE)?;
                    lp = next_lp;
                }
            }
            RuleId::DIRECTIVE_CONTAINER => {
                let open_colons = (frame.word_a as usize).max(3);
                let (indent, non_blank) = scan_indent_at(store, line_no_eol, lp);
                if indent < TAB_SIZE && store.byte_at(non_blank.pos) == Some(b':') {
                    let mut cur = store.cursor_in(Bounds::new(non_blank.pos, line_no_eol));
                    let mut colons = 0usize;
                    while cur.peek() == Some(b':') {
                        colons += 1;
                        cur.step(1);
                    }
                    if colons >= open_colons && is_blank_range(store, cur.pos(), line_no_eol) {
                        return None;
                    }
                }
            }
            RuleId::DEFINITION_BODY => {
                let need = frame.word_a as usize;
                if is_blank_range(store, lp.pos, line_no_eol) {
                    let (_, next_lp) =
                        consume_indent_cols(store, line_no_eol, lp, 0, need).unwrap_or((0, lp));
                    lp = next_lp;
                } else {
                    let (_, next_lp) = consume_indent_cols(store, line_no_eol, lp, need, need)?;
                    lp = next_lp;
                }
            }
            _ => {}
        }
    }
    Some(lp)
}

/// How pipe characters separate trailing `|WxH` / `|W` dimensions on an embed label.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PipeMode {
    /// Cross-embed (`![[target|100x200]]`): `|` or `\|`.
    Cross,
    /// Image (`![alt|100x200](url)`): unescaped `|`.
    Image,
    /// Image inside a GFM table cell: `\|` is unpiped to `|` first.
    Cell,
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
            PipeMode::Cell => slashes > 0 && slashes.is_multiple_of(2),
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

/// Replaces `\|` with `|` when `in_cell` is `true` (matching `to_ast::unpiped`).
pub fn unpipe_cell(text: &str, in_cell: bool) -> String {
    if in_cell && text.contains("\\|") {
        text.replace("\\|", "|")
    } else {
        text.to_string()
    }
}

/// Converts `\ ` into `\u{a0}` inside `Text` descendants of a `Superscript` or `Subscript`
/// without entering nested `Footnote` content (matching `to_ast::script_text`).
pub fn script_nbsp_in_nodes(nodes: &mut [Node]) {
    let mut stack: Vec<&mut Node> = nodes.iter_mut().collect();
    while let Some(node) = stack.pop() {
        match &mut node.kind {
            crate::ast::Kind::Text { literal } => {
                if literal.contains("\\ ") {
                    *literal = literal.replace("\\ ", "\u{a0}");
                }
            }
            crate::ast::Kind::Footnote { .. } => {}
            _ => stack.extend(node.owned_mut()),
        }
    }
}

/// Returns whether `bytes` (inside `<...>`) is a valid `CommonMark` URI autolink.
pub fn is_valid_uri_autolink(bytes: &[u8]) -> bool {
    let Some(colon) = bytes.iter().position(|&b| b == b':') else {
        return false;
    };
    if !(2..=AUTOLINK_SCHEME_SIZE_MAX).contains(&colon) || !bytes[0].is_ascii_alphabetic() {
        return false;
    }
    bytes[1..colon]
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'))
}

const fn is_email_atext(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'/'
                | b'='
                | b'?'
                | b'^'
                | b'_'
                | b'`'
                | b'{'
                | b'|'
                | b'}'
                | b'~'
                | b'.'
                | b'-'
        )
}

/// Returns whether `bytes` (inside `<...>`) is a valid `CommonMark` email autolink.
pub fn is_valid_email_autolink(bytes: &[u8]) -> bool {
    let Some(at) = bytes.iter().position(|&b| b == b'@') else {
        return false;
    };
    if at == 0 || at + 1 >= bytes.len() {
        return false;
    }
    if !bytes[..at].iter().all(|&b| is_email_atext(b)) {
        return false;
    }
    let domain = &bytes[at + 1..];
    for label in domain.split(|&b| b == b'.') {
        if label.is_empty()
            || label.len() > AUTOLINK_DOMAIN_SIZE_MAX
            || !label[0].is_ascii_alphanumeric()
            || !label[label.len() - 1].is_ascii_alphanumeric()
            || !label
                .iter()
                .all(|&b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
    }
    true
}

/// Classifies `bytes` (inside `<...>` after `find_autolink_stop` stops at `>`)
/// as `Some(false)` for a URI autolink, `Some(true)` for an email autolink, or `None`.
pub fn match_autolink_kind(bytes: &[u8]) -> Option<bool> {
    if is_valid_uri_autolink(bytes) {
        Some(false)
    } else if is_valid_email_autolink(bytes) {
        Some(true)
    } else {
        None
    }
}
