//! Persistent B-tree rope (`TextStore`) and coordinate mapping (`PositionMap`).
//!
//! Stores document UTF-8 bytes in shared immutable leaf chunks (`512..=2048` bytes,
//! each a whole number of scalars) under a persistent B-tree of any tier count
//! (`32..=64` children per branch) with associative `(bytes, utf16, breaks,
//! starts_lf, ends_cr)` summaries. Every lookup and unit conversion walks one
//! root-to-leaf path (`O(log n)`), and a commit of `k` edits splits and
//! concatenates along `O(k)` such paths, sharing every untouched subtree.
//!
//! This module is the only place that counts UTF-16 code units.

use crate::ast::Bounds;
use crate::session::{CommittedEdit, Edit, Position, Revision, Scope, SessionError, Side, Unit};
use std::sync::Arc;

const LEAF_MIN: usize = 512;
const LEAF_AIM: usize = 1024;
const LEAF_MAX: usize = 2048;
const FANOUT_MIN: usize = 32;
const FANOUT_MAX: usize = 64;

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
    /// What the bytes before the first line end are, as a run of `-` (`0..=3`, or 4 for no part of a `---` line): all
    /// of the slice when no line ends in it.
    pub head: u8,
    /// What the bytes after the last line end are, likewise.
    pub tail: u8,
    /// How many bytes are after the last line end.
    pub tail_len: usize,
    /// How many lines that start and end in the slice are exactly `---`.
    pub rules: usize,
}

/// A run of bytes of a line that is no part of a `---` line.
const NO_RULE: u8 = 4;

/// What `slice`, with no line end in it, is of a line: `0..=3` for that
/// many `-` and nothing else, [`NO_RULE`] otherwise.
fn rule_run(slice: &[u8]) -> u8 {
    match slice {
        [] => 0,
        b"-" => 1,
        b"--" => 2,
        b"---" => 3,
        _ => NO_RULE,
    }
}

/// The run of `left` then `right`.
fn rule_fuse(left: u8, right: u8) -> u8 {
    (left + right).min(NO_RULE)
}

/// Whether `byte` ends a line.
fn ends_line(byte: u8) -> bool {
    byte == b'\n' || byte == b'\r'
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
        let first = slice.iter().position(|byte| ends_line(*byte));
        let last = slice.iter().rposition(|byte| ends_line(*byte));
        let (head, tail, tail_len, rules) = match (first, last) {
            (Some(first), Some(last)) => (
                rule_run(&slice[..first]),
                rule_run(&slice[last + 1..]),
                slice.len() - last - 1,
                slice[first..last]
                    .split(|byte| ends_line(*byte))
                    .skip(1)
                    .filter(|line| *line == b"---")
                    .count(),
            ),
            _ => (rule_run(slice), rule_run(slice), slice.len(), 0),
        };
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
            fed: self.fed || right.fed,
            // A side no line ends in is one run, its head and its tail.
            head: if self.fed {
                self.head
            } else {
                rule_fuse(self.head, right.head)
            },
            tail: if right.fed {
                right.tail
            } else {
                rule_fuse(self.tail, right.head)
            },
            tail_len: if right.fed {
                right.tail_len
            } else {
                self.tail_len + right.bytes
            },
            rules: self.rules
                + right.rules
                + usize::from(self.fed && right.fed && rule_fuse(self.tail, right.head) == 3),
        }
    }
}

/// One node of the rope: a chunk of text, or a branch over nodes one tier lower.
#[derive(Debug)]
enum TextNode {
    Leaf(TextLeaf),
    Branch(TextBranch),
}

#[derive(Debug)]
struct TextLeaf {
    stats: TextStats,
    data: Box<[u8]>,
}

#[derive(Debug)]
struct TextBranch {
    /// Distance to the leaves: `1` over leaves.
    tier: u8,
    items: Vec<Arc<TextNode>>,
    /// Per item, the summary of the items up to and including it, so a
    /// lookup picks its child by binary search without visiting the others.
    sums: Vec<TextStats>,
}

impl TextBranch {
    /// The summary of the items before item `index`.
    fn before(&self, index: usize) -> TextStats {
        if index == 0 {
            TextStats::default()
        } else {
            self.sums[index - 1]
        }
    }
}

impl TextNode {
    fn stats(&self) -> TextStats {
        match self {
            TextNode::Leaf(leaf) => leaf.stats,
            TextNode::Branch(branch) => branch.sums[branch.sums.len() - 1],
        }
    }

