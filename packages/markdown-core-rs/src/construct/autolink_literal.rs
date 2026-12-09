//! GFM: autolink literal occurs in the [text][] content type.
//!
//! ## Grammar
//!
//! Autolink literals form with the following BNF
//! (<small>see [construct][crate::construct] for character groups</small>):
//!
//! ```bnf
//! gfm_autolink_literal ::= gfm_protocol_autolink | gfm_www_autolink | gfm_email_autolink
//!
//! ; Restriction: the code before must be `www_autolink_before`, or the
//! ; literal starts an inline note.
//! www_autolink ::= 3('w' | 'W') '.' domain extent
//! www_autolink_before ::= eof | eol | space_or_tab | '(' | '*' | '_' | '~'
//!
//! ; Restriction: the code before must be `http_autolink_before`.
//! http_autolink ::= (('h' | 'H') 2('t' | 'T') ('p' | 'P') ['s' | 'S'] | ('f' | 'F') ('t' | 'T') ('p' | 'P')) ':' 2'/' host_char domain extent
//! http_autolink_before ::= byte - ascii_alpha
//!
//! ; Restriction: the code before must be `email_autolink_before`.
//! ; Restriction: `ascii_digit` may not occur in the last label part of the label.
//! email_autolink ::= 1*('+' | '-' | '.' | '_' | ascii_alphanumeric) '@' 1*(1*label_segment label_dot_cont) 1*label_segment
//! email_autolink_before ::= byte - ascii_alpha
//!
//! ; Restriction: as much as matches; `_` may not occur in the last two
//! ; segments; a www domain holds a `.` (its prefix's counts).
//! domain ::= *(host_char | '-' | '_' | '.' | '\\' byte)
//! host_char ::= byte - eof - eol - space_or_tab - unicode_punctuation
//! ; Restriction: as much as matches; in an inline note, `]` ends it.
//! extent ::= *('\\' (ascii_punctuation - '<') | byte - eof - eol - space_or_tab - '<')
//!
//! ; Then, from the end of the extent back, as cmark-gfm's `autolink_delim`:
//! ; `?`, `!`, `.`, `,`, `:`, `*`, `_`, `~`, `'` and `"` go; `;` goes, with
//! ; the `&` and letters of a character reference before it; and `)` goes
//! ; while the literal holds more `)` than `(`.
//!
//! label_segment ::= label_dash_underscore_cont | ascii_alpha | ascii_digit
//! ; Restriction: if followed by `punct`, the whole email autolink is invalid.
//! label_dash_underscore_cont ::= '-' | '_'
//! ; Restriction: must not be followed by `punct`.
//! label_dot_cont ::= '.'
//! ```
//!
//! The grammar for GFM autolink literal is very relaxed: basically anything
//! except for whitespace is allowed after a prefix.
//! To use whitespace characters and otherwise impossible characters, in URLs,
//! you can use percent encoding:
//!
//! ```markdown
//! https://example.com/alpha%20bravo
//! ```
//!
//! Yields:
//!
//! ```html
//! <p><a href="https://example.com/alpha%20bravo">https://example.com/alpha%20bravo</a></p>
//! ```
//!
//! There are several cases where incorrect encoding of URLs would, in other
//! languages, result in a parse error.
//! In markdown, there are no errors, and URLs are normalized.
//! In addition, many characters are percent encoded
//! (`sanitize_uri` of markdown-rs).
//! For example:
//!
//! ```markdown
//! www.a👍b%
//! ```
//!
//! Yields:
//!
//! ```html
//! <p><a href="http://www.a%F0%9F%91%8Db%25">www.a👍b%</a></p>
//! ```
//!
//! There is a big difference between how www and protocol literals work
//! compared to how email literals work.
//! The first two are done when parsing, and work like anything else in
//! markdown.
//! But email literals are handled afterwards: when everything is parsed, we
//! look back at the events to figure out if there were email addresses.
//! This particularly affects how they interleave with character escapes and
//! character references.
//!
//! ## HTML
//!
//! GFM autolink literals relate to the `<a>` element in HTML.
//! See [*§ 4.5.1 The `a` element*][html_a] in the HTML spec for more info.
//! When an email autolink is used, the string `mailto:` is prepended when
//! generating the `href` attribute of the hyperlink.
//! When a www autolink is used, the string `http:` is prepended.
//!
//! ## Recommendation
//!
//! It is recommended to use labels ([label start link][label_start_link],
//! [label end][label_end]), either with a resource or a definition
//! ([definition][]), instead of autolink literals, as those allow relative
//! URLs and descriptive text to explain the URL in prose.
//!
//! ## Bugs
//!
//! GitHub’s own algorithm to parse autolink literals contains three bugs.
//! A smaller bug is left unfixed in this project for consistency.
//! Two main bugs are not present in this project.
//! The issues relating to autolink literals are:
//!
//! * [GFM autolink extension (`www.`, `https?://` parts): links don’t work when after bracket](https://github.com/github/cmark-gfm/issues/278)\
//!   fixed here ✅
//! * [GFM autolink extension (`www.` part): uppercase does not match on issues/PRs/comments](https://github.com/github/cmark-gfm/issues/280)\
//!   fixed here ✅
//! * [GFM autolink extension (`www.` part): the word `www` matches](https://github.com/github/cmark-gfm/issues/279)\
//!   present here for consistency
//!
//! ## Tokens
//!
//! * [`AutolinkLiteralEmail`][Name::AutolinkLiteralEmail]
//! * [`AutolinkLiteralMailto`][Name::AutolinkLiteralMailto]
//! * [`AutolinkLiteralProtocol`][Name::AutolinkLiteralProtocol]
//! * [`AutolinkLiteralWww`][Name::AutolinkLiteralWww]
//! * [`AutolinkLiteralXmpp`][Name::AutolinkLiteralXmpp]
//!
//! ## References
//!
//! * [`micromark-extension-gfm-autolink-literal`](https://github.com/micromark/micromark-extension-gfm-autolink-literal)
//! * [*§ 6.9 Autolinks (extension)* in `GFM`](https://github.github.com/gfm/#autolinks-extension-)
//!
//! > 👉 **Note**: `mailto:` and `xmpp:` protocols before email autolinks were
//! > added in `cmark-gfm@0.29.0.gfm.5` and are as of yet undocumented.
//!
//! [text]: crate::construct::text
//! [definition]: crate::construct::definition
//! [attention]: crate::construct::attention
//! [label_start_link]: crate::construct::label_start_link
//! [label_end]: crate::construct::label_end
//! [html_a]: https://html.spec.whatwg.org/multipage/text-level-semantics.html#the-a-element

