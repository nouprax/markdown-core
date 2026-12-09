//! Citation key occurs in the [text][] content type.
//!
//! ## Grammar
//!
//! Citation key forms with the following BNF
//! (<small>see [construct][crate::construct] for character groups</small>):
//!
//! ```bnf
//! citation_key ::= ['-'] '@' (bare | '{' braced '}')
//! bare ::= key_char *key_char *(joiner 1*key_char)
//! joiner ::= ':' | '.' | '#' | '$' | '%' | '&' | '-' | '+' | '?' | '<' | '>' | '~' | '/'
//! braced ::= 1*(brace_byte | opaque | '{' braced '}')
//! brace_byte ::= byte - (whitespace | '{' | '}')
//! opaque ::= code_text | html_text | autolink
//!
//! ; Restriction: the first byte (`-` or `@`) is not after a key character.
//! ; Restriction: an opaque span holds no whitespace.
//! ```
//!
//! Braces in a code span, in HTML or in an autolink inside a braced key do not
//! count: those spans are opaque, and the key keeps their bytes as they are.
//!
//! A key character is a letter, a number, or `_`, by Unicode category, as in
//! Pandoc: a bare key has no delimiter after it, so the class of the next
//! character ends it.
//! A joiner joins two runs of key characters, so a final period stays text.
//!
//! A key alone is an author-in-text citation (`-@` suppresses the author).
//! Brackets make groups of citations, and a bracket after a key is its tail:
//! both are decided where the bracket closes, in
//! [`label_end`][crate::construct::label_end].
//!
//! ## Tokens
//!
//! * [`CitationKey`][Name::CitationKey]
//! * [`CitationMarker`][Name::CitationMarker]
//! * [`CitationBrace`][Name::CitationBrace]
//! * [`CitationKeyText`][Name::CitationKeyText]
//!
//! ## References
//!
//! * [*Citations* in Pandoc’s manual](https://pandoc.org/MANUAL.html#citation-syntax)
//!
//! [text]: crate::construct::text

use crate::choice::Starts;
use crate::construct::{autolink, html_text, raw_text};
use crate::event::{Event, Inline, Kind, Name, Point, Role};
use crate::state::{Name as StateName, State};
use crate::tokenizer::{Label, LabelKind, Shut, Tokenizer};
use crate::util::char::{after_index, before_index};
use crate::util::classes::{classes, LETTER, NUMBER};
use crate::util::slice::advance;

/// Bytes this construct may start at.
pub const STARTS: Starts = Starts::Bytes(b"-@");

/// Whether `char` is a key character: a letter, a number, or `_`.
pub fn key_char(char: Option<char>) -> bool {
    char.is_some_and(|char| char == '_' || classes(char) & (LETTER | NUMBER) != 0)
}

/// The width of the key character at the current byte, or 0.
fn key_width(tokenizer: &Tokenizer) -> usize {
    let char = after_index(tokenizer.parse_state.bytes, tokenizer.point.index);
    if key_char(char) {
        char.map_or(0, char::len_utf8)
    } else {
        0
    }
}

/// Start of a citation key.
///
/// ```markdown
/// > | a @b c
///       ^
/// > | a -@b c
///       ^
/// ```
fn start(tokenizer: &mut Tokenizer) -> State {
    if !matches!(tokenizer.current, Some(b'-' | b'@'))
        || key_char(before_index(
            tokenizer.parse_state.bytes,
            tokenizer.point.index,
        ))
    {
        return State::Nok;
    }
    tokenizer.enter(Name::CitationKey);
    tokenizer.enter(Name::CitationMarker);
    if tokenizer.current == Some(b'-') {
        tokenizer.consume();
        return State::Next(StateName::Citation(Step::At));
    }
    State::Redo(StateName::Citation(Step::At))
}

/// At `@`.
///
/// ```markdown
/// > | a -@b c
///        ^
/// ```
fn at(tokenizer: &mut Tokenizer) -> State {
    if tokenizer.current == Some(b'@') {
        tokenizer.consume();
        State::Next(StateName::Citation(Step::MarkerAfter))
    } else {
        State::Nok
    }
}

/// After the marker, at the key.
///
/// ```markdown
/// > | a @b c
///        ^
/// > | a @{b} c
///        ^
/// ```
fn marker_after(tokenizer: &mut Tokenizer) -> State {
    tokenizer.exit(Name::CitationMarker);
    if tokenizer.current == Some(b'{') {
        tokenizer.enter(Name::CitationBrace);
        tokenizer.consume();
        tokenizer.exit(Name::CitationBrace);
        tokenizer.enter(Name::CitationKeyText);
        return State::Next(StateName::Citation(Step::Braced { depth: 0 }));
    }
    tokenizer.ends_here();
    if key_width(tokenizer) == 0 {
        return State::Nok;
    }
    tokenizer.enter(Name::CitationKeyText);
    State::Redo(StateName::Citation(Step::Bare))
}

