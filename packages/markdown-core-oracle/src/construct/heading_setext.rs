//! Heading (setext) occurs in the [flow][] content type.
//!
//! ## Grammar
//!
//! Heading (setext) forms with the following BNF
//! (<small>see [construct][crate::construct] for character groups</small>):
//!
//! ```bnf
//! heading_setext ::= paragraph eol *space_or_tab (1*'-' | 1*'=') *space_or_tab
//!
//! ; See the `paragraph` construct for the BNF of that part.
//! ```
//!
//! As this construct occurs in flow, like all flow constructs, it must be
//! followed by an eol (line ending) or eof (end of file).
//!
//! See [`paragraph`][paragraph] for grammar, notes, and recommendations on
//! that part.
//!
//! In markdown, it is also possible to create headings with a
//! [heading (atx)][heading_atx] construct.
//! The benefit of setext headings is that their text can include line endings,
//! and by extensions also hard breaks (e.g., with
//! [hard break (escape)][hard_break_escape]).
//! However, their limit is that they cannot form `<h3>` through `<h6>`
//! headings.
//!
//! [Thematic breaks][thematic_break] formed with dashes and without whitespace
//! could be interpreted as a heading (setext).
//! Which one forms depends on whether there is text directly in fron of the
//! sequence.
//!
//! > 🏛 **Background**: the word *setext* originates from a small markup
//! > language by Ian Feldman from 1991.
//! > See [*§ Setext* on Wikipedia][wiki_setext] for more info.
//! > The word *atx* originates from a tiny markup language by Aaron Swartz
//! > from 2002.
//! > See [*§ atx, the true structured text format* on `aaronsw.com`][atx] for
//! > more info.
//!
//! ## HTML
//!
//! Heading (setext) in markdown relates to the `<h1>` and `<h2>` elements in
//! HTML.
//! See [*§ 4.3.6 The `h1`, `h2`, `h3`, `h4`, `h5`, and `h6` elements* in the
//! HTML spec][html] for more info.
//!
//! ## Recommendation
//!
//! Always use heading (atx), never heading (setext).
//!
//! ## Tokens
//!
//! * [`HeadingSetext`][Name::HeadingSetext]
//! * [`HeadingSetextText`][Name::HeadingSetextText]
//! * [`HeadingSetextUnderline`][Name::HeadingSetextUnderline]
//! * [`HeadingSetextUnderlineSequence`][Name::HeadingSetextUnderlineSequence]
//!
//! ## References
//!
//! * [`setext-underline.js` in `micromark`](https://github.com/micromark/micromark/blob/main/packages/micromark-core-commonmark/dev/lib/setext-underline.js)
//! * [*§ 4.3 Setext headings* in `CommonMark`](https://spec.commonmark.org/0.31/#setext-headings)
//!
//! [flow]: crate::construct::flow
//! [prose]: crate::construct::prose
//! [header_atx]: crate::construct::header_atx
//! [thematic_break]: crate::construct::thematic_break
//! [hard_break_escape]: crate::construct::hard_break_escape
//! [html]: https://html.spec.whatwg.org/multipage/sections.html#the-h1,-h2,-h3,-h4,-h5,-and-h6-elements
//! [wiki_setext]: https://en.wikipedia.org/wiki/Setext
//! [atx]: http://www.aaronsw.com/2002/atx/

use crate::choice::Starts;
use crate::construct::parts::space_or_tab::{space_or_tab, space_or_tab_min_max};
use crate::construct::{block_identifier, content, parts};
use crate::event::{Content, Event, Kind, Name};
use crate::resolve::Name as ResolveName;
use crate::state::{Name as StateName, State};
use crate::subtokenize::Subresult;
use crate::tokenizer::{FlowState, Tokenizer};
use crate::util::{constant::TAB_SIZE, skip, slice::advance};

/// Bytes this construct can start at.
pub const STARTS: Starts = Starts::Bytes(b"\t -=");