use crate::choice::Starts;
use crate::event::{Event, Inline, Kind, Name, Role};
use crate::state::{Name as StateName, State};
use crate::tokenizer::{SpanEnds, Tokenizer};
use crate::util::{
    char::after_index,
    character_reference::decode_at,
    classes::{classes, PUNCTUATION},
    slice::Slice,
};

/// Bytes the protocol kind (`https://a.b`) can start at.
pub const PROTOCOL: Starts = Starts::Bytes(b"FHfh");

/// Bytes the `www.` kind (`www.a.b`) can start at.
pub const WWW: Starts = Starts::Bytes(b"Ww");

/// Bytes an address claims (`mailto:a@b.c`, `x:a@b.c`): its colon.
pub const ADDRESS: Starts = Starts::Bytes(b":");

/// At a colon an email address follows, which owns it as text: a directive
/// name there is the address's.
///
/// The colon is data, and the address is linked with the text around it
/// when text resolves, as cmark-gfm links it.
///
/// ```markdown
/// > | mailto:a@b.c
///           ^
/// ```
fn address_start(tokenizer: &mut Tokenizer) -> State {
    if tokenizer.current != Some(b':') {
        return State::Nok;
    }
    let (found, read) = address(tokenizer.parse_state.bytes, tokenizer.point.index + 1);
    // What is read of the address tells whether it is one: where the text
    // is cut there, it reads on.
    tokenizer.reads_to(read);
    if found {
        tokenizer.enter(Name::Data);
        tokenizer.consume();
        tokenizer.exit(Name::Data);
        State::Ok
    } else {
        State::Nok
    }
}

/// Whether an email address, as the colon claims it, starts at `start`: a
/// second `@` ends its domain (`:a@b.c@[]`), as it ends the one text links.
/// And where the bytes that tell it end.
fn address(bytes: &[u8], start: usize) -> (bool, usize) {
    let mut at = start;
    while at < bytes.len()
        && matches!(bytes[at], b'+' | b'-' | b'.' | b'0'..=b'9' | b'A'..=b'Z' | b'_' | b'a'..=b'z')
    {
        at += 1;
    }
    if at == start || bytes.get(at) != Some(&b'@') {
        return (false, at);
    }
    let (end, read) = domain(bytes, at + 1, false);
    (end.is_some(), read)
}

/// Whether a literal that could start here starts in an open label, where
/// it is none.
fn labelled(tokenizer: &mut Tokenizer) -> bool {
    let found = tokenizer.in_label();
    if found {
        turns(tokenizer);
    }
    found
}

