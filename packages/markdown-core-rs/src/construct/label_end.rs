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
use crate::construct::citation::{self, CiteScan, Cursor, Foot, Head, Part};
use crate::construct::parts;
use crate::construct::parts::space_or_tab_eol::space_or_tab_eol;
use crate::event::{Event, Kind, Name, Point};
use crate::resolve::Name as ResolveName;
use crate::session::tree::BareRole;
use crate::state::{Name as StateName, State};
use crate::subtokenize::Subresult;
use crate::tokenizer::{
    Author, Fallback, Fate, Floor, Label, LabelKind, LabelStart, Miss, Open, Shut, SpanEnds,
    Tokenizer,
};
use crate::util::{
    classes::normalize_label,
    constant::{LINK_REFERENCE_SIZE_MAX, RESOURCE_DESTINATION_BALANCE_MAX},
    skip,
    slice::{enter_of, label, label_within},
};
use std::borrow::Cow;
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
        tokenizer.lone.insert(at);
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

/// What the text holds from `from` to the event at `to`, at the level of
/// a bracket, and how much whitespace is between what its last section
/// holds and `to`.
fn stretch(tokenizer: &Tokenizer, from: Cursor, to: usize) -> (CiteScan, usize) {
    let events = &tokenizer.events;
    let bytes = tokenizer.parse_state.bytes;
    let sections = citation::sections(
        events,
        bytes,
        (&tokenizer.labels.pairs, &tokenizer.labels.shut),
        from,
        to,
    );
    // The end of the text is where its last event is.
    let last = to.min(events.len().saturating_sub(1));
    let inked = from.event < last && {
        let skip = from
            .byte
            .map_or(0, |byte| byte - events[from.event].point.index);
        let (written, _) = label_within(bytes, events, from.event, last, usize::MAX);
        written
            .iter()
            .skip(skip)
            .any(|byte| !matches!(byte, b'\t' | b' '))
    };
    // A stretch that holds none ends where it starts.
    let place = |cursor: Cursor| {
        cursor
            .byte
            .or_else(|| events.get(cursor.event).map(|event| event.point.index))
    };
    let held = match sections.as_slice() {
        [section] => Some(section.content.map_or(from, |(_, end)| end)),
        more => more
            .last()
            .and_then(|section| section.content)
            .map(|(_, end)| end),
    };
    let rest = held.zip(events.get(last)).map_or(0, |(end, stop)| {
        stop.point.index - place(end).unwrap_or(stop.point.index)
    });
    (CiteScan::of(&sections, inked), rest)
}

