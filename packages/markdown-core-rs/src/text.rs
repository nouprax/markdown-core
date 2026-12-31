//! Persistent B-tree rope (`TextStore`), coordinate mapping (`PositionMap`),
//! read-only `SourceText`, and zero-copy `RopeCursor`.
//!
//! Stores document UTF-8 bytes in shared immutable leaf chunks (`512..=2048` bytes,
//! each a whole number of scalars) under a persistent B-tree of any tier count
//! (`4..=8` children per branch) with associative `(bytes, utf16, utf32, breaks,
//! starts_lf, ends_cr, closer)` summaries. Every lookup and unit conversion walks
//! one root-to-leaf path (`O(log n)`), and a commit of `k` edits splits and
//! concatenates along `O(k)` such paths, sharing every untouched subtree.
//!
//! This module is the sole place performing UTF-16 and UTF-32 code-unit arithmetic.

use crate::ast::Bounds;
use crate::contract::{Revision, SessionError};
use crate::sum::{Items, SumTree, TreeItem, TreeStats, View, Visit, Walk};
pub use crate::util::line::Line;
use crate::util::line::LineScan;
use crate::util::row::RowScan;
use std::sync::Arc;

const LEAF_MIN: usize = 512;
const LEAF_AIM: usize = 1024;
const LEAF_MAX: usize = 2048;

/// External column and edit offset unit for editor coordinates.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum Unit {
    /// UTF-8 code units (bytes), with tab counted as 1 column per canonical spec.
    #[default]
    Utf8,
    /// UTF-16 code units (surrogate pairs count as 2 code units).
    Utf16,
    /// UTF-32 code units (Unicode scalar values, 1 unit per scalar).
    Utf32,
}

/// Border bias when mapping an offset across an insertion or replacement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Side {
    /// Stays at the start of an inserted or replaced span.
    Left,
    /// Moves to the end of an inserted or replaced span.
    Right,
}

/// 1-based line and column coordinate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Position {
    pub line: usize,
    pub column: usize,
}

/// Inclusive-end editor scope corresponding to a UTF-8 byte [`Bounds`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Scope {
    pub start: Position,
    pub end: Position,
}

/// One edit expressed in offsets of the base revision (in the active [`Unit`]).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Edit {
    /// Half-open span `[start, end)` in `base_revision`.
    pub range: Bounds,
    /// Replacement UTF-8 string.
    pub text: String,
}

/// Alias for [`Edit`] in text-tier APIs.
pub type TextEdit = Edit;

impl Edit {
    /// Construct a replacement edit over `[start, end)`.
    pub fn replace(start: usize, end: usize, text: impl Into<String>) -> Self {
        Self {
            range: Bounds::new(start, end),
            text: text.into(),
        }
    }

    /// Construct a point insertion at `offset`.
    pub fn insert(offset: usize, text: impl Into<String>) -> Self {
        Self::replace(offset, offset, text)
    }

    /// Construct a deletion over `[start, end)`.
    pub fn delete(start: usize, end: usize) -> Self {
        Self::replace(start, end, String::new())
    }
}

/// Validated edit mapped into both old and new byte coordinates.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommittedEdit {
    pub old_range: Bounds,
    pub new_range: Bounds,
    pub delta: isize,
}

/// Complete 11-bit sound over-approximation of block closer constructs.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CloserMask(pub u16);

impl CloserMask {
    pub const NONE: Self = Self(0);
    pub const FENCE_BACKTICK: u16 = 1 << 0;
    pub const FENCE_TILDE: u16 = 1 << 1;
    pub const FENCE_COLON: u16 = 1 << 2;
    pub const FORMULA_CLOSE: u16 = 1 << 3;
    pub const FRONT_RULE: u16 = 1 << 4;
    pub const COMMENT_PERCENT: u16 = 1 << 5;
    pub const HTML_COMMENT_END: u16 = 1 << 6;
    pub const HTML_PI_END: u16 = 1 << 7;
    pub const HTML_CDATA_END: u16 = 1 << 8;
    pub const HTML_RAW_TAG_END: u16 = 1 << 9;
    pub const BLANK_LINE: u16 = 1 << 10;
    pub const HTML_DECL_END: u16 = 1 << 11;
    pub const OPEN_BRACE: u16 = 1 << 12;
    pub const QUOTE_CHAR: u16 = 1 << 13;
    pub const BACKTICK_CHAR: u16 = 1 << 14;

    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    pub const fn has_bit(self, bit: u16) -> bool {
        (self.0 & bit) != 0
    }

    pub const fn bits(self) -> u16 {
        self.0
    }
}

fn starts_ignore_case(slice: &[u8], pat: &[u8]) -> bool {
    slice.len() >= pat.len() && slice[..pat.len()].eq_ignore_ascii_case(pat)
}

const CLOSER_LEAD: [bool; 256] = {
    let mut table = [false; 256];
    let leads = b"`~:$\\-.%?]>{\"'<";
    let mut idx = 0usize;
    while idx < leads.len() {
        table[leads[idx] as usize] = true;
        idx += 1;
    }
    table
};

#[inline]
fn closer_bit_at(rest: &[u8]) -> u16 {
    match rest[0] {
        b'`' => {
            if rest.starts_with(b"```") {
                CloserMask::BACKTICK_CHAR | CloserMask::FENCE_BACKTICK
            } else {
                CloserMask::BACKTICK_CHAR
            }
        }
        b'~' if rest.starts_with(b"~~~") => CloserMask::FENCE_TILDE,
        b':' if rest.starts_with(b":::") => CloserMask::FENCE_COLON,
        b'$' if rest.starts_with(b"$$") => CloserMask::FORMULA_CLOSE,
        b'\\' if rest.starts_with(b"\\]") => CloserMask::FORMULA_CLOSE,
        b'-' => {
            let mut bits = 0u16;
            if rest.starts_with(b"---") {
                bits |= CloserMask::FRONT_RULE;
            }
            if rest.starts_with(b"-->") {
                bits |= CloserMask::HTML_COMMENT_END;
            }
            bits
        }
        b'.' if rest.starts_with(b"...") => CloserMask::FRONT_RULE,
        b'%' if rest.starts_with(b"%%") => CloserMask::COMMENT_PERCENT,
        b'?' if rest.starts_with(b"?>") => CloserMask::HTML_PI_END,
        b']' if rest.starts_with(b"]]>") => CloserMask::HTML_CDATA_END,
        b'>' => CloserMask::HTML_DECL_END,
        b'{' => CloserMask::OPEN_BRACE,
        b'"' | b'\'' => CloserMask::QUOTE_CHAR,
        b'<' if rest.len() >= 5 && rest[1] == b'/' => {
            let name = &rest[2..];
            if starts_ignore_case(name, b"pre")
                || starts_ignore_case(name, b"style")
                || starts_ignore_case(name, b"script")
                || starts_ignore_case(name, b"textarea")
            {
                CloserMask::HTML_RAW_TAG_END
            } else {
                0
            }
        }
        _ => 0,
    }
}

fn scan_closer_bits_until(slice: &[u8], limit: usize) -> u16 {
    let stop = limit.min(slice.len());
    let mut bits = 0u16;
    let mut idx = 0usize;
    while idx < stop {
        if CLOSER_LEAD[usize::from(slice[idx])] {
            bits |= closer_bit_at(&slice[idx..]);
        }
        idx += 1;
    }
    bits
}

/// Associative monoid for 11-bit [`CloserMask`] with 9-byte leaf-seam fusion and
/// `\r\n`-aware blank-line tracking.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CloserStats {
    pub head_len: u8,
    pub head_bytes: [u8; 9],
    pub tail_len: u8,
    pub tail_bytes: [u8; 9],
    pub bits: u16,
    pub has_break: bool,
    pub starts_lf: bool,
    pub ends_cr: bool,
    pub head_blank: bool,
    pub tail_blank: bool,
    pub mid_blank: bool,
}

impl Default for CloserStats {
    fn default() -> Self {
        Self {
            head_len: 0,
            head_bytes: [0; 9],
            tail_len: 0,
            tail_bytes: [0; 9],
            bits: 0,
            has_break: false,
            starts_lf: false,
            ends_cr: false,
            head_blank: true,
            tail_blank: true,
            mid_blank: false,
        }
    }
}

