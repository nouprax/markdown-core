//! Persistent B-tree rope (`TextStore`) and coordinate mapping (`PositionMap`).
//!
//! Stores document UTF-8 bytes in shared immutable leaf chunks (`512..=2048` bytes,
//! each a whole number of scalars) under a persistent B-tree of any tier count
//! (`4..=8` children per branch) with associative `(bytes, utf16, breaks,
//! starts_lf, ends_cr)` summaries. Every lookup and unit conversion walks one
//! root-to-leaf path (`O(log n)`), and a commit of `k` edits splits and
//! concatenates along `O(k)` such paths, sharing every untouched subtree.
//!
//! This module is the only place that counts UTF-16 code units.

use crate::ast::Bounds;
use crate::session::sum::{Items, SumTree, TreeItem, TreeStats, View, Visit, Walk};
use crate::session::{CommittedEdit, Edit, Position, Revision, Scope, SessionError, Side, Unit};
pub use crate::util::line::Line;
use crate::util::line::LineScan;
use crate::util::row::RowScan;
use std::sync::Arc;

const LEAF_MIN: usize = 512;
const LEAF_AIM: usize = 1024;
const LEAF_MAX: usize = 2048;

/// Associative monoid summary over a slice of UTF-8 text.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TextStats {
    pub bytes: usize,
    pub utf16: usize,
    pub breaks: usize,
    pub starts_lf: bool,
    pub ends_cr: bool,
    /// Whether a line ends in the slice.
    pub fed: bool,
    /// What the bytes before the first line end are to the lines that
    /// the text tells of: all of the slice when no line ends in it.
    pub head: LineScan,
    /// What the bytes after the last line end are, likewise.
    pub tail: LineScan,
    /// How many bytes are after the last line end.
    pub tail_len: usize,
    /// How many lines that start and end in the slice are exactly `---`.
    pub rules: usize,
    /// How many lines that start and end in the slice are `%%` fences.
    pub fences: usize,
    /// How many lines that start and end in the slice end as `%%` fences
    /// in containers do.
    pub tails: usize,
    /// What the bytes before the first line end are to a table: all of
    /// the slice when no line ends in it.
    pub row: RowScan,
}

/// Whether `byte` ends a line.
fn ends_line(byte: u8) -> bool {
    byte == b'\n' || byte == b'\r'
}

impl TextStats {
    /// How many lines that start and end in the slice are `line`.
    fn lines(&self, line: Line) -> usize {
        match line {
            Line::Rule => self.rules,
            Line::Fence => self.fences,
            Line::TailFence => self.tails,
        }
    }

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
        let first = slice.iter().position(|byte| ends_line(*byte));
        let last = slice.iter().rposition(|byte| ends_line(*byte));
        let (head, tail, tail_len) = match (first, last) {
            (Some(first), Some(last)) => (
                LineScan::of(&slice[..first]),
                LineScan::of(&slice[last + 1..]),
                slice.len() - last - 1,
            ),
            _ => (LineScan::of(slice), LineScan::of(slice), slice.len()),
        };
        let (mut rules, mut fences, mut tails) = (0, 0, 0);
        if let (Some(first), Some(last)) = (first, last) {
            for line in slice[first..last].split(|byte| ends_line(*byte)).skip(1) {
                let scan = LineScan::of(line);
                rules += usize::from(scan.is(Line::Rule));
                fences += usize::from(scan.is(Line::Fence));
                tails += usize::from(scan.is(Line::TailFence));
            }
        }
        let row = RowScan::of(&slice[..first.unwrap_or(slice.len())]);
        Self {
            bytes: slice.len(),
            utf16,
            breaks,
            starts_lf: slice[0] == b'\n',
            ends_cr: slice[slice.len() - 1] == b'\r',
            fed: first.is_some(),
            head,
            tail,
            tail_len,
            rules,
            fences,
            tails,
            row,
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
        // The line that starts in this side and ends in the other.
        let between = (self.fed && right.fed).then(|| self.tail.then(right.head));
        Self {
            bytes: self.bytes + right.bytes,
            utf16: self.utf16 + right.utf16,
            breaks: self.breaks + right.breaks - fused_crlf,
            starts_lf: self.starts_lf,
            ends_cr: right.ends_cr,
            fed: self.fed || right.fed,
            // A side no line ends in is one run, its head and its tail.
            head: if self.fed {
                self.head
            } else {
                self.head.then(right.head)
            },
            tail: if right.fed {
                right.tail
            } else {
                self.tail.then(right.head)
            },
            tail_len: if right.fed {
                right.tail_len
            } else {
                self.tail_len + right.bytes
            },
            rules: self.rules
                + right.rules
                + usize::from(between.is_some_and(|line| line.is(Line::Rule))),
            fences: self.fences
                + right.fences
                + usize::from(between.is_some_and(|line| line.is(Line::Fence))),
            tails: self.tails
                + right.tails
                + usize::from(between.is_some_and(|line| line.is(Line::TailFence))),
            row: if self.fed {
                self.row
            } else {
                self.row.then(right.row)
            },
        }
    }
}