/// A literal is one, or is none, as the label starts that are open tell:
/// where the text has none of its own open, those of the text before it
/// tell, so the literal is a loose end of the text.
/// The literal of `name` that formed starts where the text does, and the
/// text is cut in its line there: what is before the literal, which tells
/// whether it is one, is in the text before.
fn led(tokenizer: &mut Tokenizer, name: Name) {
    let start = tokenizer
        .events
        .iter()
        .rev()
        .find(|event| event.kind == Kind::Enter && event.name == name)
        .map(|event| event.point.index);
    if tokenizer.seams.0 && start == tokenizer.events.first().map(|event| event.point.index) {
        tokenizer.led = true;
    }
}

fn turns(tokenizer: &mut Tokenizer) {
    if tokenizer
        .labels
        .starts
        .iter()
        .all(|start| start.outer.is_some())
    {
        tokenizer.ends.shows |= SpanEnds::LABEL;
        tokenizer.brackets.turns = true;
    }
}

/// Start of protocol autolink literal.
///
/// ```markdown
/// > | https://example.com/a?b#c
///     ^
/// ```
fn protocol_start(tokenizer: &mut Tokenizer) -> State {
    if matches!(tokenizer.current, Some(b'F' | b'H' | b'f' | b'h'))
            // Source: <https://github.com/github/cmark-gfm/blob/ef1cfcb/extensions/autolink.c#L214>.
            && !matches!(tokenizer.previous, Some(b'A'..=b'Z' | b'a'..=b'z'))
            // No literal inside an open label.
            && !labelled(tokenizer)
    {
        tokenizer.enter(Name::AutolinkLiteralProtocol);
        tokenizer.attempt(
            State::Next(StateName::AutolinkLiteral(Step::ProtocolAfter)),
            State::Nok,
        );
        tokenizer.attempt(
            State::Next(StateName::AutolinkLiteral(Step::Scan { short: true })),
            State::Nok,
        );
        State::Redo(StateName::AutolinkLiteral(Step::ProtocolPrefixInside {
            start: tokenizer.point.index,
        }))
    } else {
        State::Nok
    }
}

/// After a protocol autolink literal.
///
/// ```markdown
/// > | https://example.com/a?b#c
///                              ^
/// ```
fn protocol_after(tokenizer: &mut Tokenizer) -> State {
    tokenizer.exit(Name::AutolinkLiteralProtocol);
    led(tokenizer, Name::AutolinkLiteralProtocol);
    turns(tokenizer);
    State::Ok
}

/// In protocol.
///
/// ```markdown
/// > | https://example.com/a?b#c
///     ^^^^^
/// ```
fn protocol_prefix_inside(tokenizer: &mut Tokenizer, start: usize) -> State {
    match tokenizer.current {
        Some(b'A'..=b'Z' | b'a'..=b'z')
            // `5` is size of `https`
            if tokenizer.point.index - start < 5 =>
        {
            tokenizer.consume();
            State::Next(StateName::AutolinkLiteral(Step::ProtocolPrefixInside { start }))
        }
        Some(b':') => {
            let slice = Slice::from_indices(
                tokenizer.parse_state.bytes,
                start,
                tokenizer.point.index,
            );
            let name = slice.as_str().to_ascii_lowercase();

            if name == "http" || name == "https" || name == "ftp" {
                tokenizer.consume();
                State::Next(StateName::AutolinkLiteral(Step::ProtocolSlashesInside {
                    size: 0,
                }))
            } else {
                State::Nok
            }
        }
        _ => tokenizer.stop(),
    }
}

/// In protocol slashes.
///
/// ```markdown
/// > | https://example.com/a?b#c
///           ^^
/// ```
fn protocol_slashes_inside(tokenizer: &mut Tokenizer, size: usize) -> State {
    if tokenizer.current == Some(b'/') {
        tokenizer.consume();
        if size == 0 {
            State::Next(StateName::AutolinkLiteral(Step::ProtocolSlashesInside {
                size: 1,
            }))
        } else {
            State::Ok
        }
    } else {
        tokenizer.stop()
    }
}