    fn tier(&self) -> u8 {
        match self {
            TextNode::Leaf(_) => 0,
            TextNode::Branch(branch) => branch.tier,
        }
    }

    /// Whether this node is filled well below a root: what keeps the tier
    /// count `O(log n)`.
    fn filled(&self) -> bool {
        match self {
            TextNode::Leaf(leaf) => leaf.data.len() >= LEAF_MIN,
            TextNode::Branch(branch) => branch.items.len() >= FANOUT_MIN,
        }
    }
}

fn leaf_of(slice: &[u8]) -> Arc<TextNode> {
    Arc::new(TextNode::Leaf(TextLeaf {
        stats: TextStats::from_bytes(slice),
        data: slice.to_vec().into_boxed_slice(),
    }))
}

/// A branch over `items` (one or more nodes of one tier), or the lone item.
fn branch_of(mut items: Vec<Arc<TextNode>>) -> Arc<TextNode> {
    if items.len() == 1 {
        return items.pop().expect("one item");
    }
    let mut stats = TextStats::default();
    let mut sums = Vec::with_capacity(items.len());
    for item in &items {
        stats = stats.combine(item.stats());
        sums.push(stats);
    }
    let tier = items[0].tier() + 1;
    Arc::new(TextNode::Branch(TextBranch { tier, items, sums }))
}

/// One node over the nodes `left` then `right`, all of one tier.
fn fuse_items(left: &[Arc<TextNode>], right: &[Arc<TextNode>]) -> Arc<TextNode> {
    let mut all = Vec::with_capacity(left.len() + right.len());
    all.extend_from_slice(left);
    all.extend_from_slice(right);
    if all.len() <= FANOUT_MAX {
        return branch_of(all);
    }
    let back = all.split_off(all.len() / 2);
    branch_of(vec![branch_of(all), branch_of(back)])
}

/// Where to cut `bytes` near `aim` so that no scalar is split.
fn scalar_cut(bytes: &[u8], aim: usize) -> usize {
    let mut cut = aim.min(bytes.len());
    while cut < bytes.len() && (bytes[cut] & 0xC0) == 0x80 {
        cut += 1;
    }
    cut
}

/// One node over the text of two leaves, of which one is too small to stand alone.
fn fuse_leaves(left: &TextLeaf, right: &TextLeaf) -> Arc<TextNode> {
    let mut bytes = Vec::with_capacity(left.data.len() + right.data.len());
    bytes.extend_from_slice(&left.data);
    bytes.extend_from_slice(&right.data);
    if bytes.len() <= LEAF_MAX {
        return leaf_of(&bytes);
    }
    let cut = scalar_cut(&bytes, bytes.len() / 2);
    branch_of(vec![leaf_of(&bytes[..cut]), leaf_of(&bytes[cut..])])
}

/// The rope of `left` followed by `right`, in `O(|tier difference| + 1)` new nodes.
///
/// Every node below the root of either stays shared or is rebuilt filled; the
/// recursion follows one edge path, so its depth is the tier count.
fn concat(left: &Arc<TextNode>, right: &Arc<TextNode>) -> Arc<TextNode> {
    use core::cmp::Ordering as Order;
    match left.tier().cmp(&right.tier()) {
        Order::Equal => {
            if left.filled() && right.filled() {
                return branch_of(vec![Arc::clone(left), Arc::clone(right)]);
            }
            match (left.as_ref(), right.as_ref()) {
                (TextNode::Leaf(a), TextNode::Leaf(b)) => fuse_leaves(a, b),
                (TextNode::Branch(a), TextNode::Branch(b)) => fuse_items(&a.items, &b.items),
                _ => unreachable!("nodes of one tier are of one kind"),
            }
        }
        Order::Less => {
            let TextNode::Branch(wide) = right.as_ref() else {
                unreachable!("a node above another is a branch");
            };
            if left.tier() + 1 == wide.tier && left.filled() {
                return fuse_items(core::slice::from_ref(left), &wide.items);
            }
            let head = concat(left, &wide.items[0]);
            if head.tier() + 1 == wide.tier {
                fuse_items(core::slice::from_ref(&head), &wide.items[1..])
            } else {
                let TextNode::Branch(pair) = head.as_ref() else {
                    unreachable!("an overfull fusion is a branch");
                };
                fuse_items(&pair.items, &wide.items[1..])
            }
        }
        Order::Greater => {
            let TextNode::Branch(wide) = left.as_ref() else {
                unreachable!("a node above another is a branch");
            };
            let last = wide.items.len() - 1;
            if right.tier() + 1 == wide.tier && right.filled() {
                return fuse_items(&wide.items, core::slice::from_ref(right));
            }
            let tail = concat(&wide.items[last], right);
            if tail.tier() + 1 == wide.tier {
                fuse_items(&wide.items[..last], core::slice::from_ref(&tail))
            } else {
                let TextNode::Branch(pair) = tail.as_ref() else {
                    unreachable!("an overfull fusion is a branch");
                };
                fuse_items(&wide.items[..last], &pair.items)
            }
        }
    }
}