impl CloserStats {
    #[allow(clippy::cast_possible_truncation)]
    pub fn from_bytes(slice: &[u8]) -> Self {
        if slice.is_empty() {
            return Self::default();
        }
        let take_head = slice.len().min(9);
        let mut head_bytes = [0u8; 9];
        head_bytes[..take_head].copy_from_slice(&slice[..take_head]);

        let take_tail = slice.len().min(9);
        let mut tail_bytes = [0u8; 9];
        tail_bytes[..take_tail].copy_from_slice(&slice[slice.len() - take_tail..]);

        let starts_lf = slice[0] == b'\n';
        let ends_cr = slice[slice.len() - 1] == b'\r';
        let mut bits = 0u16;
        let mut has_break = false;
        let mut head_blank = true;
        let mut cur_blank = true;
        let mut mid_blank = false;
        let mut idx = 0usize;
        while idx < slice.len() {
            let b = slice[idx];
            if b == b'\r' || b == b'\n' {
                if has_break {
                    mid_blank = mid_blank || cur_blank;
                } else {
                    head_blank = cur_blank;
                    has_break = true;
                }
                cur_blank = true;
                if b == b'\r' && idx + 1 < slice.len() && slice[idx + 1] == b'\n' {
                    idx += 2;
                } else {
                    idx += 1;
                }
            } else {
                if b != b' ' && b != b'\t' {
                    cur_blank = false;
                    if CLOSER_LEAD[usize::from(b)] {
                        bits |= closer_bit_at(&slice[idx..]);
                    }
                }
                idx += 1;
            }
        }
        let tail_blank = cur_blank;
        if !has_break {
            head_blank = cur_blank;
        }
        Self {
            head_len: take_head as u8,
            head_bytes,
            tail_len: take_tail as u8,
            tail_bytes,
            bits,
            has_break,
            starts_lf,
            ends_cr,
            head_blank,
            tail_blank,
            mid_blank,
        }
    }

    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub fn combine(self, right: Self) -> Self {
        if self.head_len == 0 {
            return right;
        }
        if right.head_len == 0 {
            return self;
        }

        let mut head_bytes = self.head_bytes;
        let mut head_len = self.head_len as usize;
        if head_len < 9 {
            let add = (9 - head_len).min(right.head_len as usize);
            head_bytes[head_len..head_len + add].copy_from_slice(&right.head_bytes[..add]);
            head_len += add;
        }

        let mut tail_bytes = [0u8; 9];
        let right_tail_len = right.tail_len as usize;
        let tail_len = if right_tail_len == 9 {
            tail_bytes = right.tail_bytes;
            9
        } else {
            let keep_left = (9 - right_tail_len).min(self.tail_len as usize);
            let left_from = (self.tail_len as usize) - keep_left;
            tail_bytes[..keep_left]
                .copy_from_slice(&self.tail_bytes[left_from..left_from + keep_left]);
            tail_bytes[keep_left..keep_left + right_tail_len]
                .copy_from_slice(&right.tail_bytes[..right_tail_len]);
            keep_left + right_tail_len
        };

        let mut seam = [0u8; 18];
        let left_n = self.tail_len as usize;
        let right_n = right.head_len as usize;
        seam[..left_n].copy_from_slice(&self.tail_bytes[..left_n]);
        seam[left_n..left_n + right_n].copy_from_slice(&right.head_bytes[..right_n]);
        let bits =
            self.bits | right.bits | scan_closer_bits_until(&seam[..left_n + right_n], left_n);

        let (has_break, head_blank, tail_blank, mid_blank) = if self.ends_cr && right.starts_lf {
            (
                true,
                self.head_blank,
                right.tail_blank,
                self.mid_blank || right.mid_blank,
            )
        } else {
            let seam_blank = self.tail_blank && right.head_blank;
            match (self.has_break, right.has_break) {
                (false, false) => (false, seam_blank, seam_blank, false),
                (true, false) => (true, self.head_blank, seam_blank, self.mid_blank),
                (false, true) => (true, seam_blank, right.tail_blank, right.mid_blank),
                (true, true) => (
                    true,
                    self.head_blank,
                    right.tail_blank,
                    self.mid_blank || seam_blank || right.mid_blank,
                ),
            }
        };

        Self {
            head_len: head_len as u8,
            head_bytes,
            tail_len: tail_len as u8,
            tail_bytes,
            bits,
            has_break,
            starts_lf: self.starts_lf,
            ends_cr: right.ends_cr,
            head_blank,
            tail_blank,
            mid_blank,
        }
    }

    /// Project the 11-bit [`CloserMask`] over a complete line-aligned span
    /// `[first_line_start .. last_line_content_end]`.
    pub const fn mask_for_lines(self) -> CloserMask {
        let blank = if self.has_break {
            self.head_blank || self.mid_blank || self.tail_blank
        } else {
            self.head_blank
        };
        let blank_bit = if blank { CloserMask::BLANK_LINE } else { 0 };
        CloserMask((self.bits & 0x0FFF) | blank_bit)
    }
}

