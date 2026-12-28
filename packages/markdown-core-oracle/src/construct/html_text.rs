//! HTML (text) occurs in the [text][] content type.
//!
//! ## Grammar
//!
//! HTML (text) forms with the following BNF
//! (<small>see [construct][crate::construct] for character groups</small>):
//!
//! ```bnf
//! html_text ::= comment | instruction | declaration | cdata | tag_close | tag_open
//!
//! ; Restriction: the text is not allowed to start with `>`, `->`, or to contain `--`.
//! comment ::= '<!--' *byte '-->'
//! instruction ::= '<?' *byte '?>'
//! declaration ::= '<!' ascii_alphabetic *byte '>'
//! ; Restriction: the text is not allowed to contain `]]`.
//! cdata ::= '<![CDATA[' *byte ']]>'
//! tag_close ::= '</' tag_name [space_or_tab_eol] '>'
//! opening_tag ::= '<' tag_name *(space_or_tab_eol attribute) [[space_or_tab_eol] '/'] [space_or_tab_eol] '>'
//!
//! tag_name ::= ascii_alphabetic *( '-' | ascii_alphanumeric )
//! attribute ::= attribute_name [[space_or_tab_eol] '=' [space_or_tab_eol] attribute_value]
//! attribute_name ::= (':' | '_' | ascii_alphabetic) *('-' | '.' | ':' | '_' | ascii_alphanumeric)
//! attribute_value ::= '"' *(byte - '"') '"' | "'" *(byte - "'")  "'" | 1*(text - '"' - "'" - '/' - '<' - '=' - '>' - '`')
//! ```
//!
//! The grammar for HTML in markdown does not follow the rules of parsing
//! HTML according to the [*§ 13.2 Parsing HTML documents* in the HTML
//! spec][html_parsing].
//! See the related flow construct [HTML (flow)][html_flow] for more info.
//!
//! Because the **tag open** and **tag close** productions in the grammar form
//! with just tags instead of complete elements, it is possible to interleave
//! (a word for switching between languages) markdown and HTML together.
//! For example:
//!
//! ```markdown
//! This is equivalent to <code>*emphasised* code</code>.
//! ```
//!
//! ## Tokens
//!
//! * [`HtmlText`][Name::HtmlText]
//! * [`HtmlTextData`][Name::HtmlTextData]
//!
//! ## References
//!
//! * [`html-text.js` in `micromark`](https://github.com/micromark/micromark/blob/main/packages/micromark-core-commonmark/dev/lib/html-text.js)
//! * [*§ 6.6 Raw HTML* in `CommonMark`](https://spec.commonmark.org/0.31/#raw-html)
//!
//! [text]: crate::construct::text
//! [html_flow]: crate::construct::html_flow
//! [html_parsing]: https://html.spec.whatwg.org/multipage/parsing.html#parsing

use crate::choice::Starts;
use crate::construct::parts::space_or_tab::space_or_tab;
use crate::event::{Event, Kind, Name, Point};
use crate::state::{Name as StateName, State};
use crate::tokenizer::{LexMode, SpanEnds, Tokenizer};
use crate::util::constant::HTML_CDATA_PREFIX;

/// The size of the `<!--` of a comment.
const HTML_COMMENT_OPEN_SIZE: usize = 4;

/// The size of the `-->` of a comment.
const HTML_COMMENT_CLOSE_SIZE: usize = 3;

/// Bytes this construct can start at.
pub const STARTS: Starts = Starts::Bytes(b"<");

/// Start of HTML (text).
///
/// ```markdown
/// > | a <b> c
///       ^
/// ```
fn start(tokenizer: &mut Tokenizer) -> State {
    if Some(b'<') == tokenizer.current {
        tokenizer.enter(Name::HtmlText);
        tokenizer.enter(Name::HtmlTextData);
        tokenizer.consume();
        tokenizer.opened();
        State::Next(StateName::HtmlText(Step::Open))
    } else {
        State::Nok
    }
}

/// After `<`, at tag name or other stuff.
///
/// ```markdown
/// > | a <b> c
///        ^
/// > | a <!doctype> c
///        ^
/// > | a <!--b--> c
///        ^
/// ```
fn open(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b'!') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::DeclarationOpen))
        }
        Some(b'/') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::TagCloseStart))
        }
        Some(b'?') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::Instruction))
        }
        // ASCII alphabetical.
        Some(b'A'..=b'Z' | b'a'..=b'z') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::TagOpen))
        }
        _ => tokenizer.stop(),
    }
}

