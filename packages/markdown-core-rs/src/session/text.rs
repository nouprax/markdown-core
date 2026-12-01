//! Persistent B-tree rope (`TextStore`) and coordinate mapping (`PositionMap`).
//!
//! Stores document UTF-8 bytes in shared immutable leaf chunks (`512..=2048` bytes)
//! organized in a fixed-depth 64-way persistent B-tree with zero recursive types
//! (preventing unbounded call-stack drop glue) and associative `(bytes, utf16,
//! breaks, starts_lf, ends_cr)` summaries for `O(log n)` byte/line/UTF-16 queries.

use crate::ast::Bounds;
use crate::session::{CommittedEdit, Edit, Position, Revision, Scope, SessionError, Side, Unit};
use std::sync::Arc;

const LEAF_AIM: usize = 1024;
const LEAF_MAX: usize = 2048;
const FANOUT_MAX: usize = 64;

/// Associative monoid summary over a slice of UTF-8 text.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TextStats {
    pub bytes: usize,
    pub utf16: usize,
    pub breaks: usize,
    pub starts_lf: bool,
    pub ends_cr: bool,
}

impl TextStats {
    pub fn from_bytes(slice: &[u8]) -> Self {
        if slice.is_empty() {
            return Self::default();
        }
        let mut utf16 = 0usize;
        let mut breaks = 0usize;
        let mut idx = 0usize;
        while idx < slice.len() {
            let b = slice[idx];
            if b == b'\r' {
                breaks += 1;
                utf16 += 1;
                if idx + 1 < slice.len() && slice[idx + 1] == b'\n' {
                    utf16 += 1;
                    idx += 2;
                    continue;
                }
                idx += 1;
            } else if b == b'\n' {
                breaks += 1;
                utf16 += 1;
                idx += 1;
            } else if b < 0x80 {
                utf16 += 1;
                idx += 1;
            } else if b < 0xE0 {
                utf16 += 1;
                idx += 2;
            } else if b < 0xF0 {
                utf16 += 1;
                idx += 3;
            } else {
                utf16 += 2;
                idx += 4;
            }
        }
        Self {
            bytes: slice.len(),
            utf16,
            breaks,
            starts_lf: slice[0] == b'\n',
            ends_cr: slice[slice.len() - 1] == b'\r',
        }
    }

    #[must_use]
    pub fn combine(self, right: Self) -> Self {
        if self.bytes == 0 {
            return right;
        }
        if right.bytes == 0 {
            return self;
        }
        let fused_crlf = usize::from(self.ends_cr && right.starts_lf);
        Self {
            bytes: self.bytes + right.bytes,
            utf16: self.utf16 + right.utf16,
            breaks: self.breaks + right.breaks - fused_crlf,
            starts_lf: self.starts_lf,
            ends_cr: right.ends_cr,
        }
    }
}

#[derive(Clone, Debug)]
pub struct TextLeaf {
    pub stats: TextStats,
    pub data: Box<[u8]>,
}

impl TextLeaf {
    pub fn new(slice: &[u8]) -> Arc<Self> {
        Arc::new(Self {
            stats: TextStats::from_bytes(slice),
            data: slice.to_vec().into_boxed_slice(),
        })
    }
}

#[derive(Clone, Debug)]
struct TextNode1 {
    stats: TextStats,
    items: Vec<Arc<TextLeaf>>,
}

impl TextNode1 {
    fn from_leaves(items: Vec<Arc<TextLeaf>>) -> Arc<Self> {
        let mut stats = TextStats::default();
        for item in &items {
            stats = stats.combine(item.stats);
        }
        Arc::new(Self { stats, items })
    }
}

#[derive(Clone, Debug)]
struct TextNode2 {
    stats: TextStats,
    items: Vec<Arc<TextNode1>>,
}

impl TextNode2 {
    fn from_nodes(items: Vec<Arc<TextNode1>>) -> Arc<Self> {
        let mut stats = TextStats::default();
        for item in &items {
            stats = stats.combine(item.stats);
        }
        Arc::new(Self { stats, items })
    }
}