/// Associative monoid summary over a slice of UTF-8 text.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TextStats {
    pub bytes: usize,
    pub utf16: usize,
    pub utf32: usize,
    pub breaks: usize,
    pub starts_lf: bool,
    pub ends_cr: bool,
    /// Whether a line ends in the slice.
    pub fed: bool,
    /// What the bytes before the first line end are to the lines that
    /// the text tells of: all of the slice when no line ends in it.
    pub head: LineScan,
    /// How many bytes are before the first line end.
    pub head_len: usize,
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
    /// Seam-fusing 11-bit block closer summary.
    pub closer: CloserStats,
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
        let units = UnitStats::from_slice(slice);
        let first = slice.iter().position(|byte| ends_line(*byte));
        let last = first.and_then(|_| slice.iter().rposition(|byte| ends_line(*byte)));
        let head_len = first.unwrap_or(slice.len());
        let (head, tail, tail_len) = if let (Some(first), Some(last)) = (first, last) {
            (
                LineScan::of(&slice[..first]),
                LineScan::of(&slice[last + 1..]),
                slice.len() - last - 1,
            )
        } else {
            let scan = LineScan::of(slice);
            (scan, scan, slice.len())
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
        let row = RowScan::of(&slice[..head_len]);
        let closer = CloserStats::from_bytes(slice);
        Self {
            bytes: units.bytes,
            utf16: units.utf16,
            utf32: units.utf32,
            breaks: units.breaks,
            starts_lf: units.starts_lf,
            ends_cr: units.ends_cr,
            fed: first.is_some(),
            head,
            head_len,
            tail,
            tail_len,
            rules,
            fences,
            tails,
            row,
            closer,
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
            utf32: self.utf32 + right.utf32,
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
            head_len: if self.fed {
                self.head_len
            } else {
                self.head_len + right.head_len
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
            closer: self.closer.combine(right.closer),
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

/// Full root summary view over [`TextStats`].
impl View<TextStats> for TextStats {
    fn of(stats: &TextStats, (): ()) -> Self {
        *stats
    }

    fn then(&self, right: &Self) -> Self {
        TreeStats::combine(self, right)
    }
}

/// Minimal byte-offset [`View`] over [`TextStats`] so byte-offset seeks avoid
/// combining line, table-row, and block-closer seam summaries.
#[derive(Clone, Copy, Debug, Default)]
struct OffsetSum(usize);

impl View<TextStats> for OffsetSum {
    #[inline]
    fn of(stats: &TextStats, (): ()) -> Self {
        Self(stats.bytes)
    }

    #[inline]
    fn then(&self, right: &Self) -> Self {
        Self(self.0 + right.0)
    }
}

/// Minimal code-unit and line-break [`View`] over [`TextStats`] for line and unit conversions.
#[derive(Clone, Copy, Debug, Default)]
struct UnitStats {
    bytes: usize,
    utf16: usize,
    utf32: usize,
    breaks: usize,
    starts_lf: bool,
    ends_cr: bool,
}

impl UnitStats {
    fn from_slice(slice: &[u8]) -> Self {
        if slice.is_empty() {
            return Self::default();
        }
        let mut utf16 = 0usize;
        let mut utf32 = 0usize;
        let mut breaks = 0usize;
        let mut idx = 0usize;
        while idx < slice.len() {
            let b = slice[idx];
            if b == b'\r' {
                breaks += 1;
                utf16 += 1;
                utf32 += 1;
                if idx + 1 < slice.len() && slice[idx + 1] == b'\n' {
                    utf16 += 1;
                    utf32 += 1;
                    idx += 2;
                    continue;
                }
                idx += 1;
            } else if b == b'\n' {
                breaks += 1;
                utf16 += 1;
                utf32 += 1;
                idx += 1;
            } else if b < 0x80 {
                utf16 += 1;
                utf32 += 1;
                idx += 1;
            } else if b < 0xE0 {
                utf16 += 1;
                utf32 += 1;
                idx += 2;
            } else if b < 0xF0 {
                utf16 += 1;
                utf32 += 1;
                idx += 3;
            } else {
                utf16 += 2;
                utf32 += 1;
                idx += 4;
            }
        }
        Self {
            bytes: slice.len(),
            utf16,
            utf32,
            breaks,
            starts_lf: slice[0] == b'\n',
            ends_cr: slice[slice.len() - 1] == b'\r',
        }
    }

    #[inline]
    #[must_use]
    fn combine(self, right: Self) -> Self {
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
            utf32: self.utf32 + right.utf32,
            breaks: self.breaks + right.breaks - fused_crlf,
            starts_lf: self.starts_lf,
            ends_cr: right.ends_cr,
        }
    }
}

impl View<TextStats> for UnitStats {
    #[inline]
    fn of(stats: &TextStats, (): ()) -> Self {
        Self {
            bytes: stats.bytes,
            utf16: stats.utf16,
            utf32: stats.utf32,
            breaks: stats.breaks,
            starts_lf: stats.starts_lf,
            ends_cr: stats.ends_cr,
        }
    }

    #[inline]
    fn then(&self, right: &Self) -> Self {
        Self::combine(*self, *right)
    }
}

#[derive(Debug)]
struct LeafText(Box<str>);

impl LeafText {
    #[inline]
    fn as_str(&self) -> &str {
        &self.0
    }
}

impl core::ops::Deref for LeafText {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

/// One chunk of the text: a whole number of scalars.
#[derive(Debug)]
pub struct TextLeaf {
    stats: TextStats,
    data: LeafText,
}

impl TreeItem for TextLeaf {
    type Stats = TextStats;
    type Tag = ();

    fn stats(&self) -> TextStats {
        self.stats
    }
}

fn leaf_of(slice: &[u8]) -> Arc<TextLeaf> {
    let valid = core::str::from_utf8(slice).expect("whole scalars per leaf");
    Arc::new(TextLeaf {
        stats: TextStats::from_bytes(slice),
        data: LeafText(valid.into()),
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

/// Replaces `[span.start, span.end)` in `tree` with `fresh` in a single seam pass,
/// keeping every chunk filled (`>= LEAF_MIN`) except a lone root chunk.
fn text_replace(tree: &TextTree, span: Bounds, fresh: &[u8]) -> TextTree {
    let total = tree.all::<OffsetSum>().0;
    if total == 0 {
        return TextTree::from_items(&leaves_of(fresh));
    }

    let mut p_lo_cache = None;
    let (lhs, head_part): (TextTree, &[u8]) = if span.start == 0 {
        (TextTree::default(), &[])
    } else if span.start >= total {
        (tree.clone(), &[])
    } else {
        let p_lo = tree
            .seek(|sum: &OffsetSum| sum.0 > span.start)
            .expect("a tree with bytes");
        let cut_lo = span.start - p_lo.before.0;
        let whole = tree.prefix(p_lo.index);
        p_lo_cache = Some(p_lo);
        let item_ref = &p_lo_cache.as_ref().expect("cached").item;
        if cut_lo == 0 {
            (whole, &[])
        } else {
            (whole, &item_ref.data[..cut_lo])
        }
    };

    let (rhs, tail_part): (TextTree, &[u8]) = if span.end >= total {
        (TextTree::default(), &[])
    } else if span.end == 0 {
        (tree.clone(), &[])
    } else if let Some(ref p_lo) = p_lo_cache {
        let lo_end = p_lo.before.0 + p_lo.item.data.len();
        match span.end.cmp(&lo_end) {
            core::cmp::Ordering::Less => {
                let cut_hi = span.end - p_lo.before.0;
                (tree.suffix(p_lo.index + 1), &p_lo.item.data[cut_hi..])
            }
            core::cmp::Ordering::Equal => (tree.suffix(p_lo.index + 1), &[]),
            core::cmp::Ordering::Greater => {
                let p_hi = tree
                    .seek(|sum: &OffsetSum| sum.0 > span.end)
                    .expect("a tree with bytes");
                let cut_hi = span.end - p_hi.before.0;
                if cut_hi == 0 {
                    (tree.suffix(p_hi.index), &[])
                } else {
                    let tail_vec = p_hi.item.data[cut_hi..].to_vec();
                    let mut seam =
                        Vec::with_capacity(head_part.len() + fresh.len() + tail_vec.len());
                    seam.extend_from_slice(head_part);
                    seam.extend_from_slice(fresh);
                    seam.extend_from_slice(&tail_vec);
                    return finish_text_seam(lhs, seam, tree.suffix(p_hi.index + 1));
                }
            }
        }
    } else {
        let p_hi = tree
            .seek(|sum: &OffsetSum| sum.0 > span.end)
            .expect("a tree with bytes");
        let cut_hi = span.end - p_hi.before.0;
        if cut_hi == 0 {
            (tree.suffix(p_hi.index), &[])
        } else {
            let tail_vec = p_hi.item.data[cut_hi..].to_vec();
            let mut seam = Vec::with_capacity(head_part.len() + fresh.len() + tail_vec.len());
            seam.extend_from_slice(head_part);
            seam.extend_from_slice(fresh);
            seam.extend_from_slice(&tail_vec);
            return finish_text_seam(lhs, seam, tree.suffix(p_hi.index + 1));
        }
    };

    let mut seam = Vec::with_capacity(head_part.len() + fresh.len() + tail_part.len());
    seam.extend_from_slice(head_part);
    seam.extend_from_slice(fresh);
    seam.extend_from_slice(tail_part);
    finish_text_seam(lhs, seam, rhs)
}

fn finish_text_seam(mut lhs: TextTree, mut seam: Vec<u8>, mut rhs: TextTree) -> TextTree {
    if let Some(leaf) = lhs.count().checked_sub(1).and_then(|at| lhs.item(at)) {
        if leaf.data.len() < LEAF_MIN && (!seam.is_empty() || rhs.count() > 0) {
            let mut combined = Vec::with_capacity(leaf.data.len() + seam.len());
            combined.extend_from_slice(&leaf.data);
            combined.extend_from_slice(&seam);
            seam = combined;
            lhs = lhs.prefix(lhs.count() - 1);
        }
    }
    if let Some(leaf) = rhs.item(0) {
        if leaf.data.len() < LEAF_MIN && (!seam.is_empty() || lhs.count() > 0) {
            seam.extend_from_slice(&leaf.data);
            rhs = rhs.suffix(1);
        }
    }
    if seam.is_empty() {
        return lhs.concat(&rhs);
    }
    while seam.len() < LEAF_MIN {
        if let Some(leaf) = lhs.count().checked_sub(1).and_then(|at| lhs.item(at)) {
            let mut combined = Vec::with_capacity(leaf.data.len() + seam.len());
            combined.extend_from_slice(&leaf.data);
            combined.extend_from_slice(&seam);
            seam = combined;
            lhs = lhs.prefix(lhs.count() - 1);
        } else if let Some(leaf) = rhs.item(0) {
            seam.extend_from_slice(&leaf.data);
            rhs = rhs.suffix(1);
        } else {
            break;
        }
    }
    let mid_leaves = if seam.len() <= LEAF_MAX {
        vec![leaf_of(&seam)]
    } else {
        leaves_of(&seam)
    };
    lhs.concat(&TextTree::from_items(&mid_leaves)).concat(&rhs)
}

/// Zero-copy iterator over the text chunks of a byte range of a [`SourceText`].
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
        match tree.seek(|sum: &OffsetSum| sum.0 > start) {
            Some(place) if left > 0 => Self {
                leaves: tree.items(place.index),
                from: start - place.before.0,
                left,
            },
            _ => Self {
                leaves: tree.items(tree.count()),
                from: 0,
                left: 0,
            },
        }
    }

    pub(crate) fn next_bytes(&mut self) -> Option<&'a [u8]> {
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
        if self.left == 0 {
            return None;
        }
        let leaf = self.leaves.next()?;
        let to = leaf.data.len().min(self.from + self.left);
        let piece = &leaf.data.as_str()[self.from..to];
        self.left -= piece.len();
        self.from = 0;
        Some(piece)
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

    /// Construct a `TextStore` whose physical leaf boundaries preserve every valid cut in `cuts`.
    pub fn from_pieces(source: &str, cuts: &[usize]) -> Self {
        let bytes = source.as_bytes();
        if bytes.is_empty() {
            return Self::default();
        }
        let mut leaves = Vec::new();
        for pair in cuts.windows(2) {
            let start = pair[0].min(bytes.len());
            let end = pair[1].min(bytes.len());
            if start < end {
                leaves.extend(leaves_of(&bytes[start..end]));
            }
        }
        if leaves.is_empty() {
            return Self::from_text(source);
        }
        Self {
            tree: TextTree::from_items(&leaves),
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
            Unit::Utf32 => self.stats().utf32,
        }
    }

    /// Total UTF-8 byte count (`O(1)`).
    pub fn len_bytes(&self) -> usize {
        self.tree.all::<OffsetSum>().0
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

    /// The leaf that holds byte `offset` (`offset < len`), paired with the byte
    /// offset of all text before that leaf (`O(log n)`).
    fn seek(&self, offset: usize) -> Option<(&TextLeaf, usize)> {
        if offset >= self.len_bytes() {
            return None;
        }
        let place = self.tree.seek(|sum: &OffsetSum| sum.0 > offset)?;
        Some((place.item.as_ref(), place.before.0))
    }

    /// The leaf slice holding `offset`, paired with the byte start of that leaf (`O(log n)`).
    pub fn leaf_at(&self, offset: usize) -> (&[u8], usize) {
        match self.seek(offset) {
            Some((leaf, before_bytes)) => (&leaf.data, before_bytes),
            None => (&[], self.len_bytes()),
        }
    }

    pub fn leaf_str_at(&self, offset: usize) -> (&str, usize) {
        match self.seek(offset) {
            Some((leaf, before_bytes)) => (leaf.data.as_str(), before_bytes),
            None => ("", self.len_bytes()),
        }
    }

    /// Create a zero-copy [`RopeCursor`] bounded to `bounds` (`O(log n)`).
    pub fn cursor_in(&self, bounds: Bounds) -> RopeCursor<'_> {
        RopeCursor::new(self, bounds)
    }

    /// Create a zero-copy [`RopeCursor`] bounded to `bounds` that skips sorted disjoint `holes`.
    pub fn cursor_in_with_holes<'a>(
        &'a self,
        bounds: Bounds,
        holes: HoleSlice<'a>,
    ) -> RopeCursor<'a> {
        RopeCursor::with_holes(self, bounds, holes)
    }

    /// Create a zero-copy [`RopeCursor`] reusing a caller-supplied [`LeafCache`] across sequential steps.
    pub fn cursor_cached<'t, 'h>(
        &'t self,
        bounds: Bounds,
        holes: HoleSlice<'h>,
        cache: &mut LeafCache<'t>,
    ) -> RopeCursor<'h>
    where
        't: 'h,
    {
        RopeCursor::with_holes_cached(self, bounds, holes, cache)
    }

    /// Inspect a single byte at `offset` in `O(log n)`.
    pub fn byte_at(&self, offset: usize) -> Option<u8> {
        let (leaf, before_bytes) = self.seek(offset)?;
        Some(leaf.data[offset - before_bytes])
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
        let place = self.tree.seek(|sum: &OffsetSum| sum.0 > from)?;
        // The scan of the line the search is in, where that line starts,
        // and where the next chunk starts. A subtree with no such line is
        // passed by its summary, so the walk is one path to the line.
        let mut run = LineScan::default();
        let mut start = from;
        let mut base = place.before.0;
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
        if bounds.start >= end {
            return out;
        }
        let Some(place) = self.tree.seek(|sum: &OffsetSum| sum.0 > bounds.start) else {
            return out;
        };
        let mut base = place.before.0;
        self.tree.walk(place.index, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if base >= end {
                    return Walk::Stop;
                }
                if base >= bounds.start && stats.fed && base + stats.head_len == end {
                    out = out.then(stats.row);
                    base = end;
                    return Walk::Stop;
                }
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
                out = out.then(if from == 0 && to == item.stats.head_len {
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

    /// Byte offset of the `nth` (zero-based) unescaped `|` within single-line
    /// `bounds`, resolved in `O(log n)` using [`RowScan`] subtree summaries.
    #[must_use]
    pub fn nth_row_pipe(&self, bounds: Bounds, nth: usize) -> Option<usize> {
        let end = bounds.end.min(self.len_bytes());
        if bounds.start >= end {
            return None;
        }
        let place = self.tree.seek(|sum: &OffsetSum| sum.0 > bounds.start)?;
        let mut base = place.before.0;
        let mut seen = 0usize;
        let mut prev_esc = false;
        let mut found = None;
        self.tree.walk(place.index, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if base >= end {
                    return Walk::Stop;
                }
                let full_line_head =
                    base >= bounds.start && stats.fed && base + stats.head_len == end;
                let full_span = base >= bounds.start && !stats.fed && base + stats.bytes <= end;
                if full_line_head || full_span {
                    let kept = prev_esc && matches!(stats.row.ends(), Some((b'|', _)));
                    let sub_pipes = (stats.row.pipes() as usize).saturating_sub(usize::from(kept));
                    if seen + sub_pipes <= nth {
                        seen += sub_pipes;
                        if let Some((_, last_b)) = stats.row.ends() {
                            prev_esc = last_b == b'\\';
                        }
                        if full_line_head {
                            base = end;
                            return Walk::Stop;
                        }
                        base += stats.bytes;
                        return Walk::Pass;
                    }
                }
                Walk::Open
            }
            Visit::Item { item, .. } => {
                if base >= end {
                    return Walk::Stop;
                }
                let from = bounds.start.saturating_sub(base);
                let to = (end - base).min(item.data.len());
                if from < to {
                    if from == 0 && to == item.stats.head_len {
                        let kept = prev_esc && matches!(item.stats.row.ends(), Some((b'|', _)));
                        let leaf_pipes =
                            (item.stats.row.pipes() as usize).saturating_sub(usize::from(kept));
                        if seen + leaf_pipes <= nth {
                            seen += leaf_pipes;
                            if let Some((_, last_b)) = item.stats.row.ends() {
                                prev_esc = last_b == b'\\';
                            }
                            base += item.data.len();
                            return Walk::Pass;
                        }
                    }
                    for (rel_i, &b) in item.data[from..to].iter().enumerate() {
                        if b == b'|' && !prev_esc {
                            if seen == nth {
                                found = Some(base + from + rel_i);
                                return Walk::Stop;
                            }
                            seen += 1;
                        }
                        prev_esc = b == b'\\';
                    }
                }
                base += item.data.len();
                Walk::Pass
            }
        });
        found
    }

    /// What the bytes of `bounds`, which no line ends in, are to the lines
    /// that the text tells of, in `O(log n)`, as [`row`][Self::row] is.
    pub fn scan(&self, bounds: Bounds) -> LineScan {
        let end = bounds.end.min(self.len_bytes());
        let mut out = LineScan::default();
        if bounds.start >= end {
            return out;
        }
        let Some(place) = self.tree.seek(|sum: &OffsetSum| sum.0 > bounds.start) else {
            return out;
        };
        let mut base = place.before.0;
        self.tree.walk(place.index, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if base >= end {
                    return Walk::Stop;
                }
                if base >= bounds.start && stats.fed && base + stats.head_len == end {
                    out = out.then(stats.head);
                    base = end;
                    return Walk::Stop;
                }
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
                out = out.then(if from == 0 && to == item.stats.head_len {
                    item.stats.head
                } else {
                    LineScan::of(&item.data[from.min(to)..to])
                });
                base += item.data.len();
                Walk::Pass
            }
        });
        out
    }

    /// Seam-fused [`CloserStats`] over `bounds` in `O(log n)`.
    pub fn closer_stats(&self, bounds: Bounds) -> CloserStats {
        let end = bounds.end.min(self.len_bytes());
        if bounds.start >= end {
            return CloserStats::default();
        }
        let mut out = CloserStats::default();
        let Some(place) = self.tree.seek(|sum: &OffsetSum| sum.0 > bounds.start) else {
            return out;
        };
        let mut base = place.before.0;
        self.tree.walk(place.index, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if base < bounds.start || base + stats.bytes > end {
                    return Walk::Open;
                }
                out = out.combine(stats.closer);
                base += stats.bytes;
                Walk::Pass
            }
            Visit::Item { item, .. } => {
                if base >= end {
                    return Walk::Stop;
                }
                let from = bounds.start.saturating_sub(base);
                let to = (end - base).min(item.data.len());
                out = out.combine(if from == 0 && to == item.data.len() {
                    item.stats.closer
                } else {
                    CloserStats::from_bytes(&item.data[from.min(to)..to])
                });
                base += item.data.len();
                Walk::Pass
            }
        });
        out
    }

    /// Evaluate the complete 11-bit [`CloserMask`] over complete line-aligned `bounds` in `O(log n)`.
    pub fn closer_mask(&self, bounds: Bounds) -> CloserMask {
        let first_start = self.line_start_from(bounds.start);
        let last_end = self.line_end_from(bounds.end.min(self.len_bytes()));
        self.closer_stats(Bounds::new(first_start, last_end))
            .mask_for_lines()
    }

    /// Evaluate the union [`CloserMask`] across the complete post-edit lines of `edits` in `O(k log n)`.
    pub fn affected_lines_closer_mask(&self, edits: &[CommittedEdit]) -> CloserMask {
        let mut mask = CloserMask::NONE;
        for edit in edits {
            mask = mask.union(self.closer_mask(edit.new_range));
        }
        mask
    }

    /// True if `bounds` contains `"` or `'` (`CloserMask::QUOTE_CHAR`) in `O(log n)`.
    pub fn has_quote_in(&self, bounds: Bounds) -> bool {
        (self.closer_stats(bounds).bits & CloserMask::QUOTE_CHAR) != 0
    }

    /// Walks leaf byte slices intersecting `[floor, before)` right-to-left whose leaf holds at
    /// least one bit of `need`, skipping `need`-free subtrees in `O(log n)` with zero heap
    /// allocations while accumulating the [`CloserMask`] of all bytes in `(chunk_end, before)`.
    pub fn walk_leaves_back(
        &self,
        floor: usize,
        before: usize,
        need: CloserMask,
        mut on_chunk: impl FnMut(usize, &[u8], CloserMask) -> Walk,
    ) {
        let end = before.min(self.len_bytes());
        if floor >= end || need.0 == 0 {
            return;
        }
        if self
            .tree
            .stats()
            .is_none_or(|s| (s.closer.bits & need.0) == 0)
        {
            return;
        }
        let (end_place, mut rem_end) = match self.tree.seek(|sum: &OffsetSum| sum.0 >= end) {
            Some(p) => (p.index + 1, p.before.0 + p.item.data.len()),
            None => (self.tree.count(), self.len_bytes()),
        };
        let mut after_bits = 0u16;
        self.tree.walk_back(end_place, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                let sub_start = rem_end.saturating_sub(stats.bytes);
                if rem_end <= floor {
                    return Walk::Stop;
                }
                if (stats.closer.bits & need.0) != 0 {
                    Walk::Open
                } else {
                    if sub_start >= floor && rem_end <= end {
                        after_bits |= stats.closer.bits;
                    } else if (stats.closer.bits & !after_bits) != 0 {
                        return Walk::Open;
                    }
                    rem_end = sub_start;
                    Walk::Pass
                }
            }
            Visit::Item { item, .. } => {
                let item_start = rem_end.saturating_sub(item.data.len());
                if rem_end <= floor {
                    return Walk::Stop;
                }
                let lo = floor.saturating_sub(item_start).min(item.data.len());
                let hi = end.saturating_sub(item_start).min(item.data.len());
                if lo < hi {
                    let slice = &item.data[lo..hi];
                    let has_need = (item.stats.closer.bits & need.0) != 0;
                    if has_need
                        && on_chunk(item_start + lo, slice, CloserMask(after_bits)) == Walk::Stop
                    {
                        return Walk::Stop;
                    }
                    if lo == 0 && hi == item.data.len() {
                        after_bits |= item.stats.closer.bits;
                    } else if (item.stats.closer.bits & !after_bits) != 0 {
                        after_bits |= scan_closer_bits_until(slice, slice.len());
                    }
                }
                rem_end = item_start;
                Walk::Pass
            }
        });
    }

    /// Finds the rightmost `{` in `[floor, before)` in `O(log n)` by skipping
    /// subtrees without `CloserMask::OPEN_BRACE` (`0` heap allocations).
    pub fn rfind_open_brace(&self, floor: usize, before: usize) -> Option<usize> {
        let mut found = None;
        self.walk_leaves_back(
            floor,
            before,
            CloserMask(CloserMask::OPEN_BRACE),
            |base, slice, _| {
                if let Some(rel) = slice.iter().rposition(|&b| b == b'{') {
                    found = Some(base + rel);
                    Walk::Stop
                } else {
                    Walk::Pass
                }
            },
        );
        found
    }

    /// Finds the leftmost `` ` `` in `[from, before)` in `O(log n)` by skipping
    /// subtrees without `CloserMask::BACKTICK_CHAR`.
    pub fn find_backtick(&self, from: usize, before: usize) -> Option<usize> {
        let end = before.min(self.len_bytes());
        if from >= end {
            return None;
        }
        if self
            .tree
            .stats()
            .is_none_or(|s| (s.closer.bits & CloserMask::BACKTICK_CHAR) == 0)
        {
            return None;
        }
        let place = self.tree.seek(|sum: &OffsetSum| sum.0 > from)?;
        let mut base = place.before.0;
        let mut found: Option<usize> = None;
        self.tree.walk(place.index, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if base >= end {
                    return Walk::Stop;
                }
                if (stats.closer.bits & CloserMask::BACKTICK_CHAR) != 0 {
                    Walk::Open
                } else {
                    base += stats.bytes;
                    Walk::Pass
                }
            }
            Visit::Item { item, .. } => {
                if base >= end {
                    return Walk::Stop;
                }
                if (item.stats.closer.bits & CloserMask::BACKTICK_CHAR) != 0 {
                    let lo = from.saturating_sub(base);
                    let hi = (end - base).min(item.data.len());
                    if lo < hi {
                        if let Some(rel) = item.data[lo..hi].iter().position(|&b| b == b'`') {
                            found = Some(base + lo + rel);
                            return Walk::Stop;
                        }
                    }
                }
                base += item.data.len();
                Walk::Pass
            }
        });
        found
    }

    /// Where the line that holds the scalar border `offset` ends, before
    /// its line ending, in `O(log n)`.
    pub fn line_end_from(&self, offset: usize) -> usize {
        let next = self.next_line_end(offset);
        if next <= offset {
            return offset.min(self.len_bytes());
        }
        let ending =
            |back: usize, byte: u8| next >= back && self.byte_at(next - back) == Some(byte);
        (if ending(1, b'\n') {
            next - 1 - usize::from(ending(2, b'\r'))
        } else {
            next - usize::from(ending(1, b'\r'))
        })
        .max(self.line_start_from(offset))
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
        let mut chunks = self.raw_chunks(bounds.start, bounds.end);
        let mut out = String::with_capacity(chunks.left);
        for piece in &mut chunks {
            out.push_str(piece);
        }
        out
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

    /// Deterministic 64-bit FNV-1a hash over `[bounds.start, bounds.end)` without allocating.
    #[must_use]
    pub fn hash_bytes(&self, bounds: Bounds) -> u64 {
        let mut h: u64 = 0xCBF2_9CE4_8422_2325;
        let mut chunks = self.raw_chunks(bounds.start, bounds.end);
        while let Some(piece) = chunks.next_bytes() {
            for &b in piece {
                let norm = if b == b'\r' { b'\n' } else { b };
                h = (h ^ u64::from(norm)).wrapping_mul(0x0000_0100_0000_01B3);
            }
        }
        h
    }

    /// Export full document text (explicit `O(n)` operation).
    pub fn full_text(&self) -> String {
        self.slice_str(Bounds::new(0, self.len_bytes()))
    }

    /// Scans forward across leaf slices from `from` up to `limit`, returning the first
    /// byte offset where the byte differs from `byte` (or `limit.min(self.len_bytes())`).
    pub fn run_end_of(&self, from: usize, limit: usize, byte: u8) -> usize {
        let cap = limit.min(self.len_bytes());
        if from >= cap {
            return cap;
        }
        let mut cur = from;
        let mut chunks = self.raw_chunks(from, cap);
        while let Some(slice) = chunks.next_bytes() {
            if let Some(rel) = slice.iter().position(|&b| b != byte) {
                return cur + rel;
            }
            cur += slice.len();
        }
        cur
    }

    /// Scans backward across leaf slices from `at` down to `floor`, returning the earliest
    /// byte offset `>= floor` whose suffix up to `at` consists solely of `byte`.
    pub fn run_start_of(&self, floor: usize, at: usize, byte: u8) -> usize {
        let mut cur = at.min(self.len_bytes());
        if cur <= floor {
            return cur;
        }
        while cur > floor {
            let (leaf, base) = self.leaf_at(cur - 1);
            let lo = floor.max(base);
            let slice = &leaf[(lo - base)..(cur - base)];
            if let Some(rel) = slice.iter().rposition(|&b| b != byte) {
                return lo + rel + 1;
            }
            cur = lo;
        }
        cur
    }

    /// Where the line starts that holds `from`, in `O(log n)`.
    pub fn line_start_from(&self, from: usize) -> usize {
        let len = self.len_bytes();
        let at = from.min(len);
        if at == 0
            || self
                .tree
                .stats()
                .is_none_or(|s| s.breaks == 0 || at <= s.head_len)
        {
            return 0;
        }
        let Some(place) = self.tree.seek(|sum: &UnitStats| sum.bytes >= at) else {
            return 0;
        };
        let base = place.before.bytes;
        let mut cut = at - base;
        let data = &place.item.data;
        let split_crlf = data[cut - 1] == b'\r'
            && if cut < data.len() {
                data[cut] == b'\n'
            } else {
                at < len && self.byte_at(at) == Some(b'\n')
            };
        if split_crlf {
            cut -= 1;
        }
        if cut > 0 && place.item.stats.breaks > 0 {
            if let Some(rel) = data[..cut].iter().rposition(|&b| ends_line(b)) {
                return base + rel + 1;
            }
        }
        self.start_of_line(place.before.breaks)
    }

    /// The offset after the line ending of the line that holds `from`,
    /// in `O(log n)`.
    pub fn next_line_end(&self, from: usize) -> usize {
        let len = self.len_bytes();
        let at = from.min(len);
        if at >= len {
            return len;
        }
        if let Some(s) = self.tree.stats() {
            if s.breaks == 0 {
                return len;
            }
            if at <= s.head_len {
                let brk = s.head_len;
                let is_crlf =
                    self.byte_at(brk) == Some(b'\r') && self.byte_at(brk + 1) == Some(b'\n');
                return brk + 1 + usize::from(is_crlf);
            }
        } else {
            return len;
        }
        let Some(place) = self.tree.seek(|sum: &OffsetSum| sum.0 > at) else {
            return len;
        };
        let base = place.before.0;
        let cut = at - base;
        let data = &place.item.data;
        if place.item.stats.breaks > 0 {
            if let Some(rel) = data[cut..].iter().position(|&b| ends_line(b)) {
                let end = at + rel + 1;
                let is_cr = data[cut + rel] == b'\r';
                let next_lf = is_cr
                    && if cut + rel + 1 < data.len() {
                        data[cut + rel + 1] == b'\n'
                    } else {
                        self.byte_at(end) == Some(b'\n')
                    };
                return end + usize::from(next_lf);
            }
        }
        let mut cur_base = base + data.len();
        let mut found = None;
        self.tree.walk(place.index + 1, &mut |visit| match visit {
            Visit::Tree { stats, .. } => {
                if stats.breaks == 0 {
                    cur_base += stats.bytes;
                    Walk::Pass
                } else {
                    Walk::Open
                }
            }
            Visit::Item { item, .. } => {
                if item.stats.breaks == 0 {
                    cur_base += item.data.len();
                    return Walk::Pass;
                }
                if let Some(idx) = item.data.iter().position(|&b| ends_line(b)) {
                    let end = cur_base + idx + 1;
                    let is_cr = item.data[idx] == b'\r';
                    let next_lf = is_cr
                        && if idx + 1 < item.data.len() {
                            item.data[idx + 1] == b'\n'
                        } else {
                            self.byte_at(end) == Some(b'\n')
                        };
                    found = Some(end + usize::from(next_lf));
                    return Walk::Stop;
                }
                cur_base += item.data.len();
                Walk::Pass
            }
        });
        found.unwrap_or(len)
    }

    /// Compute prefix code-unit and break summary over `[0, offset)` in `O(log n)`.
    fn prefix_units(&self, offset: usize) -> UnitStats {
        if offset >= self.len_bytes() {
            return self.tree.all::<UnitStats>();
        }
        match self.tree.seek(|sum: &UnitStats| sum.bytes > offset) {
            Some(place) => place.before.combine(UnitStats::from_slice(
                &place.item.data[..offset - place.before.bytes],
            )),
            None => self.tree.all::<UnitStats>(),
        }
    }

    /// The 0-based line of scalar border `offset`, unchecked (`O(log n)`).
    ///
    /// An offset between the `\r` and `\n` of one line ending is on the line
    /// that ending closes.
    fn line_of(&self, offset: usize) -> usize {
        let before = self.prefix_units(offset);
        let split_crlf = before.ends_cr && self.byte_at(offset) == Some(b'\n');
        before.breaks - usize::from(split_crlf)
    }

    /// The byte offset where 0-based `line` starts, for `line <= breaks` (`O(log n)`).
    fn start_of_line(&self, line: usize) -> usize {
        if line == 0 {
            return 0;
        }
        // The first leaf with which the count of endings reaches `line`.
        let Some(place) = self.tree.seek(|sum: &UnitStats| sum.breaks >= line) else {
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

    /// The byte offset where 0-based `line` ends before its line break (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] when `line >= self.line_count()`.
    pub fn line_end(&self, line: usize) -> Result<usize, SessionError> {
        let count = self.line_count();
        if line >= count {
            return Err(SessionError::OutOfBounds {
                range: Bounds::new(line, line),
                len: count,
            });
        }
        if line + 1 >= count {
            return Ok(self.len_bytes());
        }
        let next = self.start_of_line(line + 1);
        let ending =
            |back: usize, byte: u8| next >= back && self.byte_at(next - back) == Some(byte);
        let end = if ending(1, b'\n') {
            next - 1 - usize::from(ending(2, b'\r'))
        } else {
            next - usize::from(ending(1, b'\r'))
        };
        Ok(end)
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
            Unit::Utf16 => self.prefix_units(byte).utf16,
            Unit::Utf32 => self.prefix_units(byte).utf32,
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
            Unit::Utf32 => self.utf32_to_byte(offset),
        }
    }

    fn utf16_to_byte(&self, utf16_offset: usize) -> Result<usize, SessionError> {
        let total = self.tree.all::<UnitStats>();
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
            .seek(|sum: &UnitStats| sum.utf16 > utf16_offset)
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

    fn utf32_to_byte(&self, utf32_offset: usize) -> Result<usize, SessionError> {
        let total = self.tree.all::<UnitStats>();
        if utf32_offset > total.utf32 {
            return Err(SessionError::OutOfBounds {
                range: Bounds::new(utf32_offset, utf32_offset),
                len: total.utf32,
            });
        }
        if utf32_offset == total.utf32 {
            return Ok(total.bytes);
        }
        let place = self
            .tree
            .seek(|sum: &UnitStats| sum.utf32 > utf32_offset)
            .expect("a tree with scalars");
        let mut rem = utf32_offset - place.before.utf32;
        let slice = &place.item.data;
        let mut idx = 0usize;
        while rem > 0 && idx < slice.len() {
            let b = slice[idx];
            idx += if b < 0x80 {
                1
            } else if b < 0xE0 {
                2
            } else if b < 0xF0 {
                3
            } else {
                4
            };
            rem -= 1;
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
            Unit::Utf16 => self.prefix_units(offset).utf16 - self.prefix_units(line_start).utf16,
            Unit::Utf32 => self.prefix_units(offset).utf32 - self.prefix_units(line_start).utf32,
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

    /// Atomically validate and apply `edits` expressed in `unit` (`Unit::Utf8`, `Unit::Utf16`, or `Unit::Utf32`).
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
            Unit::Utf16 | Unit::Utf32 => {
                if edits.is_empty() {
                    return Ok(None);
                }
                let unit_len = self.len(unit);
                let mut byte_edits = Vec::with_capacity(edits.len());
                for edit in edits {
                    if edit.range.start > edit.range.end || edit.range.end > unit_len {
                        return Err(SessionError::OutOfBounds {
                            range: edit.range,
                            len: unit_len,
                        });
                    }
                    let b_start = self.to_byte(edit.range.start, unit)?;
                    let b_end = self.to_byte(edit.range.end, unit)?;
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

        // From the last edit to the first, so each range stays in old coordinates.
        let mut next_tree = self.tree.clone();
        for edit in effective.iter().rev() {
            next_tree = text_replace(&next_tree, edit.range, edit.text.as_bytes());
        }

        let store = Self { tree: next_tree };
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

/// Borrowed, read-only access to the text of one snapshot, with every unit
/// conversion (UTF-8 bytes, UTF-16 code units, UTF-32 scalars, lines).
///
/// Offsets passed in and returned are UTF-8 bytes unless a [`Unit`] says
/// otherwise; line numbers are 0-based (`0..line_count()`).
#[derive(Clone, Copy, Debug)]
pub struct SourceText<'a> {
    store: &'a TextStore,
}

impl<'a> SourceText<'a> {
    pub(crate) fn new(store: &'a TextStore) -> Self {
        Self { store }
    }

    /// Total length in `unit` (`O(1)`).
    pub fn len(&self, unit: Unit) -> usize {
        self.store.len(unit)
    }

    /// True when the text has no bytes.
    pub fn is_vacant(&self) -> bool {
        self.store.is_vacant()
    }

    /// Count of lines (`O(1)`), at least `1`: one more than the line endings.
    pub fn line_count(&self) -> usize {
        self.store.line_count()
    }

    /// Borrow `bounds` as UTF-8 chunks without copying.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn chunks(&self, bounds: Bounds) -> Result<TextChunks<'a>, SessionError> {
        self.store.chunks(bounds)
    }

    /// Copy `bounds` into a `String`.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn slice(&self, bounds: Bounds) -> Result<String, SessionError> {
        let chunks = self.store.chunks(bounds)?;
        let mut out = String::with_capacity(bounds.end - bounds.start);
        for chunk in chunks {
            out.push_str(chunk);
        }
        Ok(out)
    }

    /// The 0-based line that holds `byte` (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn line_at(&self, byte: usize) -> Result<usize, SessionError> {
        self.store.line_at(byte)
    }

    /// The byte offset where 0-based `line` starts (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] when `line >= self.line_count()`.
    pub fn line_start(&self, line: usize) -> Result<usize, SessionError> {
        self.store.line_start(line)
    }

    /// The byte offset where 0-based `line` ends before its line break (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] when `line >= self.line_count()`.
    pub fn line_end(&self, line: usize) -> Result<usize, SessionError> {
        self.store.line_end(line)
    }

    /// Complete 11-bit [`CloserMask`] over the complete line-aligned span of `bounds` (`O(log n)`).
    pub fn closer_mask(&self, bounds: Bounds) -> CloserMask {
        self.store.closer_mask(bounds)
    }

    /// Convert a byte offset to an offset in `unit` (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn to_unit(&self, byte: usize, unit: Unit) -> Result<usize, SessionError> {
        self.store.to_unit(byte, unit)
    }

    /// Convert an offset in `unit` to a byte offset (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn to_byte(&self, offset: usize, unit: Unit) -> Result<usize, SessionError> {
        self.store.to_byte(offset, unit)
    }

    /// Convert byte `bounds` to bounds in `unit` (`O(log n)`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::OutOfBounds`] or [`SessionError::NotCharBorder`] if invalid.
    pub fn bounds_in(&self, bounds: Bounds, unit: Unit) -> Result<Bounds, SessionError> {
        if bounds.start > bounds.end {
            return Err(SessionError::OutOfBounds {
                range: bounds,
                len: self.store.len_bytes(),
            });
        }
        Ok(Bounds::new(
            self.store.to_unit(bounds.start, unit)?,
            self.store.to_unit(bounds.end, unit)?,
        ))
    }
}

/// Single sorted disjoint container-prefix hole with cumulative preceding hole byte count.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HoleSpan {
    pub bounds: Bounds,
    pub before: usize,
}