/// After `<!`, at declaration, comment, or CDATA.
///
/// ```markdown
/// > | a <!doctype> c
///         ^
/// > | a <!--b--> c
///         ^
/// > | a <![CDATA[>&<]]> c
///         ^
/// ```
fn declaration_open(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b'-') => {
            tokenizer.consume();
            // What is written of the opener of a comment is of it: when
            // no comment forms, it is a marker that is text.
            tokenizer.opened();
            State::Next(StateName::HtmlText(Step::CommentOpenInside))
        }
        // ASCII alphabetical.
        Some(b'A'..=b'Z' | b'a'..=b'z') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::Declaration))
        }
        Some(b'[') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::CdataOpenInside { size: 0 }))
        }
        _ => tokenizer.stop(),
    }
}

/// In a comment, after `<!-`, at another `-`.
///
/// ```markdown
/// > | a <!--b--> c
///          ^
/// ```
fn comment_open_inside(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b'-') => {
            tokenizer.consume();
            // The opener of a comment is all of `<!--`.
            tokenizer.opened();
            State::Next(StateName::HtmlText(Step::CommentEnd))
        }
        _ => tokenizer.stop(),
    }
}

/// In comment.
///
/// ```markdown
/// > | a <!--b--> c
///           ^
/// ```
fn comment(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        None => stopped(tokenizer, LexMode::HtmlComment),
        Some(b'\n') => {
            tokenizer.attempt(State::Next(StateName::HtmlText(Step::Comment)), State::Nok);
            State::Redo(StateName::HtmlText(Step::LineEndingBefore))
        }
        Some(b'-') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::CommentClose))
        }
        _ => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::Comment))
        }
    }
}

/// In comment, after `-`.
///
/// ```markdown
/// > | a <!--b--> c
///             ^
/// ```
fn comment_close(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b'-') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::CommentEnd))
        }
        _ => State::Redo(StateName::HtmlText(Step::Comment)),
    }
}
/// In comment, after `-`.
///
/// ```markdown
/// > | a <!--b--> c
///             ^
/// ```
fn comment_end(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b'>') => State::Redo(StateName::HtmlText(Step::End)),
        Some(b'-') => State::Redo(StateName::HtmlText(Step::CommentClose)),
        _ => State::Redo(StateName::HtmlText(Step::Comment)),
    }
}

/// After `<![`, in CDATA, expecting `CDATA[`.
///
/// ```markdown
/// > | a <![CDATA[>&<]]> b
///          ^^^^^^
/// ```
fn cdata_open_inside(tokenizer: &mut Tokenizer, size: usize) -> State {
    if tokenizer.current == Some(HTML_CDATA_PREFIX[size]) {
        tokenizer.consume();

        if size + 1 == HTML_CDATA_PREFIX.len() {
            State::Next(StateName::HtmlText(Step::Cdata))
        } else {
            State::Next(StateName::HtmlText(Step::CdataOpenInside {
                size: size + 1,
            }))
        }
    } else {
        tokenizer.stop()
    }
}

/// In CDATA.
///
/// ```markdown
/// > | a <![CDATA[>&<]]> b
///                ^^^
/// ```
fn cdata(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        None => stopped(tokenizer, LexMode::Cdata),
        Some(b'\n') => {
            tokenizer.attempt(State::Next(StateName::HtmlText(Step::Cdata)), State::Nok);
            State::Redo(StateName::HtmlText(Step::LineEndingBefore))
        }
        Some(b']') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::CdataClose))
        }
        _ => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::Cdata))
        }
    }
}

/// In CDATA, after `]`, at another `]`.
///
/// ```markdown
/// > | a <![CDATA[>&<]]> b
///                    ^
/// ```
fn cdata_close(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b']') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::CdataEnd))
        }
        _ => State::Redo(StateName::HtmlText(Step::Cdata)),
    }
}

/// In CDATA, after `]]`, at `>`.
///
/// ```markdown
/// > | a <![CDATA[>&<]]> b
///                     ^
/// ```
fn cdata_end(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b'>') => State::Redo(StateName::HtmlText(Step::End)),
        Some(b']') => State::Redo(StateName::HtmlText(Step::CdataClose)),
        _ => State::Redo(StateName::HtmlText(Step::Cdata)),
    }
}

