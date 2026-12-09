//! Ordered lists of constructs, tried one after another.
//!
//! Each content type (flow, text, string) has one [`Choice`]: the
//! constructs that can occur in it, in the order they are tried, and a
//! fallback (content in flow, data in text and string).
//! A construct says which bytes it can start at with [`Starts`]; the driver
//! here only attempts the entries whose [`Starts`] match the current byte,
//! goes to the list’s `ok` state when one succeeds, and to the fallback when
//! none does.
//! Which bytes can start a construct is also what data stops at, so the
//! data markers of text and string come from the same list.
//!
//! ## References
//!
//! * [`create-tokenizer.js` in `micromark`](https://github.com/micromark/micromark/blob/main/packages/micromark/dev/lib/create-tokenizer.js)
//! * [`constructs.js` in `micromark`](https://github.com/micromark/micromark/blob/main/packages/micromark/dev/lib/constructs.js)

use crate::construct::{flow, string, text};
use crate::event::Name;
use crate::session::profile::RuleId;
use crate::state::{Name as StateName, State};
use crate::tokenizer::Tokenizer;

/// Bytes a construct can start at.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Starts {
    /// Any byte, and the end of the input.
    Any,
    /// One of these bytes.
    Bytes(&'static [u8]),
}

impl Starts {
    /// Whether `byte` (`None` is the end of the input) can start the
    /// construct.
    fn matches(self, byte: Option<u8>) -> bool {
        match self {
            Starts::Any => true,
            Starts::Bytes(bytes) => matches!(byte, Some(byte) if bytes.contains(&byte)),
        }
    }
}

/// One construct in a list.
#[derive(Debug)]
pub struct Entry {
    /// Bytes the construct can start at.
    pub starts: Starts,
    /// Start state of the construct.
    pub step: StateName,
}

/// Ordered constructs of a content type.
#[derive(Debug)]
pub struct Choice {
    /// Constructs, in the order they are tried.
    entries: &'static [Entry],
    /// State after a construct succeeded.
    ok: StateName,
    /// State when no construct succeeded.
    fallback: StateName,
    /// Bytes that can start some entry, by byte value.
    marks: [bool; 256],
}

impl Choice {
    /// Make a list.
    pub const fn new(entries: &'static [Entry], ok: StateName, fallback: StateName) -> Choice {
        let mut marks = [false; 256];
        let mut index = 0;
        while index < entries.len() {
            match entries[index].starts {
                Starts::Any => {
                    let mut byte = 0;
                    while byte < 256 {
                        marks[byte] = true;
                        byte += 1;
                    }
                }
                Starts::Bytes(bytes) => {
                    let mut at = 0;
                    while at < bytes.len() {
                        marks[bytes[at] as usize] = true;
                        at += 1;
                    }
                }
            }
            index += 1;
        }
        Choice {
            entries,
            ok,
            fallback,
            marks,
        }
    }

    /// Whether `byte` can start some construct in this list.
    pub fn marks(&self, byte: u8) -> bool {
        self.marks[byte as usize]
    }
}

/// The lists.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum List {
    Flow,
    Text,
    String,
}

impl List {
    /// Get the constructs of this list.
    pub fn choice(self) -> &'static Choice {
        match self {
            List::Flow => &flow::CHOICE,
            List::Text => &text::CHOICE,
            List::String => &string::CHOICE,
        }
    }
}

fn flow_rule(index: usize) -> RuleId {
    match index {
        0 => RuleId::FRONTMATTER,
        1 => RuleId::CODE_INDENTED,
        2 => RuleId::CALLOUT_HEADER,
        3 => RuleId::FORMULA_FLOW,
        4 => RuleId::RAW_FLOW,
        5 => RuleId::HTML_FLOW,
        6 => RuleId::HEADING_ATX,
        7 => RuleId::HEADING_SETEXT,
        8 => RuleId::THEMATIC_BREAK,
        9 => RuleId::DIRECTIVE_LEAF,
        10 => RuleId::COMMENT_FLOW,
        11 => RuleId::BLOCK_IDENTIFIER,
        12 => RuleId::DEFINITION_TERM,
        13 => RuleId::TABLE,
        _ => RuleId::PARAGRAPH,
    }
}