/// Borrowed slice of prefix-summed container continuation holes (`O(log H)` range byte queries).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HoleSlice<'a>(&'a [HoleSpan]);

impl<'a> HoleSlice<'a> {
    pub const NONE: Self = Self(&[]);

    pub const fn is_empty(self) -> bool {
        self.0.is_empty()
    }

    pub const fn len(self) -> usize {
        self.0.len()
    }

    pub const fn spans(self) -> &'a [HoleSpan] {
        self.0
    }

    #[must_use]
    pub fn subslice(self, from: usize) -> Self {
        Self(&self.0[from.min(self.0.len())..])
    }

    pub fn get(self, index: usize) -> Option<Bounds> {
        self.0.get(index).map(|s| s.bounds)
    }

    pub fn partition_end_le(self, pos: usize) -> usize {
        self.0.partition_point(|s| s.bounds.end <= pos)
    }

    pub fn partition_start_lt(self, pos: usize) -> usize {
        self.0.partition_point(|s| s.bounds.start < pos)
    }

    /// Computes total hole bytes across `self.0[hole_idx..last_idx]` clamped to `limit` in `O(1)`.
    ///
    /// Requires `hole_idx <= last_idx <= self.0.len()` and every hole in `hole_idx..last_idx`
    /// to have `bounds.start < limit`, with all holes `< last_idx - 1` satisfying `bounds.end <= limit`.
    pub fn bytes_in_window(self, hole_idx: usize, last_idx: usize, limit: usize) -> usize {
        if hole_idx >= last_idx {
            0
        } else {
            let last = self.0[last_idx - 1];
            (last.before - self.0[hole_idx].before)
                + last.bounds.end.min(limit).saturating_sub(last.bounds.start)
        }
    }

    pub fn iter_bounds(
        self,
    ) -> impl DoubleEndedIterator<Item = Bounds> + ExactSizeIterator + Clone + 'a {
        self.0.iter().map(|s| s.bounds)
    }
}