/// In declaration.
///
/// ```markdown
/// > | a <!b> c
///          ^
/// ```
fn declaration(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        None | Some(b'>') => State::Redo(StateName::HtmlText(Step::End)),
        Some(b'\n') => {
            tokenizer.attempt(
                State::Next(StateName::HtmlText(Step::Declaration)),
                State::Nok,
            );
            State::Redo(StateName::HtmlText(Step::LineEndingBefore))
        }
        _ => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::Declaration))
        }
    }
}

/// In instruction.
///
/// ```markdown
/// > | a <?b?> c
///         ^
/// ```
fn instruction(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        None => stopped(tokenizer, LexMode::Instruction),
        Some(b'\n') => {
            tokenizer.attempt(
                State::Next(StateName::HtmlText(Step::Instruction)),
                State::Nok,
            );
            State::Redo(StateName::HtmlText(Step::LineEndingBefore))
        }
        Some(b'?') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::InstructionClose))
        }
        _ => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::Instruction))
        }
    }
}

/// In instruction, after `?`, at `>`.
///
/// ```markdown
/// > | a <?b?> c
///           ^
/// ```
fn instruction_close(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b'>') => State::Redo(StateName::HtmlText(Step::End)),
        _ => State::Redo(StateName::HtmlText(Step::Instruction)),
    }
}

/// After `</`, in closing tag, at tag name.
///
/// ```markdown
/// > | a </b> c
///         ^
/// ```
fn tag_close_start(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        // ASCII alphabetical.
        Some(b'A'..=b'Z' | b'a'..=b'z') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::TagClose))
        }
        _ => tokenizer.stop(),
    }
}

/// After `</x`, in a tag name.
///
/// ```markdown
/// > | a </b> c
///          ^
/// ```
fn tag_close(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        // ASCII alphanumerical and `-`.
        Some(b'-' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::TagClose))
        }
        _ => State::Redo(StateName::HtmlText(Step::TagCloseBetween)),
    }
}

/// In closing tag, after tag name.
///
/// ```markdown
/// > | a </b> c
///          ^
/// ```
fn tag_close_between(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b'\n') => {
            tokenizer.attempt(
                State::Next(StateName::HtmlText(Step::TagCloseBetween)),
                State::Nok,
            );
            State::Redo(StateName::HtmlText(Step::LineEndingBefore))
        }
        Some(b'\t' | b' ') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::TagCloseBetween))
        }
        _ => State::Redo(StateName::HtmlText(Step::End)),
    }
}

/// After `<x`, in opening tag name.
///
/// ```markdown
/// > | a <b> c
///         ^
/// ```
fn tag_open(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        // ASCII alphanumerical and `-`.
        Some(b'-' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::TagOpen))
        }
        Some(b'\t' | b'\n' | b' ' | b'/' | b'>') => {
            State::Redo(StateName::HtmlText(Step::TagOpenBetween))
        }
        _ => tokenizer.stop(),
    }
}

/// In opening tag, after tag name.
///
/// ```markdown
/// > | a <b> c
///         ^
/// ```
fn tag_open_between(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b'\n') => {
            tokenizer.attempt(
                State::Next(StateName::HtmlText(Step::TagOpenBetween)),
                State::Nok,
            );
            State::Redo(StateName::HtmlText(Step::LineEndingBefore))
        }
        Some(b'\t' | b' ') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::TagOpenBetween))
        }
        Some(b'/') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::End))
        }
        // ASCII alphabetical and `:` and `_`.
        Some(b':' | b'A'..=b'Z' | b'_' | b'a'..=b'z') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::TagOpenAttributeName))
        }
        _ => State::Redo(StateName::HtmlText(Step::End)),
    }
}

/// In attribute name.
///
/// ```markdown
/// > | a <b c> d
///          ^
/// ```
fn tag_open_attribute_name(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        // ASCII alphabetical and `-`, `.`, `:`, and `_`.
        Some(b'-' | b'.' | b'0'..=b'9' | b':' | b'A'..=b'Z' | b'_' | b'a'..=b'z') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::TagOpenAttributeName))
        }
        _ => State::Redo(StateName::HtmlText(Step::TagOpenAttributeNameAfter)),
    }
}

