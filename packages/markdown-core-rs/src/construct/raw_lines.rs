//! The lines of a raw leaf occur in the [flow][] content type.
//!
//! A raw leaf is a block whose lines are kept as written: [code
//! (fenced)][raw_flow], a [formula][] block, a [comment][] block and
//! [frontmatter][].
//! Each construct reads its own opening line and its own closing line; the
//! lines between them are read here, the same for each leaf.
//!
//! ## Grammar
//!
//! ```bnf
//! raw_lines ::= *(eol *space_or_tab [chunk])
//! chunk ::= 1*byte
//! ```
//!
//! At each line ending in the leaf, the closing line of the leaf is tried
//! first; when the line is not one, the whitespace that the leaf takes off
//! its lines is skipped and the rest of the line is a chunk.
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

use crate::construct::parts::non_lazy_continuation;
use crate::construct::parts::space_or_tab::space_or_tab_min_max;
use crate::construct::{comment, flow, formula, frontmatter, raw_flow};
use crate::event::Name;
use crate::state::{Name as StateName, State};
use crate::tokenizer::{FlowState, Tokenizer};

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
}

impl RawLeaf {
    /// The token of the leaf.
    fn name(self) -> Name {
        match self {
            RawLeaf::Code(_) => Name::CodeFenced,
            RawLeaf::Formula(_) => Name::FormulaFlow,
            RawLeaf::Comment => Name::CommentFlow,
            RawLeaf::Front(_) => Name::Frontmatter,
        }
    }

    /// The token of what a line of the leaf holds.
    fn chunk(self) -> Name {
        match self {
            RawLeaf::Code(_) => Name::CodeFlowChunk,
            RawLeaf::Formula(_) => Name::FormulaChunk,
            RawLeaf::Comment => Name::CommentChunk,
            RawLeaf::Front(_) => Name::FrontmatterChunk,
        }
    }

    /// Where the closing line of the leaf is read, from the start of a
    /// line.
    fn closer(self) -> StateName {
        match self {
            RawLeaf::Code(fence) => StateName::RawFlow(raw_flow::Step::CloseStart { fence }),
            RawLeaf::Formula(form) => StateName::Formula(formula::Step::FenceStart {
                form: Some(form),
                indent: usize::MAX,
            }),
            RawLeaf::Comment => StateName::Comment(comment::Step::FenceStart),
            RawLeaf::Front(marker) => {
                StateName::Frontmatter(frontmatter::Step::CloseStart { marker })
            }
        }
    }

    /// How much whitespace the leaf takes off the start of each line.
    fn prefix(self) -> usize {
        match self {
            RawLeaf::Code(fence) => fence.prefix,
            RawLeaf::Formula(_) | RawLeaf::Comment | RawLeaf::Front(_) => 0,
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
}

/// Whether `name` is the token of a raw leaf.
pub fn is_leaf(name: Name) -> bool {
    matches!(
        name,
        Name::CodeFenced | Name::FormulaFlow | Name::CommentFlow | Name::Frontmatter
    )
}

/// After the opening line of `leaf`, at its line ending.
///
/// ```markdown
/// > | ~~~js
///          ^
///   | console.log(1)
///   | ~~~
/// ```
pub fn open(tokenizer: &mut Tokenizer, leaf: RawLeaf) -> State {
    // Do not form containers.
    tokenizer.concrete = true;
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
    tokenizer.attempt(
        State::Next(StateName::RawLines(Step::After { leaf })),
        State::Next(StateName::RawLines(Step::Eol { leaf })),
    );
    tokenizer.enter(Name::LineEnding);
    tokenizer.consume();
    tokenizer.exit(Name::LineEnding);
    State::Next(leaf.closer())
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
/// closes the leaf, goes on with it or is not of its containers, or `mid`
/// a line of it, which goes on where the tile before was cut.
fn resume(tokenizer: &mut Tokenizer, leaf: RawLeaf, mid: bool) -> State {
    if !mid && (tokenizer.lazy || tokenizer.pierce || tokenizer.current.is_none()) {
        shut(tokenizer);
        return if tokenizer.current.is_none() {
            State::Ok
        } else {
            State::Redo(StateName::Flow(flow::Step::Start))
        };
    }
    tokenizer.enter(leaf.name());
    tokenizer.flow = FlowState::Raw(leaf);
    tokenizer.concrete = true;
    tokenizer.attempt(State::Next(StateName::Flow(flow::Step::After)), State::Nok);
    if mid {
        State::Redo(StateName::RawLines(Step::Line { leaf }))
    } else {
        tokenizer.attempt(
            State::Next(StateName::RawLines(Step::After { leaf })),
            State::Next(StateName::RawLines(Step::Prefix { leaf })),
        );
        State::Redo(leaf.closer())
    }
}

/// Steps of this construct.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Resume { leaf: RawLeaf, mid: bool },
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
        Step::Resume { leaf, mid } => resume(tokenizer, leaf, mid),
        Step::Line { leaf } => line(tokenizer, leaf),
        Step::Break { leaf } => line_break(tokenizer, leaf),
        Step::Eol { leaf } => eol(tokenizer, leaf),
        Step::Prefix { leaf } => prefix(tokenizer, leaf),
        Step::Chunk { leaf } => chunk(tokenizer, leaf),
        Step::After { leaf } => after(tokenizer, leaf),
    }
}