/// Owned sorted disjoint container continuation holes maintaining running cumulative byte totals.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HoleList {
    spans: Vec<HoleSpan>,
    total: usize,
}

impl HoleList {
    pub const fn new() -> Self {
        Self {
            spans: Vec::new(),
            total: 0,
        }
    }

    pub fn from_bounds(holes: &[Bounds]) -> Self {
        let mut list = Self::new();
        for &b in holes {
            list.push_merged(b);
        }
        list
    }

    pub fn clear(&mut self) {
        self.spans.clear();
        self.total = 0;
    }

    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    pub fn len(&self) -> usize {
        self.spans.len()
    }

    pub fn as_slice(&self) -> HoleSlice<'_> {
        HoleSlice(&self.spans)
    }

    pub fn iter_bounds(&self) -> impl DoubleEndedIterator<Item = Bounds> + ExactSizeIterator + '_ {
        self.spans.iter().map(|s| s.bounds)
    }

    pub fn push_merged(&mut self, next: Bounds) {
        if next.start >= next.end {
            return;
        }
        if let Some(last) = self.spans.last_mut() {
            if next.start <= last.bounds.end {
                if next.end > last.bounds.end {
                    let add = next.end - last.bounds.end;
                    last.bounds.end = next.end;
                    self.total += add;
                }
                return;
            }
        }
        let before = self.total;
        self.total += next.end - next.start;
        self.spans.push(HoleSpan {
            bounds: next,
            before,
        });
    }

    pub fn extend_from_slice(&mut self, other: HoleSlice<'_>) {
        for b in other.iter_bounds() {
            self.push_merged(b);
        }
    }

    pub fn split_at(&self, cut_at: usize) -> (Self, Self) {
        let mut before = Self::new();
        let mut after = Self::new();
        for s in &self.spans {
            let h = s.bounds;
            if h.end <= cut_at {
                before.push_merged(h);
            } else if h.start >= cut_at {
                after.push_merged(h);
            } else {
                before.push_merged(Bounds::new(h.start, cut_at));
                after.push_merged(Bounds::new(cut_at, h.end));
            }
        }
        (before, after)
    }
}