/// After attribute name, before initializer, the end of the tag, or
/// whitespace.
///
/// ```markdown
/// > | a <b c> d
///           ^
/// ```
fn tag_open_attribute_name_after(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b'\n') => {
            tokenizer.attempt(
                State::Next(StateName::HtmlText(Step::TagOpenAttributeNameAfter)),
                State::Nok,
            );
            State::Redo(StateName::HtmlText(Step::LineEndingBefore))
        }
        Some(b'\t' | b' ') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::TagOpenAttributeNameAfter))
        }
        Some(b'=') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::TagOpenAttributeValueBefore))
        }
        _ => State::Redo(StateName::HtmlText(Step::TagOpenBetween)),
    }
}

/// Before unquoted, double quoted, or single quoted attribute value, allowing
/// whitespace.
///
/// ```markdown
/// > | a <b c=d> e
///            ^
/// ```
fn tag_open_attribute_value_before(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        None | Some(b'<' | b'=' | b'>' | b'`') => tokenizer.stop(),
        Some(b'\n') => {
            tokenizer.attempt(
                State::Next(StateName::HtmlText(Step::TagOpenAttributeValueBefore)),
                State::Nok,
            );
            State::Redo(StateName::HtmlText(Step::LineEndingBefore))
        }
        Some(b'\t' | b' ') => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::TagOpenAttributeValueBefore))
        }
        Some(b'"' | b'\'') => {
            let marker = tokenizer.current.unwrap();
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::TagOpenAttributeValueQuoted {
                marker,
            }))
        }
        Some(_) => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::TagOpenAttributeValueUnquoted))
        }
    }
}

/// In double or single quoted attribute value.
///
/// ```markdown
/// > | a <b c="d"> e
///             ^
/// ```
fn tag_open_attribute_value_quoted(tokenizer: &mut Tokenizer, marker: u8) -> State {
    if tokenizer.current == Some(marker) {
        tokenizer.consume();
        State::Next(StateName::HtmlText(Step::TagOpenAttributeValueQuotedAfter))
    } else {
        match tokenizer.current {
            None => tokenizer.stop(),
            Some(b'\n') => {
                tokenizer.attempt(
                    State::Next(StateName::HtmlText(Step::TagOpenAttributeValueQuoted {
                        marker,
                    })),
                    State::Nok,
                );
                State::Redo(StateName::HtmlText(Step::LineEndingBefore))
            }
            _ => {
                tokenizer.consume();
                State::Next(StateName::HtmlText(Step::TagOpenAttributeValueQuoted {
                    marker,
                }))
            }
        }
    }
}

/// In unquoted attribute value.
///
/// ```markdown
/// > | a <b c=d> e
///            ^
/// ```
fn tag_open_attribute_value_unquoted(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        None | Some(b'"' | b'\'' | b'<' | b'=' | b'`') => tokenizer.stop(),
        // `/` may be in an unquoted value (CommonMark 6.6).
        Some(b'\t' | b'\n' | b' ' | b'>') => State::Redo(StateName::HtmlText(Step::TagOpenBetween)),
        Some(_) => {
            tokenizer.consume();
            State::Next(StateName::HtmlText(Step::TagOpenAttributeValueUnquoted))
        }
    }
}

/// After double or single quoted attribute value, before whitespace or the end
/// of the tag.
///
/// ```markdown
/// > | a <b c="d"> e
///               ^
/// ```
fn tag_open_attribute_value_quoted_after(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b'\t' | b'\n' | b' ' | b'/' | b'>') => {
            State::Redo(StateName::HtmlText(Step::TagOpenBetween))
        }
        _ => tokenizer.stop(),
    }
}

/// In certain circumstances of a tag where only an `>` is allowed.
///
/// ```markdown
/// > | a <b c="d"> e
///               ^
/// ```
fn end(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b'>') => {
            tokenizer.consume();
            tokenizer.exit(Name::HtmlTextData);
            sequences(tokenizer, true);
            tokenizer.exit(Name::HtmlText);
            State::Ok
        }
        _ => tokenizer.stop(),
    }
}

/// The text ended in HTML that its closer alone ends, which is read in
/// `mode`: it goes on in the text after, or waits for its closer.
fn stopped(tokenizer: &mut Tokenizer, mode: LexMode) -> State {
    if !tokenizer.share(Name::HtmlText, mode) {
        return tokenizer.exhaust_in(match mode {
            LexMode::HtmlComment => SpanEnds::CLOSE_COMMENT,
            LexMode::Cdata => SpanEnds::CLOSE_CDATA,
            _ => SpanEnds::CLOSE_INSTRUCTION,
        });
    }
    // Data that the end of the text stopped before its first byte is none.
    let bare = tokenizer.events.last().is_some_and(|event| {
        event.kind == Kind::Enter && event.point.index == tokenizer.point.index
    });
    if bare {
        tokenizer.events.pop();
        tokenizer.stack.pop();
    } else {
        tokenizer.exit(Name::HtmlTextData);
    }
    sequences(tokenizer, false);
    tokenizer.exit(Name::HtmlText);
    State::Ok
}