/// Persistent chunked UTF-8 rope supporting `O(log n)` indexing and zero-copy suffix sharing.
#[derive(Clone, Debug, Default)]
pub struct TextStore {
    stats: TextStats,
    roots: Vec<Arc<TextNode2>>,
}

impl TextStore {
    /// Construct a chunked persistent `TextStore` from a UTF-8 string slice.
    pub fn from_text(source: &str) -> Self {
        let leaves = chunk_bytes(source.as_bytes());
        Self::from_leaves(leaves)
    }

    fn from_leaves(leaves: Vec<Arc<TextLeaf>>) -> Self {
        if leaves.is_empty() {
            return Self::default();
        }
        let mut n1_list = Vec::with_capacity(leaves.len().div_ceil(FANOUT_MAX));
        let mut cur1 = Vec::with_capacity(FANOUT_MAX);
        for leaf in leaves {
            cur1.push(leaf);
            if cur1.len() == FANOUT_MAX {
                n1_list.push(TextNode1::from_leaves(core::mem::take(&mut cur1)));
                cur1 = Vec::with_capacity(FANOUT_MAX);
            }
        }
        if !cur1.is_empty() {
            n1_list.push(TextNode1::from_leaves(cur1));
        }

        let mut roots = Vec::with_capacity(n1_list.len().div_ceil(FANOUT_MAX));
        let mut cur2 = Vec::with_capacity(FANOUT_MAX);
        for n1 in n1_list {
            cur2.push(n1);
            if cur2.len() == FANOUT_MAX {
                roots.push(TextNode2::from_nodes(core::mem::take(&mut cur2)));
                cur2 = Vec::with_capacity(FANOUT_MAX);
            }
        }
        if !cur2.is_empty() {
            roots.push(TextNode2::from_nodes(cur2));
        }
        Self::from_roots(roots)
    }

    fn from_roots(roots: Vec<Arc<TextNode2>>) -> Self {
        let mut stats = TextStats::default();
        for r in &roots {
            stats = stats.combine(r.stats);
        }
        Self { stats, roots }
    }

    /// Total UTF-8 byte count (`O(1)`).
    pub fn len_bytes(&self) -> usize {
        self.stats.bytes
    }

    /// Total UTF-16 code unit count (`O(1)`).
    pub fn len_utf16(&self) -> usize {
        self.stats.utf16
    }

    /// Total 1-based line count (`O(1)`).
    pub fn line_count(&self) -> usize {
        self.stats.breaks + 1
    }

    /// True if the text has zero bytes.
    pub fn is_vacant(&self) -> bool {
        self.stats.bytes == 0
    }

    /// Inspect a single byte at `offset` in `O(log n)`.
    pub fn byte_at(&self, offset: usize) -> Option<u8> {
        if offset >= self.stats.bytes {
            return None;
        }
        let (leaf, rel) = self.locate_leaf(offset)?;
        Some(leaf.data[rel])
    }

    /// Check whether `offset` falls on a valid UTF-8 scalar border in `O(log n)`.
    pub fn is_char_border(&self, offset: usize) -> bool {
        if offset == 0 || offset == self.stats.bytes {
            return true;
        }
        if offset > self.stats.bytes {
            return false;
        }
        match self.byte_at(offset) {
            Some(b) => (b & 0xC0) != 0x80,
            None => false,
        }
    }

    fn locate_leaf(&self, offset: usize) -> Option<(&Arc<TextLeaf>, usize)> {
        if offset >= self.stats.bytes {
            return None;
        }
        let mut rem = offset;
        let mut r_idx = 0;
        while r_idx < self.roots.len() && rem >= self.roots[r_idx].stats.bytes {
            rem -= self.roots[r_idx].stats.bytes;
            r_idx += 1;
        }
        let n2 = self.roots.get(r_idx)?;
        let mut i1 = 0;
        while i1 < n2.items.len() && rem >= n2.items[i1].stats.bytes {
            rem -= n2.items[i1].stats.bytes;
            i1 += 1;
        }
        let n1 = n2.items.get(i1)?;
        let mut i0 = 0;
        while i0 < n1.items.len() && rem >= n1.items[i0].stats.bytes {
            rem -= n1.items[i0].stats.bytes;
            i0 += 1;
        }
        let leaf = n1.items.get(i0)?;
        Some((leaf, rem))
    }