/// In a bare key, at a key character, a joiner, or its end.
///
/// ```markdown
/// > | a @b.c d
///        ^^^
/// ```
fn bare(tokenizer: &mut Tokenizer) -> State {
    let width = key_width(tokenizer);
    if width > 0 {
        tokenizer.consume();
        return State::Next(StateName::Citation(Step::Rest { left: width - 1 }));
    }
    if matches!(
        tokenizer.current,
        Some(
            b':' | b'.'
                | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'-'
                | b'+'
                | b'?'
                | b'<'
                | b'>'
                | b'~'
                | b'/'
        )
    ) {
        tokenizer.attempt(
            State::Next(StateName::Citation(Step::Bare)),
            State::Next(StateName::Citation(Step::End)),
        );
        return State::Redo(StateName::Citation(Step::Joiner));
    }
    State::Redo(StateName::Citation(Step::End))
}

/// In a key character of more than one byte.
///
/// ```markdown
/// > | a @é b
///        ^
/// ```
fn rest(tokenizer: &mut Tokenizer, left: usize) -> State {
    if left == 0 {
        return State::Redo(StateName::Citation(Step::Bare));
    }
    tokenizer.consume();
    State::Next(StateName::Citation(Step::Rest { left: left - 1 }))
}

/// At a joiner, which a key character must follow.
///
/// ```markdown
/// > | a @b.c d
///         ^
/// ```
fn joiner(tokenizer: &mut Tokenizer) -> State {
    tokenizer.consume();
    State::Next(StateName::Citation(Step::JoinerAfter))
}

/// After a joiner.
///
/// ```markdown
/// > | a @b.c d
///          ^
/// ```
fn joiner_after(tokenizer: &mut Tokenizer) -> State {
    tokenizer.ends_here();
    if key_width(tokenizer) > 0 {
        State::Ok
    } else {
        State::Nok
    }
}

/// In a braced key.
///
/// ```markdown
/// > | a @{b{c}} d
///         ^^^^
/// > | a @{b`}`} d
///         ^^^^
/// ```
fn braced(tokenizer: &mut Tokenizer, depth: usize) -> State {
    match tokenizer.current {
        // The end of the text could be before the `}`: more text could
        // close the key.
        None => {
            tokenizer.ends_here();
            State::Nok
        }
        Some(b'\t' | b'\n' | b'\r' | b' ') => State::Nok,
        // An empty pair of braces holds no key.
        Some(b'}') if tokenizer.previous == Some(b'{') => State::Nok,
        Some(b'}') if depth == 0 => {
            tokenizer.exit(Name::CitationKeyText);
            tokenizer.enter(Name::CitationBrace);
            tokenizer.consume();
            tokenizer.exit(Name::CitationBrace);
            tokenizer.exit(Name::CitationKey);
            State::Ok
        }
        Some(byte @ (b'`' | b'<')) if !escaped(tokenizer) => {
            let span = Span {
                depth,
                mark: tokenizer.events.len(),
                from: tokenizer.point.index,
            };
            if byte == b'`' {
                tokenizer.attempt(
                    State::Next(StateName::Citation(Step::Opaque(span))),
                    State::Next(StateName::Citation(Step::Byte { depth })),
                );
                State::Redo(StateName::RawText(raw_text::Step::Start))
            } else {
                tokenizer.attempt(
                    State::Next(StateName::Citation(Step::Opaque(span))),
                    State::Next(StateName::Citation(Step::Tag(span))),
                );
                State::Redo(StateName::HtmlText(html_text::Step::Start))
            }
        }
        Some(_) => State::Redo(StateName::Citation(Step::Byte { depth })),
    }
}

/// In a braced key, at a byte that is part of the key.
///
/// ```markdown
/// > | a @{b{c}} d
///         ^^^^
/// ```
fn byte(tokenizer: &mut Tokenizer, depth: usize) -> State {
    let depth = match tokenizer.current {
        Some(b'{') => depth + 1,
        Some(b'}') => depth - 1,
        _ => depth,
    };
    tokenizer.consume();
    State::Next(StateName::Citation(Step::Braced { depth }))
}

/// In a braced key, at a `<` that starts no HTML: maybe an autolink.
///
/// ```markdown
/// > | a @{b<c:d>} e
///          ^
/// ```
fn tag(tokenizer: &mut Tokenizer, span: Span) -> State {
    tokenizer.attempt(
        State::Next(StateName::Citation(Step::Opaque(span))),
        State::Next(StateName::Citation(Step::Byte { depth: span.depth })),
    );
    State::Redo(StateName::Autolink(autolink::Step::Start))
}

/// In a braced key, after an opaque span: it is key bytes, so its events
/// go, and whitespace in it ends the key.
///
/// ```markdown
/// > | a @{b`}`} d
///             ^
/// ```
fn opaque(tokenizer: &mut Tokenizer, span: Span) -> State {
    let bytes = &tokenizer.parse_state.bytes[span.from..tokenizer.point.index];
    if bytes
        .iter()
        .any(|byte| matches!(byte, b'\t' | b'\n' | b'\r' | b' '))
    {
        return State::Nok;
    }
    tokenizer.events.truncate(span.mark);
    State::Redo(StateName::Citation(Step::Braced { depth: span.depth }))
}