/// Start of www autolink literal.
///
/// ```markdown
/// > | www.example.com/a?b#c
///     ^
/// ```
fn www_start(tokenizer: &mut Tokenizer) -> State {
    if matches!(tokenizer.current, Some(b'W' | b'w'))
            // Source: <https://github.com/github/cmark-gfm/blob/ef1cfcb/extensions/autolink.c#L156>.
            && (matches!(tokenizer.previous, None | Some(b'\t' | b'\n' | b' ' | b'(' | b'*' | b'_' | b'~'))
                // The start of an inline note is a start of text.
                || tokenizer.at_note_start())
            // No literal inside an open label.
            && !labelled(tokenizer)
    {
        tokenizer.enter(Name::AutolinkLiteralWww);
        tokenizer.attempt(
            State::Next(StateName::AutolinkLiteral(Step::WwwAfter)),
            State::Nok,
        );
        // Note: we *check*, so we can discard the `www.` we parsed.
        // If it worked, we consider it as a part of the domain.
        tokenizer.check(
            State::Next(StateName::AutolinkLiteral(Step::Scan { short: false })),
            State::Nok,
        );
        State::Redo(StateName::AutolinkLiteral(Step::WwwPrefixInside {
            size: 0,
        }))
    } else {
        State::Nok
    }
}

/// After a www autolink literal.
///
/// ```markdown
/// > | www.example.com/a?b#c
///                          ^
/// ```
fn www_after(tokenizer: &mut Tokenizer) -> State {
    tokenizer.exit(Name::AutolinkLiteralWww);
    led(tokenizer, Name::AutolinkLiteralWww);
    turns(tokenizer);
    State::Ok
}

/// In www prefix.
///
/// ```markdown
/// > | www.example.com
///     ^^^^
/// ```
fn www_prefix_inside(tokenizer: &mut Tokenizer, size: usize) -> State {
    match tokenizer.current {
        Some(b'.') if size == 3 => {
            tokenizer.consume();
            State::Next(StateName::AutolinkLiteral(Step::WwwPrefixAfter))
        }
        Some(b'W' | b'w') if size < 3 => {
            tokenizer.consume();
            State::Next(StateName::AutolinkLiteral(Step::WwwPrefixInside {
                size: size + 1,
            }))
        }
        _ => tokenizer.stop(),
    }
}

/// After www prefix.
///
/// ```markdown
/// > | www.example.com
///         ^
/// ```
fn www_prefix_after(tokenizer: &mut Tokenizer) -> State {
    // If there is *anything*, we can link: the whitespace that ends the text
    // is none, as cmark-gfm strips it. Text that goes on after its end here
    // goes on with a word.
    match tokenizer.current {
        None if tokenizer.seams.1 => State::Ok,
        None => State::Nok,
        Some(b'\t' | b' ') => {
            tokenizer.consume();
            State::Next(StateName::AutolinkLiteral(Step::WwwPrefixAfter))
        }
        Some(_) => State::Ok,
    }
}

/// At the domain: after `www.`'s check, at its first `w`, or after `://`.
///
/// The literal is read as cmark-gfm reads it: its domain to the first byte
/// that is no host character, checked for underscores whole; on to the
/// extent's end; then back over the trail. A check reads to the extent's
/// end, which the text's end may cut short, and leaves where the literal
/// ends in [`Tokenizer::mark`]; the attempt then takes those bytes.
///
/// ```markdown
/// > | https://example.com/a
///             ^
/// > | www.example.com/a
///     ^
/// ```
fn scan(tokenizer: &mut Tokenizer, short: bool) -> State {
    let start = tokenizer.point.index;
    let (end, read) = domain_end(tokenizer.parse_state.bytes, start, short);
    // What is read of the domain tells whether it is one, and where it
    // ends: where the text is cut there, it reads on.
    tokenizer.reads_to(read);
    match end {
        Some(end) => {
            tokenizer.check(
                State::Next(StateName::AutolinkLiteral(Step::Take)),
                State::Nok,
            );
            State::Redo(StateName::AutolinkLiteral(Step::Reach { start, end }))
        }
        None => State::Nok,
    }
}

/// In the check: through the domain, which ends at `end`, then to the end
/// of the extent.
///
/// ```markdown
/// > | https://example.com/a).
///             ^^^^^^^^^^^^^^^
/// ```
fn reach(tokenizer: &mut Tokenizer, start: usize, end: usize) -> State {
    let bytes = tokenizer.parse_state.bytes;
    match tokenizer.current {
        Some(_) if tokenizer.point.index < end => {
            tokenizer.consume();
            State::Next(StateName::AutolinkLiteral(Step::Reach { start, end }))
        }
        None | Some(b'\t' | b'\n' | b'\r' | b' ' | b'<') => close(tokenizer, start),
        // In an inline note, `]` is the end.
        Some(b']') if !tokenizer.labels.starts.is_empty() => close(tokenizer, start),
        Some(b'\\')
            if bytes
                .get(tokenizer.point.index + 1)
                .is_some_and(|next| next.is_ascii_punctuation() && *next != b'<') =>
        {
            tokenizer.consume();
            State::Next(StateName::AutolinkLiteral(Step::Escape { start, end }))
        }
        Some(byte) => {
            // With a label start in text before this, the `]` would end it.
            if byte == b']' {
                turns(tokenizer);
            }
            tokenizer.consume();
            State::Next(StateName::AutolinkLiteral(Step::Reach { start, end }))
        }
    }
}