/// At start of heading (setext) underline.
///
/// ```markdown
///   | aa
/// > | ==
///     ^
/// ```
fn start(tokenizer: &mut Tokenizer) -> State {
    let before = if tokenizer.events.is_empty() {
        None
    } else {
        Some(
            tokenizer.events[skip::opt_back(
                &tokenizer.events,
                tokenizer.events.len() - 1,
                &[Name::LineEnding, Name::SpaceOrTab],
            )]
            .name,
        )
    };
    if tokenizer.lazy || tokenizer.pierce {
        return State::Nok;
    }
    // Content is open where the tile starts, and the tile before holds
    // none of its paragraph: lines of a paragraph are not cut from what
    // underlines them, so that content is definitions alone.
    if before.is_none() && tokenizer.flow == FlowState::Paragraph && shaped(tokenizer) {
        return State::Redo(StateName::Content(content::Step::ChunkStart));
    }
    if before != Some(Name::Content) {
        return State::Nok;
    }
    // Content of definitions alone has no paragraph to underline: the line
    // is the next line of that content, and so starts its paragraph
    // (CommonMark 4.3, 4.7).
    if shaped(tokenizer) && barren(tokenizer) {
        return State::Redo(StateName::Content(content::Step::ChunkStart));
    }
    tokenizer.enter(Name::HeadingSetextUnderline);

    if matches!(tokenizer.current, Some(b'\t' | b' ')) {
        tokenizer.attempt(
            State::Next(StateName::HeadingSetext(Step::Before)),
            State::Nok,
        );
        State::Redo(space_or_tab_min_max(0, TAB_SIZE - 1))
    } else {
        State::Redo(StateName::HeadingSetext(Step::Before))
    }
}

/// Whether the line from here is an underline: one run of `-` or of `=`
/// between spaces and tabs.
fn shaped(tokenizer: &Tokenizer) -> bool {
    let bytes = tokenizer.parse_state.bytes;
    let mut index = tokenizer.point.index;
    while matches!(bytes.get(index), Some(b' ' | b'\t')) {
        index += 1;
    }
    let Some(&marker @ (b'-' | b'=')) = bytes.get(index) else {
        return false;
    };
    while bytes.get(index) == Some(&marker) {
        index += 1;
    }
    while matches!(bytes.get(index), Some(b' ' | b'\t')) {
        index += 1;
    }
    matches!(bytes.get(index), None | Some(b'\n' | b'\r'))
}

/// Whether the content that the events end in holds definitions alone: its
/// chunks, joined as the content resolver joins them, tokenized as content
/// make no paragraph.
fn barren(tokenizer: &Tokenizer) -> bool {
    let events = &tokenizer.events;
    let mut enters = vec![];
    let mut index = events.len();
    while index > 0 {
        index -= 1;
        match events[index].name {
            Name::LineEnding | Name::SpaceOrTab => {}
            Name::Content if events[index].kind == Kind::Exit => {
                index -= 1;
                enters.push(index);
                // A line that opens a container starts its content.
                if tokenizer.pierced(events[index].point.line) {
                    break;
                }
            }
            _ => break,
        }
    }
    let Some(&first) = enters.last() else {
        return false;
    };
    // Content that was open where the tile starts is lines of its
    // paragraph.
    if events[first]
        .link
        .as_ref()
        .is_some_and(|link| link.content == Content::Prose)
    {
        return false;
    }
    // A definition starts with its label, after the spaces and tabs that a
    // chunk can start with.
    let bytes = tokenizer.parse_state.bytes;
    let mut index = events[first].point.index;
    while matches!(bytes.get(index), Some(b' ' | b'\t')) {
        index += 1;
    }
    if bytes.get(index) != Some(&b'[') {
        return false;
    }
    let mut content = Tokenizer::new(events[first].point.clone(), tokenizer.parse_state);
    let mut state = State::Next(StateName::Content(content::Step::DefinitionBefore));
    for (place, &enter) in enters.iter().rev().enumerate() {
        if place > 0 {
            content.define_skip(events[enter].point.clone());
        }
        // A chunk takes the line ending after it, but the last.
        let end = if place + 1 < enters.len() && events[enter + 2].name == Name::LineEnding {
            &events[enter + 3].point
        } else {
            &events[enter + 1].point
        };
        let start = &events[enter].point;
        state = content.push((start.index, start.vs), (end.index, end.vs), state);
    }
    content.flush(state, false);
    !content
        .events
        .iter()
        .any(|event| event.name == Name::Paragraph)
}