/// Whether the byte at the cursor follows an odd run of backslashes.
fn escaped(tokenizer: &Tokenizer) -> bool {
    let bytes = &tokenizer.parse_state.bytes[..tokenizer.point.index];
    bytes
        .iter()
        .rev()
        .take_while(|byte| **byte == b'\\')
        .count()
        % 2
        == 1
}

/// After a bare key.
///
/// ```markdown
/// > | a @b. c
///         ^
/// ```
fn end(tokenizer: &mut Tokenizer) -> State {
    // The key ends at the end of the text: where that is a cut, it goes
    // on in the text after.
    tokenizer.ends_here();
    tokenizer.exit(Name::CitationKeyText);
    tokenizer.exit(Name::CitationKey);
    State::Ok
}

/// A place between events, or in a data event before a byte inside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    /// The event the place is before, or the data event it is in.
    pub event: usize,
    /// The byte inside the data event.
    pub byte: Option<usize>,
}

/// A section of a bracket, between `;`s: where its content starts and
/// ends, past the whitespace around it, and its first key.
#[derive(Debug)]
pub struct Section {
    /// The content, or `None` when the section is empty.
    pub content: Option<(Cursor, Cursor)>,
    /// The enter index of the first key at its top level.
    pub key: Option<usize>,
    /// Where the content before the key ends, before whitespace.
    pub before: Option<Cursor>,
    /// Where the content after the key starts, past whitespace.
    pub after: Option<Cursor>,
}

/// What a stretch of the text of a bracket holds at the level of the
/// bracket, where `;` splits it into sections: what tells whether the
/// bracket is a group of citations, the tail of a key, or an inline note,
/// with none of its bytes read again. The stretches of a bracket, in the
/// order of the text, [`combine`][CiteScan::combine] to what the bracket
/// holds; a bracket in it is a stretch that holds content and no more
/// ([`CiteScan::HELD`]).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
pub struct CiteScan {
    /// Whether a `;` is in it.
    pub has_semi: bool,
    /// Whether what is before the first `;`, or all of it when there is
    /// none, holds a key.
    pub first_has_key: bool,
    /// Whether each section between two `;` holds a key: so with none.
    pub mid_has_key: bool,
    /// Whether what is after the last `;`, or all of it when there is
    /// none, holds a key.
    pub last_has_key: bool,
    /// Whether it holds more than spaces and tabs.
    pub has_non_blank: bool,
}

impl Default for CiteScan {
    fn default() -> Self {
        Self {
            has_semi: false,
            first_has_key: false,
            mid_has_key: true,
            last_has_key: false,
            has_non_blank: false,
        }
    }
}

impl CiteScan {
    /// A bracket that the text holds: content of one section, with no key
    /// and no `;` of the text.
    pub const HELD: Self = Self {
        has_semi: false,
        first_has_key: false,
        mid_has_key: true,
        last_has_key: false,
        has_non_blank: true,
    };

    /// That of a stretch with `sections`, which holds more than spaces
    /// and tabs when `has_non_blank`.
    #[must_use]
    pub fn of(sections: &[Section], has_non_blank: bool) -> Self {
        let has = |section: Option<&Section>| section.is_some_and(|section| section.key.is_some());
        let between = sections.len().saturating_sub(1).max(1);
        Self {
            has_semi: sections.len() > 1,
            first_has_key: has(sections.first()),
            mid_has_key: sections[1.min(sections.len())..between]
                .iter()
                .all(|section| section.key.is_some()),
            last_has_key: has(sections.last()),
            has_non_blank,
        }
    }

    /// That of this stretch and then of `right`, the stretch after it.
    #[must_use]
    pub fn combine(self, right: Self) -> Self {
        let has_non_blank = self.has_non_blank || right.has_non_blank;
        match (self.has_semi, right.has_semi) {
            (false, false) => {
                let has_key = self.first_has_key || right.first_has_key;
                Self {
                    has_semi: false,
                    first_has_key: has_key,
                    mid_has_key: true,
                    last_has_key: has_key,
                    has_non_blank,
                }
            }
            (false, true) => Self {
                has_semi: true,
                first_has_key: self.first_has_key || right.first_has_key,
                mid_has_key: right.mid_has_key,
                last_has_key: right.last_has_key,
                has_non_blank,
            },
            (true, false) => Self {
                has_semi: true,
                first_has_key: self.first_has_key,
                mid_has_key: self.mid_has_key,
                last_has_key: self.last_has_key || right.first_has_key,
                has_non_blank,
            },
            (true, true) => Self {
                has_semi: true,
                first_has_key: self.first_has_key,
                mid_has_key: self.mid_has_key
                    && (self.last_has_key || right.first_has_key)
                    && right.mid_has_key,
                last_has_key: right.last_has_key,
                has_non_blank,
            },
        }
    }