/// In the check, after a `\` that escapes the punctuation after it.
///
/// ```markdown
/// > | https://example.com/a\)
///                           ^
/// ```
fn escape(tokenizer: &mut Tokenizer, start: usize, end: usize) -> State {
    if tokenizer.current.is_some() {
        tokenizer.consume();
        State::Next(StateName::AutolinkLiteral(Step::Reach { start, end }))
    } else {
        close(tokenizer, start)
    }
}

/// At the end of the extent: the literal ends before its trail. At a CRLF
/// the tokenizer is at its LF, and the extent ends before the CR.
fn close(tokenizer: &mut Tokenizer, start: usize) -> State {
    let bytes = tokenizer.parse_state.bytes;
    let mut end = tokenizer.point.index;
    if end > start && bytes[end - 1] == b'\r' && bytes.get(end) == Some(&b'\n') {
        end -= 1;
    }
    tokenizer.mark = trail(bytes, start, end);
    // The extent ends where the text is cut in its line: it goes on in
    // the text after, and so may what it leaves as its trail.
    tokenizer.ends_here();
    State::Ok
}

/// After the check: the literal’s bytes, to [`Tokenizer::mark`].
///
/// ```markdown
/// > | https://example.com/a).
///             ^^^^^^^^^^^^^
/// ```
fn take(tokenizer: &mut Tokenizer) -> State {
    if tokenizer.point.index < tokenizer.mark && tokenizer.current.is_some() {
        tokenizer.consume();
        State::Next(StateName::AutolinkLiteral(Step::Take))
    } else {
        State::Ok
    }
}

/// Where the domain at `start` ends, as cmark-gfm’s `check_domain` reads
/// it: past the first character, which the caller has matched, over host
/// characters, `-`, `_`, `.` and a `\` with the byte after it. None when the
/// first character is no host character, when an underscore is in one of
/// its last two segments, or, unless `short`, when it has no dot. And
/// where the bytes that tell it end: the byte that ends the scan is read.
fn domain_end(bytes: &[u8], start: usize, short: bool) -> (Option<usize>, usize) {
    let first = width(bytes, start);
    if first == 0 {
        return (None, start);
    }
    let mut index = start + first;
    let (mut dots, mut last, mut penult) = (0, false, false);
    while index < bytes.len() {
        if bytes[index] == b'\\' && index + 1 < bytes.len() {
            index += 1;
        }
        match bytes[index] {
            b'_' => last = true,
            b'.' => {
                penult = last;
                last = false;
                dots += 1;
            }
            b'-' => {}
            _ => match width(bytes, index) {
                0 => break,
                size => {
                    index += size;
                    continue;
                }
            },
        }
        index += 1;
    }
    let end = if last || penult || (!short && dots == 0) {
        None
    } else {
        Some(index)
    };
    (end, index)
}

/// The width of the host character at `index`, or 0 when it is none.
fn width(bytes: &[u8], index: usize) -> usize {
    if host(bytes, index) {
        after_index(bytes, index).map_or(1, char::len_utf8)
    } else {
        0
    }
}

/// Where a literal from `start` to `end` ends without its trail, as
/// cmark-gfm’s `autolink_delim` reads it from the back.
fn trail(bytes: &[u8], start: usize, mut end: usize) -> usize {
    let (mut open, mut close) = (0, 0);
    for byte in &bytes[start..end] {
        match byte {
            b'(' => open += 1,
            b')' => close += 1,
            _ => {}
        }
    }
    while end > start {
        match bytes[end - 1] {
            b')' if close > open => {
                close -= 1;
                end -= 1;
            }
            b'?' | b'!' | b'.' | b',' | b':' | b'*' | b'_' | b'~' | b'\'' | b'"' => end -= 1,
            b';' => {
                let mut at = end - 1;
                while at > start && bytes[at - 1].is_ascii_alphabetic() {
                    at -= 1;
                }
                end = if at < end - 1 && at > start && bytes[at - 1] == b'&' {
                    at - 1
                } else {
                    end - 1
                };
            }
            _ => break,
        }
    }
    end
}

/// Whether the character at `index` is in a domain: a domain ends at
/// whitespace, which is a space, a tab or a line ending, or at punctuation;
/// any other character, a symbol or a form feed included, is in it.
fn host(bytes: &[u8], index: usize) -> bool {
    match bytes.get(index) {
        None | Some(b'\t' | b'\n' | b'\r' | b' ') => false,
        Some(byte) if byte.is_ascii() => !byte.is_ascii_punctuation(),
        Some(_) => after_index(bytes, index).is_some_and(|char| classes(char) & PUNCTUATION == 0),
    }
}

