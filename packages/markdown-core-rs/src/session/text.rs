//! The text of a revision: a persistent tree of chunks.
//!
//! Each chunk holds up to [`CHUNK`] bytes of UTF-8, never split inside a
//! character or between the CR and LF of one line ending. The tree sums
//! bytes, line endings and UTF-16 units, so an offset, a line or a UTF-16
//! offset is found in O(log n); an edit rebuilds the chunks it touches and
//! shares every other one with the revision before it.

use super::tree::{Item, Measure, Tree};
use std::sync::Arc;

/// The size a chunk is cut at.
pub const CHUNK: usize = 1024;

#[derive(Clone, Debug)]
pub struct Chunk(Arc<str>);

/// Counts of a run of text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub bytes: usize,
    /// Line endings: LF, CR, and CRLF once.
    pub lines: usize,
    pub utf16: usize,
}

impl Measure for Counts {
    fn combine(&self, right: &Counts) -> Counts {
        Counts {
            bytes: self.bytes + right.bytes,
            lines: self.lines + right.lines,
            utf16: self.utf16 + right.utf16,
        }
    }
}

fn counts(text: &str) -> Counts {
    let bytes = text.as_bytes();
    let mut lines = 0;
    for (index, byte) in bytes.iter().enumerate() {
        match byte {
            b'\n' => lines += 1,
            b'\r' if bytes.get(index + 1) != Some(&b'\n') => lines += 1,
            _ => {}
        }
    }
    Counts {
        bytes: bytes.len(),
        lines,
        utf16: text.chars().map(char::len_utf16).sum(),
    }
}

impl Item for Chunk {
    type Measure = Counts;
    fn measure(&self) -> Counts {
        counts(&self.0)
    }
}

/// A persistent text.
#[derive(Clone, Debug, Default)]
pub struct Text {
    tree: Tree<Chunk>,
}

/// Whether `at` is the start of a character of the UTF-8 `bytes`, or
/// their end.
pub fn char_start(bytes: &[u8], at: usize) -> bool {
    at == 0 || at >= bytes.len() || bytes[at] & 0xC0 != 0x80
}

/// Where `text` may be cut near `at`: a character boundary, not between a
/// CR and a LF, at or before `at` (or after it when nothing before is).
fn cut_point(text: &str, at: usize) -> usize {
    let bytes = text.as_bytes();
    let mut cut = at.min(text.len());
    while cut > 0
        && cut < text.len()
        && (!char_start(bytes, cut) || (bytes[cut - 1] == b'\r' && bytes[cut] == b'\n'))
    {
        cut -= 1;
    }
    if cut == 0 && !text.is_empty() {
        cut = at.min(text.len());
        while cut < text.len()
            && (!char_start(bytes, cut) || (bytes[cut - 1] == b'\r' && bytes[cut] == b'\n'))
        {
            cut += 1;
        }
    }
    cut
}

fn chunks(text: &str) -> Vec<Chunk> {
    let mut list = vec![];
    let mut rest = text;
    while !rest.is_empty() {
        let cut = if rest.len() <= CHUNK {
            rest.len()
        } else {
            cut_point(rest, CHUNK)
        };
        list.push(Chunk(Arc::from(&rest[..cut])));
        rest = &rest[cut..];
    }
    list
}

impl Text {
    pub fn new(text: &str) -> Text {
        Text {
            tree: Tree::from_vec(chunks(text)),
        }
    }