/// Zero-copy cursor reading directly across [`TextStore`] leaf slices (`512..=2048` B)
/// while transparently skipping sorted disjoint container continuation `holes`.
///
/// `chunk` is clamped between the preceding hole end and the next hole start, so fast-path
/// byte peeks, scalar peeks, steps, and backward peeks inside `chunk` execute in `O(1)`
/// without copying or remapping host text, and cursor construction / `with_bounds` / `advance_to`
/// execute in `O(log H)` via prefix-summed [`HoleSlice`].
#[derive(Clone, Copy, Debug, Default)]
pub struct LeafCache<'a> {
    leaf: &'a str,
    base: usize,
}

impl<'a> LeafCache<'a> {
    pub const fn new() -> Self {
        Self { leaf: "", base: 0 }
    }

    #[inline]
    pub fn leaf_at(&mut self, store: &'a TextStore, offset: usize) -> (&'a [u8], usize) {
        let (s, b) = self.leaf_str_at(store, offset);
        (s.as_bytes(), b)
    }

    #[inline]
    pub fn leaf_str_at(&mut self, store: &'a TextStore, offset: usize) -> (&'a str, usize) {
        if offset >= self.base && offset < self.base + self.leaf.len() {
            (self.leaf, self.base)
        } else {
            let (leaf, base) = store.leaf_str_at(offset);
            self.leaf = leaf;
            self.base = base;
            (leaf, base)
        }
    }