/// Resolve: postprocess text to find email autolink literals.
///
/// An address is read in the text that a run of data, escapes and character
/// references leaves, as cmark-gfm reads its merged text: `\_@b.c` is the
/// address `_@b.c`.
pub fn resolve(tokenizer: &mut Tokenizer) {
    tokenizer.map.consume(&mut tokenizer.events);

    let mut index = 0;
    let mut links = 0;

    while index < tokenizer.events.len() {
        let event = &tokenizer.events[index];

        if event.kind == Kind::Enter && links == 0 && piece(event.name) {
            index = run(tokenizer, index);
            continue;
        }

        if event.name == Name::Link {
            if event.kind == Kind::Enter {
                links += 1;
            } else {
                links -= 1;
            }
        }

        index += 1;
    }
}

/// Whether a token of `name` is a piece of the text an address is read in.
fn piece(name: Name) -> bool {
    data(name) || matches!(name, Name::CharacterEscape | Name::CharacterReference)
}

/// Whether a token of `name` is data: text that is its bytes, a marker
/// that is text too.
fn data(name: Name) -> bool {
    name.role() == Role::Inline(Inline::Data)
}

/// A piece of a run of text.
struct Piece {
    /// Its enter event.
    first: usize,
    /// Its exit event.
    last: usize,
    /// Where its bytes start in the source.
    start: usize,
    /// Where its bytes end in the source.
    end: usize,
    /// Where its text starts in the run's text.
    at: usize,
    /// Whether it is data, whose text is its bytes.
    data: bool,
    /// Its name: outside an address, its bytes keep it.
    name: Name,
}

/// Link the addresses in the run of text pieces whose first enter event is
/// `first`; the index of the event after the run.
fn run(tokenizer: &mut Tokenizer, first: usize) -> usize {
    let events = &tokenizer.events;
    let bytes = tokenizer.parse_state.bytes;
    let mut pieces: Vec<Piece> = Vec::new();
    let mut text = Vec::new();
    // The piece each byte of `text` is in.
    let mut owner = Vec::new();
    let mut index = first;

    while index < events.len() && events[index].kind == Kind::Enter && piece(events[index].name) {
        let name = events[index].name;
        let mut last = index + 1;
        while !(events[last].kind == Kind::Exit && events[last].name == name) {
            last += 1;
        }
        let start = events[index].point.index;
        let end = events[last].point.index;
        let at = text.len();
        match name {
            name if data(name) => text.extend_from_slice(&bytes[start..end]),
            Name::CharacterEscape => text.push(bytes[end - 1]),
            _ => {
                let value = core::str::from_utf8(&bytes[start..end])
                    .ok()
                    .and_then(|source| decode_at(source, 0))
                    .map(|(value, _)| value);
                match value {
                    Some(value) => text.extend_from_slice(value.as_bytes()),
                    None => text.extend_from_slice(&bytes[start..end]),
                }
            }
        }
        owner.resize(text.len(), pieces.len());
        pieces.push(Piece {
            first: index,
            last,
            start,
            end,
            at,
            data: data(name),
            name,
        });
        index = last + 1;
    }

    let after = index;
    // The run is cut in a word where the text is: an address could start
    // before it, or go on after it.
    let leads = tokenizer.seams.0 && first == tokenizer.halves.0;
    let trails = tokenizer.seams.1 && after == events.len() - tokenizer.halves.1;
    // A name, or a protocol and a name after its colon.
    let mut name = text.iter().take_while(|byte| atext(**byte)).count();
    if text.get(name) == Some(&b':') && text[..name].iter().all(u8::is_ascii_alphanumeric) {
        let more = text[name + 1..]
            .iter()
            .take_while(|byte| atext(**byte))
            .count();
        if more > 0 || name + 1 == text.len() {
            name += 1 + more;
        }
    }
    if leads && name > 0 && text.get(name) == Some(&b'@') {
        tokenizer.led = true;
    }
    if trails {
        let host = text
            .iter()
            .rev()
            .take_while(|byte| {
                matches!(byte, b'-' | b'.' | b'/' | b'_') || byte.is_ascii_alphanumeric()
            })
            .count();
        let at = text.len() - host;
        if at > 1 && text[at - 1] == b'@' && atext(text[at - 2]) {
            tokenizer.ends.offers |= SpanEnds::MORE;
        }
    }
    let spans = addresses(&text);

    if spans.is_empty() {
        return after;
    }
    // An address in a link is text, and a link around the text has no
    // events in it: whether one is, the text is told.
    if tokenizer.brackets.tells {
        tokenizer.ends.shows |= SpanEnds::LABEL;
    }
    if tokenizer.brackets.linked {
        return after;
    }

    // Where in the source each span starts and ends: a piece that is not
    // data is taken whole.
    let mut cuts = Vec::new();
    for (start, end, name) in spans {
        let head = &pieces[owner[start]];
        let tail = &pieces[owner[end - 1]];
        let from = if head.data {
            head.start + start - head.at
        } else {
            head.start
        };
        let to = if tail.data {
            tail.start + end - tail.at
        } else {
            tail.end
        };
        cuts.push((from, Kind::Enter, name));
        cuts.push((to, Kind::Exit, name));
    }

    let mut replace = Vec::new();
    let mut cut = 0;
    // How many addresses are open: a marker in one is its data.
    let mut open = 0usize;
    let mut point = events[first].point.clone();

    for piece in &pieces {
        let mut at = piece.start;

        while cut < cuts.len() && cuts[cut].0 < piece.end {
            let (place, kind, name) = cuts[cut].clone();
            if piece.data && place > at {
                let part = if open > 0 { Name::Data } else { piece.name };
                replace.push(Event {
                    kind: Kind::Enter,
                    name: part,
                    point: point.clone(),
                    link: None,
                });
                point = point.shift_to(bytes, place);
                replace.push(Event {
                    kind: Kind::Exit,
                    name: part,
                    point: point.clone(),
                    link: None,
                });
                at = place;
            }
            if kind == Kind::Enter {
                open += 1;
            } else {
                open -= 1;
            }
            replace.push(Event {
                kind,
                name,
                point: point.clone(),
                link: None,
            });
            cut += 1;
        }

        if piece.data {
            if at < piece.end {
                let part = if open > 0 { Name::Data } else { piece.name };
                replace.push(Event {
                    kind: Kind::Enter,
                    name: part,
                    point: point.clone(),
                    link: None,
                });
                let mut exit = events[piece.last].clone();
                exit.name = part;
                replace.push(exit);
            }
        } else {
            replace.extend_from_slice(&events[piece.first..=piece.last]);
        }
        point = events[piece.last].point.clone();
    }

    while cut < cuts.len() {
        let (_, kind, name) = cuts[cut].clone();
        replace.push(Event {
            kind,
            name,
            point: point.clone(),
            link: None,
        });
        cut += 1;
    }

    tokenizer.map.add(first, after - first, replace);
    after
}

