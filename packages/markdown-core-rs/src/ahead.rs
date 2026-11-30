//! Lookahead over later lines, under the containers of the current line.
//!
//! A flow construct that commits only when a later line closes it (such as
//! a `%%` comment block) cannot try and fail across lines: the document
//! makes container decisions for every line it feeds, based on what the
//! flow is in.
//! So before it commits, the construct looks ahead: from the next line on,
//! each line continues the containers around the current line with their
//! own continuation states, and the rest of the line is tried with the
//! construct's `test` state.
//! The lookahead stops at the first line that passes (found), at a line that
//! does not continue those containers, after the number of lines it may try,
//! or at the end (not found).
//!
//! The lookahead runs in its own tokenizer, so its events are dropped.

use crate::event::Point;
use crate::state::{Name as StateName, State};
use crate::tokenizer::Tokenizer;

/// Whether one of the next `lines` lines after the one `tokenizer` is at the
/// end of passes `test` under the containers of the current line.
pub fn ahead(tokenizer: &Tokenizer, test: StateName, lines: usize) -> bool {
    let source = tokenizer.parse_state.bytes;
    let index = tokenizer.point.index + 1;
    if tokenizer.current != Some(b'\n') {
        return false;
    }
    if index >= source.len() {
        tokenizer.parse_state.note_seen(source.len());
        return false;
    }
    tokenizer
        .parse_state
        .note_seen((index + 1).min(source.len()));
    let point = Point {
        line: tokenizer.point.line + 1,
        column: 1,
        index,
        vs: 0,
    };
    let mut scratch = Tokenizer::new(point, tokenizer.parse_state);
    scratch
        .document
        .stack
        .extend_from_slice(&tokenizer.ahead.stack);
    scratch.ahead.test = Some(test);
    scratch.ahead.lines = lines;
    // Whether found or not, the lookahead ends well.
    scratch.attempt(State::Ok, State::Ok);
    scratch.run(
        (index, 0),
        (source.len(), 0),
        State::Next(StateName::Ahead(Step::Line)),
    );
    tokenizer
        .parse_state
        .note_seen((scratch.point.index + 1).min(source.len()));
    scratch.ahead.found
}

/// At the start of a line.
fn line(tokenizer: &mut Tokenizer) -> State {
    let len = tokenizer.parse_state.bytes.len();
    tokenizer
        .parse_state
        .note_seen((tokenizer.point.index + 1).min(len));
    if tokenizer.ahead.lines == 0 {
        return State::Nok;
    }
    tokenizer.ahead.lines -= 1;
    tokenizer.document.continued = 0;
    tokenizer.document.closer = None;
    State::Redo(StateName::Ahead(Step::Cont))
}

/// Before the next container, or the test after the last.
fn cont(tokenizer: &mut Tokenizer) -> State {
    let len = tokenizer.parse_state.bytes.len();
    tokenizer
        .parse_state
        .note_seen((tokenizer.point.index + 1).min(len));
    let continued = tokenizer.document.continued;
    if continued < tokenizer.document.stack.len() {
        let name = tokenizer.document.stack[continued].kind.cont();
        tokenizer.attempt(State::Next(StateName::Ahead(Step::Kept)), State::Nok);
        State::Redo(name)
    } else if tokenizer.document.closer.map(|index| index + 1) == Some(continued) {
        // The closing fence of the innermost directive ends the containers.
        State::Nok
    } else {
        let test = tokenizer.ahead.test.expect("expected a test");
        tokenizer.attempt(
            State::Next(StateName::Ahead(Step::Found)),
            State::Next(StateName::Ahead(Step::Skip)),
        );
        State::Redo(test)
    }
}

/// After a container that continued.
fn kept(tokenizer: &mut Tokenizer) -> State {
    tokenizer.document.continued += 1;
    State::Redo(StateName::Ahead(Step::Cont))
}

/// After a line that passed the test.
fn found(tokenizer: &mut Tokenizer) -> State {
    let len = tokenizer.parse_state.bytes.len();
    tokenizer
        .parse_state
        .note_seen((tokenizer.point.index + 1).min(len));
    tokenizer.ahead.found = true;
    State::Ok
}

/// In a line that failed the test, to its end.
fn skip(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        None => {
            tokenizer
                .parse_state
                .note_seen(tokenizer.parse_state.bytes.len());
            State::Nok
        }
        Some(b'\n') => {
            tokenizer.consume();
            tokenizer.parse_state.note_seen(tokenizer.point.index);
            State::Next(StateName::Ahead(Step::Line))
        }
        Some(_) => {
            tokenizer.consume();
            tokenizer.parse_state.note_seen(tokenizer.point.index);
            State::Next(StateName::Ahead(Step::Skip))
        }
    }
}

/// Steps of a lookahead.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Line,
    Cont,
    Kept,
    Found,
    Skip,
}

impl From<Step> for StateName {
    fn from(step: Step) -> StateName {
        StateName::Ahead(step)
    }
}

/// Run a step.
pub fn step(tokenizer: &mut Tokenizer, step: Step) -> State {
    match step {
        Step::Line => line(tokenizer),
        Step::Cont => cont(tokenizer),
        Step::Kept => kept(tokenizer),
        Step::Found => found(tokenizer),
        Step::Skip => skip(tokenizer),
    }
}
