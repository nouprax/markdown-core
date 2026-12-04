//! Label end occurs in the [text][] content type.
//!
//! ## Grammar
//!
//! Label end forms with the following BNF
//! (<small>see [construct][crate::construct] for character groups</small>):
//!
//! ```bnf
//! label_end ::= ']' [resource | reference_full | reference_collapsed]
//!
//! resource ::= '(' [space_or_tab_eol] destination [space_or_tab_eol title] [space_or_tab_eol] ')'
//! reference_full ::= '[' label ']'
//! reference_collapsed ::= '[' ']'
//!
//! ; See the `destination`, `title`, and `label` constructs for the BNF of
//! ; those parts.
//! ```
//!
//! See [`destination`][destination], [`label`][label], and [`title`][title]
//! for grammar, notes, and recommendations on each part.
//!
//! In the case of a resource, the destination and title are given directly
//! with the label end.
//! In the case of a reference, this information is provided by a matched
//! [definition][].
//! Full references (`[x][y]`) match to definitions through their explicit,
//! second, label (`y`).
//! Collapsed references (`[x][]`) and shortcut references (`[x]`) match by
//! interpreting the text provided between the first, implicit, label (`x`).
//! To match, the effective label of the reference must be equal to the label
//! of the definition after normalizing with
//! [`normalize_label`][].
//!
//! Importantly, while the label of a full reference *can* include [string][string]
//! content, and in case of collapsed and shortcut references even [text][]
//! content, that content is not considered when matching.
//! To illustrate, neither label matches the definition:
//!
//! ```markdown
//! [a&b]: https://example.com
//!
//! [x][a&amp;b], [a\&b][]
//! ```
//!
//! When the resource or reference matches, the destination forms the `href`
//! attribute in case of a [label start (link)][label_start_link], and an
//! `src` attribute in case of a [label start (image)][label_start_image].
//! The title is formed, optionally, on either `<a>` or `<img>`.
//! When matched with a [gfm label start (footnote)][label_start_footnote],
//! no reference or resource can follow the label end.
//!
//! For info on how to encode characters in URLs, see
//! [`destination`][destination].
//! For info on how characters are encoded as `href` on `<a>` or `src` on
//! `<img>` when compiling, see
//! `sanitize_uri` of markdown-rs.
//!
//! In case of a matched [gfm label start (footnote)][label_start_footnote],
//! a counter is injected.
//! In case of a matched [label start (link)][label_start_link], the interpreted
//! content between it and the label end, is placed between the opening and
//! closing tags.
//! In case of a matched [label start (image)][label_start_image], the text is
//! also interpreted, but used *without* the resulting tags:
//!
//! ```markdown
//! [a *b* c](#)
//!
//! ![a *b* c](#)
//! ```
//!
//! Yields:
//!
//! ```html
//! <p><a href="#">a <em>b</em> c</a></p>
//! <p><img src="#" alt="a b c" /></p>
//! ```
//!
//! It is possible to use images in links.
//! It’s somewhat possible to have links in images (the text will be used, not
//! the HTML, see above).
//! But it’s not possible to use links (or footnotes, which result in links)
//! in links.
//! The “deepest” link (or footnote) wins.
//! To illustrate:
//!
//! ```markdown
//! a [b [c](#) d](#) e
//! ```
//!
//! Yields:
//!
//! ```html
//! <p>a [b <a href="#">c</a> d](#) e</p>
//! ```
//!
//! This limitation is imposed because links in links is invalid according to
//! HTML.
//! Technically though, in markdown it is still possible to construct them by
//! using an [autolink][] in a link.
//! You definitely should not do that.
//!
//! ## HTML
//!
//! Label end does not, on its own, relate to anything in HTML.
//! When matched with a [label start (link)][label_start_link], they together
//! relate to the `<a>` element in HTML.
//! See [*§ 4.5.1 The `a` element*][html_a] in the HTML spec for more info.
//! It can also match with [label start (image)][label_start_image], in which
//! case they form an `<img>` element.
//! See [*§ 4.8.3 The `img` element*][html_img] in the HTML spec for more info.
//! It can also match with [gfm label start (footnote)][label_start_footnote],
//! in which case they form `<sup>` and `<a>` elements in HTML.
//! See [*§ 4.5.19 The `sub` and `sup` elements*][html_sup] and
//! [*§ 4.5.1 The `a` element*][html_a] in the HTML spec for more info.
//!
//! ## Recommendation
//!
//! It is recommended to use labels for links instead of [autolinks][autolink].
//! Labels allow more characters in URLs, and allow relative URLs and `www.`
//! URLs.
//! They also allow for descriptive text to explain the URL in prose.
//!
//! In footnotes, it’s recommended to use words instead of numbers (or letters
//! or anything with an order) as calls.
//! That makes it easier to reuse and reorder footnotes.
//!
//! ## Tokens
//!
//! * [`Data`][Name::Data]
//! * [`FootnoteCall`][Name::FootnoteCall]
//! * [`Image`][Name::Image]
//! * [`Label`][Name::Label]
//! * [`LabelEnd`][Name::LabelEnd]
//! * [`LabelMarker`][Name::LabelMarker]
//! * [`LabelText`][Name::LabelText]
//! * [`LineEnding`][Name::LineEnding]
//! * [`Link`][Name::Link]
//! * [`Reference`][Name::Reference]
//! * [`ReferenceMarker`][Name::ReferenceMarker]
//! * [`ReferenceText`][Name::ReferenceText]
//! * [`Resource`][Name::Resource]
//! * [`ResourceDestination`][Name::ResourceDestination]
//! * [`ResourceDestinationLiteral`][Name::ResourceDestinationLiteral]
//! * [`ResourceDestinationLiteralMarker`][Name::ResourceDestinationLiteralMarker]
//! * [`ResourceDestinationRaw`][Name::ResourceDestinationRaw]
//! * [`ResourceDestinationText`][Name::ResourceDestinationText]
//! * [`ResourceMarker`][Name::ResourceMarker]
//! * [`ResourceTitle`][Name::ResourceTitle]
//! * [`ResourceTitleMarker`][Name::ResourceTitleMarker]
//! * [`ResourceTitleText`][Name::ResourceTitleText]
//! * [`SpaceOrTab`][Name::SpaceOrTab]
//!
//! ## References
//!
//! * [`label-end.js` in `micromark`](https://github.com/micromark/micromark/blob/main/packages/micromark-core-commonmark/dev/lib/label-end.js)
//! * [`micromark-extension-gfm-task-list-item`](https://github.com/micromark/micromark-extension-gfm-footnote)
//! * [*§ 4.7 Link reference definitions* in `CommonMark`](https://spec.commonmark.org/0.31/#link-reference-definitions)
//! * [*§ 6.3 Links* in `CommonMark`](https://spec.commonmark.org/0.31/#links)
//! * [*§ 6.4 Images* in `CommonMark`](https://spec.commonmark.org/0.31/#images)
//!
//! > 👉 **Note**: Footnotes are not specified in GFM yet.
//! > See [`github/cmark-gfm#270`](https://github.com/github/cmark-gfm/issues/270)
//! > for the related issue.
//!
//! [plain]: crate::construct::plain
//! [text]: crate::construct::text
//! [destination]: crate::construct::parts::destination
//! [title]: crate::construct::parts::title
//! [label]: crate::construct::parts::label
//! [label_start_picture]: crate::construct::label_start_picture
//! [label_start_link]: crate::construct::label_start_link
//! [label_start_footnote]: crate::construct::label_start_footnote
//! [definition]: crate::construct::definition
//! [autolink]: crate::construct::autolink
//! [normalize_label]: crate::util::classes::normalize_label
//! [html_a]: https://html.spec.whatwg.org/multipage/text-level-semantics.html#the-a-element
//! [html_img]: https://html.spec.whatwg.org/multipage/embedded-content.html#the-img-element
//! [html_sup]: https://html.spec.whatwg.org/multipage/text-level-semantics.html#the-sub-and-sup-elements

