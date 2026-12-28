//! Headings, and the titles of callouts, before their text is parsed: the
//! attribute tail their text gives back.
//!
//! ## Tail
//!
//! Attributes that end the last line of a heading or a callout's title are
//! its own, unless a token of its text crosses into them: a code span, HTML,
//! a citation, or another token that starts in the text and ends in the
//! attributes.
//! Then the attributes are text:
//!
//! ```markdown
//! # `x{#y k=`}
//! ```
//!
//! The text is tokenized with the tail, unresolved, to see whether a token
//! crosses; which tokens form there depends on no definition.

use crate::construct::text;
use crate::event::{Event, Kind, Name};
use crate::parser::ParseState;
use crate::state::{Name as StateName, State};
use crate::subtokenize::feed;
use crate::tokenizer::Tokenizer;
use crate::util::edit_map::EditMap;

/// Settle the tail of every heading and callout title in `events`, flow
/// events whose text is not parsed yet.
pub fn settle(events: &mut Vec<Event>, parse_state: &ParseState) {
    let mut map = EditMap::new();
    let mut index = 0;
    while index < events.len() {
        let event = &events[index];
        if event.kind == Kind::Enter
            && matches!(
                event.name,
                Name::HeadingAtxText | Name::HeadingSetextText | Name::CalloutTitle
            )
        {
            let exit = close(events, index);
            tail(events, parse_state, &mut map, index, exit);
            index = exit;
        }
        index += 1;
    }
    map.consume(events);
}

/// The index of the exit of the event entered at `enter`.
fn close(events: &[Event], enter: usize) -> usize {
    let mut depth = 0;
    let mut index = enter + 1;
    loop {
        if events[index].kind == Kind::Exit {
            if depth == 0 {
                return index;
            }
            depth -= 1;
        } else {
            depth += 1;
        }
        index += 1;
    }
}

/// Give the attributes after the heading text from `enter` to `exit` back to
/// the text, when a token of the text crosses into them.
fn tail(
    events: &mut [Event],
    parse_state: &ParseState,
    map: &mut EditMap,
    enter: usize,
    exit: usize,
) {
    let mut start = exit + 1;
    while matches!(events[start].name, Name::SpaceOrTab | Name::LineEnding) {
        start += 2;
    }
    if events[start].kind != Kind::Enter || events[start].name != Name::Attributes {
        return;
    }
    let end = close(events, start);
    let last = (enter + 1..exit)
        .rev()
        .find(|index| events[*index].kind == Kind::Enter && events[*index].link.is_some());
    let Some(last) = last else {
        return;
    };
    let first = enter + 1;
    let saved = events[last + 1].point.clone();
    events[last + 1].point = events[end].point.clone();
    if crosses(events, parse_state, first, events[start].point.index) {
        events[exit].point = events[end].point.clone();
        map.add(exit + 1, end - exit, Vec::new());
    } else {
        events[last + 1].point = saved;
    }
}

/// Whether a token of the text whose first chunk is at `first` crosses `cut`.
fn crosses(events: &[Event], parse_state: &ParseState, first: usize, cut: usize) -> bool {
    let mut tokenizer = Tokenizer::new(events[first].point.clone(), parse_state);
    let state = feed(
        &mut tokenizer,
        events,
        first,
        State::Next(StateName::Text(text::Step::Before)),
    );
    tokenizer.flush(state, false);
    // A token crosses when a leaf of it ends after the cut: one that starts
    // before it, or one in a token that does, whatever that token holds. The
    // attributes a token of the text takes at the cut are its own, not bytes
    // of it that cross.
    let list = &tokenizer.events;
    let mut open: Vec<usize> = vec![];
    let mut hidden = 0usize;
    for (index, event) in list.iter().enumerate() {
        if event.kind == Kind::Enter {
            if hidden > 0 || (event.name == Name::Attributes && event.point.index == cut) {
                hidden += 1;
            } else {
                open.push(event.point.index);
            }
            continue;
        }
        if hidden > 0 {
            hidden -= 1;
            continue;
        }
        let start = open.pop().unwrap_or(cut);
        let leaf = list[index - 1].kind == Kind::Enter;
        let outer = open.iter().any(|from| *from < cut);
        if leaf && event.point.index > cut && ((start < cut && event.name != Name::Data) || outer) {
            return true;
        }
    }
    false
}