fn text_rule(index: usize) -> RuleId {
    match index {
        0 => RuleId::CROSS_LINK,
        1 => RuleId::IMAGE_START,
        2 => RuleId::FORMULA_INLINE,
        3 => RuleId::CODE_INLINE,
        4 => RuleId::CHAR_REFERENCE,
        5 => RuleId::COMMENT_INLINE,
        6 | 14 | 15 => RuleId::AUTOLINK_LITERAL,
        7 => RuleId::DIRECTIVE_INLINE,
        8 => RuleId::CITATION_INLINE,
        9 => RuleId::TOPIC_INLINE,
        10 => RuleId::INLINE_NOTE_START,
        11 => RuleId::ATTENTION,
        12 => RuleId::AUTOLINK,
        13 => RuleId::HTML_INLINE,
        16 => RuleId::FOOTNOTE_CALL_START,
        17 => RuleId::LINK_START,
        18 => RuleId::CHAR_ESCAPE,
        19 => RuleId::HARD_BREAK_ESCAPE,
        20 => RuleId::LABEL_END,
        _ => RuleId::TEXT_POST,
    }
}

fn entry_active(tokenizer: &Tokenizer, list: List, index: usize) -> bool {
    if tokenizer.parse_state.profile.is_none() {
        return true;
    }
    match list {
        List::Flow => tokenizer.has_rule(flow_rule(index)),
        List::Text => tokenizer.has_rule(text_rule(index)),
        List::String => true,
    }
}

fn probe_custom_at_slot(tokenizer: &mut Tokenizer, slot: usize, ok: StateName) -> Option<State> {
    let profile = tokenizer.parse_state.profile?;
    let slots = profile.custom_inline_slots();
    if slots.is_empty() || tokenizer.point.vs != 0 {
        return None;
    }
    let cur_byte = tokenizer.current?;
    let start_idx = tokenizer.point.index;
    let limit = tokenizer.fed_end();
    for (slot_idx, spec) in slots {
        if *slot_idx != slot || !spec.starters.contains(&cur_byte) {
            continue;
        }
        let Some(func) = spec.custom_inline else {
            continue;
        };
        match func(&tokenizer.parse_state.bytes[..limit], start_idx) {
            Ok(matched) => {
                tokenizer.note_seen(matched.read_end);
                tokenizer.reads_to(matched.read_end);
                let end_idx = start_idx + matched.consumed;
                if matched.consumed > 0 && end_idx <= limit {
                    tokenizer.enter(Name::CustomToken);
                    tokenizer.consume();
                    tokenizer.advance_to((end_idx, 0));
                    tokenizer.exit(Name::CustomToken);
                    tokenizer.custom_tokens.push((
                        start_idx,
                        end_idx,
                        matched.literal,
                        matched.as_code,
                    ));
                    return Some(State::Next(ok));
                }
            }
            Err(horizon) => {
                tokenizer.note_seen(horizon);
                tokenizer.reads_to(horizon);
            }
        }
    }
    None
}

/// At the entry `index` of `list`, or a later one.
fn at(tokenizer: &mut Tokenizer, list: List, mut index: usize) -> State {
    let choice = list.choice();

    while index <= choice.entries.len() {
        if list == List::Text {
            if let Some(state) = probe_custom_at_slot(tokenizer, index, choice.ok) {
                return state;
            }
        }
        if index == choice.entries.len() {
            return State::Redo(choice.fallback);
        }
        if entry_active(tokenizer, list, index)
            && choice.entries[index].starts.matches(tokenizer.current)
        {
            tokenizer.attempt(
                State::Next(choice.ok),
                State::Next(StateName::Choice(Step::At {
                    list,
                    index: index + 1,
                })),
            );
            return State::Redo(choice.entries[index].step);
        }
        index += 1;
    }

    State::Redo(choice.fallback)
}

/// Steps of the driver.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    At { list: List, index: usize },
}

impl From<Step> for StateName {
    fn from(step: Step) -> StateName {
        StateName::Choice(step)
    }
}

/// Run a step.
pub fn step(tokenizer: &mut Tokenizer, step: Step) -> State {
    match step {
        Step::At { list, index } => at(tokenizer, list, index),
    }
}

/// Start trying `list`.
pub fn start(list: List) -> StateName {
    StateName::Choice(Step::At { list, index: 0 })
}