use crate::choice::Starts;
use crate::construct::parts::space_or_tab_eol::space_or_tab_eol;
use crate::construct::{citation, parts};
use crate::event::{Event, Kind, Name};
use crate::resolve::Name as ResolveName;
use crate::state::{Name as StateName, State};
use crate::subtokenize::Subresult;
use crate::tokenizer::{Fallback, Label, LabelKind, LabelStart, Miss, Shut, Tokenizer};
use crate::util::{
    classes::normalize_label,
    constant::{LINK_REFERENCE_SIZE_MAX, RESOURCE_DESTINATION_BALANCE_MAX},
    skip,
    slice::{enter_of, label, label_within},
};
use std::collections::BTreeSet;

/// Bytes this construct can start at.
pub const STARTS: Starts = Starts::Bytes(b"]");

/// Start of label end.
///
/// ```markdown
/// > | [a](b) c
///       ^
/// > | [a][b] c
///       ^
/// > | [a][] b
///       ^
/// > | [a] b
/// ```
fn start(tokenizer: &mut Tokenizer) -> State {
    if Some(b']') == tokenizer.current {
        // If there is an okay opening:
        if !tokenizer.labels.starts.is_empty() {
            let label_start = tokenizer.labels.starts.last().unwrap();
            let end = tokenizer.events.len();
            tokenizer.labels.close = (end, tokenizer.point.index);

            // If the corresponding label (link) start is marked as inactive,
            // it means we’d be wrapping a link, like this:
            //
            // ```markdown
            // > | a [b [c](d) e](f) g.
            //                  ^
            // ```
            //
            // We can’t have that, so it’s just balanced brackets.
            // Only a bracketed span or citations may wrap a link.
            if label_start.inactive
                && label_start.kind != LabelKind::Link
                && tokenizer.parse_state.bytes.get(tokenizer.point.index + 1) != Some(&b'{')
            {
                return State::Redo(StateName::LabelEnd(Step::Nok));
            }

            tokenizer.enter(Name::LabelEnd);
            tokenizer.enter(Name::LabelMarker);
            tokenizer.consume();
            tokenizer.exit(Name::LabelMarker);
            tokenizer.exit(Name::LabelEnd);
            return State::Next(StateName::LabelEnd(Step::After { end }));
        }
        // A `]` that no start is open for could close, with no partner.
        let at = tokenizer.point.index;
        tokenizer.mark(at, at + 1, Name::MarkerUnmatched);
    }

    State::Nok
}

/// After `]`.
///
/// ```markdown
/// > | [a](b) c
///       ^
/// > | [a][b] c
///       ^
/// > | [a][] b
///       ^
/// > | [a] b
///       ^
/// ```
fn after(tokenizer: &mut Tokenizer, end: usize) -> State {
    let start_index = tokenizer.labels.starts.len() - 1;
    let kind = tokenizer.labels.starts[start_index].kind;
    // Attributes make a bracketed span of a link, image, or footnote start,
    // which wins over a shortcut reference or a footnote call, and is all a
    // start inside a link may be.
    // (`Feature::Spans` requires `Feature::Attributes`: a profile is not
    // built with the one and not the other.)
    if tokenizer.has_feature(crate::session::profile::Feature::Spans)
        && tokenizer.current == Some(b'{')
        && kind != LabelKind::Note
    {
        tokenizer.labels.starts[start_index].kind = LabelKind::Span;
        tokenizer.attempt(
            State::Next(StateName::LabelEnd(Step::Done { end })),
            State::Next(StateName::LabelEnd(Step::Unspan { end, kind })),
        );
        return State::Redo(StateName::Attributes(parts::attributes::Step::Start {
            line: false,
        }));
    }
    // A start inside a link is no link, and a tail only where nothing
    // could follow it but a shortcut reference.
    State::Redo(StateName::LabelEnd(
        if tokenizer.labels.starts[start_index].inactive {
            Step::Cite {
                end,
                tail: !matches!(tokenizer.current, Some(b'(' | b'[')),
                defined: false,
            }
        } else {
            Step::Reference { end }
        },
    ))
}

