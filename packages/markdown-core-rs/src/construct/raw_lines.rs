//! The lines of a raw leaf occur in the [flow][] content type.
//!
//! A raw leaf is a block whose lines are kept as written: [code
//! (fenced)][raw_flow], a [formula][] block, a [comment][] block,
//! [frontmatter][] and [code (indented)][code_indented].
//! Each construct reads what opens its leaf, and what tells at a line
//! ending whether the leaf ends there: its closing line, or a line that
//! is not one of it. The lines are read here, the same for each leaf.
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
//!
//! ## Tokens
//!
//! * [`CodeFlowChunk`][Name::CodeFlowChunk]
//! * [`CommentChunk`][Name::CommentChunk]
//! * [`FormulaChunk`][Name::FormulaChunk]
//! * [`FrontmatterChunk`][Name::FrontmatterChunk]
//! * [`LineEnding`][Name::LineEnding]
//! * [`SpaceOrTab`][Name::SpaceOrTab]
//!
//! [flow]: crate::construct::flow
//! [raw_flow]: crate::construct::raw_flow
//! [formula]: crate::construct::formula
//! [comment]: crate::construct::comment
//! [frontmatter]: crate::construct::frontmatter
//! [code_indented]: crate::construct::code_indented

use crate::construct::parts::non_lazy_continuation;
use crate::construct::parts::space_or_tab::space_or_tab_min_max;
use crate::construct::{code_indented, comment, flow, formula, frontmatter, raw_flow};
use crate::event::Name;
use crate::state::{Name as StateName, State};
use crate::tokenizer::{FlowState, Tokenizer};
use crate::util::constant::TAB_SIZE;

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
}

/// What tells, at a line ending in a leaf, whether the leaf ends there.
enum Turn {
    /// The closing line of the leaf, read from the start of a line: the
    /// leaf ends with it.
    Closer(StateName),
    /// One more line of the leaf, read from the line ending up to what
    /// the line holds: the leaf ends when none is there.
    More(StateName),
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
        }
    }

    /// The token of what a line of the leaf holds.
    fn chunk(self) -> Name {
        match self {
            RawLeaf::Code(_) | RawLeaf::Indented => Name::CodeFlowChunk,
            RawLeaf::Formula(_) => Name::FormulaChunk,
            RawLeaf::Comment => Name::CommentChunk,
            RawLeaf::Front(_) => Name::FrontmatterChunk,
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
        }
    }

    /// How much whitespace the leaf takes off the start of each line.
    fn prefix(self) -> usize {
        match self {
            RawLeaf::Code(fence) => fence.prefix,
            RawLeaf::Formula(_) | RawLeaf::Comment | RawLeaf::Front(_) | RawLeaf::Indented => 0,
        }
    }

    /// Whether the leaf ends at a line that does not go on with its
    /// containers. The opening line of the others is one of a leaf when a
    /// closing line is found, which that line is then before.
    fn lax(self) -> bool {
        matches!(self, RawLeaf::Code(_) | RawLeaf::Formula(_))
    }

    /// Whether the leaf is one at the end of the text, with no closing
    /// line.
    fn open_ended(self) -> bool {
        !matches!(self, RawLeaf::Front(_))
    }

    /// Whether no container forms on a line while the leaf is open: a
    /// line that is not one of a leaf with no closing line is read as
    /// what it is.
    pub fn concrete(self) -> bool {
        !matches!(self, RawLeaf::Indented)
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
    tokenizer.concrete = leaf.concrete();
    tokenizer.flow = FlowState::Raw(leaf);
    State::Redo(StateName::RawLines(Step::Line { leaf }))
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
        None if leaf.open_ended() => State::Redo(StateName::RawLines(Step::After { leaf })),
        None => {
            shut(tokenizer);
            State::Nok
        }
        Some(b'\n') if leaf.lax() => {
            tokenizer.check(
                State::Next(StateName::RawLines(Step::Break { leaf })),
                State::Next(StateName::RawLines(Step::After { leaf })),
            );
            State::Redo(StateName::NonLazyContinuation(
                non_lazy_continuation::Step::Start,
            ))
        }
        Some(b'\n') => State::Redo(StateName::RawLines(Step::Break { leaf })),
        Some(_) => {
            tokenizer.enter(leaf.chunk());
            State::Redo(StateName::RawLines(Step::Chunk { leaf }))
        }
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
    if tokenizer.lazy || tokenizer.pierce || tokenizer.current.is_none() {
        return State::Redo(StateName::RawLines(Step::Leave));
    }
    match leaf.turn() {
        Turn::Closer(_) => State::Redo(StateName::RawLines(Step::Enter { leaf, mid })),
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
    tokenizer.attempt(State::Next(StateName::Flow(flow::Step::After)), State::Nok);
    if mid {
        return State::Redo(StateName::RawLines(Step::Line { leaf }));
    }
    match leaf.turn() {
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
        Step::Break { leaf } => line_break(tokenizer, leaf),
        Step::Eol { leaf } => eol(tokenizer, leaf),
        Step::Prefix { leaf } => prefix(tokenizer, leaf),
        Step::Chunk { leaf } => chunk(tokenizer, leaf),
        Step::After { leaf } => after(tokenizer, leaf),
    }
}
