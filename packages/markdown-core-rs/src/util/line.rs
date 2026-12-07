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
    /// A line that ends as a `%%` fence does, after what containers put
    /// before one alone: `>`, spaces and tabs. Each line that is a `%%`
    /// fence in some containers is such a line, so the lines that are
    /// none are passed where a fence is looked for in containers.
    TailFence,
}

impl Line {
    /// How much columns of spaces may be before the line at most, after
    /// its containers.
    pub fn lead(self) -> usize {
        match self {
            Line::Rule => 0,
            Line::Fence | Line::TailFence => 3,
        }
    }

    /// The line that each line which is this one in some containers is,
    /// as the text alone tells: none when the text tells of no such
    /// line.
    pub fn within(self) -> Option<Line> {
        match self {
            Line::Fence | Line::TailFence => Some(Line::TailFence),
            Line::Rule => None,
        }
    }

    /// The place where a line that is this one starts, and the place
    /// where it ends.
    fn places(self) -> (u64, u64) {
        match self {
            Line::Rule => (START, RULE),
            Line::Fence => (START, FENCE),
            Line::TailFence => (LEAD, TAIL),
        }
    }
}

/// The places of a line: at its start, after one to three spaces (`1..=3`),
/// after one `%`, in a `%%` fence, after one or two `-` (`6..=7`), in a
/// `---` line, and where the line is none that is told of. Then those of
/// a line in containers: in what they put before it, after one `%`, in a
/// `%%` fence, and where the line ends as none.
const START: u64 = 0;
const SPACES: u64 = 3;
const MARK: u64 = 4;
const FENCE: u64 = 5;
const DASH: u64 = 6;
const RULE: u64 = 8;
const DEAD: u64 = 9;
const LEAD: u64 = 10;
const ONE: u64 = 11;
const TAIL: u64 = 12;
const NONE: u64 = 13;
/// How much places a line has.
const PLACES: u64 = 14;

/// The place after `byte` at `place`.
fn turn(place: u64, byte: u8) -> u64 {
    match (place, byte) {
        (START..SPACES, b' ') | (DASH..RULE, b'-') => place + 1,
        (START..=SPACES, b'%') => MARK,
        (MARK, b'%') | (FENCE, b'\t' | b' ') => FENCE,
        (START, b'-') => DASH,
        (LEAD, b'>' | b'\t' | b' ') => LEAD,
        (LEAD, b'%') => ONE,
        (ONE, b'%') | (TAIL, b'\t' | b' ') => TAIL,
        (LEAD..=NONE, _) => NONE,
        _ => DEAD,
    }
}

/// The turns of no byte, where each place stays, and those of a stretch
/// that ends no line which is told of.
const fn turns_of(dead: bool) -> u64 {
    let mut turns = 0;
    let mut place = 0;
    while place < PLACES {
        let end = if place < LEAD { DEAD } else { NONE };
        turns |= (if dead { end } else { place }) << (4 * place);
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
        let (from, to) = line.places();
        (self.turns >> (4 * from)) & 15 == to
    }
}
