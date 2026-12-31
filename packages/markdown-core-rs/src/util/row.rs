//! What a stretch of one line is to a table.

/// What the first or the last byte of a stretch of a line that is no
/// space and no tab is.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Mark {
    /// No such byte.
    #[default]
    Vacant,
    /// A pipe that no backslash keeps in a cell.
    Pipe,
    /// Another byte, or a pipe that a backslash keeps.
    Other,
}

/// What a stretch of one line is to a table: how much cells it has as a
/// row, and whether it is a delimiter row. The summary is of the bytes
/// alone and sums up over the parts of a stretch, so a line is asked from
/// where its containers end to its end without a read of what is between.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RowScan {
    /// Where the delimiter row is after the stretch, from each place it
    /// can be in before it: three bits a place.
    turns: u32,
    /// The pipes that no backslash right before them keeps in a cell.
    pipes: u32,
    first: Mark,
    last: Mark,
    /// Whether one byte alone is no space and no tab.
    lone: bool,
    /// Whether a colon is in the stretch.
    colon: bool,
    /// Whether a backtick is in the stretch.
    ticks: bool,
    /// The first byte of the stretch and its last, when it has one.
    ends: Option<(u8, u8)>,
}

/// The places of a delimiter row: before its first cell, after a pipe,
/// after the colon that starts a cell, in the dashes of a cell, after the
/// colon that ends one, in the spaces after a cell, and where the line is
/// no delimiter row.
const ROW_START: u32 = 0;
const ROW_PIPE: u32 = 1;
const ROW_OPEN: u32 = 2;
const ROW_DASH: u32 = 3;
const ROW_CLOSE: u32 = 4;
const ROW_SPACE: u32 = 5;
const ROW_DEAD: u32 = 7;
/// The turns of no byte: each place stays.
const ROW_SAME: u32 = {
    let mut turns = 0;
    let mut place = 0;
    while place < 8 {
        turns |= place << (3 * place);
        place += 1;
    }
    turns
};
/// The turns of a dead stretch: each place ends in [`ROW_DEAD`].
const ROW_ALL_DEAD: u32 = 0x00FF_FFFF;

/// Where a delimiter row is after `byte`, from `place`.
const fn row_turn(place: u32, byte: u8) -> u32 {
    match (place, byte) {
        (ROW_START | ROW_PIPE | ROW_SPACE, b'\t' | b' ') => place,
        (ROW_DASH | ROW_CLOSE, b'\t' | b' ') => ROW_SPACE,
        (ROW_START | ROW_DASH | ROW_CLOSE | ROW_SPACE, b'|') => ROW_PIPE,
        (ROW_START | ROW_PIPE, b':') => ROW_OPEN,
        (ROW_START | ROW_PIPE | ROW_OPEN | ROW_DASH, b'-') => ROW_DASH,
        (ROW_DASH, b':') => ROW_CLOSE,
        _ => ROW_DEAD,
    }
}

/// The turns of each byte.
const ROW_TURNS: [u32; 256] = {
    let mut all = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        let mut place = 0;
        while place < 8 {
            #[allow(clippy::cast_possible_truncation)]
            let to = row_turn(place, byte as u8);
            all[byte] |= to << (3 * place);
            place += 1;
        }
        byte += 1;
    }
    all
};

impl Default for RowScan {
    fn default() -> Self {
        Self {
            turns: ROW_SAME,
            pipes: 0,
            first: Mark::Vacant,
            last: Mark::Vacant,
            lone: false,
            colon: false,
            ticks: false,
            ends: None,
        }
    }
}

impl RowScan {
    /// The summary of `slice`, which no line ends in.
    #[must_use]
    pub fn of(slice: &[u8]) -> Self {
        let mut out = Self {
            ends: slice.first().copied().zip(slice.last().copied()),
            ..Self::default()
        };
        let mut marks = 0usize;
        let mut kept = false;
        for byte in slice {
            if out.turns != ROW_ALL_DEAD {
                out.turns = turned(out.turns, ROW_TURNS[usize::from(*byte)]);
            }
            if !matches!(byte, b'\t' | b' ') {
                let mark = if *byte == b'|' && !kept {
                    out.pipes += 1;
                    Mark::Pipe
                } else {
                    Mark::Other
                };
                if marks == 0 {
                    out.first = mark;
                }
                out.last = mark;
                marks += 1;
            }
            out.colon |= *byte == b':';
            out.ticks |= *byte == b'`';
            kept = *byte == b'\\';
        }
        out.lone = marks == 1;
        out
    }

    /// The summary of the stretch and then the stretch `right` of the
    /// same line.
    #[must_use]
    pub fn then(self, right: Self) -> Self {
        // The backslash that ends the one keeps the pipe that starts the
        // other.
        let kept = matches!((self.ends, right.ends), (Some((_, b'\\')), Some((b'|', _))));
        let vacant = |scan: &Self| scan.first == Mark::Vacant;
        Self {
            turns: turned(self.turns, right.turns),
            pipes: self.pipes + right.pipes - u32::from(kept),
            first: if vacant(&self) {
                right.first
            } else {
                self.first
            },
            last: if vacant(&right) {
                self.last
            } else if kept && right.lone {
                Mark::Other
            } else {
                right.last
            },
            lone: (self.lone && vacant(&right)) || (vacant(&self) && right.lone),
            colon: self.colon || right.colon,
            ticks: self.ticks || right.ticks,
            ends: match (self.ends, right.ends) {
                (Some((first, _)), Some((_, last))) => Some((first, last)),
                (ends, None) | (None, ends) => ends,
            },
        }
    }

