//! The lines of a raw leaf occur in the [flow][] content type.
//!
//! A raw leaf is a block whose lines are kept as written: [code
//! (fenced)][raw_flow], a [formula][] block, a [comment][] block,
//! [frontmatter][], [code (indented)][code_indented] and [HTML][html_flow].
//! Each construct reads what opens its leaf, and what tells whether the
//! leaf ends: its closing line, a line that is not one of it, or what
//! closes it in a line. The lines are read here, the same for each leaf.
//!
//! ## Grammar
//!
//! ```bnf
//! raw_lines ::= *(eol *space_or_tab [chunk])
//! chunk ::= 1*byte
//! ```
//!
//! At each line ending in a leaf that a line closes, the closing line is
//! tried first; when the line is not one, the whitespace that the leaf
//! takes off its lines is skipped and the rest of the line is a chunk.
//! A leaf that no line closes goes on while a line of it is after.
//! Where what closes a leaf is in a line, the construct of the leaf reads
//! what the line holds, and the leaf ends with that line; a blank line
//! ends some such leaves.
//!
//! ## Tokens
//!
//! * [`CodeFlowChunk`][Name::CodeFlowChunk]
//! * [`CommentChunk`][Name::CommentChunk]
//! * [`FormulaChunk`][Name::FormulaChunk]
//! * [`FrontmatterChunk`][Name::FrontmatterChunk]
//! * [`HtmlFlowData`][Name::HtmlFlowData]
//! * [`LineEnding`][Name::LineEnding]
//! * [`SpaceOrTab`][Name::SpaceOrTab]
//!
//! [flow]: crate::construct::flow
//! [raw_flow]: crate::construct::raw_flow
//! [formula]: crate::construct::formula
//! [comment]: crate::construct::comment
//! [frontmatter]: crate::construct::frontmatter
//! [code_indented]: crate::construct::code_indented
//! [html_flow]: crate::construct::html_flow

use crate::ahead::rest;
use crate::construct::parts::non_lazy_continuation;
use crate::construct::parts::space_or_tab::space_or_tab_min_max;
use crate::construct::{
    blank_line, code_indented, comment, flow, formula, frontmatter, html_flow, raw_flow,
};
use crate::event::{Name, Point};
use crate::parser::ParseState;
use crate::session::tree::Prior;
use crate::state::{Name as StateName, State};
use crate::tokenizer::{Ask, ContainerState, FlowState, Tokenizer};
use crate::util::constant::TAB_SIZE;
use crate::util::line::Line;

/// A raw leaf that is open: what its closing line is told from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RawLeaf {
    /// Code (fenced), of a fence.
    Code(raw_flow::Fence),
    /// A formula block, of a form.
    Formula(formula::Form),
    /// A comment block.
    Comment,
    /// Frontmatter, of a marker.
    Front(u8),
    /// Code (indented).
    Indented,
    /// HTML, of a kind: what closes it is `shut` when it was read, and
    /// the rest of that line is of it.
    Html { kind: u8, shut: bool },
}

/// What tells, at a line ending in a leaf, whether the leaf ends there.
enum Turn {
    /// The closing line of the leaf, read from the start of a line: the
    /// leaf ends with it.
    Closer(StateName),
    /// One more line of the leaf, read from the line ending up to what
    /// the line holds: the leaf ends when none is there.
    More(StateName),
    /// What a line of the leaf holds, read by the construct of the leaf:
    /// what closes the leaf is in a line, and the leaf ends with it.
    Within(StateName),
}

impl RawLeaf {
    /// The token of the leaf.
    fn name(self) -> Name {
        match self {
            RawLeaf::Code(_) => Name::CodeFenced,
            RawLeaf::Indented => Name::CodeIndented,
            RawLeaf::Formula(_) => Name::FormulaFlow,
            RawLeaf::Comment => Name::CommentFlow,
            RawLeaf::Front(_) => Name::Frontmatter,
            RawLeaf::Html { .. } => Name::HtmlFlow,
        }
    }