fn concat_opt(left: Option<Arc<TextNode>>, right: Option<Arc<TextNode>>) -> Option<Arc<TextNode>> {
    match (left, right) {
        (Some(a), Some(b)) => Some(concat(&a, &b)),
        (Some(one), None) | (None, Some(one)) => Some(one),
        (None, None) => None,
    }
}

/// The child of `branch` that holds byte `at` (`at < branch.stats.bytes`), and the bytes before it.
fn child_at(branch: &TextBranch, at: usize) -> (usize, usize) {
    let index = branch.sums.partition_point(|sum| sum.bytes <= at);
    (index, branch.before(index).bytes)
}

/// The rope of the first `at` bytes of `node`, sharing every whole subtree in them.
fn prefix(node: &Arc<TextNode>, at: usize) -> Option<Arc<TextNode>> {
    if at == 0 {
        return None;
    }
    if at >= node.stats().bytes {
        return Some(Arc::clone(node));
    }
    match node.as_ref() {
        TextNode::Leaf(leaf) => Some(leaf_of(&leaf.data[..at])),
        TextNode::Branch(branch) => {
            let (index, before) = child_at(branch, at);
            let whole = (index > 0).then(|| branch_of(branch.items[..index].to_vec()));
            concat_opt(whole, prefix(&branch.items[index], at - before))
        }
    }
}

/// The rope of `node` from byte `at` on, sharing every whole subtree in it.
fn suffix(node: &Arc<TextNode>, at: usize) -> Option<Arc<TextNode>> {
    if at == 0 {
        return Some(Arc::clone(node));
    }
    if at >= node.stats().bytes {
        return None;
    }
    match node.as_ref() {
        TextNode::Leaf(leaf) => Some(leaf_of(&leaf.data[at..])),
        TextNode::Branch(branch) => {
            let (index, before) = child_at(branch, at);
            let whole = (index + 1 < branch.items.len())
                .then(|| branch_of(branch.items[index + 1..].to_vec()));
            concat_opt(suffix(&branch.items[index], at - before), whole)
        }
    }
}

/// Where a search for a `---` line is: the run of the line it is in, and
/// where that line starts.
struct RuleSeek {
    run: u8,
    line: usize,
}

/// The start of the first `---` line that ends in `node`, which starts at
/// byte `base` of the text, at or after the line `seek` is in: bytes before
/// `from` are not read. A subtree with no such line is passed by its
/// summary, so the walk is one path to `from` and one to the line.
fn rule_in(node: &TextNode, base: usize, from: usize, seek: &mut RuleSeek) -> Option<usize> {
    let stats = node.stats();
    let end = base + stats.bytes;
    if end <= from {
        return None;
    }
    if base >= from {
        if !stats.fed {
            seek.run = rule_fuse(seek.run, stats.head);
            return None;
        }
        if rule_fuse(seek.run, stats.head) == 3 {
            return Some(seek.line);
        }
        if stats.rules == 0 {
            seek.run = stats.tail;
            seek.line = end - stats.tail_len;
            return None;
        }
    }
    match node {
        TextNode::Leaf(leaf) => {
            let first = from.saturating_sub(base);
            for (index, byte) in leaf.data.iter().enumerate().skip(first) {
                if ends_line(*byte) {
                    if seek.run == 3 {
                        return Some(seek.line);
                    }
                    seek.run = 0;
                    seek.line = base + index + 1;
                } else {
                    seek.run = rule_fuse(seek.run, if *byte == b'-' { 1 } else { NO_RULE });
                }
            }
            None
        }
        TextNode::Branch(branch) => {
            let first = branch.sums.partition_point(|sum| base + sum.bytes <= from);
            for index in first..branch.items.len() {
                let found = rule_in(
                    &branch.items[index],
                    base + branch.before(index).bytes,
                    from,
                    seek,
                );
                if found.is_some() {
                    return found;
                }
            }
            None
        }
    }
}