/// The email addresses in `bytes`, as `(start, end, kind)`.
fn addresses(bytes: &[u8]) -> Vec<(usize, usize, Name)> {
    let mut spans = Vec::new();
    let mut byte_index = 0;
    let mut min = 0;

    while byte_index < bytes.len() {
        if bytes[byte_index] == b'@' {
            if let Some(start) = peek_bytes_atext(bytes, min, byte_index) {
                let (start, kind) = peek_protocol(bytes, min, start);

                // Note: normally we’d truncate trailing punctuation from
                // the link. However, email autolink literals cannot contain
                // any of those markers, except for `.`, but that can only
                // occur if it isn’t trailing. So we can ignore truncating
                // while postprocessing!
                if let Some(end) = peek_bytes_email_domain(
                    bytes,
                    byte_index + 1,
                    kind == Name::AutolinkLiteralXmpp,
                ) {
                    spans.push((start, end, kind));
                    byte_index = end;
                    min = end;
                }
            }
        }

        byte_index += 1;
    }

    spans
}

/// Whether `byte` is one of the name of an address, before its `@`.
fn atext(byte: u8) -> bool {
    matches!(byte, b'+' | b'-' | b'.' | b'0'..=b'9' | b'A'..=b'Z' | b'_' | b'a'..=b'z')
}

/// Move back past atext.
///
/// Moving back is only used when post processing text: so for the email address
/// algorithm.
///
/// ```markdown
/// > | a contact@example.org b
///              ^-- from
///       ^-- to
/// ```
fn peek_bytes_atext(bytes: &[u8], min: usize, end: usize) -> Option<usize> {
    let mut index = end;

    // Take simplified atext.
    // See `email_atext` in `autolink.rs` for a similar algorithm.
    // Source: <https://github.com/github/cmark-gfm/blob/ef1cfcb/extensions/autolink.c#L301>.
    while index > min && atext(bytes[index - 1]) {
        index -= 1;
    }

    // Every preceding character is allowed, a slash included.
    if index == end {
        None
    } else {
        Some(index)
    }
}