    #[inline]
    pub fn byte_at(&mut self, store: &'a TextStore, offset: usize) -> Option<u8> {
        if offset >= self.base && offset < self.base + self.leaf.len() {
            Some(self.leaf.as_bytes()[offset - self.base])
        } else {
            let (leaf, base) = store.leaf_str_at(offset);
            if offset >= base && offset < base + leaf.len() {
                self.leaf = leaf;
                self.base = base;
                Some(leaf.as_bytes()[offset - base])
            } else {
                None
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RopeCursor<'a> {
    store: &'a TextStore,
    leaf_str: &'a str,
    leaf_base: usize,
    chunk: &'a [u8],
    chunk_base: usize,
    pos: usize,
    limit: usize,
    holes: HoleSlice<'a>,
    hole_idx: usize,
    limit_last_idx: usize,
    rem_hole_bytes: usize,
}

impl<'a> RopeCursor<'a> {
    pub fn new(store: &'a TextStore, bounds: Bounds) -> Self {
        Self::with_holes(store, bounds, HoleSlice::NONE)
    }

    pub fn with_holes(store: &'a TextStore, bounds: Bounds, holes: HoleSlice<'a>) -> Self {
        let mut cache = LeafCache::new();
        Self::with_holes_cached(store, bounds, holes, &mut cache)
    }

    pub fn with_holes_cached<'t: 'a>(
        store: &'t TextStore,
        bounds: Bounds,
        holes: HoleSlice<'a>,
        cache: &mut LeafCache<'t>,
    ) -> Self {
        let total = store.len_bytes();
        let limit = bounds.end.min(total);
        let mut pos = bounds.start.min(limit);
        let spans = holes.spans();
        let mut hole_idx = if spans.is_empty() || pos >= limit {
            spans.len()
        } else {
            holes.partition_end_le(pos)
        };
        while hole_idx < spans.len() && pos < limit {
            let hole = spans[hole_idx].bounds;
            if hole.end <= pos {
                hole_idx += 1;
            } else if hole.start <= pos {
                pos = hole.end.min(limit);
                hole_idx += 1;
            } else {
                break;
            }
        }
        let limit_last_idx = if spans.is_empty() || pos >= limit {
            hole_idx
        } else {
            holes.partition_start_lt(limit).max(hole_idx)
        };
        let rem_hole_bytes = holes.bytes_in_window(hole_idx, limit_last_idx, limit);
        let mut cur = Self {
            store,
            leaf_str: "",
            leaf_base: pos,
            chunk: &[],
            chunk_base: pos,
            pos,
            limit,
            holes,
            hole_idx,
            limit_last_idx,
            rem_hole_bytes,
        };
        if cur.pos < cur.limit {
            let (leaf_s, base) = cache.leaf_str_at(store, cur.pos);
            cur.reload_chunk_from_leaf(leaf_s, base);
        }
        cur
    }

    fn reload_chunk(&mut self) {
        if self.pos < self.limit {
            let (leaf_s, base) = self.store.leaf_str_at(self.pos);
            self.reload_chunk_from_leaf(leaf_s, base);
        } else {
            self.leaf_str = "";
            self.leaf_base = self.pos;
            self.chunk = &[];
            self.chunk_base = self.pos;
        }
    }

    #[inline]
    fn reload_chunk_from_leaf(&mut self, leaf_s: &'a str, base: usize) {
        self.leaf_str = leaf_s;
        self.leaf_base = base;
        let leaf = leaf_s.as_bytes();
        let spans = self.holes.spans();
        let floor = if self.hole_idx > 0 {
            base.max(spans[self.hole_idx - 1].bounds.end)
        } else {
            base
        };
        let stop = spans
            .get(self.hole_idx)
            .map_or(self.limit, |h| self.limit.min(h.bounds.start));
        let from_in_leaf = floor.saturating_sub(base).min(leaf.len());
        let to_in_leaf = stop.saturating_sub(base).min(leaf.len());
        self.chunk = &leaf[from_in_leaf.min(to_in_leaf)..to_in_leaf];
        self.chunk_base = floor;
    }

    fn step_across_holes(&self, mut cur_pos: usize, mut cur_idx: usize, mut rem: usize) -> usize {
        let spans = self.holes.spans();
        while cur_idx < spans.len() && cur_pos < self.limit {
            let hole = spans[cur_idx].bounds;
            if hole.end <= cur_pos {
                cur_idx += 1;
                continue;
            }
            if cur_pos < hole.start {
                let avail = hole.start - cur_pos;
                if rem < avail {
                    return (cur_pos + rem).min(self.limit);
                }
                rem -= avail;
                cur_pos = hole.end.min(self.limit);
                cur_idx += 1;
            } else {
                cur_pos = hole.end.min(self.limit);
                cur_idx += 1;
            }
        }
        cur_pos.saturating_add(rem).min(self.limit)
    }

    pub const fn store(&self) -> &'a TextStore {
        self.store
    }

    pub const fn holes(&self) -> HoleSlice<'a> {
        self.holes
    }

    pub const fn pos(&self) -> usize {
        self.pos
    }

    pub const fn limit(&self) -> usize {
        self.limit
    }

    pub const fn at_end(&self) -> bool {
        self.pos >= self.limit
    }

    pub const fn left(&self) -> usize {
        self.limit
            .saturating_sub(self.pos)
            .saturating_sub(self.rem_hole_bytes)
    }

    #[inline]
    pub fn peek(&self) -> Option<u8> {
        if self.pos >= self.limit {
            return None;
        }
        let rel = self.pos - self.chunk_base;
        if let Some(&b) = self.chunk.get(rel) {
            Some(b)
        } else {
            self.store.byte_at(self.pos)
        }
    }

    pub fn peek_at(&self, offset: usize) -> Option<u8> {
        if offset >= self.limit {
            return None;
        }
        if offset >= self.chunk_base {
            let rel = offset - self.chunk_base;
            if let Some(&b) = self.chunk.get(rel) {
                return Some(b);
            }
        }
        self.store.byte_at(offset)
    }

    #[inline]
    pub fn peek_rel(&self, delta: usize) -> Option<u8> {
        if self.pos >= self.limit {
            return None;
        }
        let rel = self.pos - self.chunk_base;
        if let Some(&b) = rel.checked_add(delta).and_then(|at| self.chunk.get(at)) {
            return Some(b);
        }
        if self.holes.is_empty() {
            self.peek_at(self.pos.saturating_add(delta))
        } else {
            let off = self.step_across_holes(self.pos, self.hole_idx, delta);
            self.peek_at(off)
        }
    }

    pub fn peek_char(&self) -> Option<char> {
        self.char_at(self.pos)
    }

    pub fn char_at(&self, offset: usize) -> Option<char> {
        if offset >= self.limit {
            return None;
        }
        if offset >= self.chunk_base {
            let rel = offset - self.chunk_base;
            if let Some(&b0) = self.chunk.get(rel) {
                if b0 < 0x80 {
                    return Some(b0 as char);
                }
                let width = if b0 < 0xE0 {
                    2
                } else if b0 < 0xF0 {
                    3
                } else {
                    4
                };
                if rel + width <= self.chunk.len() && offset >= self.leaf_base {
                    let s = offset - self.leaf_base;
                    return self.leaf_str.get(s..s + width)?.chars().next();
                }
            }
        }
        let b0 = self.peek_at(offset)?;
        if b0 < 0x80 {
            return Some(b0 as char);
        }
        let width = if b0 < 0xE0 {
            2
        } else if b0 < 0xF0 {
            3
        } else {
            4
        };
        let mut buf = [0u8; 4];
        buf[0] = b0;
        for (step, slot) in buf.iter_mut().enumerate().take(width).skip(1) {
            *slot = self.peek_at(offset + step)?;
        }
        core::str::from_utf8(&buf[..width]).ok()?.chars().next()
    }

    /// Returns the non-hole `(byte_offset, byte)` immediately preceding `offset` and `>= floor`.
    pub fn prev_pos_before(&self, floor: usize, mut offset: usize) -> Option<(usize, u8)> {
        if offset <= floor || offset > self.store.len_bytes() {
            return None;
        }
        if offset > self.chunk_base && offset <= self.chunk_base + self.chunk.len() {
            let back_pos = offset - 1;
            if back_pos >= floor {
                return Some((back_pos, self.chunk[back_pos - self.chunk_base]));
            }
            return None;
        }
        let spans = self.holes.spans();
        if !spans.is_empty() {
            let idx = self.holes.partition_start_lt(offset);
            for slot in spans[..idx].iter().rev() {
                let hole = slot.bounds;
                if offset > hole.start && offset <= hole.end {
                    offset = hole.start;
                    if offset <= floor {
                        return None;
                    }
                } else if offset > hole.end {
                    break;
                }
            }
        }
        if offset <= floor {
            return None;
        }
        let back_pos = offset - 1;
        let found_byte = self.store.byte_at(back_pos)?;
        Some((back_pos, found_byte))
    }

    /// Returns the starting byte offset of the whole UTF-8 scalar immediately preceding `offset`
    /// across any intervening holes, provided the full scalar lies at or after `floor`.
    pub fn prev_char_pos_before(&self, floor: usize, offset: usize) -> Option<usize> {
        let (mut pos, mut b) = self.prev_pos_before(floor, offset)?;
        while (b & 0xC0) == 0x80 {
            let (prev_p, prev_b) = self.prev_pos_before(floor, pos)?;
            pos = prev_p;
            b = prev_b;
        }
        Some(pos)
    }

    pub fn prev_char_at(&self, floor: usize, mut offset: usize) -> Option<char> {
        if offset <= floor || offset > self.store.len_bytes() {
            return None;
        }
        let spans = self.holes.spans();
        if !(spans.is_empty()
            || offset > self.chunk_base && offset <= self.chunk_base + self.chunk.len())
        {
            let idx = self.holes.partition_start_lt(offset);
            for slot in spans[..idx].iter().rev() {
                let hole = slot.bounds;
                if offset > hole.start && offset <= hole.end {
                    offset = hole.start;
                    if offset <= floor {
                        return None;
                    }
                } else if offset > hole.end {
                    break;
                }
            }
        }
        if offset <= floor {
            return None;
        }
        let byte_at_pos = |at: usize| -> Option<u8> {
            if at >= self.chunk_base {
                let rel = at - self.chunk_base;
                if let Some(&b) = self.chunk.get(rel) {
                    return Some(b);
                }
            }
            self.store.byte_at(at)
        };
        let last_b = byte_at_pos(offset - 1)?;
        if last_b < 0x80 {
            return Some(last_b as char);
        }
        let mut back = 1usize;
        while back < 4 && offset - back > floor {
            let b = if back == 1 {
                last_b
            } else {
                byte_at_pos(offset - back)?
            };
            if (b & 0xC0) != 0x80 {
                break;
            }
            back += 1;
        }
        let start = offset - back;
        if start >= self.chunk_base
            && offset <= self.chunk_base + self.chunk.len()
            && start >= self.leaf_base
        {
            let from = start - self.leaf_base;
            let to = offset - self.leaf_base;
            return self.leaf_str.get(from..to)?.chars().next_back();
        }
        let mut buf = [0u8; 4];
        for (idx, slot) in buf.iter_mut().enumerate().take(back) {
            *slot = byte_at_pos(start + idx)?;
        }
        core::str::from_utf8(&buf[..back]).ok()?.chars().next_back()
    }

    #[inline]
    pub fn step(&mut self, n: usize) {
        if self.pos < self.limit {
            let rel = self.pos - self.chunk_base;
            if let Some(next_rel) = rel.checked_add(n) {
                if next_rel < self.chunk.len() {
                    self.pos += n;
                    return;
                }
            }
        }
        if self.holes.is_empty() {
            self.advance_to(self.pos.saturating_add(n));
        } else {
            let next_pos = self.step_across_holes(self.pos, self.hole_idx, n);
            self.advance_to(next_pos);
        }
    }

    /// Advances `self.pos` past all contiguous non-hole occurrences of `byte` up to `self.limit`
    /// by scanning `self.chunk` slices directly rather than stepping one byte at a time.
    pub fn step_while_byte(&mut self, byte: u8) {
        while self.pos < self.limit {
            let rel = self.pos.saturating_sub(self.chunk_base);
            if rel < self.chunk.len() {
                let rem = &self.chunk[rel..];
                if let Some(d) = rem.iter().position(|&b| b != byte) {
                    self.pos += d;
                    return;
                }
                let next_pos = self.chunk_base + self.chunk.len();
                self.advance_to(next_pos);
            } else if self.peek() == Some(byte) {
                self.step(1);
            } else {
                break;
            }
        }
    }

    /// Scans backward across leaf slices and holes from `offset` down to `floor`,
    /// returning the earliest non-hole byte offset `>= floor` whose non-hole bytes
    /// up to `offset` all equal `byte`.
    pub fn run_start_before(&self, floor: usize, offset: usize, byte: u8) -> usize {
        let total = self.store.len_bytes();
        if offset <= floor || offset > total {
            return offset;
        }
        let scan_part = |lo: usize, hi: usize| -> usize {
            if lo >= hi {
                return hi;
            }
            let chunk_end = self.chunk_base + self.chunk.len();
            let mut cur_hi = hi;
            if cur_hi > self.chunk_base && cur_hi <= chunk_end {
                let c_lo = lo.max(self.chunk_base);
                let slice = &self.chunk[(c_lo - self.chunk_base)..(cur_hi - self.chunk_base)];
                if let Some(rel) = slice.iter().rposition(|&b| b != byte) {
                    return c_lo + rel + 1;
                }
                cur_hi = c_lo;
            }
            if cur_hi > lo {
                self.store.run_start_of(lo, cur_hi, byte)
            } else {
                lo
            }
        };

        let spans = self.holes.spans();
        if spans.is_empty() {
            return scan_part(floor, offset);
        }

        let mut back = offset;
        let mut cur = offset;
        let idx = self.holes.partition_start_lt(cur);
        for slot in spans[..idx].iter().rev() {
            let hole = slot.bounds;
            if cur > hole.end {
                let part_lo = floor.max(hole.end);
                let s = scan_part(part_lo, cur);
                if s == cur {
                    return back;
                }
                back = s;
                if s > part_lo || hole.end <= floor {
                    return back;
                }
            }
            if cur > hole.start {
                if hole.start <= floor {
                    return back;
                }
                cur = hole.start;
            }
        }
        if cur > floor {
            let s = scan_part(floor, cur);
            if s < cur {
                back = s;
            }
        }
        back
    }

    /// Computes the number of non-hole bytes inside `bounds` in `O(log H)`.
    pub fn non_hole_bytes_in(&self, bounds: Bounds) -> usize {
        if bounds.start >= bounds.end {
            return 0;
        }
        let raw = bounds.end - bounds.start;
        if self.holes.is_empty() {
            return raw;
        }
        let lo_idx = self.holes.partition_end_le(bounds.start);
        let hi_idx = self.holes.partition_start_lt(bounds.end).max(lo_idx);
        if lo_idx >= hi_idx {
            return raw;
        }
        let all_from_lo_start = self.holes.bytes_in_window(lo_idx, hi_idx, bounds.end);
        let first_h = self.holes.spans()[lo_idx].bounds;
        let pre_clip = bounds.start.saturating_sub(first_h.start);
        raw.saturating_sub(all_from_lo_start.saturating_sub(pre_clip))
    }

    pub fn advance_to(&mut self, next_pos: usize) {
        let mut aim = next_pos.min(self.limit);
        if aim >= self.chunk_base && aim < self.chunk_base + self.chunk.len() {
            self.pos = aim;
            return;
        }
        let spans = self.holes.spans();
        if !spans.is_empty() {
            if aim >= self.limit {
                self.hole_idx = self.limit_last_idx;
                self.rem_hole_bytes = 0;
            } else {
                // Fast O(1) check for staying in current or immediately adjacent gap;
                // otherwise O(log H) binary search + O(1) prefix-sum update.
                let prev_end = if self.hole_idx > 0 {
                    spans[self.hole_idx - 1].bounds.end
                } else {
                    0
                };
                if aim >= prev_end
                    && self.hole_idx.checked_add(1).is_none_or(|nxt| {
                        nxt > spans.len()
                            || aim < spans.get(nxt).map_or(usize::MAX, |s| s.bounds.start)
                    })
                {
                    if let Some(cur_span) = spans.get(self.hole_idx) {
                        if cur_span.bounds.end <= aim {
                            self.hole_idx += 1;
                        } else if cur_span.bounds.start <= aim {
                            aim = cur_span.bounds.end.min(self.limit);
                            self.hole_idx += 1;
                        }
                    }
                } else {
                    let mut idx = self.holes.partition_end_le(aim);
                    while idx < spans.len() && aim < self.limit {
                        let hole = spans[idx].bounds;
                        if hole.end <= aim {
                            idx += 1;
                        } else if hole.start <= aim {
                            aim = hole.end.min(self.limit);
                            idx += 1;
                        } else {
                            break;
                        }
                    }
                    self.hole_idx = idx;
                }
                if aim >= self.limit {
                    self.hole_idx = self.limit_last_idx;
                    self.rem_hole_bytes = 0;
                } else {
                    self.rem_hole_bytes =
                        self.holes
                            .bytes_in_window(self.hole_idx, self.limit_last_idx, self.limit);
                }
            }
        }
        self.pos = aim;
        if (self.pos < self.chunk_base || self.pos >= self.chunk_base + self.chunk.len())
            && self.pos < self.limit
        {
            self.reload_chunk();
        }
    }

    #[must_use]
    pub fn with_bounds(&self, bounds: Bounds) -> Self {
        if bounds.start <= bounds.end
            && bounds.end <= self.limit
            && bounds.start >= self.chunk_base
            && bounds.start < self.chunk_base + self.chunk.len()
        {
            if bounds.end == self.limit {
                let mut sub = *self;
                sub.pos = bounds.start;
                return sub;
            }
            if self.holes.is_empty() {
                let end_rel = (bounds.end - self.chunk_base).min(self.chunk.len());
                return Self {
                    store: self.store,
                    leaf_str: self.leaf_str,
                    leaf_base: self.leaf_base,
                    chunk: &self.chunk[..end_rel],
                    chunk_base: self.chunk_base,
                    pos: bounds.start,
                    limit: bounds.end,
                    holes: self.holes,
                    hole_idx: 0,
                    limit_last_idx: 0,
                    rem_hole_bytes: 0,
                };
            }
        }
        Self::with_holes(self.store, bounds, self.holes)
    }

    pub fn slice_eq(&self, bounds: Bounds, expected: &[u8]) -> bool {
        let spans = self.holes.spans();
        if spans.is_empty() {
            return self.store.slice_eq(bounds, expected);
        }
        if bounds.end < bounds.start || bounds.end > self.store.len_bytes() {
            return false;
        }
        let mut checked = 0usize;
        let mut cur_pos = bounds.start;
        let idx = self.holes.partition_end_le(cur_pos);
        for slot in &spans[idx..] {
            let hole = slot.bounds;
            if hole.start >= bounds.end {
                break;
            }
            if cur_pos < hole.start {
                let part = Bounds::new(cur_pos, hole.start);
                let part_len = part.end - part.start;
                if checked + part_len > expected.len()
                    || !self
                        .store
                        .slice_eq(part, &expected[checked..checked + part_len])
                {
                    return false;
                }
                checked += part_len;
            }
            cur_pos = cur_pos.max(hole.end);
        }
        if cur_pos < bounds.end {
            let part = Bounds::new(cur_pos, bounds.end);
            let part_len = part.end - part.start;
            if checked + part_len != expected.len()
                || !self
                    .store
                    .slice_eq(part, &expected[checked..checked + part_len])
            {
                return false;
            }
            checked += part_len;
        }
        checked == expected.len()
    }

    pub fn slice_str(&self, bounds: Bounds) -> String {
        if bounds.start >= bounds.end {
            return String::new();
        }
        if let Some(s) = self.chunk_str(bounds) {
            return s.to_owned();
        }
        if bounds.start >= self.chunk_base && bounds.end <= self.chunk_base + self.chunk.len() {
            let s = bounds.start - self.chunk_base;
            let e = bounds.end - self.chunk_base;
            return core::str::from_utf8(&self.chunk[s..e])
                .expect("valid UTF-8 slice")
                .to_owned();
        }
        if self.holes.is_empty() {
            return self.store.slice_str(bounds);
        }
        let mut buf = Vec::new();
        self.read_into(bounds, &mut buf);
        String::from_utf8(buf).expect("valid UTF-8 slice")
    }

    #[inline]
    #[must_use]
    pub fn chunk_slice(&self, bounds: Bounds) -> Option<&'a [u8]> {
        (bounds.start <= bounds.end
            && bounds.start >= self.chunk_base
            && bounds.end <= self.chunk_base + self.chunk.len())
        .then(|| {
            let s = bounds.start - self.chunk_base;
            let e = bounds.end - self.chunk_base;
            &self.chunk[s..e]
        })
    }