    /// The token of what a line of the leaf holds.
    fn chunk(self) -> Name {
        match self {
            RawLeaf::Code(_) | RawLeaf::Indented => Name::CodeFlowChunk,
            RawLeaf::Formula(_) => Name::FormulaChunk,
            RawLeaf::Comment => Name::CommentChunk,
            RawLeaf::Front(_) => Name::FrontmatterChunk,
            RawLeaf::Html { .. } => Name::HtmlFlowData,
        }
    }

    /// What tells whether the leaf ends at a line ending.
    fn turn(self) -> Turn {
        match self {
            RawLeaf::Code(fence) => {
                Turn::Closer(StateName::RawFlow(raw_flow::Step::CloseStart { fence }))
            }
            RawLeaf::Formula(form) => Turn::Closer(StateName::Formula(formula::Step::FenceStart {
                form: Some(form),
                indent: usize::MAX,
            })),
            RawLeaf::Comment => Turn::Closer(StateName::Comment(comment::Step::FenceStart)),
            RawLeaf::Front(marker) => {
                Turn::Closer(StateName::Frontmatter(frontmatter::Step::CloseStart {
                    marker,
                }))
            }
            RawLeaf::Indented => {
                Turn::More(StateName::CodeIndented(code_indented::Step::FurtherStart))
            }
            RawLeaf::Html { kind, shut } => Turn::Within(html_flow::data(kind, shut)),
        }
    }

    /// How much whitespace the leaf takes off the start of each line.
    fn prefix(self) -> usize {
        match self {
            RawLeaf::Code(fence) => fence.prefix,
            RawLeaf::Formula(_)
            | RawLeaf::Comment
            | RawLeaf::Front(_)
            | RawLeaf::Indented
            | RawLeaf::Html { .. } => 0,
        }
    }

    /// Whether the leaf ends at a line that does not go on with its
    /// containers. The opening line of the others is one of a leaf when a
    /// closing line is found, which that line is then before.
    fn lax(self) -> bool {
        matches!(
            self,
            RawLeaf::Code(_) | RawLeaf::Formula(_) | RawLeaf::Html { .. }
        )
    }

    /// The line that closes the leaf, as the text alone tells of it, when
    /// the leaf is one with such a line after it alone.
    fn needs(self) -> Option<Line> {
        match self {
            RawLeaf::Comment => Some(Line::Fence),
            RawLeaf::Front(_) => Some(Line::Rule),
            RawLeaf::Code(_) | RawLeaf::Formula(_) | RawLeaf::Indented | RawLeaf::Html { .. } => {
                None
            }
        }
    }

    /// Whether no container forms on a line while the leaf is open: a
    /// line that is not one of a leaf with no closing line is read as
    /// what it is.
    pub fn concrete(self) -> bool {
        !matches!(self, RawLeaf::Indented)
    }

    /// Whether a blank line ends the leaf.
    pub fn interleaves(self) -> bool {
        matches!(self, RawLeaf::Html { kind, .. } if html_flow::interleaves(kind))
    }

    /// Whether what closes the leaf was read: the rest of the line is the
    /// last of it.
    fn shut(self) -> bool {
        matches!(self, RawLeaf::Html { shut: true, .. })
    }
}

/// Whether `name` is the token of a raw leaf.
pub fn is_leaf(name: Name) -> bool {
    matches!(
        name,
        Name::CodeFenced
            | Name::FormulaFlow
            | Name::CommentFlow
            | Name::Frontmatter
            | Name::CodeIndented
            | Name::HtmlFlow
    )
}

/// After what opens `leaf`: at the line ending of its opening line, or
/// in its first line.
///
/// ```markdown
/// > | ~~~js
///          ^
///   | console.log(1)
///   | ~~~
/// ```
pub fn open(tokenizer: &mut Tokenizer, leaf: RawLeaf) -> State {
    if leaf.needs().is_some_and(|line| !closes(tokenizer, line)) {
        return State::Nok;
    }
    tokenizer.concrete = leaf.concrete();
    tokenizer.flow = FlowState::Raw(leaf);
    State::Redo(StateName::RawLines(Step::Line { leaf }))
}