/// Move back past a `mailto:` or `xmpp:` protocol.
///
/// Moving back is only used when post processing text: so for the email address
/// algorithm.
///
/// ```markdown
/// > | a mailto:contact@example.org b
///              ^-- from
///       ^-- to
/// ```
fn peek_protocol(bytes: &[u8], min: usize, end: usize) -> (usize, Name) {
    let mut index = end;

    if index > min && bytes[index - 1] == b':' {
        index -= 1;

        // Take alphanumerical.
        while index > min && matches!(bytes[index - 1], b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z') {
            index -= 1;
        }

        // The protocol is spelled in lowercase, as cmark-gfm compares it.
        let name = &bytes[index..end - 1];

        if name == b"xmpp" {
            return (index, Name::AutolinkLiteralXmpp);
        } else if name == b"mailto" {
            return (index, Name::AutolinkLiteralMailto);
        }
    }

    (end, Name::AutolinkLiteralEmail)
}

/// Move past email domain.
///
/// Peeking like this only used when post processing text: so for the email
/// address algorithm.
///
/// ```markdown
/// > | a contact@example.org b
///               ^-- from
///                         ^-- to
/// ```
fn peek_bytes_email_domain(bytes: &[u8], start: usize, xmpp: bool) -> Option<usize> {
    // A second `@` in the run makes it no address.
    // Source: <https://github.com/github/cmark-gfm/blob/ef1cfcb/extensions/autolink.c#L326>
    domain(bytes, start, xmpp)
        .0
        .filter(|end| bytes.get(*end) != Some(&b'@'))
}

/// Move past an email domain, to the byte that ends it. And where the
/// bytes end that tell it.
fn domain(bytes: &[u8], start: usize, xmpp: bool) -> (Option<usize>, usize) {
    let mut index = start;
    let mut dot = false;

    // Move past “domain”.
    // The reference code is a bit overly complex as it handles the `@`, of which there may be just one.
    // Source: <https://github.com/github/cmark-gfm/blob/ef1cfcb/extensions/autolink.c#L318>
    while index < bytes.len() {
        match bytes[index] {
            // Alphanumerical, `-`, and `_`.
            b'-' | b'0'..=b'9' | b'A'..=b'Z' | b'_' | b'a'..=b'z' => {}
            b'/' if xmpp => {}
            // Dot followed by alphanumerical (not `-` or `_`).
            b'.' if index + 1 < bytes.len()
                && matches!(bytes[index + 1], b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z') =>
            {
                dot = true;
            }
            _ => break,
        }

        index += 1;
    }

    // Domain must not be empty, must include a dot, and must end in alphabetical or `.`.
    // Source: <https://github.com/github/cmark-gfm/blob/ef1cfcb/extensions/autolink.c#L332>.
    // The byte after a dot is read too.
    let read = (index + 1).min(bytes.len());
    if index > start && dot && matches!(bytes[index - 1], b'.' | b'A'..=b'Z' | b'a'..=b'z') {
        (Some(index), read)
    } else {
        (None, read)
    }
}

/// Steps of this construct.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    AddressStart,
    ProtocolStart,
    ProtocolAfter,
    ProtocolPrefixInside { start: usize },
    ProtocolSlashesInside { size: usize },
    WwwAfter,
    WwwStart,
    WwwPrefixInside { size: usize },
    WwwPrefixAfter,
    Scan { short: bool },
    Reach { start: usize, end: usize },
    Escape { start: usize, end: usize },
    Take,
}

impl From<Step> for StateName {
    fn from(step: Step) -> StateName {
        StateName::AutolinkLiteral(step)
    }
}

/// Run a step.
pub fn step(tokenizer: &mut Tokenizer, step: Step) -> State {
    match step {
        Step::AddressStart => address_start(tokenizer),
        Step::ProtocolStart => protocol_start(tokenizer),
        Step::ProtocolAfter => protocol_after(tokenizer),
        Step::ProtocolPrefixInside { start } => protocol_prefix_inside(tokenizer, start),
        Step::ProtocolSlashesInside { size } => protocol_slashes_inside(tokenizer, size),
        Step::WwwAfter => www_after(tokenizer),
        Step::WwwStart => www_start(tokenizer),
        Step::WwwPrefixInside { size } => www_prefix_inside(tokenizer, size),
        Step::WwwPrefixAfter => www_prefix_after(tokenizer),
        Step::Scan { short } => scan(tokenizer, short),
        Step::Reach { start, end } => reach(tokenizer, start, end),
        Step::Escape { start, end } => escape(tokenizer, start, end),
        Step::Take => take(tokenizer),
    }
}