/// What the bracket of the innermost start that is open holds, up to the
/// `]` at the event `end`: a start of text before this one is told what
/// is between it and the text, and each bracket that the text closed
/// before is a bracket held in that.
fn holds(tokenizer: &Tokenizer, end: usize) -> CiteScan {
    let start = &tokenizer.labels.starts[tokenizer.labels.starts.len() - 1];
    let Some(outer) = start.outer else {
        return stretch(tokenizer, citation::whole(start.start.1 + 1), end).0;
    };
    let (from, before) = match tokenizer.labels.ends.last() {
        Some((_, after)) => (*after, outer.scan.combine(CiteScan::HELD)),
        None => (citation::whole(0), outer.scan),
    };
    before.combine(stretch(tokenizer, from, end).0)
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
    // The label of a start of text before this one is what the text
    // before holds after the start, which this text is told where that
    // could be of a label, and what this text holds up to the `]`.
    let most = LINK_REFERENCE_SIZE_MAX * 4;
    let outer = tokenizer.labels.starts[start_index].outer;
    let (written, whole) = match outer {
        None => label_within(
            tokenizer.parse_state.bytes,
            &tokenizer.events,
            start_pos.1,
            end,
            most,
        ),
        Some(outer) => {
            let lead = &tokenizer.brackets.lead;
            match (
                most.checked_sub(outer.reach),
                lead.len().checked_sub(outer.reach),
            ) {
                (Some(left), Some(from)) => {
                    let (own, whole) =
                        label_within(tokenizer.parse_state.bytes, &tokenizer.events, 0, end, left);
                    let mut all = lead[from..].to_vec();
                    all.extend_from_slice(&own);
                    (Cow::Owned(all), whole)
                }
                _ => (Cow::Borrowed(&[][..]), false),
            }
        }
    };
    let body = &*written;

    // An inline note holds more than spaces and tabs, and takes nothing
    // after it.
    if start_kind == LabelKind::Note {
        let hollow = !holds(tokenizer, end).has_non_blank;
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

    // The text that holds the `]` tells what the label of a start of
    // text before it is looked up as.
    let at = tokenizer.events[end].point.index;
    let tell = |tokenizer: &mut Tokenizer, id: &Option<String>| {
        tokenizer.brackets.ids.retain(|(other, _)| *other != at);
        if let (Some(_), Some(id)) = (outer, id) {
            tokenizer.brackets.ids.push((at, id.clone()));
        }
    };
    tell(tokenizer, &id);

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
        // The label of the link that it could be is its text from the
        // `^` on, which is looked up with none of the whitespace after
        // the `^`.
        let shown = id
            .is_some()
            .then(|| normalize_label(&format!("^{}", String::from_utf8_lossy(body))));
        tell(tokenizer, &shown);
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
    let scan = holds(tokenizer, end);
    let group = scan.is_cite_group();
    let outer = tokenizer.labels.starts[index].outer;
    if image {
        // An image that is none is its `!` and a bracket, which a group
        // takes (`![@a]`).
        if !group {
            tokenizer.keep_asked();
            return State::Redo(link);
        }
        // The `!` of a start of text before this one is in that text.
        if outer.is_none() {
            shriek(&mut tokenizer.events, &mut tokenizer.labels.starts[index]);
        }
        tokenizer.labels.starts[index].kind = LabelKind::Group;
        return State::Redo(StateName::LabelEnd(Step::Done { end }));
    }
    // The key right before the start, where the bracket could be its
    // tail. A tail that begins with `^` is left to its own bracket
    // syntax. A start of text before this one is told its key.
    // A key that ends the text before this one is right before a start
    // that starts the text: the text is told of it.
    let ahead = tokenizer
        .brackets
        .tailed
        .filter(|_| outer.is_none() && citation::leads(&tokenizer.events, bytes, place.0));
    let author = if tail && scan.is_tail() {
        match outer {
            Some(outer) => outer.author.then_some(None),
            None if bytes.get(tokenizer.events[place.1].point.index) == Some(&b'^') => None,
            None => citation::author(&tokenizer.events, bytes, place.0)
                .map(Some)
                .or(ahead.map(|_| None)),
        }
    } else {
        None
    };
    // A tail whose key is the first of a section around it is what it is
    // with no key: for a start of text before this one, and for a key of
    // text before this one, the text is told so; for one of this text,
    // the labels tell when they are resolved.
    let taken =
        outer.is_some_and(|outer| outer.taken) || (author == Some(None) && ahead == Some(true));
    if let Some(author) = author.filter(|_| !taken) {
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
            suffix: !scan.first_has_key,
        };
    } else if author.is_some() && defined && !inactive {
        tokenizer.keep_asked();
        return State::Redo(link);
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

/// Make the image start `start` its `!`, as data, and a link start.
fn shriek(events: &mut [Event], start: &mut LabelStart) {
    let enter = start.start.0;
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
    events[enter].name = Name::MarkerLiteral;
    events[enter + 1].kind = Kind::Exit;
    events[enter + 1].name = Name::MarkerLiteral;
    events[enter + 1].point = events[enter + 2].point.clone();
    events[enter + 2].kind = Kind::Enter;
    events[enter + 2].name = Name::LabelLink;
    events[enter + 5].name = Name::LabelLink;
    start.start.0 = enter + 2;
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
    // The brackets of an inline note: its `]` here, and its `^[` where it
    // is of this text ([`BareRole::NoteOpen`]).
    if label_start.kind == LabelKind::Note {
        let (_, byte) = tokenizer.labels.close;
        tokenizer.roles.insert(byte, BareRole::NoteClose);
        if label_start.outer.is_none() {
            let at = tokenizer.events[label_start.start.0].point.index;
            tokenizer.roles.insert(at, BareRole::NoteOpen);
        }
    }

    // If this is a link, we need to mark earlier link starts as no longer
    // viable for use (as they would otherwise contain a link).
    // These link starts are still looking for balanced closing brackets, so
    // we can’t remove them, but we can mark them.
    // An inline note holds its own links: they do not reach past it, and the
    // note is no link either.
    // A footnote call, a bracketed span and a citation are no links either.
    if walls(label_start.kind) {
        // Where the link starts, in the text that opens it.
        if label_start.outer.is_none() {
            let at = tokenizer.events[label_start.start.0].point.index;
            tokenizer.roles.insert(at, BareRole::Link);
        }
        // The starts of text before this one that the text is not told
        // of are below those it is: the link leaves none of them one, down
        // to the innermost inline note, unless a note of this text holds
        // the link.
        let mut index = tokenizer.labels.starts.len();
        let mut walled = false;
        while index > 0 {
            index -= 1;
            let label_start = &mut tokenizer.labels.starts[index];
            match label_start.kind {
                LabelKind::Note => {
                    walled = label_start.outer.is_none();
                    break;
                }
                LabelKind::Image => {}
                _ => label_start.inactive = true,
            }
        }
        if !walled {
            let closed = tokenizer.brackets.made.len() + usize::from(label_start.outer.is_some());
            tokenizer.brackets.marks = Some(closed);
            tokenizer.ends.shows |= SpanEnds::LABEL;
        }
    }

    // What the text holds of a label whose start is in text before it
    // starts after the `]` before this one that closed such a start, with
    // the bracket of that one held in the section that is open.
    // What a group or a tail that starts in text before this one holds
    // here starts after the last bracket that the text closed in it.
    let suffix = matches!(label_start.kind, LabelKind::Tail { suffix: true, .. });
    let outer = label_start.outer.map(|outer| {
        let floor = Floor {
            scan: outer.scan,
            suffix,
        };
        match tokenizer.labels.ends.last() {
            Some((_, after)) => (*after, floor.held(true)),
            None => (citation::whole(0), floor.held(false)),
        }
    });
    if label_start.outer.is_some() {
        let after = citation::whole(tokenizer.events.len());
        tokenizer.labels.ends.push((end, after));
        tokenizer.brackets.made.push(Fate::Formed(label_start.kind));
        tokenizer.ends.shows |= SpanEnds::LABEL;
    }
    tokenizer.labels.pairs.push(Label {
        kind: label_start.kind,
        start: label_start.start,
        end: (end, tokenizer.events.len() - 1),
        outer,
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
    // The markers of the title of a resource that did not form have the
    // state of its `(`.
    let quotes = core::mem::take(&mut tokenizer.labels.quotes);
    let quotes = quotes
        .into_iter()
        .filter(|at| resource && missed.is_some() && *at > byte);
    let unclosed = missed.is_some_and(|missed| missed.miss == Miss::Exhausted);
    // What the end of the text stopped waits for what could end it, but
    // for what scans, which waits for what it scans for alone.
    if missed.is_some_and(|missed| missed.miss == Miss::Exhausted && !missed.scans) {
        tokenizer.ends.offers |= SpanEnds::waits(b']');
    }
    if unclosed {
        tokenizer.mark(
            byte,
            byte + 1 + usize::from(opens),
            Name::MarkerUnclosedInner,
        );
        // The brackets pair, and a definition of their text makes a link
        // of them whatever the end of the text stopped after them.
        tokenizer.roles.insert(byte, BareRole::Close);
        for at in quotes {
            tokenizer.mark(at, at + 1, Name::MarkerUnclosedInner);
        }
    } else {
        tokenizer.mark(byte, byte + 1, Name::MarkerUnresolvedClose);
        tokenizer.roles.insert(byte, BareRole::Close);
        if resource && missed.is_some() {
            tokenizer.mark(byte + 1, byte + 2, Name::MarkerLiteral);
        }
        for at in quotes {
            tokenizer.mark(at, at + 1, Name::MarkerLiteral);
        }
    }
    let name = if unclosed {
        Name::MarkerUnclosed
    } else {
        Name::MarkerUnresolvedOpen
    };
    // A start of text before this one is told what it is, where it is.
    if start.outer.is_some() {
        tokenizer.labels.ends.push((
            end,
            Cursor {
                event: end,
                byte: Some(byte + 1),
            },
        ));
        tokenizer.brackets.made.push(Fate::Shut(name));
        tokenizer.ends.shows |= SpanEnds::LABEL;
        return State::Nok;
    }
    tokenizer.labels.shut.push(Shut {
        start: start.start.0,
        end,
        byte,
    });
    // The start is behind: what it is goes with it, to where the labels
    // are resolved.
    tokenizer.labels.loose.push((start, name));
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
            tokenizer.opened();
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
    // A destination that the end of the input stopped scans for what
    // ends it: it reads each other byte as it is.
    let raw = tokenizer
        .events
        .len()
        .checked_sub(2)
        .is_some_and(|at| tokenizer.events[at].name == Name::ResourceDestinationRaw);
    if tokenizer.current.is_none() && raw {
        tokenizer.exhaust_in(SpanEnds::DEST)
    } else if matches!(tokenizer.current, Some(b'\t' | b'\n' | b' ')) {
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
        _ => tokenizer.stop(),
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
        _ => tokenizer.stop(),
    }
}

/// Resolve images, links, and footnotes.
///
/// This turns matching label starts and label ends into links, images, and
/// footnotes, and turns unmatched label starts back into data.
pub fn resolve(tokenizer: &mut Tokenizer) -> Option<Subresult> {
    // What each stretch of the text holds, and what each start that is
    // open could be the tail of, as the text is before its labels are
    // nodes.
    if tokenizer.brackets.tells {
        tell(tokenizer);
    }
    let authors = authors(tokenizer);
    let last = last_author(tokenizer);
    let mut labels = tokenizer.labels.pairs.split_off(0);
    let mut starts = tokenizer.labels.starts.split_off(0);
    starts.retain(|start| start.outer.is_none());
    // Handle loose starts: one that no `]` followed is unclosed, and what
    // one that a `]` followed is was recorded at that `]`. A `]` of text
    // after this one could close the one: where it does, the text is
    // told what the start is.
    let mut fates = Vec::with_capacity(starts.len());
    for (place, start) in starts.iter_mut().enumerate() {
        tokenizer.ends.offers |= SpanEnds::LABEL;
        tokenizer.brackets.open.push(Open {
            kind: start.kind,
            inactive: start.inactive,
            end: tokenizer.events[start.start.1].point.index,
            rest: 0,
            author: authors[place],
        });
        let fate = tokenizer.brackets.fates.get(place).copied().flatten();
        // The `!` of an image start that is a group is text.
        if fate == Some(Fate::Formed(LabelKind::Group)) && start.kind == LabelKind::Image {
            shriek(&mut tokenizer.events, start);
        }
        fates.push(fate);
    }
    // The key that ends the text is one that the bracket which starts the
    // text after could be the tail of: where it is, the text is told so,
    // after what it is told of its starts.
    tokenizer.brackets.author = last.map(|(_, author)| author);
    if last.is_some() {
        tokenizer.ends.offers |= SpanEnds::KEY;
    }
    let tailed = last.map(|(key, _)| key).filter(|_| {
        matches!(
            tokenizer.brackets.fates.get(starts.len()),
            Some(Some(Fate::Formed(LabelKind::Tail { .. })))
        )
    });
    // What the text holds of each group and each tail that starts or
    // ends in other text, the innermost last.
    let mut parts = vec![];
    if let Some(floor) = tokenizer.brackets.floor {
        let after = tokenizer.labels.ends.last().map(|(_, after)| *after);
        parts.push(Part {
            from: after.unwrap_or(citation::whole(0)),
            to: tokenizer.events.len(),
            head: Head::Before {
                held: floor.held(after.is_some()),
            },
            foot: Foot::After,
        });
    }
    // The events that enter the node of each start that text after this
    // one closes: what is inserted where one is goes around it.
    let mut enters = vec![];
    for ((start, fate), author) in starts.iter().zip(&fates).zip(&authors) {
        let bytes = tokenizer.parse_state.bytes;
        let head = match fate {
            Some(Fate::Formed(LabelKind::Group)) => Head::Group(start.start.0),
            Some(Fate::Formed(LabelKind::Tail { suffix, .. })) => {
                match citation::author(&tokenizer.events, bytes, start.start.0) {
                    Some(key) => {
                        if *suffix {
                            suffix_marker(&mut tokenizer.events, start.start.0);
                        }
                        Head::Tail(key, *suffix)
                    }
                    // The tail of the key that ends the text before this
                    // one: its cite enters there.
                    None if *author == Some(Author::Ahead) => {
                        if *suffix {
                            suffix_marker(&mut tokenizer.events, start.start.0);
                        }
                        tokenizer.brackets.mute.0 = true;
                        Head::Past(*suffix)
                    }
                    None => Head::Group(start.start.0),
                }
            }
            Some(Fate::Formed(_)) => {
                enters.push(start.start.0);
                continue;
            }
            _ => continue,
        };
        enters.push(match head {
            Head::Tail(key, _) => key,
            _ => start.start.0,
        });
        parts.push(Part {
            from: citation::whole(start.start.1 + 1),
            to: tokenizer.events.len(),
            head,
            foot: Foot::After,
        });
    }
    // The tail of the key that ends the text holds nothing of the text:
    // its cite enters at the key, with the citation of the key, which
    // goes on where the text ends: the text after tells where it ends.
    if let Some(key) = tailed {
        let end = tokenizer.events.len();
        tokenizer.brackets.mute.1 = true;
        enters.push(key);
        parts.push(Part {
            from: citation::whole(end),
            to: end,
            head: Head::Tail(key, true),
            foot: Foot::After,
        });
    }
    tokenizer.labels.ends.clear();
    // Inject labels.
    let dropped = settle(tokenizer, &mut labels, &parts);
    insert_labels(tokenizer, &labels, &enters);
    // The node of a start ends where the text does, around the nodes of
    // the starts after it: the innermost first, and what the text is in
    // last. A start that is text is marked so after those: what a
    // citation enters or exits where the start is, is before it.
    let end = tokenizer.events.len();
    let mut texts = vec![];
    let mut far = parts.iter().rev();
    if tailed.is_some() {
        if let Some(part) = far.next() {
            citation::insert(tokenizer, part, &labels, &enters);
        }
    }
    for (start, fate) in starts.iter().zip(&fates).rev() {
        match fate {
            Some(Fate::Formed(LabelKind::Group | LabelKind::Tail { .. })) => {
                if let Some(part) = far.next() {
                    citation::insert(tokenizer, part, &labels, &enters);
                }
            }
            Some(Fate::Formed(kind)) => {
                // An inline note or a link that ends in text after this
                // one starts here.
                let at = tokenizer.events[start.start.0].point.index;
                if *kind == LabelKind::Note {
                    tokenizer.roles.insert(at, BareRole::NoteOpen);
                } else if walls(*kind) {
                    tokenizer.roles.insert(at, BareRole::Link);
                }
                let point = tokenizer.events[end - 1].point.clone();
                enter_label(tokenizer, *kind, start.start, true);
                tokenizer.map.add(
                    end,
                    0,
                    vec![
                        bare(Kind::Exit, Name::LabelText, &point),
                        bare(Kind::Exit, Name::Label, &point),
                        bare(Kind::Exit, node_of(*kind), &point),
                    ],
                );
                tokenizer.halves.1 += 3;
            }
            Some(Fate::Shut(name)) => texts.push((start, *name, true)),
            None => texts.push((start, Name::MarkerUnclosed, false)),
        }
    }
    if let Some(part) = far.next() {
        citation::insert(tokenizer, part, &labels, &enters);
    }
    for (start, name, paired) in texts {
        mark_as_text(tokenizer, start, name, paired);
    }
    for start in &dropped {
        mark_as_text(tokenizer, start, Name::MarkerUnresolvedOpen, true);
    }
    for (start, name) in tokenizer.labels.loose.split_off(0) {
        mark_as_text(tokenizer, &start, name, true);
    }
    tokenizer.labels.shut.clear();

    tokenizer.map.consume(&mut tokenizer.events);
    None
}

/// Tell what each stretch of the text holds, between the `]` that closed
/// starts of text before it and the starts that it leaves open, and how
/// much whitespace it ends with.
fn tell(tokenizer: &mut Tokenizer) {
    let mut list = Vec::new();
    let mut from = citation::whole(0);
    for (end, after) in &tokenizer.labels.ends {
        list.push(stretch(tokenizer, from, *end).0);
        from = *after;
    }
    let own = tokenizer.labels.starts.iter();
    for start in own.filter(|start| start.outer.is_none()) {
        list.push(stretch(tokenizer, from, start.start.0).0);
        from = citation::whole(start.start.1 + 1);
    }
    let (scan, rest) = stretch(tokenizer, from, tokenizer.events.len());
    list.push(scan);
    tokenizer.brackets.spans = list;
    tokenizer.brackets.rest = rest;
}

/// The key right before each start of the text that is open, where it
/// could be the tail of that key: a link start with no `^` after it.
fn authors(tokenizer: &Tokenizer) -> Vec<Option<Author>> {
    let bytes = tokenizer.parse_state.bytes;
    let events = &tokenizer.events;
    let mut list = Vec::new();
    // Where the stretch that each start is in starts, and whether that
    // is where a bracket of the text does.
    let mut from = match tokenizer.labels.ends.last() {
        Some((_, after)) => (*after, false),
        None => (citation::whole(0), false),
    };
    let own = tokenizer.labels.starts.iter();
    for start in own.filter(|start| start.outer.is_none()) {
        let key = Some(start)
            .filter(|start| {
                start.kind == LabelKind::Link
                    && bytes.get(events[start.start.1].point.index) != Some(&b'^')
            })
            .and_then(|start| citation::author(events, bytes, start.start.0));
        // A start that starts the text is right after the key that ends
        // the text before, which the text is told of.
        let ahead = tokenizer.brackets.tailed.is_some()
            && start.kind == LabelKind::Link
            && bytes.get(events[start.start.1].point.index) != Some(&b'^')
            && citation::leads(events, bytes, start.start.0);
        if key.is_none() && ahead {
            list.push(Some(Author::Ahead));
            from = (citation::whole(start.start.1 + 1), true);
            continue;
        }
        list.push(key.map(|key| {
            let sections = citation::sections(
                events,
                bytes,
                (&tokenizer.labels.pairs, &tokenizer.labels.shut),
                from.0,
                start.start.0,
            );
            let first = sections.last().and_then(|section| section.key) == Some(key);
            match (first, sections.len() > 1 || from.1) {
                (false, _) => Author::Rest,
                (true, true) => Author::First,
                (true, false) => Author::Open,
            }
        }));
        from = (citation::whole(start.start.1 + 1), true);
    }
    list
}

/// The key that ends the text, past spaces and tabs, with no start of the
/// text open after it, and what it is among the keys of the bracket that
/// it is in: a bracket that starts the text after could be its tail.
fn last_author(tokenizer: &Tokenizer) -> Option<(usize, Author)> {
    let bytes = tokenizer.parse_state.bytes;
    let events = &tokenizer.events;
    let key = citation::author(events, bytes, events.len())?;
    // Where the stretch that the key is in starts, and whether that is
    // where a bracket of the text does.
    let mut own = tokenizer.labels.starts.iter();
    let from = match own.rfind(|start| start.outer.is_none()) {
        Some(start) if start.start.0 > key => return None,
        Some(start) => (citation::whole(start.start.1 + 1), true),
        None => match tokenizer.labels.ends.last() {
            Some((_, after)) => (*after, false),
            None => (citation::whole(0), false),
        },
    };
    let sections = citation::sections(
        events,
        bytes,
        (&tokenizer.labels.pairs, &tokenizer.labels.shut),
        from.0,
        events.len(),
    );
    let first = sections.last().and_then(|section| section.key) == Some(key);
    Some((
        key,
        match (first, sections.len() > 1 || from.1) {
            (false, _) => Author::Rest,
            (true, true) => Author::First,
            (true, false) => Author::Open,
        },
    ))
}

/// Settle citation tails, from the outside in: a tail whose key is the
/// referent of a group around it is what it is without the key. `parts`
/// are what the text holds of the groups and tails that start or end in
/// other text, which are around those of the text.
/// Returns the starts and ends of tails that are then brackets as text,
/// which are taken out of `labels`.
fn settle(tokenizer: &Tokenizer, labels: &mut Vec<Label>, parts: &[Part]) -> Vec<LabelStart> {
    let events = &tokenizer.events;
    let bytes = tokenizer.parse_state.bytes;
    let shut = &tokenizer.labels.shut;
    let mut referents = BTreeSet::new();
    // The first key of each section, from `from` to the event at `to`:
    // a section that goes on from text before this one, where it has
    // its key (`held`), has none of this text.
    let cited = |pairs: &[Label], (from, held): (Cursor, bool), to: usize| {
        citation::sections(events, bytes, (pairs, shut), from, to)
            .into_iter()
            .skip(usize::from(held))
            .filter_map(|section| section.key)
            .collect::<Vec<usize>>()
    };
    for part in parts {
        let held = matches!(part.head, Head::Before { held: true } | Head::Past(true));
        referents.extend(cited(labels, (part.from, held), part.to));
    }
    for label in labels.iter() {
        if let (Some(outer), LabelKind::Group | LabelKind::Tail { .. }) = (label.outer, label.kind)
        {
            referents.extend(cited(labels, outer, label.end.0));
        }
    }
    let mut dropped = vec![];
    let mut index = labels.len();
    while index > 0 {
        index -= 1;
        if labels[index].outer.is_some() {
            continue;
        }
        if let LabelKind::Tail {
            author, fallback, ..
        } = labels[index].kind
        {
            if author.is_some_and(|author| referents.contains(&author)) {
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
                                outer: None,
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
            referents.extend(cited(
                &labels[..index],
                (citation::whole(labels[index].start.1 + 1), false),
                labels[index].end.0,
            ));
        }
    }
    dropped
}

/// The name of the node of a label of `kind`.
fn node_of(kind: LabelKind) -> Name {
    match kind {
        LabelKind::Footnote => Name::FootnoteCall,
        LabelKind::Note => Name::Note,
        LabelKind::Image => Name::Image,
        LabelKind::Span => Name::Span,
        _ => Name::Link,
    }
}

impl LabelKind {
    /// Whether the node of a label of the kind is a link.
    pub fn links(self) -> bool {
        !matches!(self, LabelKind::Group | LabelKind::Tail { .. }) && node_of(self) == Name::Link
    }
}

/// An event with no bytes at `point`.
fn bare(kind: Kind, name: Name, point: &Point) -> Event {
    Event {
        kind,
        name,
        point: point.clone(),
        link: None,
    }
}

/// Enter the node of a label of `kind` at its start `start`, and its
/// label, and then its text, when it holds some (`holds`) or its caret is
/// text. Tells whether the text is entered.
fn enter_label(
    tokenizer: &mut Tokenizer,
    kind: LabelKind,
    start: (usize, usize),
    holds: bool,
) -> bool {
    // If this is a fine link or span, which starts with a footnote start
    // that did not match, we need to inject the caret as text, where it
    // may be attention.
    let mut caret = vec![];
    let start_name = tokenizer.events[start.0].name;
    let span = kind == LabelKind::Span;

    // A bracketed span from an image start leaves its `!` as text before
    // it.
    if span && start_name == Name::LabelImage {
        let mark = vec![
            bare(
                Kind::Enter,
                Name::MarkerLiteral,
                &tokenizer.events[start.0].point,
            ),
            bare(
                Kind::Exit,
                Name::MarkerLiteral,
                &tokenizer.events[start.0 + 2].point,
            ),
        ];
        tokenizer.events[start.0].name = Name::LabelLink;
        tokenizer.events[start.1].name = Name::LabelLink;
        tokenizer.events[start.0].point = tokenizer.events[start.0 + 3].point.clone();
        // Remove the `!`: Enter:LabelImageMarker, Exit:LabelImageMarker.
        tokenizer.map.add(start.0 + 1, 2, vec![]);
        tokenizer.map.add(start.0, 0, mark);
    }

    if kind == LabelKind::UndefinedFootnote || (span && start_name == Name::FootnoteCallLabel) {
        // Add caret.
        // Enter:GfmFootnoteCallMarker.
        caret.push(bare(
            Kind::Enter,
            Name::AttentionSequence,
            &tokenizer.events[start.1 - 2].point,
        ));
        // Exit:GfmFootnoteCallMarker.
        caret.push(bare(
            Kind::Exit,
            Name::AttentionSequence,
            &tokenizer.events[start.1 - 1].point,
        ));
        // Change and move label end.
        tokenizer.events[start.0].name = Name::LabelLink;
        tokenizer.events[start.1].name = Name::LabelLink;
        tokenizer.events[start.1].point = caret[0].point.clone();
        // Remove the caret.
        // Enter:GfmFootnoteCallMarker, Exit:GfmFootnoteCallMarker.
        tokenizer.map.add(start.1 - 2, 2, vec![]);
    }

    // Insert a group enter and label enter.
    let point = tokenizer.events[start.0].point.clone();
    tokenizer.map.add(
        start.0,
        0,
        vec![
            bare(Kind::Enter, node_of(kind), &point),
            bare(Kind::Enter, Name::Label, &point),
        ],
    );

    // Empty events not allowed.
    // Though: if this was what looked like a footnote, but didn’t match,
    // it’s a link instead, and we need to inject the `^`.
    // The caret is the text's first, before its exit even when nothing
    // else is in it.
    let text = holds || !caret.is_empty();
    if text {
        let mut enter = vec![bare(
            Kind::Enter,
            Name::LabelText,
            &tokenizer.events[start.1].point,
        )];
        enter.append(&mut caret);
        tokenizer.map.add_before(start.1 + 1, 0, enter);
    }
    text
}

/// Inject links/images/footnotes.
fn insert_labels(tokenizer: &mut Tokenizer, labels: &[Label], enters: &[usize]) {
    // Add grouping events.
    for (index, label) in labels.iter().enumerate() {
        let head = match (label.kind, label.outer) {
            (LabelKind::Group | LabelKind::Tail { .. }, Some((_, held))) => {
                Some(Head::Before { held })
            }
            (LabelKind::Group, None) => Some(Head::Group(label.start.0)),
            (
                LabelKind::Tail {
                    author: Some(author),
                    suffix,
                    ..
                },
                None,
            ) => Some(Head::Tail(author, suffix)),
            // The tail of the key that ends the text before this one:
            // its cite enters there, with the citation of that key,
            // which the first section goes on as the suffix of, or
            // which ends where this text starts.
            (LabelKind::Tail { suffix, .. }, None) => {
                tokenizer.brackets.heads = Some(suffix);
                tokenizer.brackets.mute.0 = true;
                Some(Head::Past(suffix))
            }
            _ => None,
        };
        if let Some(head) = head {
            if let LabelKind::Tail { suffix: true, .. } = label.kind {
                if label.outer.is_none() {
                    suffix_marker(&mut tokenizer.events, label.start.0);
                }
                suffix_marker(&mut tokenizer.events, label.end.0);
            }
            let part = Part {
                from: label
                    .outer
                    .map_or(citation::whole(label.start.1 + 1), |(from, _)| from),
                to: label.end.0,
                head,
                foot: Foot::Close(label.end.1),
            };
            citation::insert(tokenizer, &part, &labels[..index], enters);
            continue;
        }
        let group_name = node_of(label.kind);

        let text = if label.outer.is_some() {
            // The start is in text before this one: the node starts where
            // this text does, around the nodes that such starts after it
            // open, which close before it does.
            let point = tokenizer.events[0].point.clone();
            tokenizer.map.add_before(
                0,
                0,
                vec![
                    bare(Kind::Enter, group_name, &point),
                    bare(Kind::Enter, Name::Label, &point),
                    bare(Kind::Enter, Name::LabelText, &point),
                ],
            );
            tokenizer.halves.0 += 3;
            true
        } else {
            enter_label(
                tokenizer,
                label.kind,
                label.start,
                label.start.1 != label.end.0,
            )
        };
        if text {
            tokenizer.map.add(
                label.end.0,
                0,
                vec![bare(
                    Kind::Exit,
                    Name::LabelText,
                    &tokenizer.events[label.end.0].point,
                )],
            );
        }

        // Insert a label exit.
        tokenizer.map.add(
            label.end.0 + 4,
            0,
            vec![bare(
                Kind::Exit,
                Name::Label,
                &tokenizer.events[label.end.0 + 3].point,
            )],
        );

        // Insert a group exit.
        tokenizer.map.add(
            label.end.1 + 1,
            0,
            vec![bare(
                Kind::Exit,
                group_name,
                &tokenizer.events[label.end.1].point,
            )],
        );
    }
}

/// The bracket of the label start or the label end that enters at `enter`
/// is one of a tail whose first section is the suffix of its key.
fn suffix_marker(events: &mut [Event], enter: usize) {
    for event in &mut events[enter + 1..=enter + 2] {
        event.name = Name::CitationSuffixMarker;
    }
}

/// What the `[` of a pair of brackets of no construct whose start is
/// `start` is ([`BareRole::Open`]): `plain` where it is `[` alone. What
/// a pair is, is of its start alone, whatever the piece of its `]` is.
fn open_role(start: &LabelStart, plain: bool) -> BareRole {
    BareRole::Open {
        plain,
        embed: start.kind == LabelKind::Image,
        link: start.kind != LabelKind::Note,
        // A footnote start that is of a pair of no construct is one that
        // no footnote is defined for: its `]` reads it as a link start,
        // whatever piece that is in.
        caret: matches!(
            start.kind,
            LabelKind::Footnote | LabelKind::UndefinedFootnote
        ),
    }
}

/// Whether a link of `kind` that formed leaves the starts before it no
/// link: a link does, but an image, a footnote call, an inline note, a
/// bracketed span and a citation do not.
fn walls(kind: LabelKind) -> bool {
    !matches!(
        kind,
        LabelKind::Image
            | LabelKind::Footnote
            | LabelKind::Note
            | LabelKind::Span
            | LabelKind::Group
            | LabelKind::Tail { .. }
    )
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

/// Make the loose label start `start` text: a marker named `name`, which
/// tells what it could have been. A start that a `]` `paired` with is
/// told as a bracket of no construct ([`BareRole`]), whether what came
/// after the `]` was unresolved or stopped by the end of the text.
fn mark_as_text(tokenizer: &mut Tokenizer, start: &LabelStart, name: Name, paired: bool) {
    let (from, _) = start_bounds(&tokenizer.events, start);
    let name = if tokenizer.parse_state.bytes[from] == b']' {
        Name::MarkerUnresolvedClose
    } else {
        name
    };
    let role = if name == Name::MarkerUnresolvedClose {
        BareRole::Close
    } else {
        open_role(start, tokenizer.parse_state.bytes[from] == b'[')
    };
    if matches!(
        name,
        Name::MarkerUnresolvedOpen | Name::MarkerUnresolvedClose
    ) || (paired && name == Name::MarkerUnclosed)
    {
        tokenizer.roles.insert(from, role);
    }
    let enter = start.start.0;
    let exit = start.start.1;
    // The caret of a footnote start is text, where it may be attention.
    let caret = tokenizer.events[enter].name == Name::FootnoteCallLabel;
    let end = if caret { exit - 2 } else { exit };
    let mut list = vec![
        Event {
            kind: Kind::Enter,
            name,
            point: tokenizer.events[enter].point.clone(),
            link: None,
        },
        Event {
            kind: Kind::Exit,
            name,
            point: tokenizer.events[end].point.clone(),
            link: None,
        },
    ];
    if caret {
        list.push(Event {
            kind: Kind::Enter,
            name: Name::AttentionSequence,
            point: tokenizer.events[exit - 2].point.clone(),
            link: None,
        });
        list.push(Event {
            kind: Kind::Exit,
            name: Name::AttentionSequence,
            point: tokenizer.events[exit].point.clone(),
            link: None,
        });
    }
    tokenizer.map.add(enter, exit - enter + 1, list);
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