/// After a label start that attributes did not follow: it is what it was.
///
/// ```markdown
/// > | [a]{.} b
///        ^
/// ```
fn unspan(tokenizer: &mut Tokenizer, end: usize, kind: LabelKind) -> State {
    let index = tokenizer.labels.starts.len() - 1;
    tokenizer.labels.starts[index].kind = kind;
    State::Redo(StateName::LabelEnd(
        if tokenizer.labels.starts[index].inactive {
            Step::Cite {
                end,
                tail: !matches!(tokenizer.current, Some(b'(' | b'[')),
                defined: false,
            }
        } else {
            Step::Reference { end }
        },
    ))
}

/// After `]`, at what makes the label a link, an image, or a footnote call.
///
/// ```markdown
/// > | [a](b) c
///        ^
/// > | [a] b
///        ^
/// ```
fn reference(tokenizer: &mut Tokenizer, end: usize) -> State {
    let start_index = tokenizer.labels.starts.len() - 1;
    let start_kind = tokenizer.labels.starts[start_index].kind;
    let start_pos = tokenizer.labels.starts[start_index].start;

    // A label holds at most 999 characters (CommonMark 6.3), which are at
    // most four bytes each.
    let (written, whole) = label_within(
        tokenizer.parse_state.bytes,
        &tokenizer.events,
        start_pos.1,
        end,
        LINK_REFERENCE_SIZE_MAX * 4,
    );
    let body = &*written;
    let blank = |body: &[u8]| body.iter().all(|byte| matches!(byte, b'\t' | b' '));

    // An inline note holds more than spaces and tabs, and takes nothing
    // after it.
    if start_kind == LabelKind::Note {
        let hollow = blank(body)
            && (whole
                || blank(
                    label(
                        tokenizer.parse_state.bytes,
                        &tokenizer.events,
                        start_pos.1,
                        end,
                    )
                    .as_bytes(),
                ));
        return State::Redo(if hollow {
            StateName::LabelEnd(Step::Nok)
        } else {
            StateName::LabelEnd(Step::Ok { end })
        });
    }

    // A longer label matches no definition.
    let over =
        !whole || body.iter().filter(|byte| *byte & 0xC0 != 0x80).count() > LINK_REFERENCE_SIZE_MAX;
    let mut id = (!over).then(|| normalize_label(&String::from_utf8_lossy(body)));

    // See if this matches a footnote definition.
    if start_kind == LabelKind::Footnote {
        if id.as_deref().is_some_and(|k| tokenizer.probe_note(k)) {
            // A resource or a full reference makes it a link all the same.
            if matches!(tokenizer.current, Some(b'(' | b'[')) {
                tokenizer.labels.starts[start_index].kind = LabelKind::UndefinedFootnote;
                tokenizer.attempt(
                    State::Next(StateName::LabelEnd(Step::Ok { end })),
                    State::Next(StateName::LabelEnd(Step::Call { end })),
                );
                return State::Redo(StateName::LabelEnd(if tokenizer.current == Some(b'(') {
                    Step::ResourceStart
                } else {
                    Step::ReferenceFull
                }));
            }
            return State::Redo(StateName::LabelEnd(Step::Ok { end }));
        }

        // Nope, this might be a normal link?
        tokenizer.labels.starts[start_index].kind = LabelKind::UndefinedFootnote;
        id = id.map(|id| {
            let mut new_id = String::new();
            new_id.push('^');
            new_id.push_str(&id);
            new_id
        });
    }

    // The content turns on the definition only where a step below reads
    // the answer: a resource or a full reference that matches does not.
    let defined = tokenizer.ask_link(id.as_deref());

    match tokenizer.current {
        // Resource (`[asd](fgh)`)?
        // When it is none, the label is what it would be without the `(`,
        // but no citation tail.
        Some(b'(') => {
            tokenizer.attempt(
                State::Next(StateName::LabelEnd(Step::Ok { end })),
                State::Next(StateName::LabelEnd(Step::Cite {
                    end,
                    tail: false,
                    defined,
                })),
            );
            State::Redo(StateName::LabelEnd(Step::ResourceStart))
        }
        // Full (`[asd][fgh]`) or collapsed (`[asd][]`) reference?
        Some(b'[') => {
            tokenizer.attempt(
                State::Next(StateName::LabelEnd(Step::Ok { end })),
                State::Next(if defined {
                    StateName::LabelEnd(Step::ReferenceNotFull { end })
                } else {
                    StateName::LabelEnd(Step::ReferenceNone { end })
                }),
            );
            State::Redo(StateName::LabelEnd(Step::ReferenceFull))
        }
        // Shortcut (`[asd]`) reference, a citation group, or a tail?
        _ => State::Redo(StateName::LabelEnd(Step::Cite {
            end,
            tail: true,
            defined,
        })),
    }
}