    /// Copy `[bounds.start, bounds.end)` into `out` in `O(log n + bounds.len())`.
    pub fn read_into(&self, bounds: Bounds, out: &mut Vec<u8>) {
        let start = bounds.start.min(self.stats.bytes);
        let end = bounds.end.min(self.stats.bytes);
        if start >= end {
            return;
        }
        out.reserve(end - start);
        let mut pos = 0usize;
        for n2 in &self.roots {
            let n2_end = pos + n2.stats.bytes;
            if n2_end <= start {
                pos = n2_end;
                continue;
            }
            if pos >= end {
                break;
            }
            for n1 in &n2.items {
                let n1_end = pos + n1.stats.bytes;
                if n1_end <= start {
                    pos = n1_end;
                    continue;
                }
                if pos >= end {
                    break;
                }
                for leaf in &n1.items {
                    let l_end = pos + leaf.stats.bytes;
                    if l_end <= start {
                        pos = l_end;
                        continue;
                    }
                    if pos >= end {
                        break;
                    }
                    let from = start.saturating_sub(pos);
                    let to = (end - pos).min(leaf.data.len());
                    out.extend_from_slice(&leaf.data[from..to]);
                    pos = l_end;
                }
            }
        }
    }

    /// Read `[bounds.start, bounds.end)` as a `String` without flattening the rest of the rope.
    pub fn slice_str(&self, bounds: Bounds) -> String {
        let mut buf = Vec::new();
        self.read_into(bounds, &mut buf);
        String::from_utf8(buf).expect("valid UTF-8 slice")
    }

    /// Check if `[bounds.start, bounds.end)` equals `expected` without allocating.
    pub fn slice_eq(&self, bounds: Bounds, expected: &[u8]) -> bool {
        if bounds.end < bounds.start
            || bounds.end > self.stats.bytes
            || (bounds.end - bounds.start) != expected.len()
        {
            return false;
        }
        if expected.is_empty() {
            return true;
        }
        let start = bounds.start;
        let end = bounds.end;
        let mut pos = 0usize;
        let mut checked = 0usize;
        for n2 in &self.roots {
            if pos + n2.stats.bytes <= start {
                pos += n2.stats.bytes;
                continue;
            }
            if pos >= end {
                break;
            }
            for n1 in &n2.items {
                if pos + n1.stats.bytes <= start {
                    pos += n1.stats.bytes;
                    continue;
                }
                if pos >= end {
                    break;
                }
                for leaf in &n1.items {
                    let l_end = pos + leaf.stats.bytes;
                    if l_end <= start {
                        pos = l_end;
                        continue;
                    }
                    if pos >= end {
                        break;
                    }
                    let from = start.saturating_sub(pos);
                    let to = (end - pos).min(leaf.data.len());
                    let piece = &leaf.data[from..to];
                    if &expected[checked..(checked + piece.len())] != piece {
                        return false;
                    }
                    checked += piece.len();
                    pos = l_end;
                }
            }
        }
        checked == expected.len()
    }

    /// Export full document text (explicit `O(n)` operation).
    pub fn full_text(&self) -> String {
        self.slice_str(Bounds::new(0, self.stats.bytes))
    }