    /// Whether the section that is open where this ends holds a key.
    #[must_use]
    pub fn open_has_key(self) -> bool {
        if self.has_semi {
            self.last_has_key
        } else {
            self.first_has_key
        }
    }

    /// Whether a bracket that holds this is a group: each section holds a
    /// key.
    #[must_use]
    pub fn is_cite_group(self) -> bool {
        self.first_has_key && self.mid_has_key && (!self.has_semi || self.last_has_key)
    }

    /// Whether a bracket that holds this is a tail of the key before it:
    /// its first section is the suffix of that key when it holds no key,
    /// an empty one included (`@k []`), and each later section holds a
    /// key.
    #[must_use]
    pub fn is_tail(self) -> bool {
        !self.has_semi || (self.mid_has_key && self.last_has_key)
    }
}

/// The exit index of the token entered at `index`.
fn exit_of(events: &[Event], index: usize) -> usize {
    let mut depth = 0;
    let mut at = index;
    loop {
        if events[at].kind == Kind::Enter {
            depth += 1;
        } else {
            depth -= 1;
            if depth == 0 {
                return at;
            }
        }
        at += 1;
    }
}

/// The sections of the text from `from` to the event at `close`, at the
/// level of a bracket: the text between a bracket's start and its end, or
/// a stretch of that. `pairs` are the brackets closed before `close` and
/// `shut` the brackets whose `]` matched nothing: those in the stretch are
/// opaque, so their `;`s and keys are not its own.
pub fn sections(
    events: &[Event],
    bytes: &[u8],
    (pairs, shut): (&[Label], &[Shut]),
    from: Cursor,
    close: usize,
) -> Vec<Section> {
    let nested = held(events, bytes, pairs, shut, from.event, close);
    let mut list = Vec::new();
    let mut section = Section {
        content: None,
        key: None,
        before: None,
        after: None,
    };
    let mut next = 0;
    // The brackets open in the bracket that no label closed, whose `;` are
    // their own.
    let mut depth = 0;
    let mut index = from.event;
    // Where the data at `index` resumes, past the `]` of a shut bracket.
    let mut resume = from.byte;
    while index < close {
        while next < nested.len() && nested[next].start < index {
            next += 1;
        }
        if resume.is_none() && next < nested.len() && nested[next].start == index {
            let item = &nested[next];
            match item.byte {
                None => {
                    extend(&mut section, whole(index), whole(item.end + 1));
                    index = item.end + 1;
                }
                Some(byte) => {
                    let exit = exit_of(events, item.end);
                    if byte + 1 == events[exit].point.index {
                        extend(&mut section, whole(index), whole(exit + 1));
                        index = exit + 1;
                    } else {
                        let end = Cursor {
                            event: item.end,
                            byte: Some(byte + 1),
                        };
                        extend(&mut section, whole(index), end);
                        index = item.end;
                        resume = Some(byte + 1);
                    }
                }
            }
            continue;
        }
        let exit = exit_of(events, index);
        match events[index].name {
            name if name.role() == Role::Inline(Inline::Data) => {
                let first = events[index].point.index;
                // A backslash that escapes none is a marker of its own
                // before the data.
                let slash = index > 0
                    && events[index - 1].name == Name::MarkerLiteral
                    && bytes[first - 1] == b'\\';
                let from = resume.take().unwrap_or(first);
                let to = events[exit].point.index;
                for at in from..to {
                    match bytes[at] {
                        b';' if depth == 0 => {
                            list.push(section);
                            section = Section {
                                content: None,
                                key: None,
                                before: None,
                                after: None,
                            };
                        }
                        // A space after a backslash is content (a nonbreaking
                        // space in Pandoc); a tab is not.
                        b'\t' => {}
                        b' ' if at == first && !slash => {}
                        b' ' if at > first && bytes[at - 1] != b'\\' => {}
                        byte => {
                            if byte == b']' && depth > 0 {
                                depth -= 1;
                            }
                            let start = if at == first {
                                whole(index)
                            } else {
                                Cursor {
                                    event: index,
                                    byte: Some(at),
                                }
                            };
                            let end = if at + 1 == to {
                                whole(exit + 1)
                            } else {
                                Cursor {
                                    event: index,
                                    byte: Some(at + 1),
                                }
                            };
                            extend(&mut section, start, end);
                        }
                    }
                }
            }
            // The line ending of a hard break (escape) is the break’s.
            Name::LineEnding if index > 0 && events[index - 1].name == Name::HardBreakEscape => {
                extend(&mut section, whole(index), whole(exit + 1));
            }
            Name::LineEnding | Name::SpaceOrTab => {}
            // The first key is neither prefix nor suffix.
            // A key in a bracket open in this one is not its own.
            Name::CitationKey if section.key.is_none() && depth == 0 => {
                section.key = Some(index);
                section.content = Some(match section.content {
                    Some((first, _)) => (first, whole(exit + 1)),
                    None => (whole(index), whole(exit + 1)),
                });
            }
            name => {
                if matches!(
                    name,
                    Name::LabelLink | Name::LabelImage | Name::LabelNote | Name::FootnoteCallLabel
                ) {
                    depth += 1;
                } else if name == Name::LabelEnd && depth > 0 {
                    depth -= 1;
                }
                extend(&mut section, whole(index), whole(exit + 1));
            }
        }
        resume = None;
        index = exit + 1;
    }
    list.push(section);
    list
}