/// Whether a line that closes a leaf is after the line that opens it,
/// at the line ending of which the tokenizer is: a line that is `line`,
/// in the containers of the opening line. The text is asked
/// ([`closes_at`]), so that the line that opens turns on what the text
/// tells, and not on each line between.
fn closes(tokenizer: &mut Tokenizer, line: Line) -> bool {
    if tokenizer.current != Some(b'\n') {
        return false;
    }
    let point = Point {
        line: tokenizer.point.line + 1,
        column: 1,
        index: tokenizer.point.index + 1,
        vs: 0,
    };
    let stack = tokenizer.ahead.stack[..tokenizer.ahead.count].to_vec();
    let (found, last, far) = closes_at(tokenizer.parse_state, &point, &stack, line);
    tokenizer.ask(Ask::Closes {
        point,
        stack,
        line,
        found,
        last,
        far,
    });
    found
}

/// Whether a line of `text` from `point` on, where a line starts, closes
/// a leaf in the containers `stack`, as `line`; where the line starts
/// that tells so, and where it ends. Each line before that one goes on
/// in the containers and closes nothing; that one closes the leaf, or is
/// in no such containers, or the text ends with none.
///
/// In no container each line goes on, so the text tells where the first
/// such line is, far from here, with no line between read. In containers,
/// the tiles of a parse before tell how far the lines go on in them
/// ([`Prior::holds`][crate::session::tree::Prior::holds]), and the text
/// which of those could be the line ([`Line::within`]): no other is read.
/// Where no tile tells of a line, that line is read.
pub fn closes_at(
    text: &ParseState,
    point: &Point,
    stack: &[ContainerState],
    line: Line,
) -> (bool, usize, usize) {
    let len = text.end();
    // What the text told of the line before, it tells still.
    let known = text.known.iter().rev().find_map(|ask| match ask {
        Ask::Closes {
            point: at,
            stack: around,
            line: sort,
            found,
            last,
            far,
        } if at.index == point.index && *sort == line && around.as_slice() == stack => {
            Some((*found, *last, *far))
        }
        _ => None,
    });
    if let Some(known) = known {
        return known;
    }
    if stack.is_empty() {
        return match text.line_from(point.index, line) {
            Some(at) => (true, at, text.line_after(text.line_end(at)).min(len)),
            None => (false, len, len),
        };
    }
    let found = closes_in(text, point, (stack, line), text.prior);
    debug_assert_eq!(
        found,
        closes_in(text, point, (stack, line), None),
        "expected what each line tells"
    );
    found
}

/// What [`closes_at`] tells in the containers `stack`, with the tiles
/// `prior` of a parse before, or by each line where there are none.
fn closes_in(
    text: &ParseState,
    point: &Point,
    (stack, line): (&[ContainerState], Line),
    prior: Option<Prior>,
) -> (bool, usize, usize) {
    let len = text.end();
    let sort = |at: usize| {
        let start = Point {
            index: at,
            ..point.clone()
        };
        let next = text.line_after(text.line_end(at)).min(len);
        (LineSort::of(text, &start, stack, line), next)
    };
    let mut at = point.index;
    while at < len {
        // The lines that tiles of a parse before tell to go on in the
        // containers end none: of those, the ones that the text tells
        // to be the line in some containers are read alone.
        let held = prior
            .zip(text.store)
            .and_then(|(prior, (_, base))| Some(prior.holds(base + at, stack)? - base));
        let (end, within) = match held {
            // A tile that starts in a line tells of the lines after it.
            Some(end) if end < len && text.line_back(end) < end => {
                (text.line_after(text.line_end(end)).min(len), line.within())
            }
            Some(end) => (end.min(len), line.within()),
            None => (text.line_after(text.line_end(at)).min(len), None),
        };
        while at < end {
            let from = match within {
                Some(tail) => text.line_from(at, tail).filter(|from| *from < end),
                None => Some(at),
            };
            let Some(from) = from else {
                break;
            };
            match sort(from) {
                (LineSort::Closes, next) => return (true, from, next),
                (LineSort::Ends, next) => return (false, from, next),
                (LineSort::Holds, next) => at = next,
            }
        }
        at = end;
    }
    (false, len, len)
}