    /// Find the byte offset immediately after the physical line ending starting at or after `from`.
    pub fn next_line_end(&self, from: usize) -> usize {
        if from >= self.stats.bytes {
            return self.stats.bytes;
        }
        let mut pos = 0usize;
        let mut saw_cr = false;
        for n2 in &self.roots {
            if pos + n2.stats.bytes <= from {
                pos += n2.stats.bytes;
                continue;
            }
            for n1 in &n2.items {
                if pos + n1.stats.bytes <= from {
                    pos += n1.stats.bytes;
                    continue;
                }
                for leaf in &n1.items {
                    let l_end = pos + leaf.stats.bytes;
                    if l_end <= from {
                        pos = l_end;
                        continue;
                    }
                    let local_start = from.saturating_sub(pos);
                    for (idx, &b) in leaf.data[local_start..].iter().enumerate() {
                        let abs = pos + local_start + idx;
                        if saw_cr {
                            return if b == b'\n' { abs + 1 } else { abs };
                        }
                        if b == b'\n' {
                            return abs + 1;
                        }
                        if b == b'\r' {
                            saw_cr = true;
                        }
                    }
                    pos = l_end;
                }
            }
        }
        self.stats.bytes
    }

    /// Compute prefix summary over `[0, offset)` in `O(log n)`.
    fn prefix_stats(&self, offset: usize) -> TextStats {
        let limit = offset.min(self.stats.bytes);
        if limit == 0 {
            return TextStats::default();
        }
        let mut acc = TextStats::default();
        let mut rem = limit;
        for n2 in &self.roots {
            if rem >= n2.stats.bytes {
                acc = acc.combine(n2.stats);
                rem -= n2.stats.bytes;
                if rem == 0 {
                    return acc;
                }
                continue;
            }
            for n1 in &n2.items {
                if rem >= n1.stats.bytes {
                    acc = acc.combine(n1.stats);
                    rem -= n1.stats.bytes;
                    if rem == 0 {
                        return acc;
                    }
                    continue;
                }
                for leaf in &n1.items {
                    if rem >= leaf.stats.bytes {
                        acc = acc.combine(leaf.stats);
                        rem -= leaf.stats.bytes;
                        if rem == 0 {
                            return acc;
                        }
                        continue;
                    }
                    return acc.combine(TextStats::from_bytes(&leaf.data[..rem]));
                }
            }
        }
        acc
    }

    /// Find the start byte offset of the line containing `offset` in `O(log n + line_len)`.
    fn line_start_of(&self, offset: usize) -> usize {
        let mut cur = offset.min(self.stats.bytes);
        // Walk backwards until a line break (`\n`, or `\r` not part of `cur`'s own `\r\n` split).
        while cur > 0 {
            let prev = cur - 1;
            let b = self.byte_at(prev).unwrap_or(0);
            if b == b'\n' {
                return cur;
            }
            if b == b'\r' {
                // If `cur < len` and `byte_at(cur) == b'\n'`, `offset` stood between `\r` and `\n`;
                // otherwise `\r` ended the previous line.
                if cur == offset && self.byte_at(cur) == Some(b'\n') {
                    cur -= 1;
                    continue;
                }
                return cur;
            }
            cur -= 1;
        }
        0
    }

    /// Convert UTF-8 byte [`Bounds`] into canonical 1-based [`Scope`] in `unit` (`O(log n + line_len)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn scope_of(&self, bounds: Bounds, unit: Unit) -> Result<Scope, SessionError> {
        if bounds.start > bounds.end || bounds.end > self.stats.bytes {
            return Err(SessionError::OutOfBounds {
                range: bounds,
                len: self.stats.bytes,
            });
        }
        if !self.is_char_border(bounds.start) {
            return Err(SessionError::NotCharBorder {
                offset: bounds.start,
            });
        }
        if !self.is_char_border(bounds.end) {
            return Err(SessionError::NotCharBorder { offset: bounds.end });
        }