/// After `]`, where no resource or full reference matched: a citation
/// tail, when a key is right before the start and nothing but a shortcut
/// reference could follow (`tail`), then a citation group, then a defined
/// shortcut reference.
///
/// ```markdown
/// > | a @b [c] d
///             ^
/// > | a [@b; @c] d
///               ^
/// ```
fn cite(tokenizer: &mut Tokenizer, end: usize, tail: bool, defined: bool) -> State {
    let index = tokenizer.labels.starts.len() - 1;
    let link = if defined {
        StateName::LabelEnd(Step::Ok { end })
    } else {
        StateName::LabelEnd(Step::Nok)
    };
    let inactive = tokenizer.labels.starts[index].inactive;
    if !tokenizer.has_feature(crate::session::profile::Feature::Citations) {
        return State::Redo(if inactive {
            StateName::LabelEnd(Step::Nok)
        } else {
            tokenizer.keep_asked();
            link
        });
    }
    let (kind, place) = {
        let start = &tokenizer.labels.starts[index];
        (start.kind, start.start)
    };
    let image = kind == LabelKind::Image;
    if kind != LabelKind::Link && !image {
        tokenizer.keep_asked();
        return State::Redo(link);
    }
    let bytes = tokenizer.parse_state.bytes;
    let sections = citation::sections(
        &tokenizer.events,
        bytes,
        &tokenizer.labels.pairs,
        &tokenizer.labels.shut,
        place.1,
        end,
    );
    let group = citation::group(&sections);
    if image {
        // An image that is none is its `!` and a bracket, which a group
        // takes (`![@a]`).
        if !group {
            tokenizer.keep_asked();
            return State::Redo(link);
        }
        shriek(tokenizer, index);
        tokenizer.labels.starts[index].kind = LabelKind::Group;
        return State::Redo(StateName::LabelEnd(Step::Done { end }));
    }
    // A tail that begins with `^` is left to its own bracket syntax.
    let caret = bytes.get(tokenizer.events[place.1].point.index) == Some(&b'^');
    let author = if tail && !caret && citation::tail(&sections) {
        citation::author(&tokenizer.events, bytes, place.0)
    } else {
        None
    };
    if let Some(author) = author {
        if !inactive {
            tokenizer.keep_asked();
        }
        tokenizer.labels.starts[index].kind = LabelKind::Tail {
            author,
            fallback: if defined && !inactive {
                Fallback::Link
            } else if group {
                Fallback::Group
            } else {
                Fallback::Data
            },
        };
    } else if group {
        tokenizer.labels.starts[index].kind = LabelKind::Group;
    } else if inactive {
        return State::Redo(StateName::LabelEnd(Step::Nok));
    } else {
        tokenizer.keep_asked();
        return State::Redo(link);
    }
    State::Redo(StateName::LabelEnd(Step::Done { end }))
}

/// After `]`, at `[`, where no full reference matched and the label is not
/// defined: that it is not is what the content turns on.
///
/// ```markdown
/// > | [a][b] c
///        ^
/// ```
fn reference_none(tokenizer: &mut Tokenizer, end: usize) -> State {
    tokenizer.keep_asked();
    State::Redo(StateName::LabelEnd(Step::Cite {
        end,
        tail: false,
        defined: false,
    }))
}

/// Make the image start `index` its `!`, as data, and a link start.
fn shriek(tokenizer: &mut Tokenizer, index: usize) {
    let enter = tokenizer.labels.starts[index].start.0;
    let events = &mut tokenizer.events;
    debug_assert_eq!(
        events[enter].name,
        Name::LabelImage,
        "expected an image start"
    );
    debug_assert_eq!(
        events[enter + 1].name,
        Name::LabelImageMarker,
        "expected its `!`"
    );
    events[enter].name = Name::Data;
    events[enter + 1].kind = Kind::Exit;
    events[enter + 1].name = Name::Data;
    events[enter + 1].point = events[enter + 2].point.clone();
    events[enter + 2].kind = Kind::Enter;
    events[enter + 2].name = Name::LabelLink;
    events[enter + 5].name = Name::LabelLink;
    tokenizer.labels.starts[index].start.0 = enter + 2;
}

/// After a defined footnote call that no resource follows.
///
/// ```markdown
/// > | [^a] b
///         ^
/// ```
fn call(tokenizer: &mut Tokenizer, end: usize) -> State {
    let index = tokenizer.labels.starts.len() - 1;
    tokenizer.labels.starts[index].kind = LabelKind::Footnote;
    State::Redo(StateName::LabelEnd(Step::Ok { end }))
}

/// After `]`, at `[`, but not at a full reference.
///
/// > 👉 **Note**: we only get here if the label is defined.
///
/// ```markdown
/// > | [a][] b
///        ^
/// > | [a] b
///        ^
/// ```
fn reference_not_full(tokenizer: &mut Tokenizer, end: usize) -> State {
    tokenizer.keep_asked();
    tokenizer.attempt(
        State::Next(StateName::LabelEnd(Step::Ok { end })),
        State::Next(StateName::LabelEnd(Step::ReferenceShortcut { end })),
    );
    State::Redo(StateName::LabelEnd(Step::ReferenceCollapsed))
}

/// After `]`, at `[`, but at no full or collapsed reference.
///
/// A shortcut reference is not followed by a link label (`CommonMark` 6.3),
/// whatever that label names: a `[` that opens no label in this content
/// leaves it one. The label is read as each label is, so it ends where the
/// content does.
///
/// ```markdown
/// > | [a][b] c
///        ^
/// > | [a][b
///        ^
/// ```
fn reference_shortcut(tokenizer: &mut Tokenizer, end: usize) -> State {
    tokenizer.check(
        State::Next(StateName::LabelEnd(Step::Nok)),
        State::Next(StateName::LabelEnd(Step::Ok { end })),
    );
    State::Redo(StateName::Label(parts::label::Step::Start(
        parts::label::Names {
            whole: Name::Reference,
            marker: Name::ReferenceMarker,
            text: Name::ReferenceText,
        },
    )))
}