/// A bracket held in another, opaque to it: a pair or a shut bracket.
struct Opaque {
    /// Enter index of its start.
    start: usize,
    /// Exit index of the end of a pair; enter index of the data that starts
    /// with the `]` of a shut bracket.
    end: usize,
    /// Byte index of the `]` of a shut bracket.
    byte: Option<usize>,
}

/// The brackets that the text from the event at `from` to the one at
/// `close` holds directly, in the order they start.
///
/// Pairs and shut brackets nest, and each list is in the order they close,
/// so those in the text are at the back of each, and the ones it holds
/// directly are the last one to close and, before each, the last one to
/// close before it starts.
fn held(
    events: &[Event],
    bytes: &[u8],
    pairs: &[Label],
    shut: &[Shut],
    from: usize,
    close: usize,
) -> Vec<Opaque> {
    let pair_low = pairs.partition_point(|pair| pair.end.1 < from);
    let mut pair_top = pairs.partition_point(|pair| pair.end.1 < close);
    let shut_low = shut.partition_point(|item| item.end < from);
    let mut shut_top = shut.partition_point(|item| item.end < close);
    let mut list: Vec<Opaque> = Vec::new();
    loop {
        let pair = pairs[pair_low..pair_top].last();
        let item = shut[shut_low..shut_top].last();
        let start = match (pair, item) {
            (None, None) => break,
            (Some(pair), item) if item.is_none_or(|item| item.end < pair.end.1) => {
                list.push(Opaque {
                    start: pair.start.0,
                    end: pair.end.1,
                    byte: None,
                });
                pair.start.0
            }
            (_, None) => unreachable!(),
            (_, Some(item)) => {
                shut_top -= 1;
                // Only a bracket whose start and `]` are as when it shut,
                // whose start opens in its holder, is opaque.
                let start = &events[item.start];
                let end = &events[item.end];
                if start.kind != Kind::Enter
                    || !matches!(
                        start.name,
                        Name::LabelLink
                            | Name::LabelImage
                            | Name::LabelNote
                            | Name::FootnoteCallLabel
                    )
                    || end.kind != Kind::Enter
                    || end.name.role() != Role::Inline(Inline::Data)
                    || end.point.index != item.byte
                    || bytes.get(item.byte) != Some(&b']')
                {
                    continue;
                }
                list.push(Opaque {
                    start: item.start,
                    end: item.end,
                    byte: Some(item.byte),
                });
                item.start
            }
        };
        pair_top = pair_low + pairs[pair_low..pair_top].partition_point(|pair| pair.end.1 < start);
        shut_top = shut_low + shut[shut_low..shut_top].partition_point(|item| item.end < start);
    }
    list.reverse();
    list
}

/// The place before the event at `event`.
pub fn whole(event: usize) -> Cursor {
    Cursor { event, byte: None }
}

/// Take the content from `start` to `end` into `section`.
fn extend(section: &mut Section, start: Cursor, end: Cursor) {
    if section.key.is_none() {
        section.before = Some(end);
    } else if section.after.is_none() {
        section.after = Some(start);
    }
    section.content = Some(match section.content {
        Some((first, _)) => (first, end),
        None => (start, end),
    });
}

/// Whether the bracket that enters at `start` starts the text, past
/// spaces and tabs: a key that ends the text before is right before it.
pub fn leads(events: &[Event], bytes: &[u8], start: usize) -> bool {
    let mut index = 0;
    while index < start {
        let event = &events[index];
        let blank = match event.name {
            Name::SpaceOrTab => true,
            Name::Data => {
                let end = events[index + 1].point.index;
                event.kind == Kind::Enter
                    && bytes[event.point.index..end]
                        .iter()
                        .all(|byte| matches!(byte, b'\t' | b' '))
            }
            _ => false,
        };
        if !blank {
            return false;
        }
        index += 2;
    }
    true
}