/// What a line is to a leaf that a line before it opens and a later line
/// closes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LineSort {
    /// A line in the containers of the leaf that does not close it.
    Holds,
    /// The line that closes the leaf.
    Closes,
    /// A line in no such containers: the leaf is not open in it.
    Ends,
}

impl LineSort {
    /// What the line of `text` at `point` is, in the containers `stack`,
    /// to a leaf that a line which is `line` closes. The line is read as
    /// far as its containers go, and what is after them is summed up.
    pub fn of(text: &ParseState, point: &Point, stack: &[ContainerState], line: Line) -> Self {
        let end = text.line_end(point.index);
        let Some(from) = rest(text, point, stack, end) else {
            return LineSort::Ends;
        };
        let (index, columns) = text.indent(&from, end);
        if columns <= line.lead() && text.scan(index, end).is(line) {
            LineSort::Closes
        } else {
            LineSort::Holds
        }
    }
}

/// In a line, after the whitespace that the leaf takes off it.
///
/// ```markdown
///   | ~~~js
/// > | console.log(1)
///     ^             ^
///   | ~~~
/// ```
fn line(tokenizer: &mut Tokenizer, leaf: RawLeaf) -> State {
    match tokenizer.current {
        None | Some(b'\n') if leaf.shut() => State::Redo(StateName::RawLines(Step::After { leaf })),
        None => State::Redo(StateName::RawLines(Step::After { leaf })),
        Some(b'\n') if leaf.interleaves() => {
            tokenizer.check(
                State::Next(StateName::RawLines(Step::After { leaf })),
                State::Next(StateName::RawLines(Step::Lax { leaf })),
            );
            State::Redo(StateName::RawLines(Step::Blank))
        }
        Some(b'\n') => State::Redo(StateName::RawLines(Step::Lax { leaf })),
        Some(_) => {
            tokenizer.enter(leaf.chunk());
            State::Redo(match leaf.turn() {
                Turn::Within(data) => data,
                Turn::Closer(_) | Turn::More(_) => StateName::RawLines(Step::Chunk { leaf }),
            })
        }
    }
}

/// At a line ending, before a line that is blank or not.
///
/// ```markdown
/// > | <div>
///          ^
///   |
/// ```
fn blank(tokenizer: &mut Tokenizer) -> State {
    tokenizer.enter(Name::LineEnding);
    tokenizer.consume();
    tokenizer.exit(Name::LineEnding);
    State::Next(StateName::RawLines(Step::BlankAfter))
}

/// At the start of a line that is blank or not.
///
/// ```markdown
///   | <div>
/// > |
///     ^
/// ```
fn blank_after(tokenizer: &mut Tokenizer) -> State {
    if tokenizer.current.is_none() && tokenizer.more {
        // The text is a tile that ends before one more line of the leaf.
        State::Nok
    } else {
        State::Redo(StateName::BlankLine(blank_line::Step::Start))
    }
}

/// At a line ending, before a line that goes on with the containers of
/// the leaf or not.
///
/// ```markdown
/// > | > ~~~js
///            ^
///   | b
/// ```
fn lax(tokenizer: &mut Tokenizer, leaf: RawLeaf) -> State {
    if leaf.lax() {
        tokenizer.check(
            State::Next(StateName::RawLines(Step::Break { leaf })),
            State::Next(StateName::RawLines(Step::After { leaf })),
        );
        State::Redo(StateName::NonLazyContinuation(
            non_lazy_continuation::Step::Start,
        ))
    } else {
        State::Redo(StateName::RawLines(Step::Break { leaf }))
    }
}