/// Done, we found something.
///
/// ```markdown
/// > | [a](b) c
///           ^
/// > | [a][b] c
///           ^
/// > | [a][] b
///          ^
/// > | [a] b
///        ^
/// ```
fn ok(tokenizer: &mut Tokenizer, end: usize) -> State {
    let kind = &tokenizer.labels.starts[tokenizer.labels.starts.len() - 1].kind;
    let media = matches!(
        kind,
        LabelKind::Link | LabelKind::Image | LabelKind::UndefinedFootnote
    );
    if tokenizer.current == Some(b'{') && media {
        tokenizer.attempt(
            State::Next(StateName::LabelEnd(Step::Done { end })),
            State::Next(StateName::LabelEnd(Step::Done { end })),
        );
        State::Redo(StateName::Attributes(parts::attributes::Step::Start {
            line: false,
        }))
    } else {
        State::Redo(StateName::LabelEnd(Step::Done { end }))
    }
}

/// Done, with the attributes of a link or an image.
///
/// ```markdown
/// > | [a](b){.c} d
///               ^
/// ```
fn done(tokenizer: &mut Tokenizer, end: usize) -> State {
    // Remove the start.
    let label_start = tokenizer.labels.starts.pop().unwrap();

    // If this is a link, we need to mark earlier link starts as no longer
    // viable for use (as they would otherwise contain a link).
    // These link starts are still looking for balanced closing brackets, so
    // we can’t remove them, but we can mark them.
    // An inline note holds its own links: they do not reach past it, and the
    // note is no link either.
    // A footnote call, a bracketed span and a citation are no links either.
    if !matches!(
        label_start.kind,
        LabelKind::Image
            | LabelKind::Footnote
            | LabelKind::Note
            | LabelKind::Span
            | LabelKind::Group
            | LabelKind::Tail { .. }
    ) {
        let mut index = tokenizer.labels.starts.len();
        while index > 0 {
            index -= 1;
            let label_start = &mut tokenizer.labels.starts[index];
            match label_start.kind {
                LabelKind::Note => break,
                LabelKind::Image => {}
                _ => label_start.inactive = true,
            }
        }
    }

    tokenizer.labels.pairs.push(Label {
        kind: label_start.kind,
        start: label_start.start,
        end: (end, tokenizer.events.len() - 1),
    });
    tokenizer.register_resolver_before(ResolveName::Label);
    State::Ok
}

/// Done, it’s nothing.
///
/// There was an okay opening, but we didn’t match anything.
///
/// ```markdown
/// > | [a](b c
///        ^
/// > | [a][b c
///        ^
/// > | [a] b
///        ^
/// ```
fn nok(tokenizer: &mut Tokenizer) -> State {
    let start = tokenizer.labels.starts.pop().unwrap();
    let (end, byte) = tokenizer.labels.close;
    // What followed the `]` and did not form, a resource or a reference,
    // tells what the brackets are: unclosed where the end of the text
    // stopped it, and else balanced brackets that resolve to nothing.
    let missed = tokenizer.missed.filter(|missed| missed.start == byte + 1);
    let resource = tokenizer.parse_state.bytes.get(byte + 1) == Some(&b'(');
    // The `(` of a resource and the `{` of the attributes of a span go
    // with the `]`.
    let opens = matches!(tokenizer.parse_state.bytes.get(byte + 1), Some(b'(' | b'{'));
    let (from, to) = start_bounds(&tokenizer.events, &start);
    // The markers of the title of a resource that did not form have the
    // state of its `(`.
    let quotes = core::mem::take(&mut tokenizer.labels.quotes);
    let quotes = quotes
        .into_iter()
        .filter(|at| resource && missed.is_some() && *at > byte);
    if missed.is_some_and(|missed| missed.miss == Miss::Exhausted) {
        tokenizer.mark(from, to, Name::MarkerUnclosed);
        tokenizer.mark(
            byte,
            byte + 1 + usize::from(opens),
            Name::MarkerUnclosedInner,
        );
        for at in quotes {
            tokenizer.mark(at, at + 1, Name::MarkerUnclosedInner);
        }
    } else {
        tokenizer.mark(from, to, Name::MarkerUnresolvedOpen);
        tokenizer.mark(byte, byte + 1, Name::MarkerUnresolvedClose);
        if resource && missed.is_some() {
            tokenizer.mark(byte + 1, byte + 2, Name::MarkerLiteral);
        }
        for at in quotes {
            tokenizer.mark(at, at + 1, Name::MarkerLiteral);
        }
    }
    tokenizer.labels.shut.push(Shut {
        start: start.start.0,
        end,
        byte,
    });
    tokenizer.labels.loose.push(start);
    State::Nok
}

/// At a resource.
///
/// ```markdown
/// > | [a](b) c
///        ^
/// ```
fn resource_start(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b'(') => {
            tokenizer.labels.quotes.clear();
            tokenizer.enter(Name::Resource);
            tokenizer.enter(Name::ResourceMarker);
            tokenizer.consume();
            tokenizer.exit(Name::ResourceMarker);
            State::Next(StateName::LabelEnd(Step::ResourceBefore))
        }
        _ => unreachable!("expected `(`"),
    }
}

/// In resource, after `(`, at optional whitespace.
///
/// ```markdown
/// > | [a](b) c
///         ^
/// ```
fn resource_before(tokenizer: &mut Tokenizer) -> State {
    if matches!(tokenizer.current, Some(b'\t' | b'\n' | b' ')) {
        tokenizer.attempt(
            State::Next(StateName::LabelEnd(Step::ResourceOpen)),
            State::Next(StateName::LabelEnd(Step::ResourceOpen)),
        );
        State::Redo(space_or_tab_eol())
    } else {
        State::Redo(StateName::LabelEnd(Step::ResourceOpen))
    }
}

/// In resource, after optional whitespace, at `)` or a destination.
///
/// ```markdown
/// > | [a](b) c
///         ^
/// ```
fn resource_open(tokenizer: &mut Tokenizer) -> State {
    if let Some(b')') = tokenizer.current {
        State::Redo(StateName::LabelEnd(Step::ResourceEnd))
    } else {
        tokenizer.attempt(
            State::Next(StateName::LabelEnd(Step::ResourceDestinationAfter)),
            State::Nok,
        );
        State::Redo(StateName::Destination(parts::destination::Step::Start(
            parts::destination::Options {
                names: parts::destination::Names {
                    whole: Name::ResourceDestination,
                    literal: Name::ResourceDestinationLiteral,
                    marker: Name::ResourceDestinationLiteralMarker,
                    raw: Name::ResourceDestinationRaw,
                    text: Name::ResourceDestinationText,
                },
                limit: RESOURCE_DESTINATION_BALANCE_MAX,
            },
        )))
    }
}