        let start_pos = self.point_at(bounds.start, unit, false);
        let end_pos = self.point_at(bounds.end, unit, true);
        Ok(Scope {
            start: start_pos,
            end: end_pos,
        })
    }

    fn point_at(&self, offset: usize, unit: Unit, inclusive_end: bool) -> Position {
        let pre = self.prefix_stats(offset);
        // If `pre.ends_cr` and next byte is `\n`, that `\r` hasn't completed its CRLF break yet.
        let split_crlf = pre.ends_cr && self.byte_at(offset) == Some(b'\n');
        let line = 1 + pre.breaks - usize::from(split_crlf);
        let line_start = self.line_start_of(offset);
        let mut line_buf = Vec::new();
        self.read_into(Bounds::new(line_start, offset), &mut line_buf);
        let col_units = match unit {
            Unit::Utf8 => line_buf.len(),
            Unit::Utf16 => TextStats::from_bytes(&line_buf).utf16,
        };
        let column = if inclusive_end {
            col_units
        } else {
            col_units + 1
        };
        Position { line, column }
    }

    /// Extract untouched sub-range `[start, end)` as reusable `Arc<TextNode1>` / `Arc<TextLeaf>` pieces,
    /// sharing untouched interior `TextNode1`s and `TextLeaf`s in `O(log n)`.
    fn collect_range_nodes(
        &self,
        start: usize,
        end: usize,
        out_n1: &mut Vec<Arc<TextNode1>>,
        held_leaves: &mut Vec<Arc<TextLeaf>>,
    ) {
        if start >= end {
            return;
        }
        let flush_held = |out_n1: &mut Vec<Arc<TextNode1>>, held: &mut Vec<Arc<TextLeaf>>| {
            if held.is_empty() {
                return;
            }
            let drained = core::mem::take(held);
            for chunk in drained.chunks(FANOUT_MAX) {
                out_n1.push(TextNode1::from_leaves(chunk.to_vec()));
            }
        };

        let mut pos = 0usize;
        for n2 in &self.roots {
            let n2_end = pos + n2.stats.bytes;
            if n2_end <= start {
                pos = n2_end;
                continue;
            }
            if pos >= end {
                break;
            }
            for n1 in &n2.items {
                let n1_end = pos + n1.stats.bytes;
                if n1_end <= start {
                    pos = n1_end;
                    continue;
                }
                if pos >= end {
                    break;
                }
                if pos >= start && n1_end <= end {
                    flush_held(out_n1, held_leaves);
                    out_n1.push(Arc::clone(n1));
                    pos = n1_end;
                    continue;
                }
                for leaf in &n1.items {
                    let l_end = pos + leaf.stats.bytes;
                    if l_end <= start {
                        pos = l_end;
                        continue;
                    }
                    if pos >= end {
                        break;
                    }
                    if pos >= start && l_end <= end {
                        held_leaves.push(Arc::clone(leaf));
                    } else {
                        let from = start.saturating_sub(pos);
                        let to = (end - pos).min(leaf.data.len());
                        held_leaves.push(TextLeaf::new(&leaf.data[from..to]));
                    }
                    pos = l_end;
                }
            }
        }
    }

    /// Convert a UTF-16 code-unit offset into a UTF-8 byte offset in `O(log n)`.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] if `utf16_offset > self.len_utf16()`, or
    /// [`SessionError::NotCharBorder`] if `utf16_offset` lands between the surrogates of a 4-byte scalar.
    pub fn utf16_to_byte(&self, utf16_offset: usize) -> Result<usize, SessionError> {
        if utf16_offset == 0 {
            return Ok(0);
        }
        if utf16_offset == self.stats.utf16 {
            return Ok(self.stats.bytes);
        }
        if utf16_offset > self.stats.utf16 {
            return Err(SessionError::OutOfBounds {
                range: Bounds::new(utf16_offset, utf16_offset),
                len: self.stats.utf16,
            });
        }

        let mut rem = utf16_offset;
        let mut byte_pos = 0usize;
        let mut r_idx = 0;
        while r_idx < self.roots.len() && rem >= self.roots[r_idx].stats.utf16 {
            rem -= self.roots[r_idx].stats.utf16;
            byte_pos += self.roots[r_idx].stats.bytes;
            r_idx += 1;
        }
        if rem == 0 {
            return Ok(byte_pos);
        }
        let n2 = &self.roots[r_idx];
        let mut i1 = 0;
        while i1 < n2.items.len() && rem >= n2.items[i1].stats.utf16 {
            rem -= n2.items[i1].stats.utf16;
            byte_pos += n2.items[i1].stats.bytes;
            i1 += 1;
        }
        if rem == 0 {
            return Ok(byte_pos);
        }
        let n1 = &n2.items[i1];
        let mut i0 = 0;
        while i0 < n1.items.len() && rem >= n1.items[i0].stats.utf16 {
            rem -= n1.items[i0].stats.utf16;
            byte_pos += n1.items[i0].stats.bytes;
            i0 += 1;
        }
        if rem == 0 {
            return Ok(byte_pos);
        }
        let leaf = &n1.items[i0];
        let slice = &leaf.data;
        let mut idx = 0usize;
        while rem > 0 && idx < slice.len() {
            let b = slice[idx];
            if b < 0x80 {
                rem -= 1;
                idx += 1;
            } else if b < 0xE0 {
                rem -= 1;
                idx += 2;
            } else if b < 0xF0 {
                rem -= 1;
                idx += 3;
            } else {
                if rem == 1 {
                    return Err(SessionError::NotCharBorder {
                        offset: utf16_offset,
                    });
                }
                rem -= 2;
                idx += 4;
            }
        }
        Ok(byte_pos + idx)
    }

    /// Atomically validate and apply `edits` expressed in `unit` (`Unit::Utf8` or `Unit::Utf16`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError`] on out-of-bounds, mid-scalar/mid-surrogate offsets, overlaps, or border insertions.
    pub fn commit_batch_in_unit(
        &self,
        base_rev: Revision,
        unit: Unit,
        edits: &[Edit],
    ) -> Result<Option<(Self, PositionMap)>, SessionError> {
        match unit {
            Unit::Utf8 => self.commit_batch(base_rev, edits),
            Unit::Utf16 => {
                if edits.is_empty() {
                    return Ok(None);
                }
                let u16_len = self.stats.utf16;
                let mut byte_edits = Vec::with_capacity(edits.len());
                for edit in edits {
                    if edit.range.start > edit.range.end || edit.range.end > u16_len {
                        return Err(SessionError::OutOfBounds {
                            range: edit.range,
                            len: u16_len,
                        });
                    }
                    let b_start = self.utf16_to_byte(edit.range.start)?;
                    let b_end = self.utf16_to_byte(edit.range.end)?;
                    byte_edits.push(Edit {
                        range: Bounds::new(b_start, b_end),
                        text: edit.text.clone(),
                    });
                }
                self.commit_batch(base_rev, &byte_edits)
            }
        }
    }

    /// Atomically validate and apply `edits` (in UTF-8 byte offsets) against `self`.
    ///
    /// Returns `Ok(None)` when `edits` is empty or every edit is an identity replacement.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError`] on out-of-bounds, mid-scalar offsets, overlaps, or border insertions.
    pub fn commit_batch(
        &self,
        _base_rev: Revision,
        edits: &[Edit],
    ) -> Result<Option<(Self, PositionMap)>, SessionError> {
        if edits.is_empty() {
            return Ok(None);
        }

        let len = self.stats.bytes;
        for edit in edits {
            if edit.range.start > edit.range.end || edit.range.end > len {
                return Err(SessionError::OutOfBounds {
                    range: edit.range,
                    len,
                });
            }
            if !self.is_char_border(edit.range.start) {
                return Err(SessionError::NotCharBorder {
                    offset: edit.range.start,
                });
            }
            if !self.is_char_border(edit.range.end) {
                return Err(SessionError::NotCharBorder {
                    offset: edit.range.end,
                });
            }
        }

        let mut sorted: Vec<&Edit> = edits.iter().collect();
        sorted.sort_by(|a, b| {
            a.range
                .start
                .cmp(&b.range.start)
                .then_with(|| a.range.end.cmp(&b.range.end))
        });

        for pair in sorted.windows(2) {
            let first = pair[0];
            let second = pair[1];
            let f_point = first.range.start == first.range.end;
            let s_point = second.range.start == second.range.end;

            if f_point && s_point && first.range.start == second.range.start {
                return Err(SessionError::EditOverlap {
                    first: first.range,
                    second: second.range,
                });
            }
            if f_point && !s_point && first.range.start == second.range.start {
                return Err(SessionError::BorderInsert {
                    insert_at: first.range.start,
                    replacement: second.range,
                });
            }
            if !f_point && s_point && second.range.start <= first.range.end {
                return Err(SessionError::BorderInsert {
                    insert_at: second.range.start,
                    replacement: first.range,
                });
            }
            if !f_point && !s_point && second.range.start < first.range.end {
                return Err(SessionError::EditOverlap {
                    first: first.range,
                    second: second.range,
                });
            }
        }

        let mut effective: Vec<&Edit> = Vec::with_capacity(sorted.len());
        for edit in sorted {
            if !self.slice_eq(edit.range, edit.text.as_bytes()) {
                effective.push(edit);
            }
        }
        if effective.is_empty() {
            return Ok(None);
        }

        let mut out_n1: Vec<Arc<TextNode1>> = Vec::new();
        let mut held_leaves: Vec<Arc<TextLeaf>> = Vec::new();
        let mut committed: Vec<CommittedEdit> = Vec::with_capacity(effective.len());
        let mut stale_spans: Vec<Bounds> = Vec::with_capacity(effective.len());
        let mut old_cursor = 0usize;
        let mut shift: isize = 0;

        for edit in effective {
            self.collect_range_nodes(old_cursor, edit.range.start, &mut out_n1, &mut held_leaves);
            if !edit.text.is_empty() {
                for leaf in chunk_bytes(edit.text.as_bytes()) {
                    held_leaves.push(leaf);
                }
            }
            let new_start = shift_offset(edit.range.start, shift);
            let new_end = new_start + edit.text.len();
            let old_len = edit.range.end - edit.range.start;
            #[allow(clippy::cast_possible_wrap)]
            let delta = (edit.text.len() as isize) - (old_len as isize);
            shift += delta;

            let new_range = Bounds::new(new_start, new_end);
            committed.push(CommittedEdit {
                old_range: edit.range,
                new_range,
                delta,
            });
            if let Some(last) = stale_spans.last_mut() {
                if new_range.start <= last.end {
                    last.end = last.end.max(new_range.end);
                } else {
                    stale_spans.push(new_range);
                }
            } else {
                stale_spans.push(new_range);
            }

            old_cursor = edit.range.end;
        }

        self.collect_range_nodes(old_cursor, len, &mut out_n1, &mut held_leaves);
        if !held_leaves.is_empty() {
            let coalesced = coalesce_leaves(&held_leaves);
            for chunk in coalesced.chunks(FANOUT_MAX) {
                out_n1.push(TextNode1::from_leaves(chunk.to_vec()));
            }
        }

        let rebalanced_n1 = rebalance_n1(out_n1);
        let mut roots = Vec::with_capacity(rebalanced_n1.len().div_ceil(FANOUT_MAX));
        for chunk in rebalanced_n1.chunks(FANOUT_MAX) {
            roots.push(TextNode2::from_nodes(chunk.to_vec()));
        }

        let store = Self::from_roots(roots);
        let map = PositionMap {
            edits: committed,
            stale_spans,
        };
        Ok(Some((store, map)))
    }
}