/// At a line ending, before a closing line or a line of the leaf.
///
/// ```markdown
///   | ~~~js
/// > | console.log(1)
///                   ^
///   | ~~~
/// ```
fn line_break(tokenizer: &mut Tokenizer, leaf: RawLeaf) -> State {
    match leaf.turn() {
        Turn::Closer(closer) => {
            tokenizer.attempt(
                State::Next(StateName::RawLines(Step::After { leaf })),
                State::Next(StateName::RawLines(Step::Eol { leaf })),
            );
            tokenizer.enter(Name::LineEnding);
            tokenizer.consume();
            tokenizer.exit(Name::LineEnding);
            State::Next(closer)
        }
        Turn::More(more) => {
            tokenizer.attempt(
                State::Next(StateName::RawLines(Step::Line { leaf })),
                State::Next(StateName::RawLines(Step::After { leaf })),
            );
            State::Redo(more)
        }
        Turn::Within(_) => State::Redo(StateName::RawLines(Step::Eol { leaf })),
    }
}

/// At a line ending, before a line of the leaf.
///
/// ```markdown
/// > | ~~~js
///          ^
///   | console.log(1)
///   | ~~~
/// ```
fn eol(tokenizer: &mut Tokenizer, leaf: RawLeaf) -> State {
    tokenizer.enter(Name::LineEnding);
    tokenizer.consume();
    tokenizer.exit(Name::LineEnding);
    State::Next(StateName::RawLines(Step::Prefix { leaf }))
}

/// At the start of a line of the leaf.
///
/// ```markdown
///   | ~~~js
/// > | console.log(1)
///     ^
///   | ~~~
/// ```
fn prefix(tokenizer: &mut Tokenizer, leaf: RawLeaf) -> State {
    if leaf.prefix() > 0 && matches!(tokenizer.current, Some(b'\t' | b' ')) {
        tokenizer.attempt(
            State::Next(StateName::RawLines(Step::Line { leaf })),
            State::Nok,
        );
        State::Redo(space_or_tab_min_max(0, leaf.prefix()))
    } else {
        State::Redo(StateName::RawLines(Step::Line { leaf }))
    }
}

/// In what a line of the leaf holds.
///
/// ```markdown
///   | ~~~js
/// > | console.log(1)
///     ^^^^^^^^^^^^^^
///   | ~~~
/// ```
fn chunk(tokenizer: &mut Tokenizer, leaf: RawLeaf) -> State {
    if matches!(tokenizer.current, None | Some(b'\n')) {
        tokenizer.exit(leaf.chunk());
        State::Redo(StateName::RawLines(Step::Line { leaf }))
    } else {
        tokenizer.consume();
        State::Next(StateName::RawLines(Step::Chunk { leaf }))
    }
}

/// After the leaf.
///
/// ```markdown
///   | ~~~js
///   | console.log(1)
/// > | ~~~
///        ^
/// ```
fn after(tokenizer: &mut Tokenizer, leaf: RawLeaf) -> State {
    if let RawLeaf::Html { kind, shut } = leaf {
        html_flow::sequences(tokenizer, kind, shut);
    }
    tokenizer.exit(leaf.name());
    shut(tokenizer);
    State::Ok
}

/// No leaf is open.
fn shut(tokenizer: &mut Tokenizer) {
    // Feel free to interrupt.
    tokenizer.interrupt = false;
    // No longer concrete.
    tokenizer.concrete = false;
    tokenizer.flow = FlowState::Idle;
}

/// Start of a tile where `leaf` is open: at the start of a line, which
/// closes the leaf, goes on with it or is not of it, or `mid` a line of
/// it, which goes on where the tile before was cut.
fn resume(tokenizer: &mut Tokenizer, leaf: RawLeaf, mid: bool) -> State {
    if mid {
        return State::Redo(StateName::RawLines(Step::Enter { leaf, mid }));
    }
    if tokenizer.lazy || tokenizer.pierce || tokenizer.current.is_none() || leaf.shut() {
        return State::Redo(StateName::RawLines(Step::Leave));
    }
    match leaf.turn() {
        Turn::Within(_) if leaf.interleaves() => {
            // The line is one of the leaf when it is not blank.
            tokenizer.check(
                State::Next(StateName::RawLines(Step::Leave)),
                State::Next(StateName::RawLines(Step::Enter { leaf, mid })),
            );
            State::Redo(StateName::BlankLine(blank_line::Step::Start))
        }
        Turn::Closer(_) | Turn::Within(_) => {
            State::Redo(StateName::RawLines(Step::Enter { leaf, mid }))
        }
        Turn::More(_) => {
            // The line is one of the leaf when it is indented as one.
            tokenizer.check(
                State::Next(StateName::RawLines(Step::Enter { leaf, mid })),
                State::Next(StateName::RawLines(Step::Leave)),
            );
            State::Redo(space_or_tab_min_max(TAB_SIZE, TAB_SIZE))
        }
    }
}