/// In resource, after destination, at optional whitespace.
///
/// ```markdown
/// > | [a](b) c
///          ^
/// ```
fn resource_destination_after(tokenizer: &mut Tokenizer) -> State {
    if matches!(tokenizer.current, Some(b'\t' | b'\n' | b' ')) {
        tokenizer.attempt(
            State::Next(StateName::LabelEnd(Step::ResourceBetween)),
            State::Next(StateName::LabelEnd(Step::ResourceEnd)),
        );
        State::Redo(space_or_tab_eol())
    } else {
        State::Redo(StateName::LabelEnd(Step::ResourceEnd))
    }
}

/// In resource, after destination and whitespace, at `(` or title.
///
/// ```markdown
/// > | [a](b ) c
///           ^
/// ```
fn resource_between(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b'"' | b'\'' | b'(') => {
            tokenizer.attempt(
                State::Next(StateName::LabelEnd(Step::ResourceTitleAfter)),
                State::Nok,
            );
            State::Redo(StateName::Title(parts::title::Step::Start(
                parts::title::Names {
                    whole: Name::ResourceTitle,
                    marker: Name::ResourceTitleMarker,
                    text: Name::ResourceTitleText,
                },
            )))
        }
        _ => State::Redo(StateName::LabelEnd(Step::ResourceEnd)),
    }
}

/// In resource, after title, at optional whitespace.
///
/// ```markdown
/// > | [a](b "c") d
///              ^
/// ```
fn resource_title_after(tokenizer: &mut Tokenizer) -> State {
    if matches!(tokenizer.current, Some(b'\t' | b'\n' | b' ')) {
        tokenizer.attempt(
            State::Next(StateName::LabelEnd(Step::ResourceEnd)),
            State::Next(StateName::LabelEnd(Step::ResourceEnd)),
        );
        State::Redo(space_or_tab_eol())
    } else {
        State::Redo(StateName::LabelEnd(Step::ResourceEnd))
    }
}

/// In resource, at `)`.
///
/// ```markdown
/// > | [a](b) d
///          ^
/// ```
fn resource_end(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b')') => {
            tokenizer.enter(Name::ResourceMarker);
            tokenizer.consume();
            tokenizer.exit(Name::ResourceMarker);
            tokenizer.exit(Name::Resource);
            State::Ok
        }
        _ => State::Nok,
    }
}

/// In reference (full), at `[`.
///
/// ```markdown
/// > | [a][b] d
///        ^
/// ```
fn reference_full(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b'[') => {
            tokenizer.attempt(
                State::Next(StateName::LabelEnd(Step::ReferenceFullAfter)),
                State::Nok,
            );
            State::Redo(StateName::Label(parts::label::Step::Start(
                parts::label::Names {
                    whole: Name::Reference,
                    marker: Name::ReferenceMarker,
                    text: Name::ReferenceText,
                },
            )))
        }
        _ => unreachable!("expected `[`"),
    }
}

/// In reference (full), after `]`.
///
/// ```markdown
/// > | [a][b] d
///          ^
/// ```
fn reference_full_after(tokenizer: &mut Tokenizer) -> State {
    let ref_id = normalize_label(&{
        let end = skip::to_back(
            &tokenizer.events,
            tokenizer.events.len() - 1,
            &[Name::ReferenceText],
        );
        label(
            tokenizer.parse_state.bytes,
            &tokenizer.events,
            enter_of(&tokenizer.events, end),
            end,
        )
    });
    if tokenizer.probe_link(&ref_id) {
        State::Ok
    } else {
        // The label is whole, and names nothing.
        tokenizer.refuse();
        State::Nok
    }
}

/// In reference (collapsed), at `[`.
///
/// > 👉 **Note**: we only get here if the label is defined.
///
/// ```markdown
/// > | [a][] d
///        ^
/// ```
fn reference_collapsed(tokenizer: &mut Tokenizer) -> State {
    // We only attempt a collapsed label if there’s a `[`.
    debug_assert_eq!(tokenizer.current, Some(b'['), "expected opening bracket");
    tokenizer.enter(Name::Reference);
    tokenizer.enter(Name::ReferenceMarker);
    tokenizer.consume();
    tokenizer.exit(Name::ReferenceMarker);
    State::Next(StateName::LabelEnd(Step::ReferenceCollapsedOpen))
}

/// In reference (collapsed), at `]`.
///
/// > 👉 **Note**: we only get here if the label is defined.
///
/// ```markdown
/// > | [a][] d
///         ^
/// ```
fn reference_collapsed_open(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b']') => {
            tokenizer.enter(Name::ReferenceMarker);
            tokenizer.consume();
            tokenizer.exit(Name::ReferenceMarker);
            tokenizer.exit(Name::Reference);
            State::Ok
        }
        _ => State::Nok,
    }
}

/// Resolve images, links, and footnotes.
///
/// This turns matching label starts and label ends into links, images, and
/// footnotes, and turns unmatched label starts back into data.
pub fn resolve(tokenizer: &mut Tokenizer) -> Option<Subresult> {
    // Inject labels.
    let mut labels = tokenizer.labels.pairs.split_off(0);
    let dropped = settle(tokenizer, &mut labels);
    insert_labels(tokenizer, &labels);
    mark_as_data(tokenizer, &dropped, Some(Name::MarkerUnresolvedOpen));
    // Handle loose starts: one that no `]` followed is unclosed, and what
    // one that a `]` followed is was recorded at that `]`.
    let starts = tokenizer.labels.starts.split_off(0);
    mark_as_data(tokenizer, &starts, Some(Name::MarkerUnclosed));
    let starts = tokenizer.labels.loose.split_off(0);
    mark_as_data(tokenizer, &starts, None);
    tokenizer.labels.shut.clear();

    tokenizer.map.consume(&mut tokenizer.events);
    None
}