impl TreeStats for TextStats {
    type Flow = ();

    fn combine(&self, right: &Self) -> Self {
        TextStats::combine(*self, *right)
    }

    fn flow(&self, (): ()) {}
}

/// The summary of a stretch of text is small: a lookup takes all of it.
impl View<TextStats> for TextStats {
    fn of(stats: &TextStats, (): ()) -> Self {
        *stats
    }

    fn then(&self, right: &Self) -> Self {
        TreeStats::combine(self, right)
    }
}

/// One chunk of the text: a whole number of scalars.
#[derive(Debug)]
pub struct TextLeaf {
    stats: TextStats,
    data: Box<[u8]>,
}

impl TreeItem for TextLeaf {
    type Stats = TextStats;

    fn stats(&self) -> TextStats {
        self.stats
    }
}

fn leaf_of(slice: &[u8]) -> Arc<TextLeaf> {
    Arc::new(TextLeaf {
        stats: TextStats::from_bytes(slice),
        data: slice.to_vec().into_boxed_slice(),
    })
}

/// Where to cut `bytes` near `aim` so that no scalar is split.
fn scalar_cut(bytes: &[u8], aim: usize) -> usize {
    let mut cut = aim.min(bytes.len());
    while cut < bytes.len() && (bytes[cut] & 0xC0) == 0x80 {
        cut += 1;
    }
    cut
}

/// The chunks of `bytes`: each filled, but a lone one.
fn leaves_of(bytes: &[u8]) -> Vec<Arc<TextLeaf>> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let mut cuts = vec![0usize];
    let mut start = 0usize;
    while start < bytes.len() {
        start = scalar_cut(bytes, start + LEAF_AIM);
        cuts.push(start);
    }
    // A short last chunk is one leaf with the chunk before it: the two are
    // under `LEAF_MIN + LEAF_AIM` and a scalar, which a leaf holds.
    let count = cuts.len();
    if count > 2 && cuts[count - 1] - cuts[count - 2] < LEAF_MIN {
        cuts.remove(count - 2);
    }
    cuts.windows(2)
        .map(|pair| leaf_of(&bytes[pair[0]..pair[1]]))
        .collect()
}

type TextTree = SumTree<TextLeaf>;

/// The text of `left` followed by that of `right`. A chunk at the seam
/// that is not filled is one with the chunks next to it, so that each
/// chunk but a lone one stays filled.
fn text_concat(left: &TextTree, right: &TextTree) -> TextTree {
    let (Some(last), Some(first)) = (
        left.count().checked_sub(1).and_then(|at| left.item(at)),
        right.item(0),
    ) else {
        return left.concat(right);
    };
    if last.data.len() >= LEAF_MIN && first.data.len() >= LEAF_MIN {
        return left.concat(right);
    }
    let mut left = left.prefix(left.count() - 1);
    let mut right = right.suffix(1);
    let mut seam = Vec::with_capacity(last.data.len() + first.data.len());
    seam.extend_from_slice(&last.data);
    seam.extend_from_slice(&first.data);
    while seam.len() < LEAF_MIN {
        if let Some(leaf) = left.count().checked_sub(1).and_then(|at| left.item(at)) {
            seam.splice(0..0, leaf.data.iter().copied());
            left = left.prefix(left.count() - 1);
        } else if let Some(leaf) = right.item(0) {
            seam.extend_from_slice(&leaf.data);
            right = right.suffix(1);
        } else {
            break;
        }
    }
    let seam = if seam.len() <= LEAF_MAX {
        vec![leaf_of(&seam)]
    } else {
        leaves_of(&seam)
    };
    left.concat(&TextTree::from_items(&seam)).concat(&right)
}