    pub fn len(&self) -> usize {
        self.tree.measure().bytes
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn counts(&self) -> Counts {
        self.tree.measure()
    }

    /// The chunk holding `offset` (the last one at the end): its index and
    /// the counts before it.
    fn locate(&self, offset: usize) -> Option<(usize, &Chunk, Counts)> {
        self.tree.seek(|counts| counts.bytes > offset).or_else(|| {
            let last = self.tree.len().checked_sub(1)?;
            let (chunk, before) = self.tree.get(last)?;
            Some((last, chunk, before))
        })
    }

    /// Whether `offset` is on a character boundary.
    pub fn on_char(&self, offset: usize) -> bool {
        if offset == 0 || offset == self.len() {
            return true;
        }
        if offset > self.len() {
            return false;
        }
        let (_, chunk, before) = self.locate(offset).expect("expected a chunk");
        char_start(chunk.0.as_bytes(), offset - before.bytes)
    }

    /// The bytes `from..to`, copied out.
    pub fn slice(&self, from: usize, to: usize) -> String {
        let mut out = String::with_capacity(to - from);
        if from >= to {
            return out;
        }
        let Some((index, _, before)) = self.locate(from) else {
            return out;
        };
        let mut at = before.bytes;
        for chunk in self.tree.iter_from(index) {
            let text = &chunk.0;
            let start = from.saturating_sub(at).min(text.len());
            let end = (to - at).min(text.len());
            out.push_str(&text[start..end]);
            at += text.len();
            if at >= to {
                break;
            }
        }
        out
    }

    /// The bytes `from..to`, copied out; the ends need not be character
    /// boundaries.
    pub fn bytes(&self, from: usize, to: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(to.saturating_sub(from));
        if from >= to {
            return out;
        }
        let Some((index, _, before)) = self.locate(from) else {
            return out;
        };
        let mut at = before.bytes;
        for chunk in self.tree.iter_from(index) {
            let text = chunk.0.as_bytes();
            let start = from.saturating_sub(at).min(text.len());
            let end = (to - at).min(text.len());
            out.extend_from_slice(&text[start..end]);
            at += text.len();
            if at >= to {
                break;
            }
        }
        out
    }

    /// The byte at `offset`.
    pub fn byte(&self, offset: usize) -> Option<u8> {
        let (_, chunk, before) = self.locate(offset)?;
        chunk.0.as_bytes().get(offset - before.bytes).copied()
    }

    /// The whole text.
    pub fn string(&self) -> String {
        let mut out = String::with_capacity(self.len());
        for chunk in self.tree.iter() {
            out.push_str(&chunk.0);
        }
        out
    }

    /// The counts of the text before `offset`.
    pub fn counts_to(&self, offset: usize) -> Counts {
        if offset >= self.len() {
            return self.counts();
        }
        let (_, chunk, before) = self.locate(offset).expect("expected a chunk");
        let at = offset - before.bytes;
        let mut part = counts(&chunk.0[..at]);
        // A CR whose LF is at `offset` ends no line yet: the counts count a
        // CRLF at its LF (a chunk never splits one).
        let bytes = chunk.0.as_bytes();
        if at > 0 && bytes[at - 1] == b'\r' && bytes[at] == b'\n' {
            part.lines -= 1;
        }
        before.combine(&part)
    }

    /// The line (from 0) and byte column of `offset`.
    pub fn line_column(&self, offset: usize) -> (usize, usize) {
        let line = self.counts_to(offset).lines;
        let start = self.line_start(line);
        (line, offset - start)
    }

    /// Where line `line` (from 0) starts.
    pub fn line_start(&self, line: usize) -> usize {
        if line == 0 {
            return 0;
        }
        let Some((_, chunk, before)) = self.tree.seek(|counts| counts.lines >= line) else {
            return self.len();
        };
        let bytes = chunk.0.as_bytes();
        let mut seen = before.lines;
        for (index, byte) in bytes.iter().enumerate() {
            let ends = match byte {
                b'\n' => true,
                b'\r' => bytes.get(index + 1) != Some(&b'\n'),
                _ => false,
            };
            if ends {
                seen += 1;
                if seen == line {
                    return before.bytes + index + 1;
                }
            }
        }
        self.len()
    }

    /// The UTF-16 offset of the byte offset `offset`.
    pub fn utf16_of(&self, offset: usize) -> usize {
        self.counts_to(offset).utf16
    }

    /// The byte offset of the UTF-16 offset `units`, when it is on a
    /// character boundary.
    pub fn offset_of_utf16(&self, units: usize) -> Option<usize> {
        if units == 0 {
            return Some(0);
        }
        let (_, chunk, before) = self.tree.seek(|counts| counts.utf16 >= units)?;
        let mut seen = before.utf16;
        for (index, ch) in chunk.0.char_indices() {
            if seen == units {
                return Some(before.bytes + index);
            }
            seen += ch.len_utf16();
            if seen > units {
                return None;
            }
        }
        (seen == units).then(|| before.bytes + chunk.0.len())
    }

    /// This text with the sorted, disjoint replacements `edits` (ranges of
    /// this text) applied. Only the chunks an edit touches are rebuilt.
    #[must_use]
    pub fn edit(&self, edits: &[(usize, usize, &str)]) -> Text {
        let mut tree = self.tree.clone();
        // Right to left, so earlier offsets stay valid.
        for &(from, to, insert) in edits.iter().rev() {
            if self.tree.is_empty() {
                let mut text = String::new();
                text.push_str(insert);
                tree = Tree::from_vec(chunks(&text));
                continue;
            }
            // The chunks that hold `from..to`, widened by one on each side
            // so that a line ending split by the edit is joined again.
            let first = tree
                .seek(|counts| counts.bytes > from)
                .map_or(tree.len() - 1, |(i, _, _)| i);
            let first = first.saturating_sub(1);
            let last = tree
                .seek(|counts| counts.bytes >= to)
                .map_or(tree.len() - 1, |(i, _, _)| i);
            let last = (last + 1).min(tree.len() - 1);
            let (_, base) = tree.get(first).expect("expected a chunk");
            let mut text = String::new();
            for chunk in tree.iter_from(first).take(last + 1 - first) {
                text.push_str(&chunk.0);
            }
            let (start, end) = (from - base.bytes, to - base.bytes);
            let mut rebuilt = String::with_capacity(text.len() - (end - start) + insert.len());
            rebuilt.push_str(&text[..start]);
            rebuilt.push_str(insert);
            rebuilt.push_str(&text[end..]);
            tree = tree.replace(first, last + 1, Tree::from_vec(chunks(&rebuilt)));
        }
        Text { tree }
    }

    /// Whether `self` and `other` share their root.
    pub fn ptr_eq(&self, other: &Text) -> bool {
        self.tree.ptr_eq(&other.tree)
    }

    /// How many nodes of this text's tree are not shared with `older`.
    pub fn unshared_nodes(&self, older: &Text) -> usize {
        let mut seen = std::collections::HashSet::new();
        older.tree.visit_nodes(&mut |at| seen.insert(at));
        let mut fresh = 0;
        self.tree.visit_nodes(&mut |at| {
            if seen.contains(&at) {
                false
            } else {
                fresh += 1;
                true
            }
        });
        fresh
    }

    /// The number of chunks.
    pub fn chunk_count(&self) -> usize {
        self.tree.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inside_crlf() {
        let text = Text::new("a\r\nb");
        assert_eq!(text.line_column(1), (0, 1));
        assert_eq!(text.line_column(2), (0, 2));
        assert_eq!(text.line_column(3), (1, 0));
        assert_eq!(text.counts_to(2).lines, 0);
        assert_eq!(text.counts_to(3).lines, 1);
    }

    #[test]
    fn edits_lines_and_units() {
        let mut model = String::new();
        for index in 0..3000 {
            use core::fmt::Write;
            write!(model, "line {index} 猫😀\r\n").unwrap();
        }
        let mut text = Text::new(&model);
        let mut seed = 11u64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            usize::try_from(seed).unwrap() % n.max(1)
        };
        for _ in 0..500 {
            let mut from = next(model.len() + 1);
            while !char_start(model.as_bytes(), from) {
                from -= 1;
            }
            let mut to = from + next(40);
            to = to.min(model.len());
            while !char_start(model.as_bytes(), to) {
                to -= 1;
            }
            let insert = ["", "\n", "\r", "a", "猫", "\r\n", "x\ny"][next(7)];
            let old = text.clone();
            let old_string = model.clone();
            text = text.edit(&[(from, to, insert)]);
            model.replace_range(from..to, insert);
            assert_eq!(text.string(), model);
            assert_eq!(old.string(), old_string);
            assert_eq!(text.len(), model.len());
            let at = next(model.len());
            let mut end = (at + 50).min(model.len());
            while !char_start(model.as_bytes(), end) {
                end -= 1;
            }
            if char_start(model.as_bytes(), at) && at <= end {
                assert_eq!(text.slice(at, end), &model[at..end]);
                let utf16 = model[..at].encode_utf16().count();
                assert_eq!(text.utf16_of(at), utf16);
                assert_eq!(text.offset_of_utf16(utf16), Some(at));
            }
            let lines = model
                .replace("\r\n", "\n")
                .replace('\r', "\n")
                .matches('\n')
                .count();
            assert_eq!(text.counts().lines, lines);
        }
    }
}