    /// Whether the stretch has no byte but spaces and tabs.
    #[must_use]
    pub fn blank(&self) -> bool {
        self.first == Mark::Vacant
    }

    /// How much cells the stretch has as a row of a table: none when it
    /// has no byte but spaces and tabs, or a pipe alone.
    #[must_use]
    pub fn cells(&self) -> Option<usize> {
        if self.blank() || self.celless() {
            return None;
        }
        let sides = u32::from(self.first == Mark::Pipe) + u32::from(self.last == Mark::Pipe);
        Some((self.pipes + 1 - sides) as usize)
    }

    /// Whether a backtick is in the stretch.
    #[must_use]
    pub fn ticked(&self) -> bool {
        self.ticks
    }

    /// Whether the stretch is a pipe alone between spaces and tabs: a
    /// row of no cells.
    #[must_use]
    pub fn celless(&self) -> bool {
        self.lone && self.first == Mark::Pipe
    }

    /// Count of unescaped pipes in the stretch.
    #[must_use]
    pub const fn pipes(&self) -> u32 {
        self.pipes
    }

    /// First and last byte of the stretch when non-vacant.
    #[must_use]
    pub const fn ends(&self) -> Option<(u8, u8)> {
        self.ends
    }

    /// How much cells the stretch has as the delimiter row of a table,
    /// when it is one: cells of `-` with an optional `:` at either end,
    /// between pipes, with a pipe or a colon in the row.
    #[must_use]
    pub fn rule_cells(&self) -> Option<usize> {
        let end = self.turns & 7;
        let whole = matches!(end, ROW_PIPE | ROW_DASH | ROW_CLOSE | ROW_SPACE);
        if whole && (self.pipes > 0 || self.colon) {
            self.cells().or(Some(0))
        } else {
            None
        }
    }
}

/// The turns of a stretch and then the turns `right` of the next.
const fn turned(left: u32, right: u32) -> u32 {
    if left == ROW_ALL_DEAD || right == ROW_ALL_DEAD {
        return ROW_ALL_DEAD;
    }
    let mut out = 0;
    let mut place = 0;
    while place < 8 {
        let mid = (left >> (3 * place)) & 7;
        out |= ((right >> (3 * mid)) & 7) << (3 * place);
        place += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank(byte: u8) -> bool {
        matches!(byte, b'\t' | b' ')
    }

    /// The cells of a row, read from its first byte to its last.
    fn cells(row: &[u8]) -> Option<usize> {
        let mut index = row.iter().position(|byte| !blank(*byte))?;
        let mut seen = row[index] != b'|';
        let mut parts = usize::from(seen);
        let mut cells = 0;
        while index < row.len() {
            if blank(row[index]) {
                index += 1;
                continue;
            }
            parts += 1;
            if seen {
                seen = false;
                cells += 1;
            }
            if row[index] == b'|' {
                seen = true;
                index += 1;
                continue;
            }
            while index < row.len() && !blank(row[index]) && row[index] != b'|' {
                let escape = row[index] == b'\\';
                index += 1;
                if escape && row.get(index) == Some(&b'|') {
                    index += 1;
                }
            }
        }
        (parts > 1).then_some(cells)
    }

    /// The cells of a delimiter row, read from its first byte to its last.
    fn rule_cells(row: &[u8]) -> Option<usize> {
        let mut index = row
            .iter()
            .position(|byte| !blank(*byte))
            .unwrap_or(row.len());
        let mut seen = false;
        let mut cells = 0;
        loop {
            match row.get(index) {
                Some(b'-' | b':') => {}
                Some(b'|') => {
                    seen = true;
                    index += 1;
                    while row.get(index).is_some_and(|byte| blank(*byte)) {
                        index += 1;
                    }
                }
                _ => return None,
            }
            let left = match row.get(index) {
                None => break,
                Some(b':') => {
                    index += 1;
                    true
                }
                Some(b'-') => false,
                Some(_) => return None,
            };
            if row.get(index) != Some(&b'-') {
                return None;
            }
            while row.get(index) == Some(&b'-') {
                index += 1;
            }
            let right = row.get(index) == Some(&b':');
            index += usize::from(right);
            seen |= left || right;
            cells += 1;
            while row.get(index).is_some_and(|byte| blank(*byte)) {
                index += 1;
            }
            match row.get(index) {
                None => break,
                Some(b'|') => {}
                Some(_) => return None,
            }
        }
        seen.then_some(cells)
    }

    /// Each row of up to seven of the bytes that tell rows apart reads as
    /// it does from its first byte to its last, and its summary is the
    /// sum of the summaries of its two parts, wherever it is cut.
    #[test]
    fn a_row_scan_sums_up_to_what_the_row_reads_as() {
        let marks = *b" |-:\\`";
        let mut row = vec![];
        for size in 0..=7u32 {
            for mut number in 0..marks.len().pow(size) {
                row.clear();
                for _ in 0..size {
                    row.push(marks[number % marks.len()]);
                    number /= marks.len();
                }
                let whole = RowScan::of(&row);
                assert_eq!(whole.cells(), cells(&row), "cells of {row:?}");
                assert_eq!(
                    whole.rule_cells(),
                    rule_cells(&row),
                    "delimiter cells of {row:?}"
                );
                for cut in 0..=row.len() {
                    let (left, right) = row.split_at(cut);
                    assert_eq!(
                        RowScan::of(left).then(RowScan::of(right)),
                        whole,
                        "{row:?} cut at {cut}"
                    );
                }
            }
        }
    }
}