/// At the start of text that HTML from the text before goes on in, which
/// is read in `mode`.
///
/// ```markdown
/// > | b--> c
///     ^
/// ```
fn resume(tokenizer: &mut Tokenizer, mode: LexMode) -> State {
    let step = match mode {
        LexMode::HtmlComment => Step::Comment,
        LexMode::Cdata => Step::Cdata,
        _ => Step::Instruction,
    };
    tokenizer.shares.0 = Some(tokenizer.point.index);
    tokenizer.enter(Name::HtmlText);
    tokenizer.attempt(State::Next(StateName::HtmlText(step)), State::Nok);
    // Text that was cut in a line goes on in that line.
    if tokenizer.seams.0 {
        State::Redo(StateName::HtmlText(Step::LineEndingAfterPrefix))
    } else {
        State::Redo(StateName::HtmlText(Step::LineEndingAfter))
    }
}

/// The `<!--` and the `-->` (the `>` or `->` of an empty one) of the HTML
/// that is open, when it is a comment, are its sequences, and what is
/// between them its data, in each dialect: where comments are no feature
/// the node is HTML that holds them, and they are what was typed to open
/// and close it all the same. `ended` tells that its closer is right
/// before here: else it goes on in the text after. One that goes on from
/// the text before has no opener here.
fn sequences(tokenizer: &mut Tokenizer, ended: bool) {
    let bytes = tokenizer.parse_state.bytes;
    let mut first = tokenizer.events.len();
    while tokenizer.events[first - 1].name != Name::HtmlText {
        first -= 1;
    }
    let start = tokenizer.events[first - 1].point.index;
    let end = tokenizer.point.index;
    let lead = tokenizer.shares.0 == Some(start);
    let opens = !lead && bytes[start..end].starts_with(b"<!--");
    if !(opens || lead && tokenizer.lex.0 == LexMode::HtmlComment) {
        return;
    }
    let open = if opens {
        start + HTML_COMMENT_OPEN_SIZE
    } else {
        start
    };
    let close = if ended {
        open.max(end - HTML_COMMENT_CLOSE_SIZE)
    } else {
        end
    };
    let part = |name: Name, from: &Point, to: &Point| {
        [
            Event {
                kind: Kind::Enter,
                name,
                point: from.clone(),
                link: None,
            },
            Event {
                kind: Kind::Exit,
                name,
                point: to.clone(),
                link: None,
            },
        ]
    };
    let mut events = Vec::with_capacity(tokenizer.events.len() - first + 4);
    for pair in tokenizer.events[first..].chunks_exact(2) {
        let (enter, exit) = (&pair[0].point, &pair[1].point);
        if pair[0].name != Name::HtmlTextData {
            events.extend(pair.iter().cloned());
            continue;
        }
        // The opener is at the start of the first data, and the closer at
        // the end of the last.
        let from = enter.index.max(open).min(exit.index);
        let to = exit.index.min(close).max(from);
        let shift = |point: &Point, index: usize| {
            if point.index < index {
                point.shift_to(bytes, index)
            } else {
                point.clone()
            }
        };
        let opened = shift(enter, from);
        let closes = if to < exit.index {
            shift(&opened, to)
        } else {
            exit.clone()
        };
        if enter.index < from {
            events.extend(part(Name::HtmlCommentSequence, enter, &opened));
        }
        if from < to {
            events.extend(part(Name::HtmlTextData, &opened, &closes));
        }
        if to < exit.index {
            events.extend(part(Name::HtmlCommentSequence, &closes, exit));
        }
    }
    tokenizer.events.truncate(first);
    tokenizer.events.extend(events);
}

/// At eol.
///
/// > 👉 **Note**: we can’t have blank lines in text, so no need to worry about
/// > empty tokens.
///
/// ```markdown
/// > | a <!--a
///            ^
///   | b-->
/// ```
fn line_ending_before(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b'\n') => {
            tokenizer.exit(Name::HtmlTextData);
            tokenizer.enter(Name::LineEnding);
            tokenizer.consume();
            tokenizer.exit(Name::LineEnding);
            State::Next(StateName::HtmlText(Step::LineEndingAfter))
        }
        _ => unreachable!("expected eol"),
    }
}