/// Settle citation tails, from the outside in: a tail whose key is the
/// referent of a group around it is what it is without the key.
/// Returns the starts and ends of tails that are then brackets as text,
/// which are taken out of `labels`.
fn settle(tokenizer: &Tokenizer, labels: &mut Vec<Label>) -> Vec<LabelStart> {
    let mut referents = BTreeSet::new();
    let mut dropped = vec![];
    let mut index = labels.len();
    while index > 0 {
        index -= 1;
        if let LabelKind::Tail { author, fallback } = labels[index].kind {
            if referents.contains(&author) {
                labels[index].kind = match fallback {
                    Fallback::Link => LabelKind::Link,
                    Fallback::Group => LabelKind::Group,
                    Fallback::Data => {
                        let label = labels.remove(index);
                        for range in [label.start, label.end] {
                            dropped.push(LabelStart {
                                kind: LabelKind::Link,
                                start: range,
                                inactive: false,
                            });
                        }
                        continue;
                    }
                };
            }
        }
        if matches!(
            labels[index].kind,
            LabelKind::Group | LabelKind::Tail { .. }
        ) {
            let sections = citation::sections(
                &tokenizer.events,
                tokenizer.parse_state.bytes,
                &labels[..index],
                &tokenizer.labels.shut,
                labels[index].start.1,
                labels[index].end.0,
            );
            referents.extend(sections.iter().filter_map(|section| section.key));
        }
    }
    dropped
}

/// Inject links/images/footnotes.
fn insert_labels(tokenizer: &mut Tokenizer, labels: &[Label]) {
    // Add grouping events.
    let mut index = 0;
    while index < labels.len() {
        let label = &labels[index];
        match label.kind {
            LabelKind::Group => {
                citation::insert(tokenizer, label, None, &labels[..index]);
                index += 1;
                continue;
            }
            LabelKind::Tail { author, .. } => {
                citation::insert(tokenizer, label, Some(author), &labels[..index]);
                index += 1;
                continue;
            }
            _ => {}
        }
        let group_name = if label.kind == LabelKind::Footnote {
            Name::FootnoteCall
        } else if label.kind == LabelKind::Note {
            Name::Note
        } else if label.kind == LabelKind::Image {
            Name::Image
        } else if label.kind == LabelKind::Span {
            Name::Span
        } else {
            Name::Link
        };

        // If this is a fine link or span, which starts with a footnote start
        // that did not match, we need to inject the caret as text, where it
        // may be attention.
        let mut caret = vec![];
        let start_name = tokenizer.events[label.start.0].name;
        let span = label.kind == LabelKind::Span;

        // A bracketed span from an image start leaves its `!` as text before
        // it.
        if span && start_name == Name::LabelImage {
            let mark = vec![
                Event {
                    kind: Kind::Enter,
                    name: Name::Data,
                    point: tokenizer.events[label.start.0].point.clone(),
                    link: None,
                },
                Event {
                    kind: Kind::Exit,
                    name: Name::Data,
                    point: tokenizer.events[label.start.0 + 2].point.clone(),
                    link: None,
                },
            ];
            tokenizer.events[label.start.0].name = Name::LabelLink;
            tokenizer.events[label.start.1].name = Name::LabelLink;
            tokenizer.events[label.start.0].point =
                tokenizer.events[label.start.0 + 3].point.clone();
            // Remove the `!`: Enter:LabelImageMarker, Exit:LabelImageMarker.
            tokenizer.map.add(label.start.0 + 1, 2, vec![]);
            tokenizer.map.add(label.start.0, 0, mark);
        }

        if label.kind == LabelKind::UndefinedFootnote
            || (span && start_name == Name::FootnoteCallLabel)
        {
            // Add caret.
            caret.push(Event {
                kind: Kind::Enter,
                name: Name::AttentionSequence,
                // Enter:GfmFootnoteCallMarker.
                point: tokenizer.events[label.start.1 - 2].point.clone().clone(),
                link: None,
            });
            caret.push(Event {
                kind: Kind::Exit,
                name: Name::AttentionSequence,
                // Exit:GfmFootnoteCallMarker.
                point: tokenizer.events[label.start.1 - 1].point.clone(),
                link: None,
            });
            // Change and move label end.
            tokenizer.events[label.start.0].name = Name::LabelLink;
            tokenizer.events[label.start.1].name = Name::LabelLink;
            tokenizer.events[label.start.1].point = caret[0].point.clone();
            // Remove the caret.
            // Enter:GfmFootnoteCallMarker, Exit:GfmFootnoteCallMarker.
            tokenizer.map.add(label.start.1 - 2, 2, vec![]);
        }

        // Insert a group enter and label enter.
        tokenizer.map.add(
            label.start.0,
            0,
            vec![
                Event {
                    kind: Kind::Enter,
                    name: group_name,
                    point: tokenizer.events[label.start.0].point.clone(),
                    link: None,
                },
                Event {
                    kind: Kind::Enter,
                    name: Name::Label,
                    point: tokenizer.events[label.start.0].point.clone(),
                    link: None,
                },
            ],
        );

        // Empty events not allowed.
        // Though: if this was what looked like a footnote, but didn’t match,
        // it’s a link instead, and we need to inject the `^`.
        // The caret is the text's first, before its exit even when nothing
        // else is in it.
        if label.start.1 != label.end.0 || !caret.is_empty() {
            let mut enter = vec![Event {
                kind: Kind::Enter,
                name: Name::LabelText,
                point: tokenizer.events[label.start.1].point.clone(),
                link: None,
            }];
            enter.append(&mut caret);
            tokenizer.map.add_before(label.start.1 + 1, 0, enter);
            tokenizer.map.add(
                label.end.0,
                0,
                vec![Event {
                    kind: Kind::Exit,
                    name: Name::LabelText,
                    point: tokenizer.events[label.end.0].point.clone(),
                    link: None,
                }],
            );
        }

        // Insert a label exit.
        tokenizer.map.add(
            label.end.0 + 4,
            0,
            vec![Event {
                kind: Kind::Exit,
                name: Name::Label,
                point: tokenizer.events[label.end.0 + 3].point.clone(),
                link: None,
            }],
        );

        // Insert a group exit.
        tokenizer.map.add(
            label.end.1 + 1,
            0,
            vec![Event {
                kind: Kind::Exit,
                name: group_name,
                point: tokenizer.events[label.end.1].point.clone(),
                link: None,
            }],
        );

        index += 1;
    }
}