/// After optional whitespace, at `-` or `=`.
///
/// ```markdown
///   | aa
/// > | ==
///     ^
/// ```
fn before(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b'-' | b'=') => {
            tokenizer.enter(Name::HeadingSetextUnderlineSequence);
            State::Redo(StateName::HeadingSetext(Step::Inside {
                marker: tokenizer.current.unwrap(),
            }))
        }
        _ => State::Nok,
    }
}

/// In sequence.
///
/// ```markdown
///   | aa
/// > | ==
///     ^
/// ```
fn inside(tokenizer: &mut Tokenizer, marker: u8) -> State {
    if tokenizer.current == Some(marker) {
        tokenizer.consume();
        State::Next(StateName::HeadingSetext(Step::Inside { marker }))
    } else {
        tokenizer.exit(Name::HeadingSetextUnderlineSequence);

        if matches!(tokenizer.current, Some(b'\t' | b' ')) {
            tokenizer.attempt(
                State::Next(StateName::HeadingSetext(Step::After)),
                State::Nok,
            );
            State::Redo(space_or_tab())
        } else {
            State::Redo(StateName::HeadingSetext(Step::After))
        }
    }
}

/// After sequence, after optional whitespace.
///
/// ```markdown
///   | aa
/// > | ==
///       ^
/// ```
fn after(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        None | Some(b'\n') => {
            // Feel free to interrupt.
            tokenizer.interrupt = false;
            tokenizer.register_resolver(ResolveName::HeadingSetext);
            tokenizer.exit(Name::HeadingSetextUnderline);
            State::Ok
        }
        _ => State::Nok,
    }
}

/// Resolve heading (setext).
pub fn resolve(tokenizer: &mut Tokenizer) -> Option<Subresult> {
    let mut enter = skip::to(&tokenizer.events, 0, &[Name::HeadingSetextUnderline]);

    while enter < tokenizer.events.len() {
        let exit = skip::to(
            &tokenizer.events,
            enter + 1,
            &[Name::HeadingSetextUnderline],
        );

        // An underline is only made after content that makes a paragraph.
        let paragraph_exit_before = skip::opt_back(
            &tokenizer.events,
            enter - 1,
            &[
                Name::SpaceOrTab,
                Name::ContainerIndent,
                Name::LineEnding,
                Name::BlockQuotePrefix,
            ],
        );
        debug_assert_eq!(
            tokenizer.events[paragraph_exit_before].name,
            Name::Paragraph,
            "expected a paragraph before an underline"
        );
        let paragraph_enter = skip::to_back(
            &tokenizer.events,
            paragraph_exit_before - 1,
            &[Name::Paragraph],
        );

        // A heading has no block identifier.
        block_identifier::restore(tokenizer, paragraph_enter, paragraph_exit_before);
        // Change types of Enter:Paragraph, Exit:Paragraph.
        tokenizer.events[paragraph_enter].name = Name::HeadingSetextText;
        tokenizer.events[paragraph_exit_before].name = Name::HeadingSetextText;

        // Add Enter:HeadingSetext, Exit:HeadingSetext.
        let mut heading_enter = tokenizer.events[paragraph_enter].clone();
        heading_enter.name = Name::HeadingSetext;
        tokenizer.map.add(paragraph_enter, 0, vec![heading_enter]);
        let mut heading_exit = tokenizer.events[exit].clone();
        heading_exit.name = Name::HeadingSetext;
        tokenizer.map.add(exit + 1, 0, vec![heading_exit]);
        tail(tokenizer, paragraph_exit_before);

        enter = skip::to(&tokenizer.events, exit + 1, &[Name::HeadingSetextUnderline]);
    }

    tokenizer.map.consume(&mut tokenizer.events);
    None
}