fn shift_offset(base: usize, delta: isize) -> usize {
    if let Ok(pos) = usize::try_from(delta) {
        base + pos
    } else if let Ok(sub) = usize::try_from(-delta) {
        base.saturating_sub(sub)
    } else {
        0
    }
}

fn chunk_bytes(bytes: &[u8]) -> Vec<Arc<TextLeaf>> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(bytes.len().div_ceil(LEAF_AIM));
    let mut start = 0usize;
    while start < bytes.len() {
        let mut end = (start + LEAF_AIM).min(bytes.len());
        while end < bytes.len() && (bytes[end] & 0xC0) == 0x80 {
            end += 1;
        }
        out.push(TextLeaf::new(&bytes[start..end]));
        start = end;
    }
    out
}

fn coalesce_leaves(leaves: &[Arc<TextLeaf>]) -> Vec<Arc<TextLeaf>> {
    let mut out: Vec<Arc<TextLeaf>> = Vec::with_capacity(leaves.len());
    let mut buf: Vec<u8> = Vec::new();
    for leaf in leaves {
        if leaf.data.len() >= LEAF_AIM / 2 {
            if !buf.is_empty() {
                for c in chunk_bytes(&buf) {
                    out.push(c);
                }
                buf.clear();
            }
            out.push(Arc::clone(leaf));
        } else {
            buf.extend_from_slice(&leaf.data);
            if buf.len() >= LEAF_MAX {
                for c in chunk_bytes(&buf) {
                    out.push(c);
                }
                buf.clear();
            }
        }
    }
    if !buf.is_empty() {
        for c in chunk_bytes(&buf) {
            out.push(c);
        }
    }
    out
}