/// The bytes of a label start that are text when it is loose: all of it,
/// but the caret of a footnote start, which is attention.
fn start_bounds(events: &[Event], start: &LabelStart) -> (usize, usize) {
    let caret = events[start.start.0].name == Name::FootnoteCallLabel;
    let exit = if caret {
        start.start.1 - 2
    } else {
        start.start.1
    };
    (events[start.start.0].point.index, events[exit].point.index)
}

/// Remove loose label starts, which are markers with the state `state`
/// where that was not recorded before.
fn mark_as_data(tokenizer: &mut Tokenizer, events: &[LabelStart], state: Option<Name>) {
    let mut index = 0;

    while index < events.len() {
        if let Some(name) = state {
            let (from, to) = start_bounds(&tokenizer.events, &events[index]);
            let name = if tokenizer.parse_state.bytes[from] == b']' {
                Name::MarkerUnresolvedClose
            } else {
                name
            };
            tokenizer.mark(from, to, name);
        }
        let data_enter_index = events[index].start.0;
        let data_exit_index = events[index].start.1;
        // The caret of a footnote start is text, where it may be attention.
        let caret = tokenizer.events[data_enter_index].name == Name::FootnoteCallLabel;
        let data_end = if caret {
            data_exit_index - 2
        } else {
            data_exit_index
        };
        let mut list = vec![
            Event {
                kind: Kind::Enter,
                name: Name::Data,
                point: tokenizer.events[data_enter_index].point.clone(),
                link: None,
            },
            Event {
                kind: Kind::Exit,
                name: Name::Data,
                point: tokenizer.events[data_end].point.clone(),
                link: None,
            },
        ];
        if caret {
            list.push(Event {
                kind: Kind::Enter,
                name: Name::AttentionSequence,
                point: tokenizer.events[data_exit_index - 2].point.clone(),
                link: None,
            });
            list.push(Event {
                kind: Kind::Exit,
                name: Name::AttentionSequence,
                point: tokenizer.events[data_exit_index].point.clone(),
                link: None,
            });
        }

        tokenizer.map.add(
            data_enter_index,
            data_exit_index - data_enter_index + 1,
            list,
        );

        index += 1;
    }
}

/// Steps of this construct.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Start,
    After {
        end: usize,
    },
    ResourceStart,
    ResourceBefore,
    ResourceOpen,
    ResourceDestinationAfter,
    ResourceBetween,
    ResourceTitleAfter,
    ResourceEnd,
    Ok {
        end: usize,
    },
    Done {
        end: usize,
    },
    Nok,
    ReferenceFull,
    ReferenceFullAfter,
    ReferenceNone {
        end: usize,
    },
    ReferenceNotFull {
        end: usize,
    },
    ReferenceShortcut {
        end: usize,
    },
    Call {
        end: usize,
    },
    Unspan {
        end: usize,
        kind: LabelKind,
    },
    Cite {
        end: usize,
        tail: bool,
        defined: bool,
    },
    Reference {
        end: usize,
    },
    ReferenceCollapsed,
    ReferenceCollapsedOpen,
}

impl From<Step> for StateName {
    fn from(step: Step) -> StateName {
        StateName::LabelEnd(step)
    }
}

/// Run a step.
pub fn step(tokenizer: &mut Tokenizer, step: Step) -> State {
    match step {
        Step::Start => start(tokenizer),
        Step::After { end } => after(tokenizer, end),
        Step::ResourceStart => resource_start(tokenizer),
        Step::ResourceBefore => resource_before(tokenizer),
        Step::ResourceOpen => resource_open(tokenizer),
        Step::ResourceDestinationAfter => resource_destination_after(tokenizer),
        Step::ResourceBetween => resource_between(tokenizer),
        Step::ResourceTitleAfter => resource_title_after(tokenizer),
        Step::ResourceEnd => resource_end(tokenizer),
        Step::Ok { end } => ok(tokenizer, end),
        Step::Done { end } => done(tokenizer, end),
        Step::Nok => nok(tokenizer),
        Step::ReferenceFull => reference_full(tokenizer),
        Step::ReferenceFullAfter => reference_full_after(tokenizer),
        Step::ReferenceNone { end } => reference_none(tokenizer, end),
        Step::ReferenceNotFull { end } => reference_not_full(tokenizer, end),
        Step::ReferenceShortcut { end } => reference_shortcut(tokenizer, end),
        Step::Call { end } => call(tokenizer, end),
        Step::Unspan { end, kind } => unspan(tokenizer, end, kind),
        Step::Cite { end, tail, defined } => cite(tokenizer, end, tail, defined),
        Step::Reference { end } => reference(tokenizer, end),
        Step::ReferenceCollapsed => reference_collapsed(tokenizer),
        Step::ReferenceCollapsedOpen => reference_collapsed_open(tokenizer),
    }
}