/// Steps of this construct.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Start,
    Before,
    Inside { marker: u8 },
    After,
}

impl From<Step> for StateName {
    fn from(step: Step) -> StateName {
        StateName::HeadingSetext(step)
    }
}

/// Run a step.
pub fn step(tokenizer: &mut Tokenizer, step: Step) -> State {
    match step {
        Step::Start => start(tokenizer),
        Step::Before => before(tokenizer),
        Step::Inside { marker } => inside(tokenizer, marker),
        Step::After => after(tokenizer),
    }
}

/// Take the attributes that end the last line of the heading text, whose
/// exit is at `exit`, from its data.
fn tail(tokenizer: &mut Tokenizer, exit: usize) {
    let data = exit - 1;
    if tokenizer.events[data].name != Name::Data || tokenizer.events[data - 1].name != Name::Data {
        return;
    }
    let start = &tokenizer.events[data - 1].point;
    let end = tokenizer.events[data].point.index;
    // Only a chunk of the last line alone.
    if tokenizer.parse_state.bytes[start.index..end]
        .iter()
        .any(|byte| matches!(byte, b'\n' | b'\r'))
    {
        return;
    }
    if let Some((cut, events)) = parts::attributes::line_tail(tokenizer, start, end) {
        let enter = data - 1;
        if cut.index > start.index {
            tokenizer.events[data].point = cut.clone();
            tokenizer.events[exit].point = cut;
        } else if let Some(previous) = tokenizer.events[enter]
            .link
            .as_ref()
            .and_then(|link| link.previous)
        {
            let bytes = tokenizer.parse_state.bytes;
            let from = tokenizer.events[previous].point.index;
            let mut to = tokenizer.events[previous + 1].point.index;
            while to > from && matches!(bytes[to - 1], b'\n' | b'\r') {
                to -= 1;
            }
            // After a hard break escape, the line is the text's.
            let slashes = bytes[from..to]
                .iter()
                .rev()
                .take_while(|byte| **byte == b'\\')
                .count();
            if slashes % 2 == 1 {
                return;
            }
            while to > from && matches!(bytes[to - 1], b'\t' | b' ') {
                to -= 1;
            }
            // A line of attributes alone: the text ends with the line before,
            // without its line ending.
            if let Some(link) = tokenizer.events[previous].link.as_mut() {
                link.next = None;
            }
            let point = advance(bytes, &tokenizer.events[previous].point, to);
            // The whitespace and line ending the text line ends with are
            // no longer its data: they go after the text as what they are.
            let line = tokenizer.events[previous + 1].point.clone();
            let mut stop = line.index;
            while stop > to && matches!(bytes[stop - 1], b'\n' | b'\r') {
                stop -= 1;
            }
            let ending = advance(bytes, &point, stop);
            let mut between = Vec::new();
            for (name, from, until) in [
                (Name::SpaceOrTab, &point, &ending),
                (Name::LineEnding, &ending, &line),
            ] {
                if from.index < until.index {
                    for (kind, place) in [(Kind::Enter, from), (Kind::Exit, until)] {
                        between.push(Event {
                            kind,
                            name,
                            point: place.clone(),
                            link: None,
                        });
                    }
                }
            }
            tokenizer.events[previous + 1].point = point.clone();
            tokenizer.events[exit].point = point;
            // What is between the lines (container prefixes) goes after the
            // text, before the attributes.
            between.extend_from_slice(&tokenizer.events[previous + 2..enter]);
            tokenizer.map.add(previous + 2, data - previous - 1, vec![]);
            tokenizer.map.add(exit + 1, 0, between);
        } else {
            // The heading's only line: it has no text.
            tokenizer.events[exit].point = tokenizer.events[enter].point.clone();
            tokenizer.map.add(enter, 2, vec![]);
        }
        tokenizer.map.add(exit + 1, 0, events);
    }
}