/// Start of a tile, in the leaf that is open.
fn enter(tokenizer: &mut Tokenizer, leaf: RawLeaf, mid: bool) -> State {
    tokenizer.enter(leaf.name());
    tokenizer.flow = FlowState::Raw(leaf);
    tokenizer.concrete = leaf.concrete();
    tokenizer.entered = Some(leaf);
    tokenizer.attempt(State::Next(StateName::Flow(flow::Step::After)), State::Nok);
    if mid {
        return State::Redo(StateName::RawLines(Step::Line { leaf }));
    }
    match leaf.turn() {
        Turn::Within(_) => State::Redo(StateName::RawLines(Step::Line { leaf })),
        Turn::Closer(closer) => {
            tokenizer.attempt(
                State::Next(StateName::RawLines(Step::After { leaf })),
                State::Next(StateName::RawLines(Step::Prefix { leaf })),
            );
            State::Redo(closer)
        }
        Turn::More(_) => {
            tokenizer.attempt(
                State::Next(StateName::RawLines(Step::Line { leaf })),
                State::Nok,
            );
            State::Redo(space_or_tab_min_max(TAB_SIZE, TAB_SIZE))
        }
    }
}

/// Whether the flow is in what a line of a raw leaf holds when `name` is
/// the state that it is in: the line can be cut there, and the leaf goes
/// on from there as it would from a line of it.
pub fn cuts(name: StateName) -> bool {
    match name {
        StateName::RawLines(Step::Chunk { .. }) => true,
        StateName::HtmlFlow(step) => html_flow::cuts(step),
        _ => false,
    }
}

/// Start of a tile, at a line that is not of the leaf that was open.
fn leave(tokenizer: &mut Tokenizer) -> State {
    shut(tokenizer);
    if tokenizer.current.is_none() {
        State::Ok
    } else {
        State::Redo(StateName::Flow(flow::Step::Start))
    }
}

/// Steps of this construct.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Open { leaf: RawLeaf },
    Resume { leaf: RawLeaf, mid: bool },
    Enter { leaf: RawLeaf, mid: bool },
    Leave,
    Line { leaf: RawLeaf },
    Blank,
    BlankAfter,
    Lax { leaf: RawLeaf },
    Break { leaf: RawLeaf },
    Eol { leaf: RawLeaf },
    Prefix { leaf: RawLeaf },
    Chunk { leaf: RawLeaf },
    After { leaf: RawLeaf },
}

impl From<Step> for StateName {
    fn from(step: Step) -> StateName {
        StateName::RawLines(step)
    }
}

/// Run a step.
pub fn step(tokenizer: &mut Tokenizer, step: Step) -> State {
    match step {
        Step::Open { leaf } => open(tokenizer, leaf),
        Step::Resume { leaf, mid } => resume(tokenizer, leaf, mid),
        Step::Enter { leaf, mid } => enter(tokenizer, leaf, mid),
        Step::Leave => leave(tokenizer),
        Step::Line { leaf } => line(tokenizer, leaf),
        Step::Blank => blank(tokenizer),
        Step::BlankAfter => blank_after(tokenizer),
        Step::Lax { leaf } => lax(tokenizer, leaf),
        Step::Break { leaf } => line_break(tokenizer, leaf),
        Step::Eol { leaf } => eol(tokenizer, leaf),
        Step::Prefix { leaf } => prefix(tokenizer, leaf),
        Step::Chunk { leaf } => chunk(tokenizer, leaf),
        Step::After { leaf } => after(tokenizer, leaf),
    }
}
