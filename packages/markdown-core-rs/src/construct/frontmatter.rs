//! Frontmatter occurs in the [flow][] content type, at the start of the
//! document.
//!
//! ## Grammar
//!
//! Frontmatter forms with the following BNF
//! (<small>see [construct][crate::construct] for character groups</small>):
//!
//! ```bnf
//! frontmatter ::= fence_open *( eol *byte ) eol fence_close
//! fence_open ::= sequence
//! fence_close ::= sequence
//! sequence ::= 3'-'
//! ```
//!
//! Frontmatter can only occur once, at the document’s first byte.
//! It cannot occur in a container.
//! It must have a closing fence: the first later line that is exactly
//! `---`, which can end the file.
//! The fences hold no spaces or tabs.
//!
//! ## Extension
//!
//! > 👉 **Note**: frontmatter is not part of `CommonMark`.
//!
//! The dialect reads its payload as properties
//! ([`properties`][crate::util::properties]).
//!
//! ## Tokens
//!
//! * [`Frontmatter`][Name::Frontmatter]
//! * [`FrontmatterFence`][Name::FrontmatterFence]
//! * [`FrontmatterSequence`][Name::FrontmatterSequence]
//! * [`FrontmatterChunk`][Name::FrontmatterChunk]
//! * [`LineEnding`][Name::LineEnding]
//!
//! ## References
//!
//! * [`micromark-extension-frontmatter`](https://github.com/micromark/micromark-extension-frontmatter)
//!
//! [flow]: crate::construct::flow

use crate::choice::Starts;
use crate::construct::raw_lines::{self, RawLeaf};
use crate::event::Name;
use crate::state::{Name as StateName, State};
use crate::tokenizer::Tokenizer;
use crate::util::constant::FRONTMATTER_SEQUENCE_SIZE;

/// Bytes this construct can start at.
pub const STARTS: Starts = Starts::Bytes(b"-");

/// Start of frontmatter.
///
/// ```markdown
/// > | ---
///     ^
///   | title: "Venus"
///   | ---
/// ```
fn start(tokenizer: &mut Tokenizer) -> State {
    // Indent not allowed.
    if tokenizer.front && tokenizer.point.index == 0 && tokenizer.current == Some(b'-') {
        let marker = tokenizer.current.unwrap();
        tokenizer.enter(Name::Frontmatter);
        tokenizer.enter(Name::FrontmatterFence);
        tokenizer.enter(Name::FrontmatterSequence);
        State::Redo(StateName::Frontmatter(Step::OpenSequence {
            marker,
            size: 0,
        }))
    } else {
        State::Nok
    }
}

/// In open sequence.
///
/// ```markdown
/// > | ---
///     ^
///   | title: "Venus"
///   | ---
/// ```
fn open_sequence(tokenizer: &mut Tokenizer, marker: u8, size: usize) -> State {
    if tokenizer.current == Some(marker) {
        tokenizer.consume();
        State::Next(StateName::Frontmatter(Step::OpenSequence {
            marker,
            size: size + 1,
        }))
    } else if size == FRONTMATTER_SEQUENCE_SIZE {
        tokenizer.exit(Name::FrontmatterSequence);
        State::Redo(StateName::Frontmatter(Step::OpenAfter { marker }))
    } else {
        State::Nok
    }
}

/// After open sequence.
///
/// ```markdown
/// > | ---
///        ^
///   | title: "Venus"
///   | ---
/// ```
fn open_after(tokenizer: &mut Tokenizer, marker: u8) -> State {
    if let Some(b'\n') = tokenizer.current {
        tokenizer.exit(Name::FrontmatterFence);
        raw_lines::open(tokenizer, RawLeaf::Front(marker))
    } else {
        State::Nok
    }
}

/// Start of close sequence.
///
/// ```markdown
///   | ---
///   | title: "Venus"
/// > | ---
///     ^
/// ```
fn close_start(tokenizer: &mut Tokenizer, marker: u8) -> State {
    if tokenizer.current == Some(marker) {
        tokenizer.enter(Name::FrontmatterFence);
        tokenizer.enter(Name::FrontmatterSequence);
        State::Redo(StateName::Frontmatter(Step::CloseSequence {
            marker,
            size: 0,
        }))
    } else {
        State::Nok
    }
}

/// In close sequence.
///
/// ```markdown
///   | ---
///   | title: "Venus"
/// > | ---
///     ^
/// ```
fn close_sequence(tokenizer: &mut Tokenizer, marker: u8, size: usize) -> State {
    if tokenizer.current == Some(marker) {
        tokenizer.consume();
        State::Next(StateName::Frontmatter(Step::CloseSequence {
            marker,
            size: size + 1,
        }))
    } else if size == FRONTMATTER_SEQUENCE_SIZE {
        tokenizer.exit(Name::FrontmatterSequence);
        State::Redo(StateName::Frontmatter(Step::CloseAfter))
    } else {
        State::Nok
    }
}

/// After close sequence.
///
/// ```markdown
///   | ---
///   | title: "Venus"
/// > | ---
///        ^
/// ```
fn close_after(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        None | Some(b'\n') => {
            tokenizer.exit(Name::FrontmatterFence);
            State::Ok
        }
        _ => State::Nok,
    }
}

/// Steps of this construct.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Start,
    OpenSequence { marker: u8, size: usize },
    OpenAfter { marker: u8 },
    CloseStart { marker: u8 },
    CloseSequence { marker: u8, size: usize },
    CloseAfter,
}

impl From<Step> for StateName {
    fn from(step: Step) -> StateName {
        StateName::Frontmatter(step)
    }
}

/// Run a step.
pub fn step(tokenizer: &mut Tokenizer, step: Step) -> State {
    match step {
        Step::Start => start(tokenizer),
        Step::OpenSequence { marker, size } => open_sequence(tokenizer, marker, size),
        Step::OpenAfter { marker } => open_after(tokenizer, marker),
        Step::CloseStart { marker } => close_start(tokenizer, marker),
        Step::CloseSequence { marker, size } => close_sequence(tokenizer, marker, size),
        Step::CloseAfter => close_after(tokenizer),
    }
}