/// The text of the first `at` bytes of `tree`.
fn text_before(tree: &TextTree, at: usize) -> TextTree {
    if at == 0 {
        return TextTree::default();
    }
    if at >= tree.all::<TextStats>().bytes {
        return tree.clone();
    }
    let place = tree
        .seek(|sum: &TextStats| sum.bytes > at)
        .expect("a tree with bytes");
    let cut = at - place.before.bytes;
    let whole = tree.prefix(place.index);
    if cut == 0 {
        whole
    } else {
        text_concat(
            &whole,
            &TextTree::from_items(&[leaf_of(&place.item.data[..cut])]),
        )
    }
}

/// The text of `tree` from byte `at` on.
fn text_from(tree: &TextTree, at: usize) -> TextTree {
    if at == 0 {
        return tree.clone();
    }
    if at >= tree.all::<TextStats>().bytes {
        return TextTree::default();
    }
    let place = tree
        .seek(|sum: &TextStats| sum.bytes > at)
        .expect("a tree with bytes");
    let cut = at - place.before.bytes;
    if cut == 0 {
        tree.suffix(place.index)
    } else {
        text_concat(
            &TextTree::from_items(&[leaf_of(&place.item.data[cut..])]),
            &tree.suffix(place.index + 1),
        )
    }
}

/// Zero-copy iterator over the text chunks of a byte range of a [`TextStore`].
///
/// Every chunk is valid UTF-8: leaves hold whole scalars and the range was
/// checked to start and end on scalar borders.
pub struct TextChunks<'a> {
    /// The leaves from the one the next chunk is in.
    leaves: Items<'a, TextLeaf>,
    /// Where the next chunk starts in the next leaf.
    from: usize,
    /// Bytes still to return.
    left: usize,
}

impl<'a> TextChunks<'a> {
    fn new(tree: &'a TextTree, start: usize, end: usize) -> Self {
        let left = end.saturating_sub(start);
        match tree.seek(|sum: &TextStats| sum.bytes > start) {
            Some(place) if left > 0 => Self {
                leaves: tree.items(place.index),
                from: start - place.before.bytes,
                left,
            },
            _ => Self {
                leaves: tree.items(tree.count()),
                from: 0,
                left: 0,
            },
        }
    }

    fn next_bytes(&mut self) -> Option<&'a [u8]> {
        if self.left == 0 {
            return None;
        }
        let leaf = self.leaves.next()?;
        let to = leaf.data.len().min(self.from + self.left);
        let piece = &leaf.data[self.from..to];
        self.left -= piece.len();
        self.from = 0;
        Some(piece)
    }
}

impl<'a> Iterator for TextChunks<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        self.next_bytes()
            .map(|piece| core::str::from_utf8(piece).expect("whole scalars per chunk"))
    }
}

/// Persistent chunked UTF-8 rope: `O(log n)` lookups and conversions, `O(1)` clone.
#[derive(Clone, Debug, Default)]
pub struct TextStore {
    tree: TextTree,
}

impl TextStore {
    /// Construct a chunked persistent `TextStore` from a UTF-8 string slice.
    pub fn from_text(source: &str) -> Self {
        Self {
            tree: TextTree::from_items(&leaves_of(source.as_bytes())),
        }
    }

    fn stats(&self) -> TextStats {
        self.tree.all()
    }

    /// Total length in `unit` (`O(1)`).
    pub fn len(&self, unit: Unit) -> usize {
        match unit {
            Unit::Utf8 => self.stats().bytes,
            Unit::Utf16 => self.stats().utf16,
        }
    }

    /// Total UTF-8 byte count (`O(1)`).
    pub fn len_bytes(&self) -> usize {
        self.stats().bytes
    }

    /// Total line count (`O(1)`): one more than the count of line endings.
    pub fn line_count(&self) -> usize {
        self.stats().breaks + 1
    }

    /// True if the text has zero bytes.
    pub fn is_vacant(&self) -> bool {
        self.tree.is_vacant()
    }

    /// Count of tiers above the leaves (`0` for at most one leaf).
    pub fn tier_count(&self) -> usize {
        if self.tree.count() <= 1 {
            0
        } else {
            self.tree.tier_count() + 1
        }
    }