/// The enter index of the key right before the bracket that enters at
/// `start`, past spaces, tabs, and at most one line ending.
pub fn author(events: &[Event], bytes: &[u8], start: usize) -> Option<usize> {
    let mut index = start;
    let mut breaks = 0;
    while index > 0 {
        let event = &events[index - 1];
        // The suffix of the key, which text after this one goes on with,
        // is entered where it is open: it holds nothing before that.
        if event.kind == Kind::Enter && event.name == Name::CitationSuffix {
            index -= 1;
            continue;
        }
        if event.kind != Kind::Exit {
            return None;
        }
        let mut enter = index - 2;
        while events[enter].kind != Kind::Enter || events[enter].name != event.name {
            enter -= 1;
        }
        match event.name {
            Name::CitationKey => return Some(enter),
            Name::LineEnding => {
                breaks += 1;
                if breaks > 1 {
                    return None;
                }
            }
            // The spaces of a hard break, in text that is read: the
            // line ending after them is the one.
            Name::SpaceOrTab | Name::HardBreakTail => {}
            Name::Data => {
                if !bytes[events[enter].point.index..event.point.index]
                    .iter()
                    .all(|byte| matches!(byte, b'\t' | b' '))
                {
                    return None;
                }
            }
            _ => return None,
        }
        index = enter;
    }
    None
}

/// Where the citations of a bracket start, of those that a text holds.
#[derive(Clone, Copy, Debug)]
pub enum Head {
    /// At the start of the bracket, which enters at this event: a group.
    Group(usize),
    /// At the key right before the bracket, a tail: the key enters at
    /// this event, and the first section of the bracket is its suffix
    /// or, with a key, a citation.
    Tail(usize, bool),
    /// In text before this one: the citation of the section that is open
    /// where the text starts has its key (`held`), or none so far.
    Before { held: bool },
    /// In text before this one, at the key that ends it: the first
    /// section of the bracket is the suffix of that key, which starts
    /// where the section does; or the citation of that key ends where
    /// this text starts, and each section of the bracket is a citation.
    Past(bool),
}

/// Where the citations of a bracket end, of those that a text holds.
#[derive(Clone, Copy, Debug)]
pub enum Foot {
    /// After the end of the bracket, which exits at this event.
    Close(usize),
    /// In text after this one.
    After,
}

/// What a text holds of a bracket that is a group or a tail: its
/// sections from `from` to the event at `to`.
#[derive(Clone, Copy, Debug)]
pub struct Part {
    pub from: Cursor,
    pub to: usize,
    pub head: Head,
    pub foot: Foot,
}

/// What is open of a citation where the sections of a text are walked.
#[derive(Clone, Copy, Default)]
struct Shape {
    /// The part that is entered and not exited.
    part: Option<Name>,
    /// Whether the citation is entered and not exited.
    open: bool,
    /// Whether it has its key.
    key: bool,
}