    #[inline]
    #[must_use]
    pub fn chunk_str(&self, bounds: Bounds) -> Option<&'a str> {
        (bounds.start <= bounds.end
            && bounds.start >= self.chunk_base
            && bounds.end <= self.chunk_base + self.chunk.len()
            && bounds.start >= self.leaf_base)
            .then(|| {
                let s = bounds.start - self.leaf_base;
                let e = bounds.end - self.leaf_base;
                self.leaf_str.get(s..e)
            })
            .flatten()
    }

    pub fn read_into(&self, bounds: Bounds, out: &mut Vec<u8>) {
        if bounds.start >= bounds.end {
            return;
        }
        if bounds.start >= self.chunk_base && bounds.end <= self.chunk_base + self.chunk.len() {
            let s = bounds.start - self.chunk_base;
            let e = bounds.end - self.chunk_base;
            out.extend_from_slice(&self.chunk[s..e]);
            return;
        }
        let spans = self.holes.spans();
        if spans.is_empty() {
            self.store.read_into(bounds, out);
            return;
        }
        let mut cur_pos = bounds.start;
        let idx = self.holes.partition_end_le(cur_pos);
        for slot in &spans[idx..] {
            let hole = slot.bounds;
            if hole.start >= bounds.end {
                break;
            }
            if cur_pos < hole.start {
                self.store
                    .read_into(Bounds::new(cur_pos, hole.start.min(bounds.end)), out);
            }
            cur_pos = cur_pos.max(hole.end);
        }
        if cur_pos < bounds.end {
            self.store.read_into(Bounds::new(cur_pos, bounds.end), out);
        }
    }

    pub fn line_end(&self, from: usize) -> usize {
        self.store.line_end_from(from)
    }

    pub fn next_line_end(&self, from: usize) -> usize {
        self.store.next_line_end(from)
    }

    pub fn line_scan(&self, bounds: Bounds) -> LineScan {
        self.store.scan(bounds)
    }

    pub fn row_scan(&self, bounds: Bounds) -> RowScan {
        self.store.row(bounds)
    }

    pub fn closer_mask(&self, bounds: Bounds) -> CloserMask {
        self.store.closer_mask(bounds)
    }

    pub fn next_line_with(&self, from: usize, mask: Line) -> Option<usize> {
        self.store.line_from(from, mask)
    }
}