fn rebalance_n1(nodes: Vec<Arc<TextNode1>>) -> Vec<Arc<TextNode1>> {
    let mut out: Vec<Arc<TextNode1>> = Vec::with_capacity(nodes.len());
    let mut held: Vec<Arc<TextLeaf>> = Vec::new();
    for n1 in nodes {
        if n1.items.len() >= FANOUT_MAX / 4 && held.is_empty() {
            out.push(n1);
        } else {
            held.extend(n1.items.iter().cloned());
            while held.len() >= FANOUT_MAX {
                let rest = held.split_off(FANOUT_MAX);
                out.push(TextNode1::from_leaves(held));
                held = rest;
            }
        }
    }
    if !held.is_empty() {
        let coalesced = coalesce_leaves(&held);
        for chunk in coalesced.chunks(FANOUT_MAX) {
            out.push(TextNode1::from_leaves(chunk.to_vec()));
        }
    }
    out
}

/// Bidirectional byte coordinate map across a committed edit batch.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PositionMap {
    pub edits: Vec<CommittedEdit>,
    /// Disjoint affected intervals in new coordinates (never blindly merged end-to-end).
    pub stale_spans: Vec<Bounds>,
}

impl PositionMap {
    /// Map an offset from old coordinates to new coordinates with border `side` bias (`O(log E)`).
    pub fn old_to_new(&self, old_offset: usize, side: Side) -> usize {
        let mut shift: isize = 0;
        for edit in &self.edits {
            if old_offset < edit.old_range.start {
                break;
            }
            if old_offset == edit.old_range.start && edit.old_range.start == edit.old_range.end {
                return match side {
                    Side::Left => edit.new_range.start,
                    Side::Right => edit.new_range.end,
                };
            }
            if old_offset <= edit.old_range.end {
                if old_offset == edit.old_range.start && side == Side::Left {
                    return edit.new_range.start;
                }
                if old_offset == edit.old_range.end && side == Side::Right {
                    return edit.new_range.end;
                }
                return match side {
                    Side::Left => edit.new_range.start,
                    Side::Right => edit.new_range.end,
                };
            }
            shift += edit.delta;
        }
        shift_offset(old_offset, shift)
    }

    /// Map an offset from new coordinates back to old coordinates with border `side` bias.
    pub fn new_to_old(&self, new_offset: usize, side: Side) -> usize {
        let mut shift: isize = 0;
        for edit in &self.edits {
            if new_offset < edit.new_range.start {
                break;
            }
            if new_offset <= edit.new_range.end {
                if new_offset == edit.new_range.start && side == Side::Left {
                    return edit.old_range.start;
                }
                if new_offset == edit.new_range.end && side == Side::Right {
                    return edit.old_range.end;
                }
                return match side {
                    Side::Left => edit.old_range.start,
                    Side::Right => edit.old_range.end,
                };
            }
            shift += edit.delta;
        }
        shift_offset(new_offset, -shift)
    }
}