/// Insert the events of what the text holds of a group or a tail, `part`:
/// `pairs` are the brackets closed in the text, and `starts` the events
/// that enter the nodes of its label starts which text after closes.
///
/// A bracket that starts in text before this one enters where the text
/// does, with the citation of the section that is open there; one that
/// ends in text after this one exits where the text does, with the
/// citation of its last section, which has no key when it holds none so
/// far. Each such end is three events with no bytes: of the cite, of
/// that citation, and of the part of it that the text around goes on in.
pub fn insert(tokenizer: &mut Tokenizer, part: &Part, pairs: &[Label], starts: &[usize]) {
    let events = &tokenizer.events;
    let bytes = tokenizer.parse_state.bytes;
    let all = sections(
        events,
        bytes,
        (pairs, &tokenizer.labels.shut),
        part.from,
        part.to,
    );
    let mut lead: Vec<(Kind, Name)> = Vec::new();
    // What ends, where the text starts, of what goes on from before it.
    let mut shuts: Vec<(Kind, Name)> = Vec::new();
    let mut inserts: Vec<(Cursor, Vec<Event>)> = Vec::new();
    let mut add = |cursor: Cursor, names: &[(Kind, Name)]| {
        let point = match cursor.byte {
            Some(byte) => advance(bytes, &events[cursor.event].point, byte),
            // Before an event, or after the last one.
            None => match events.get(cursor.event) {
                // A bracketed span from an image start, whose `!` turns to
                // text before it: before the `!`.
                Some(event)
                    if event.name == Name::LabelLink
                        && events.get(cursor.event + 1).map(|next| next.name)
                            == Some(Name::LabelImageMarker) =>
                {
                    events[cursor.event + 1].point.clone()
                }
                Some(event) => event.point.clone(),
                None => events[events.len() - 1].point.clone(),
            },
        };
        let mut made: Vec<Event> = names
            .iter()
            .map(|(kind, name)| Event {
                kind: kind.clone(),
                name: *name,
                point: point.clone(),
                link: None,
            })
            .collect();
        match inserts.last_mut() {
            Some((last, events)) if *last == cursor => events.append(&mut made),
            _ => inserts.push((cursor, made)),
        }
    };
    let closes = matches!(part.foot, Foot::Close(_));
    let mut rest = &all[..];
    let mut shape = Shape::default();
    match part.head {
        Head::Group(start) => add(whole(start), &[(Kind::Enter, Name::Cite)]),
        Head::Tail(key, suffix) => {
            add(
                whole(key),
                &[(Kind::Enter, Name::Cite), (Kind::Enter, Name::Citation)],
            );
            if !suffix {
                add(
                    whole(exit_of(events, key) + 1),
                    &[(Kind::Exit, Name::Citation)],
                );
            }
        }
        Head::Before { held } => {
            let first = &all[0];
            let ends = first.content.map_or(part.from, |(_, end)| end);
            let shut = closes || all.len() > 1;
            // What a bracket that the text closed before the sections
            // start holds is of the part that is open.
            let name = if held {
                Name::CitationSuffix
            } else {
                Name::CitationPrefix
            };
            lead.extend([
                (Kind::Enter, Name::Cite),
                (Kind::Enter, Name::Citation),
                (Kind::Enter, name),
            ]);
            shape = Shape {
                part: Some(name),
                open: true,
                key: held,
            };
            if let (false, Some(_)) = (held, first.key) {
                add(
                    first.before.unwrap_or(part.from),
                    &[(Kind::Exit, Name::CitationPrefix)],
                );
                shape.part = None;
                shape.key = true;
                if let Some(after) = first.after {
                    add(after, &[(Kind::Enter, Name::CitationSuffix)]);
                    shape.part = Some(Name::CitationSuffix);
                }
            }
            if shut {
                if let Some(name) = shape.part.take() {
                    add(ends, &[(Kind::Exit, name)]);
                }
                add(ends, &[(Kind::Exit, Name::Citation)]);
                shape.open = false;
            }
            rest = &all[1..];
        }
        Head::Past(suffix) => {
            // What goes on from the text before holds nothing here: the
            // suffix of the key is where the first section is.
            lead.extend([
                (Kind::Enter, Name::Cite),
                (Kind::Enter, Name::Citation),
                (Kind::Enter, Name::CitationSuffix),
            ]);
            shuts.push((Kind::Exit, Name::CitationSuffix));
            if !suffix {
                shuts.push((Kind::Exit, Name::Citation));
            }
        }
    }
    if let Head::Tail(_, true) | Head::Past(true) = part.head {
        // The first section goes on with the citation of the key: an
        // empty suffix is where the bracket opens, and one that text
        // after this goes on with where it does.
        shape = Shape {
            part: None,
            open: true,
            key: true,
        };
        let shut = closes || all.len() > 1;
        let bounds = match all[0].content {
            None if shut => Some((part.from, part.from)),
            other => other,
        };
        if let Some((start, end)) = bounds {
            add(start, &[(Kind::Enter, Name::CitationSuffix)]);
            shape.part = Some(Name::CitationSuffix);
            if shut {
                add(
                    end,
                    &[
                        (Kind::Exit, Name::CitationSuffix),
                        (Kind::Exit, Name::Citation),
                    ],
                );
                shape = Shape::default();
            }
        }
        rest = &all[1..];
    }
    for (at, section) in rest.iter().enumerate() {
        let shut = closes || at + 1 < rest.len();
        let Some((start, end)) = section.content else {
            // A section with nothing in it so far, which text after this
            // one goes on with, has its citation where the text ends.
            shape = Shape::default();
            continue;
        };
        add(start, &[(Kind::Enter, Name::Citation)]);
        shape = Shape {
            part: None,
            open: true,
            key: section.key.is_some(),
        };
        let before = match section.key {
            Some(_) => section.before,
            None => Some(end),
        };
        if let Some(before) = before {
            add(start, &[(Kind::Enter, Name::CitationPrefix)]);
            if section.key.is_some() || shut {
                add(before, &[(Kind::Exit, Name::CitationPrefix)]);
            } else {
                shape.part = Some(Name::CitationPrefix);
            }
        }
        if let Some(after) = section.after {
            add(after, &[(Kind::Enter, Name::CitationSuffix)]);
            if shut {
                add(end, &[(Kind::Exit, Name::CitationSuffix)]);
            } else {
                shape.part = Some(Name::CitationSuffix);
            }
        }
        if shut {
            add(end, &[(Kind::Exit, Name::Citation)]);
            shape.open = false;
        }
    }
    let mut tail: Vec<Event> = Vec::new();
    match part.foot {
        Foot::Close(end) => add(whole(end + 1), &[(Kind::Exit, Name::Cite)]),
        Foot::After => {
            // The citation of the last section, with a key or none, and
            // the cite end where the text does.
            let point = events[events.len() - 1].point.clone();
            let event = |kind: Kind, name: Name| Event {
                kind,
                name,
                point: point.clone(),
                link: None,
            };
            if !shape.open {
                tail.push(event(Kind::Enter, Name::Citation));
                shape.key = false;
            }
            // The part that the text after goes on in: the suffix of a
            // citation that has its key.
            let name = shape.part.unwrap_or_else(|| {
                let name = if shape.key {
                    Name::CitationSuffix
                } else {
                    Name::CitationPrefix
                };
                tail.push(event(Kind::Enter, name));
                name
            });
            tail.extend(
                [name, Name::Citation, Name::Cite]
                    .into_iter()
                    .map(|name| event(Kind::Exit, name)),
            );
        }
    }
    // The pairs the part holds directly, as in `held`: an insert enters
    // where only those do, as the others are in them. So does one where
    // a start that text after this one closes enters its node.
    let low = pairs.partition_point(|pair| pair.end.1 < part.from.event);
    let mut top = pairs.partition_point(|pair| pair.end.1 < part.to);
    let mut nested: Vec<usize> = Vec::new();
    while top > low {
        let pair = &pairs[top - 1];
        if pair.outer.is_some() {
            top -= 1;
            continue;
        }
        nested.push(match pair.kind {
            // The tail of a key in text before this one enters where
            // the text does.
            LabelKind::Tail { author, .. } => author.unwrap_or(0),
            _ => pair.start.0,
        });
        top = low + pairs[low..top - 1].partition_point(|inner| inner.end.1 <= pair.start.1);
    }
    nested.extend(starts.iter().filter(|start| **start >= part.from.event));
    nested.sort_unstable();
    let point = tokenizer.events[0].point.clone();
    let entered = lead.len();
    let lead: Vec<Event> = lead
        .into_iter()
        .chain(shuts)
        .map(|(kind, name)| Event {
            kind,
            name,
            point: point.clone(),
            link: None,
        })
        .collect();
    if !lead.is_empty() {
        tokenizer.halves.0 += entered;
        tokenizer.map.add_before(0, 0, lead);
    }
    place(tokenizer, &inserts, &nested);
    if !tail.is_empty() {
        let exits = tail.iter().filter(|event| event.kind == Kind::Exit);
        tokenizer.halves.1 += exits.count();
        let end = tokenizer.events.len();
        tokenizer.map.add(end, 0, tail);
    }
}