/// A balanced rope over `bytes`, or none for no bytes.
fn rope_of(bytes: &[u8]) -> Option<Arc<TextNode>> {
    if bytes.is_empty() {
        return None;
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
    let mut row: Vec<Arc<TextNode>> = cuts
        .windows(2)
        .map(|pair| leaf_of(&bytes[pair[0]..pair[1]]))
        .collect();
    while row.len() > 1 {
        let mut above = Vec::with_capacity(row.len().div_ceil(FANOUT_MAX));
        let mut rest = row.as_slice();
        while !rest.is_empty() {
            // Leave the last two branches of a row evenly filled.
            let take = if rest.len() > FANOUT_MAX && rest.len() < FANOUT_MAX + FANOUT_MIN {
                rest.len() / 2
            } else {
                rest.len().min(FANOUT_MAX)
            };
            above.push(branch_of(rest[..take].to_vec()));
            rest = &rest[take..];
        }
        row = above;
    }
    row.pop()
}

/// Zero-copy iterator over the text chunks of a byte range of a [`TextStore`].
///
/// Every chunk is valid UTF-8: leaves hold whole scalars and the range was
/// checked to start and end on scalar borders.
#[derive(Clone, Debug)]
pub struct TextChunks<'a> {
    /// Branches from the root to the next leaf, each with the index of its next item.
    path: Vec<(&'a TextBranch, usize)>,
    /// The next leaf to read, if the walk has reached one.
    leaf: Option<&'a TextLeaf>,
    /// Where the next chunk starts in `leaf`.
    from: usize,
    /// Bytes still to return.
    left: usize,
}

impl<'a> TextChunks<'a> {
    fn new(root: Option<&'a Arc<TextNode>>, start: usize, end: usize) -> Self {
        let mut chunks = Self {
            path: Vec::new(),
            leaf: None,
            from: 0,
            left: end.saturating_sub(start),
        };
        if chunks.left == 0 {
            return chunks;
        }
        let mut node = root.expect("a rope with bytes").as_ref();
        let mut at = start;
        loop {
            match node {
                TextNode::Leaf(leaf) => {
                    chunks.leaf = Some(leaf);
                    chunks.from = at;
                    return chunks;
                }
                TextNode::Branch(branch) => {
                    let (index, before) = child_at(branch, at);
                    chunks.path.push((branch, index + 1));
                    node = branch.items[index].as_ref();
                    at -= before;
                }
            }
        }
    }

    /// Move to the first leaf after the current one.
    fn advance(&mut self) {
        self.leaf = None;
        self.from = 0;
        while let Some((branch, next)) = self.path.pop() {
            if next < branch.items.len() {
                self.path.push((branch, next + 1));
                let mut node = branch.items[next].as_ref();
                loop {
                    match node {
                        TextNode::Leaf(leaf) => {
                            self.leaf = Some(leaf);
                            return;
                        }
                        TextNode::Branch(below) => {
                            self.path.push((below, 1));
                            node = below.items[0].as_ref();
                        }
                    }
                }
            }
        }
    }

    fn next_bytes(&mut self) -> Option<&'a [u8]> {
        if self.left == 0 {
            return None;
        }
        let leaf = self.leaf?;
        let to = leaf.data.len().min(self.from + self.left);
        let piece = &leaf.data[self.from..to];
        self.left -= piece.len();
        if self.left > 0 {
            self.advance();
        }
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
    root: Option<Arc<TextNode>>,
}

impl TextStore {
    /// Construct a chunked persistent `TextStore` from a UTF-8 string slice.
    pub fn from_text(source: &str) -> Self {
        Self {
            root: rope_of(source.as_bytes()),
        }
    }

    fn stats(&self) -> TextStats {
        self.root
            .as_ref()
            .map_or_else(TextStats::default, |root| root.stats())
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
        self.root.is_none()
    }

    /// Count of tiers above the leaves (`0` for at most one leaf).
    pub fn tier_count(&self) -> usize {
        self.root
            .as_ref()
            .map_or(0, |root| usize::from(root.tier()))
    }

    /// The leaf that holds byte `offset` (`offset < len`), with the summary of
    /// all text before that leaf (`O(log n)`).
    fn seek(&self, offset: usize) -> Option<(&TextLeaf, TextStats)> {
        let mut node = self.root.as_ref()?.as_ref();
        if offset >= node.stats().bytes {
            return None;
        }
        let mut before = TextStats::default();
        loop {
            match node {
                TextNode::Leaf(leaf) => return Some((leaf, before)),
                TextNode::Branch(branch) => {
                    let (index, _) = child_at(branch, offset - before.bytes);
                    before = before.combine(branch.before(index));
                    node = branch.items.get(index)?.as_ref();
                }
            }
        }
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
    fn raw_chunks(&self, start: usize, end: usize) -> TextChunks<'_> {
        let len = self.len_bytes();
        TextChunks::new(self.root.as_ref(), start.min(len), end.min(len))
    }

    /// The start of the first line at or after `from`, where a line
    /// starts, that is exactly `---`, in `O(log n)`.
    pub fn rule_line_from(&self, from: usize) -> Option<usize> {
        let mut seek = RuleSeek { run: 0, line: from };
        if from > self.len_bytes() {
            return None;
        }
        self.root
            .as_ref()
            .and_then(|root| rule_in(root, 0, from, &mut seek))
            .or((seek.run == 3).then_some(seek.line))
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

    /// Find the byte offset immediately after the physical line ending starting at or after `from`.
    pub fn next_line_end(&self, from: usize) -> usize {
        let len = self.len_bytes();
        let mut at = from;
        let mut saw_cr = false;
        let mut chunks = self.raw_chunks(from, len);
        while let Some(piece) = chunks.next_bytes() {
            for &b in piece {
                if saw_cr {
                    return if b == b'\n' { at + 1 } else { at };
                }
                if b == b'\n' {
                    return at + 1;
                }
                saw_cr = b == b'\r';
                at += 1;
            }
        }
        len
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
        let Some(root) = self.root.as_ref() else {
            return 0;
        };
        let mut node = root.as_ref();
        let mut before = TextStats::default();
        loop {
            match node {
                TextNode::Branch(branch) => {
                    // The first item with which the count of endings reaches `line`.
                    let index = branch
                        .sums
                        .partition_point(|sum| before.combine(*sum).breaks < line)
                        .min(branch.items.len() - 1);
                    before = before.combine(branch.before(index));
                    node = branch.items[index].as_ref();
                }
                TextNode::Leaf(leaf) => {
                    let mut count = before.breaks;
                    let mut after_cr = before.ends_cr;
                    for (index, &b) in leaf.data.iter().enumerate() {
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
                    return before.bytes + leaf.data.len();
                }
            }
        }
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
        let mut node = self.root.as_ref().expect("a rope with units").as_ref();
        let mut rem = utf16_offset;
        let mut byte_pos = 0usize;
        loop {
            if rem == 0 {
                return Ok(byte_pos);
            }
            match node {
                TextNode::Branch(branch) => {
                    let index = branch
                        .sums
                        .partition_point(|sum| sum.utf16 <= rem)
                        .min(branch.items.len() - 1);
                    let skipped = branch.before(index);
                    rem -= skipped.utf16;
                    byte_pos += skipped.bytes;
                    node = branch.items[index].as_ref();
                }
                TextNode::Leaf(leaf) => {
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
                    return Ok(byte_pos + idx);
                }
            }
        }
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
        fn leaves(store: &TextStore) -> Vec<usize> {
            let mut out = Vec::new();
            let mut todo: Vec<&Arc<TextNode>> = store.root.iter().collect();
            while let Some(node) = todo.pop() {
                match node.as_ref() {
                    TextNode::Leaf(_) => out.push(Arc::as_ptr(node) as usize),
                    TextNode::Branch(branch) => todo.extend(branch.items.iter()),
                }
            }
            out.sort_unstable();
            out
        }
        let mine = leaves(self);
        let theirs = leaves(other);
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
        let mut head = self.root.clone();
        let mut done: Option<Arc<TextNode>> = None;
        for edit in effective.iter().rev() {
            let kept_after = head.as_ref().and_then(|node| suffix(node, edit.range.end));
            let fresh = concat_opt(rope_of(edit.text.as_bytes()), kept_after);
            done = concat_opt(fresh, done);
            head = head
                .as_ref()
                .and_then(|node| prefix(node, edit.range.start));
        }

        let store = Self {
            root: concat_opt(head, done),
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
