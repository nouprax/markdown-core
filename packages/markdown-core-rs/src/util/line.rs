//! What a stretch of one line is to the lines that the text alone tells
//! of.
//!
//! A line that is exactly `---` closes frontmatter, and a line that is a
//! `%%` fence closes a comment block: whether the line that opens one of
//! these has such a line after it is told by the text, far from that
//! line. The summary here is of the bytes of a stretch alone and sums up
//! over its parts, so the text answers from the summaries it keeps.

/// A line that the text tells of.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Line {
    /// A line that is exactly `---`.
    Rule,
    /// A line that is `%%` after at most three spaces, with spaces and
    /// tabs alone after it: a tab before it is as wide as four spaces
    /// are, where a line starts.
    Fence,
}

impl Line {
    /// How much columns of spaces may be before the line at most.
    pub fn lead(self) -> usize {
        match self {
            Line::Rule => 0,
            Line::Fence => 3,
        }
    }
}

/// The places of a line: at its start, after one to three spaces (`1..=3`),
/// after one `%`, in a `%%` fence, after one or two `-` (`6..=7`), in a
/// `---` line, and where the line is none that is told of.
const START: u64 = 0;
const SPACES: u64 = 3;
const MARK: u64 = 4;
const FENCE: u64 = 5;
const DASH: u64 = 6;
const RULE: u64 = 8;
const DEAD: u64 = 9;
/// How much places a line has.
const PLACES: u64 = 10;

/// The place after `byte` at `place`.
fn turn(place: u64, byte: u8) -> u64 {
    match (place, byte) {
        (START..SPACES, b' ') | (DASH..RULE, b'-') => place + 1,
        (START..=SPACES, b'%') => MARK,
        (MARK, b'%') | (FENCE, b'\t' | b' ') => FENCE,
        (START, b'-') => DASH,
        _ => DEAD,
    }
}

/// The turns of no byte, where each place stays, and those of a stretch
/// that ends no line which is told of.
const fn turns_of(dead: bool) -> u64 {
    let mut turns = 0;
    let mut place = 0;
    while place < PLACES {
        turns |= (if dead { DEAD } else { place }) << (4 * place);
        place += 1;
    }
    turns
}

/// What a stretch of one line is to the lines that the text tells of:
/// where a line is after the stretch, from each place it can be in before
/// it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LineScan {
    /// Four bits a place.
    turns: u64,
}

impl Default for LineScan {
    fn default() -> Self {
        Self {
            turns: turns_of(false),
        }
    }
}

impl LineScan {
    /// The scan of `slice`, which no line ends in.
    pub fn of(slice: &[u8]) -> Self {
        let mut turns = turns_of(false);
        for byte in slice {
            // Most lines are none of these from their first bytes on.
            if turns == turns_of(true) {
                break;
            }
            let mut next = 0;
            for place in 0..PLACES {
                next |= turn((turns >> (4 * place)) & 15, *byte) << (4 * place);
            }
            turns = next;
        }
        Self { turns }
    }

    /// The scan of this stretch and then `next`.
    #[must_use]
    pub fn then(self, next: Self) -> Self {
        let mut turns = 0;
        for place in 0..PLACES {
            let middle = (self.turns >> (4 * place)) & 15;
            turns |= ((next.turns >> (4 * middle)) & 15) << (4 * place);
        }
        Self { turns }
    }

    /// Whether the stretch, from the start of a line to its end, is the
    /// line `line`.
    pub fn is(self, line: Line) -> bool {
        (self.turns & 15)
            == match line {
                Line::Rule => RULE,
                Line::Fence => FENCE,
            }
    }
}