/// Place `inserts`: between events, or cutting a data event in two.
/// The brackets that enter at `nested`, in order, are inside, and were
/// inserted before: what enters where one of them does goes around it.
fn place(tokenizer: &mut Tokenizer, inserts: &[(Cursor, Vec<Event>)], nested: &[usize]) {
    let mut index = 0;
    while index < inserts.len() {
        let (cursor, _) = &inserts[index];
        if cursor.byte.is_none() {
            let (cursor, list) = inserts[index].clone();
            if nested.binary_search(&cursor.event).is_ok() {
                tokenizer.map.add_before(cursor.event, 0, list);
            } else {
                tokenizer.map.add(cursor.event, 0, list);
            }
            index += 1;
            continue;
        }
        // All the cuts of one data event.
        let data = cursor.event;
        let enter = tokenizer.events[data].clone();
        let exit = tokenizer.events[data + 1].clone();
        let mut list = Vec::new();
        let mut from: Point = enter.point.clone();
        while index < inserts.len()
            && inserts[index].0.event == data
            && inserts[index].0.byte.is_some()
        {
            let (cursor, events) = inserts[index].clone();
            let point = advance(
                tokenizer.parse_state.bytes,
                &enter.point,
                cursor.byte.expect("expected a byte"),
            );
            list.push(Event {
                kind: Kind::Enter,
                name: enter.name,
                point: from,
                link: None,
            });
            list.push(Event {
                kind: Kind::Exit,
                name: enter.name,
                point: point.clone(),
                link: None,
            });
            list.extend(events);
            from = point;
            index += 1;
        }
        list.push(Event {
            kind: Kind::Enter,
            name: enter.name,
            point: from,
            link: None,
        });
        list.push(exit);
        tokenizer.map.add(data, 2, list);
    }
}

/// Steps of this construct.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Start,
    At,
    MarkerAfter,
    Bare,
    Rest { left: usize },
    Joiner,
    JoinerAfter,
    Braced { depth: usize },
    Byte { depth: usize },
    Tag(Span),
    Opaque(Span),
    End,
}

/// An opaque span in a braced key: the depth of braces around it, the events
/// before it, and its first byte.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Span {
    depth: usize,
    mark: usize,
    from: usize,
}

impl From<Step> for StateName {
    fn from(step: Step) -> StateName {
        StateName::Citation(step)
    }
}

/// Run a step.
pub fn step(tokenizer: &mut Tokenizer, step: Step) -> State {
    match step {
        Step::Start => start(tokenizer),
        Step::At => at(tokenizer),
        Step::MarkerAfter => marker_after(tokenizer),
        Step::Bare => bare(tokenizer),
        Step::Rest { left } => rest(tokenizer, left),
        Step::Joiner => joiner(tokenizer),
        Step::JoinerAfter => joiner_after(tokenizer),
        Step::Braced { depth } => braced(tokenizer, depth),
        Step::Byte { depth } => byte(tokenizer, depth),
        Step::Tag(span) => tag(tokenizer, span),
        Step::Opaque(span) => opaque(tokenizer, span),
        Step::End => end(tokenizer),
    }
}