    /// The leaf that holds byte `offset` (`offset < len`), with the summary of
    /// all text before that leaf (`O(log n)`).
    fn seek(&self, offset: usize) -> Option<(&TextLeaf, TextStats)> {
        if offset >= self.len_bytes() {
            return None;
        }
        let place = self.tree.seek(|sum: &TextStats| sum.bytes > offset)?;
        Some((place.item.as_ref(), place.before))
    }

    /// The bytes from `start` to `end`, one after another: `O(log n)` to
    /// the first, and `O(1)` each after it.
    pub(crate) fn bytes_on(&self, start: usize, end: usize) -> impl Iterator<Item = u8> + '_ {
        let mut chunks = self.raw_chunks(start, end);
        core::iter::from_fn(move || chunks.next_bytes())
            .flatten()
            .copied()
    }

    /// Inspect a single byte at `offset` in `O(log n)`.
    pub fn byte_at(&self, offset: usize) -> Option<u8> {
        let (leaf, before) = self.seek(offset)?;
        Some(leaf.data[offset - before.bytes])
    }

    /// Check whether `offset` falls on a valid UTF-8 scalar border in `O(log n)`.
    pub fn is_char_border(&self, offset: usize) -> bool {
        let len = self.len_bytes();
        if offset == 0 || offset == len {
            return true;
        }
        self.byte_at(offset).is_some_and(|b| (b & 0xC0) != 0x80)
    }

    /// Check that `offset` is a scalar border inside the text.
    fn check_border(&self, offset: usize) -> Result<(), SessionError> {
        let len = self.len_bytes();
        if offset > len {
            return Err(SessionError::OutOfBounds {
                range: Bounds::new(offset, offset),
                len,
            });
        }
        if !self.is_char_border(offset) {
            return Err(SessionError::NotCharBorder { offset });
        }
        Ok(())
    }

    /// Check that `bounds` is an ordered range of scalar borders inside the text.
    fn check_bounds(&self, bounds: Bounds) -> Result<(), SessionError> {
        let len = self.len_bytes();
        if bounds.start > bounds.end || bounds.end > len {
            return Err(SessionError::OutOfBounds { range: bounds, len });
        }
        if !self.is_char_border(bounds.start) {
            return Err(SessionError::NotCharBorder {
                offset: bounds.start,
            });
        }
        if !self.is_char_border(bounds.end) {
            return Err(SessionError::NotCharBorder { offset: bounds.end });
        }
        Ok(())
    }

    /// The byte chunks of `[start, end)`, clamped to the text, without any check.
    pub(crate) fn raw_chunks(&self, start: usize, end: usize) -> TextChunks<'_> {
        let len = self.len_bytes();
        TextChunks::new(&self.tree, start.min(len), end.min(len))
    }

    /// The start of the first line at or after `from`, where a line
    /// starts, that is `line`, in `O(log n)`.
    pub fn line_from(&self, from: usize, line: Line) -> Option<usize> {
        if from >= self.len_bytes() {
            return None;
        }
        let place = self.tree.seek(|sum: &TextStats| sum.bytes > from)?;
        // The scan of the line the search is in, where that line starts,
        // and where the next chunk starts. A subtree with no such line is
        // passed by its summary, so the walk is one path to the line.
        let mut run = LineScan::default();
        let mut start = from;
        let mut base = place.before.bytes;
        let mut found = None;
        self.tree.walk(place.index, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if base < from {
                    return Walk::Open;
                }
                if !stats.fed {
                    run = run.then(stats.head);
                } else if run.then(stats.head).is(line) {
                    found = Some(start);
                    return Walk::Stop;
                } else if stats.lines(line) == 0 {
                    run = stats.tail;
                    start = base + stats.bytes - stats.tail_len;
                } else {
                    return Walk::Open;
                }
                base += stats.bytes;
                Walk::Pass
            }
            Visit::Item { item, .. } => {
                let mut at = from.saturating_sub(base);
                while at < item.data.len() {
                    let rest = &item.data[at..];
                    let end = rest.iter().position(|byte| ends_line(*byte));
                    run = run.then(LineScan::of(&rest[..end.unwrap_or(rest.len())]));
                    let Some(end) = end else {
                        break;
                    };
                    if run.is(line) {
                        found = Some(start);
                        return Walk::Stop;
                    }
                    run = LineScan::default();
                    at += end + 1;
                    start = base + at;
                }
                base += item.data.len();
                Walk::Pass
            }
        });
        found.or(run.is(line).then_some(start))
    }

    /// What the bytes of `bounds`, which no line ends in, are to a table,
    /// in `O(log n)`: a chunk that the bounds end in is read, and what is
    /// between two such chunks is summed up.
    pub fn row(&self, bounds: Bounds) -> RowScan {
        let end = bounds.end.min(self.len_bytes());
        let mut out = RowScan::default();
        let Some(place) = self.tree.seek(|sum: &TextStats| sum.bytes > bounds.start) else {
            return out;
        };
        let mut base = place.before.bytes;
        self.tree.walk(place.index, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if base < bounds.start || base + stats.bytes > end {
                    return Walk::Open;
                }
                out = out.then(stats.row);
                base += stats.bytes;
                Walk::Pass
            }
            Visit::Item { item, .. } => {
                if base >= end {
                    return Walk::Stop;
                }
                let from = bounds.start.saturating_sub(base);
                let to = (end - base).min(item.data.len());
                out = out.then(if from == 0 && to == item.data.len() {
                    item.stats.row
                } else {
                    RowScan::of(&item.data[from.min(to)..to])
                });
                base += item.data.len();
                Walk::Pass
            }
        });
        out
    }

    /// What the bytes of `bounds`, which no line ends in, are to the lines
    /// that the text tells of, in `O(log n)`, as [`row`][Self::row] is.
    pub fn scan(&self, bounds: Bounds) -> LineScan {
        let end = bounds.end.min(self.len_bytes());
        let mut out = LineScan::default();
        let Some(place) = self.tree.seek(|sum: &TextStats| sum.bytes > bounds.start) else {
            return out;
        };
        let mut base = place.before.bytes;
        self.tree.walk(place.index, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if base < bounds.start || base + stats.bytes > end {
                    return Walk::Open;
                }
                out = out.then(stats.head);
                base += stats.bytes;
                Walk::Pass
            }
            Visit::Item { item, .. } => {
                if base >= end {
                    return Walk::Stop;
                }
                let from = bounds.start.saturating_sub(base);
                let to = (end - base).min(item.data.len());
                out = out.then(LineScan::of(&item.data[from.min(to)..to]));
                base += item.data.len();
                Walk::Pass
            }
        });
        out
    }

    /// Where the line that holds the scalar border `offset` ends, before
    /// its line ending, in `O(log n)`.
    pub fn line_end_from(&self, offset: usize) -> usize {
        let next = self.next_line_end(offset);
        let ending =
            |back: usize, byte: u8| next >= back && self.byte_at(next - back) == Some(byte);
        if ending(1, b'\n') {
            next - 1 - usize::from(ending(2, b'\r'))
        } else {
            next - usize::from(ending(1, b'\r'))
        }
    }

    /// Borrow `bounds` as text chunks without copying (`O(log n)` to the first chunk).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn chunks(&self, bounds: Bounds) -> Result<TextChunks<'_>, SessionError> {
        self.check_bounds(bounds)?;
        Ok(self.raw_chunks(bounds.start, bounds.end))
    }

    /// Copy `[bounds.start, bounds.end)` into `out` in `O(log n + bounds.len())`.
    pub fn read_into(&self, bounds: Bounds, out: &mut Vec<u8>) {
        let mut chunks = self.raw_chunks(bounds.start, bounds.end);
        out.reserve(chunks.left);
        while let Some(piece) = chunks.next_bytes() {
            out.extend_from_slice(piece);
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
            || bounds.end > self.len_bytes()
            || (bounds.end - bounds.start) != expected.len()
        {
            return false;
        }
        let mut checked = 0usize;
        let mut chunks = self.raw_chunks(bounds.start, bounds.end);
        while let Some(piece) = chunks.next_bytes() {
            if &expected[checked..checked + piece.len()] != piece {
                return false;
            }
            checked += piece.len();
        }
        checked == expected.len()
    }

    /// Export full document text (explicit `O(n)` operation).
    pub fn full_text(&self) -> String {
        self.slice_str(Bounds::new(0, self.len_bytes()))
    }

    /// Where the line starts that holds `from`, in `O(log n)`.
    pub fn line_start_from(&self, from: usize) -> usize {
        self.start_of_line(self.line_of(from.min(self.len_bytes())))
    }

    /// The offset after the line ending of the line that holds `from`,
    /// in `O(log n)`.
    pub fn next_line_end(&self, from: usize) -> usize {
        let len = self.len_bytes();
        let line = self.line_of(from.min(len));
        if line + 1 >= self.line_count() {
            return len;
        }
        self.start_of_line(line + 1)
    }

    /// Compute prefix summary over `[0, offset)` in `O(log n)`.
    fn prefix_stats(&self, offset: usize) -> TextStats {
        match self.seek(offset) {
            Some((leaf, before)) => {
                before.combine(TextStats::from_bytes(&leaf.data[..offset - before.bytes]))
            }
            None => self.stats(),
        }
    }

    /// The 0-based line of scalar border `offset`, unchecked (`O(log n)`).
    ///
    /// An offset between the `\r` and `\n` of one line ending is on the line
    /// that ending closes.
    fn line_of(&self, offset: usize) -> usize {
        let before = self.prefix_stats(offset);
        let split_crlf = before.ends_cr && self.byte_at(offset) == Some(b'\n');
        before.breaks - usize::from(split_crlf)
    }

    /// The byte offset where 0-based `line` starts, for `line <= breaks` (`O(log n)`).
    fn start_of_line(&self, line: usize) -> usize {
        if line == 0 {
            return 0;
        }
        // The first leaf with which the count of endings reaches `line`.
        let Some(place) = self.tree.seek(|sum: &TextStats| sum.breaks >= line) else {
            return 0;
        };
        let before = place.before;
        let mut count = before.breaks;
        let mut after_cr = before.ends_cr;
        for (index, &b) in place.item.data.iter().enumerate() {
            if b == b'\r' || (b == b'\n' && !after_cr) {
                count += 1;
            }
            after_cr = b == b'\r';
            if count == line {
                let end = before.bytes + index + 1;
                // A `\r\n` is one ending, and its `\n` may start the next leaf.
                let fused = after_cr && self.byte_at(end) == Some(b'\n');
                return end + usize::from(fused);
            }
        }
        before.bytes + place.item.data.len()
    }

    /// The 0-based line that holds scalar border `byte` (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn line_at(&self, byte: usize) -> Result<usize, SessionError> {
        self.check_border(byte)?;
        Ok(self.line_of(byte))
    }

    /// The byte offset where 0-based `line` starts (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] when `line >= self.line_count()`.
    pub fn line_start(&self, line: usize) -> Result<usize, SessionError> {
        let count = self.line_count();
        if line >= count {
            return Err(SessionError::OutOfBounds {
                range: Bounds::new(line, line),
                len: count,
            });
        }
        Ok(self.start_of_line(line))
    }

    /// Convert scalar border `byte` to an offset in `unit` (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn to_unit(&self, byte: usize, unit: Unit) -> Result<usize, SessionError> {
        self.check_border(byte)?;
        Ok(match unit {
            Unit::Utf8 => byte,
            Unit::Utf16 => self.prefix_stats(byte).utf16,
        })
    }

    /// Convert `offset` in `unit` to a UTF-8 byte offset (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] past the end, or
    /// [`SessionError::NotCharBorder`] inside a scalar or between the
    /// surrogates of one.
    pub fn to_byte(&self, offset: usize, unit: Unit) -> Result<usize, SessionError> {
        match unit {
            Unit::Utf8 => {
                self.check_border(offset)?;
                Ok(offset)
            }
            Unit::Utf16 => self.utf16_to_byte(offset),
        }
    }

    fn utf16_to_byte(&self, utf16_offset: usize) -> Result<usize, SessionError> {
        let total = self.stats();
        if utf16_offset > total.utf16 {
            return Err(SessionError::OutOfBounds {
                range: Bounds::new(utf16_offset, utf16_offset),
                len: total.utf16,
            });
        }
        if utf16_offset == total.utf16 {
            return Ok(total.bytes);
        }
        let place = self
            .tree
            .seek(|sum: &TextStats| sum.utf16 > utf16_offset)
            .expect("a tree with units");
        let mut rem = utf16_offset - place.before.utf16;
        let slice = &place.item.data;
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
        Ok(place.before.bytes + idx)
    }

    /// Convert UTF-8 byte [`Bounds`] into canonical 1-based [`Scope`] in `unit` (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn scope_of(&self, bounds: Bounds, unit: Unit) -> Result<Scope, SessionError> {
        self.check_bounds(bounds)?;
        Ok(Scope {
            start: self.point_at(bounds.start, unit, false),
            end: self.point_at(bounds.end, unit, true),
        })
    }

    fn point_at(&self, offset: usize, unit: Unit, inclusive_end: bool) -> Position {
        let line = self.line_of(offset);
        let line_start = self.start_of_line(line);
        let col_units = match unit {
            Unit::Utf8 => offset - line_start,
            Unit::Utf16 => self.prefix_stats(offset).utf16 - self.prefix_stats(line_start).utf16,
        };
        let column = if inclusive_end {
            col_units
        } else {
            col_units + 1
        };
        Position {
            line: line + 1,
            column,
        }
    }

    /// Count of leaves, and of those also held (pointer-identical) by `other`:
    /// what a commit shares with the revision before it. Explicit `O(n)`.
    pub fn shared_leaves(&self, other: &Self) -> (usize, usize) {
        let mine = self.tree.addresses();
        let theirs = other.tree.addresses();
        let shared = mine
            .iter()
            .filter(|addr| theirs.binary_search(addr).is_ok())
            .count();
        (mine.len(), shared)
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
                let u16_len = self.stats().utf16;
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

    /// Atomically validate and apply `edits` (in UTF-8 byte offsets) against `self`
    /// in `O(k log n)` for `k` edits, sharing every subtree no edit touches.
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

        for edit in edits {
            self.check_bounds(edit.range)?;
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

        let mut committed: Vec<CommittedEdit> = Vec::with_capacity(effective.len());
        let mut stale_spans: Vec<Bounds> = Vec::with_capacity(effective.len());
        let mut shift: isize = 0;
        for edit in &effective {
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
        }

        // From the last edit to the first, so that `head` stays in old coordinates:
        // `head` is the old text before the edits done, `done` the new text after it.
        let mut head = self.tree.clone();
        let mut done = TextTree::default();
        for edit in effective.iter().rev() {
            let kept_after = text_from(&head, edit.range.end);
            let fresh = text_concat(
                &TextTree::from_items(&leaves_of(edit.text.as_bytes())),
                &kept_after,
            );
            done = text_concat(&fresh, &done);
            head = text_before(&head, edit.range.start);
        }

        let store = Self {
            tree: text_concat(&head, &done),
        };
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
        // The edits are in order and apart, so the first that ends at or
        // after the offset is the one that holds it, if one does.
        let at = self
            .edits
            .partition_point(|edit| edit.old_range.end < old_offset);
        if let Some(edit) = self.edits.get(at) {
            if old_offset >= edit.old_range.start {
                return match side {
                    Side::Left => edit.new_range.start,
                    Side::Right => edit.new_range.end,
                };
            }
        }
        // What the edits before it moved it by is in the last of them.
        match at.checked_sub(1).map(|last| &self.edits[last]) {
            Some(edit) => edit.new_range.end + (old_offset - edit.old_range.end),
            None => old_offset,
        }
    }

    /// Where what started at `old_offset` starts now (`O(log E)`): after
    /// what an edit wrote there, but where an edit removed its first
    /// byte, where the edit wrote.
    pub fn start_now(&self, old_offset: usize) -> usize {
        let at = self
            .edits
            .partition_point(|edit| edit.old_range.end <= old_offset);
        let cut = self
            .edits
            .get(at)
            .is_some_and(|edit| edit.old_range.start <= old_offset);
        self.old_to_new(old_offset, if cut { Side::Left } else { Side::Right })
    }

    /// Map an offset from new coordinates back to old coordinates with border `side` bias (`O(log E)`).
    pub fn new_to_old(&self, new_offset: usize, side: Side) -> usize {
        let at = self
            .edits
            .partition_point(|edit| edit.new_range.end < new_offset);
        if let Some(edit) = self.edits.get(at) {
            if new_offset >= edit.new_range.start {
                return match side {
                    Side::Left => edit.old_range.start,
                    Side::Right => edit.old_range.end,
                };
            }
        }
        match at.checked_sub(1).map(|last| &self.edits[last]) {
            Some(edit) => edit.old_range.end + (new_offset - edit.new_range.end),
            None => new_offset,
        }
    }
}