/// After eol, at optional whitespace.
///
/// > 👉 **Note**: we can’t have blank lines in text, so no need to worry about
/// > empty tokens.
///
/// ```markdown
///   | a <!--a
/// > | b-->
///     ^
/// ```
fn line_ending_after(tokenizer: &mut Tokenizer) -> State {
    if matches!(tokenizer.current, Some(b'\t' | b' ')) {
        tokenizer.attempt(
            State::Next(StateName::HtmlText(Step::LineEndingAfterPrefix)),
            State::Nok,
        );
        State::Redo(space_or_tab())
    } else {
        State::Redo(StateName::HtmlText(Step::LineEndingAfterPrefix))
    }
}

/// After eol, after optional whitespace.
///
/// > 👉 **Note**: we can’t have blank lines in text, so no need to worry about
/// > empty tokens.
///
/// ```markdown
///   | a <!--a
/// > | b-->
///     ^
/// ```
fn line_ending_after_prefix(tokenizer: &mut Tokenizer) -> State {
    tokenizer.enter(Name::HtmlTextData);
    State::Ok
}

/// Steps of this construct.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Start,
    Resume { mode: LexMode },
    Open,
    DeclarationOpen,
    TagCloseStart,
    TagClose,
    TagCloseBetween,
    TagOpen,
    TagOpenBetween,
    TagOpenAttributeName,
    TagOpenAttributeNameAfter,
    TagOpenAttributeValueBefore,
    TagOpenAttributeValueQuoted { marker: u8 },
    TagOpenAttributeValueQuotedAfter,
    TagOpenAttributeValueUnquoted,
    Cdata,
    CdataOpenInside { size: usize },
    CdataClose,
    CdataEnd,
    CommentOpenInside,
    Comment,
    CommentClose,
    CommentEnd,
    Declaration,
    End,
    Instruction,
    InstructionClose,
    LineEndingBefore,
    LineEndingAfter,
    LineEndingAfterPrefix,
}

impl From<Step> for StateName {
    fn from(step: Step) -> StateName {
        StateName::HtmlText(step)
    }
}

/// Run a step.
pub fn step(tokenizer: &mut Tokenizer, step: Step) -> State {
    match step {
        Step::Start => start(tokenizer),
        Step::Resume { mode } => resume(tokenizer, mode),
        Step::Open => open(tokenizer),
        Step::DeclarationOpen => declaration_open(tokenizer),
        Step::TagCloseStart => tag_close_start(tokenizer),
        Step::TagClose => tag_close(tokenizer),
        Step::TagCloseBetween => tag_close_between(tokenizer),
        Step::TagOpen => tag_open(tokenizer),
        Step::TagOpenBetween => tag_open_between(tokenizer),
        Step::TagOpenAttributeName => tag_open_attribute_name(tokenizer),
        Step::TagOpenAttributeNameAfter => tag_open_attribute_name_after(tokenizer),
        Step::TagOpenAttributeValueBefore => tag_open_attribute_value_before(tokenizer),
        Step::TagOpenAttributeValueQuoted { marker } => {
            tag_open_attribute_value_quoted(tokenizer, marker)
        }
        Step::TagOpenAttributeValueQuotedAfter => tag_open_attribute_value_quoted_after(tokenizer),
        Step::TagOpenAttributeValueUnquoted => tag_open_attribute_value_unquoted(tokenizer),
        Step::Cdata => cdata(tokenizer),
        Step::CdataOpenInside { size } => cdata_open_inside(tokenizer, size),
        Step::CdataClose => cdata_close(tokenizer),
        Step::CdataEnd => cdata_end(tokenizer),
        Step::CommentOpenInside => comment_open_inside(tokenizer),
        Step::Comment => comment(tokenizer),
        Step::CommentClose => comment_close(tokenizer),
        Step::CommentEnd => comment_end(tokenizer),
        Step::Declaration => declaration(tokenizer),
        Step::End => end(tokenizer),
        Step::Instruction => instruction(tokenizer),
        Step::InstructionClose => instruction_close(tokenizer),
        Step::LineEndingBefore => line_ending_before(tokenizer),
        Step::LineEndingAfter => line_ending_after(tokenizer),
        Step::LineEndingAfterPrefix => line_ending_after_prefix(tokenizer),
    }
}
