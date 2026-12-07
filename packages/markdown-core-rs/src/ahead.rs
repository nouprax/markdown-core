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
use crate::parser::ParseState;
use crate::state::{Name as StateName, State};
use crate::tokenizer::{ContainerState, Definitions, Tokenizer};

/// Whether one of the next `lines` lines after the one `tokenizer` is at the
/// end of passes `test` under the containers of the current line.
pub fn ahead(tokenizer: &mut Tokenizer, test: StateName, lines: usize) -> bool {
    let source = tokenizer.parse_state.bytes;
    let index = tokenizer.point.index + 1;
    if tokenizer.current != Some(b'\n') {
        return false;
    }
    if index >= source.len() {
        tokenizer.note_seen(source.len());
        return false;
    }
    tokenizer.note_seen((index + 1).min(source.len()));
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
        .extend_from_slice(&tokenizer.ahead.stack[..tokenizer.ahead.count]);
    scratch.ahead.test = Some(test);
    scratch.ahead.lines = lines;
    // Whether found or not, the lookahead ends well.
    scratch.attempt(State::Ok, State::Ok);
    scratch.run(
        (index, 0),
        (source.len(), 0),
        State::Next(StateName::Ahead(Step::Line)),
    );
    let reach = scratch
        .seen
        .max((scratch.point.index + 1).min(source.len()));
    tokenizer.note_seen(reach);
    scratch.ahead.found
}

/// Where the rest of the line of `text` at `start` starts, which ends at
/// `end`, after the containers `stack` of a line before it: when each
/// goes on in the line, and none ends with it. As much of the line is
/// read as its containers take, however long it is.
pub fn rest(
    text: &ParseState,
    start: &Point,
    stack: &[ContainerState],
    end: usize,
) -> Option<Point> {
    if stack.is_empty() {
        return Some(start.clone());
    }
    // The line ending is read with the line, as a container may ask of it.
    let whole = text.line_after(end).min(text.end());
    let mut size = REST_SIZE;
    loop {
        let to = (start.index + size).min(whole);
        let bytes = text.far(start.index, to);
        let part = ParseState {
            bytes: &bytes,
            definitions: Definitions::default(),
            profile: text.profile,
            lookup: None,
            store: None,
            known: &[],
            prior: None,
        };
        let first = Point {
            index: 0,
            ..start.clone()
        };
        let mut scratch = Tokenizer::new(first, &part);
        scratch.document.stack.extend_from_slice(stack);
        scratch.ahead.lines = 1;
        // Once the containers have told, what is left of the part is passed.
        let told = State::Next(StateName::Ahead(Step::Told));
        scratch.attempt(told.clone(), told.clone());
        let line = State::Next(StateName::Ahead(Step::Line));
        let state = if to == whole {
            scratch.run((0, 0), (bytes.len(), 0), line)
        } else {
            scratch.push((0, 0), (bytes.len(), 0), line)
        };
        // What is read tells, or the part is all of the line.
        if state == told || to == whole {
            return scratch.ahead.rest.map(|point| Point {
                index: start.index + point.index,
                ..point
            });
        }
        size *= 2;
    }
}

/// How much bytes of a line are read first for its containers.
const REST_SIZE: usize = 64;

/// At the start of a line.
fn line(tokenizer: &mut Tokenizer) -> State {
    let len = tokenizer.parse_state.bytes.len();
    tokenizer.note_seen((tokenizer.point.index + 1).min(len));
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
    tokenizer.note_seen((tokenizer.point.index + 1).min(len));
    let continued = tokenizer.document.continued;
    if continued < tokenizer.document.stack.len() {
        let name = tokenizer.document.stack[continued].kind.cont();
        tokenizer.attempt(State::Next(StateName::Ahead(Step::Kept)), State::Nok);
        State::Redo(name)
    } else if tokenizer.document.closer.map(|index| index + 1) == Some(continued) {
        // The closing fence of the innermost directive ends the containers.
        State::Nok
    } else {
        // With no test, the line is asked where its rest starts alone.
        let Some(test) = tokenizer.ahead.test else {
            tokenizer.ahead.rest = Some(tokenizer.point.clone());
            return State::Ok;
        };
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
    tokenizer.note_seen((tokenizer.point.index + 1).min(len));
    tokenizer.ahead.found = true;
    State::Ok
}

/// In a line that failed the test, to its end.
fn skip(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        None => {
            let len = tokenizer.parse_state.bytes.len();
            tokenizer.note_seen(len);
            State::Nok
        }
        Some(b'\n') => {
            tokenizer.consume();
            let at = tokenizer.point.index;
            tokenizer.note_seen(at);
            State::Next(StateName::Ahead(Step::Line))
        }
        Some(_) => {
            tokenizer.consume();
            let at = tokenizer.point.index;
            tokenizer.note_seen(at);
            State::Next(StateName::Ahead(Step::Skip))
        }
    }
}

/// After the containers of a line have told, to the end of what is read.
fn told(tokenizer: &mut Tokenizer) -> State {
    if tokenizer.current.is_none() {
        return State::Ok;
    }
    tokenizer.consume();
    State::Next(StateName::Ahead(Step::Told))
}

/// Steps of a lookahead.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Line,
    Cont,
    Kept,
    Found,
    Skip,
    Told,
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
        Step::Told => told(tokenizer),
    }
}
