//! GFM: Footnote definition occurs in the [document][] content type.
//!
//! ## Grammar
//!
//! Footnote definitions form with the following BNF
//! (<small>see [construct][crate::construct] for character groups</small>):
//!
//! ```bnf
//! ; Restriction: `label` must start with `^` (and not be empty after it).
//! ; See the `label` construct for the BNF of that part.
//! gfm_footnote_definition_start ::= label ':' *space_or_tab
//!
//! ; Restriction: blank line allowed.
//! gfm_footnote_definition_cont ::= 4(space_or_tab)
//! ```
//!
//! Further lines that are not prefixed with `footnote_definition_cont`
//! cause the footnote definition to be exited, except when those lines are
//! lazy continuation or blank.
//! Like so many things in markdown, footnote definition too are complex.
//! See [*§ Phase 1: block structure* in `CommonMark`][commonmark_block] for
//! more on parsing details.
//!
//! See [`label`][label] for grammar, notes, and recommendations on that part.
//!
//! The `label` part is interpreted as the [string][string] content type.
//! That means that [character escapes][character_escape] and
//! [character references][character_reference] are allowed.
//!
//! Definitions match to calls through identifiers.
//! To match, both labels must be equal after normalizing with
//! [`normalize_label`][].
//! One definition can match to multiple calls.
//! Multiple definitions with the same, normalized, identifier are ignored: the
//! first definition is preferred.
//! To illustrate, the definition with the content of `x` wins:
//!
//! ```markdown
//! [^a]: x
//! [^a]: y
//!
//! [^a]
//! ```
//!
//! Importantly, while labels *can* include [string][string] content (character
//! escapes and character references), these are not considered when matching.
//! To illustrate, neither definition matches the call:
//!
//! ```markdown
//! [^a&amp;b]: x
//! [^a\&b]: y
//!
//! [^a&b]
//! ```
//!
//! Because footnote definitions are containers (like block quotes and list
//! items), they can contain more footnote definitions, and they can include
//! calls to themselves.
//!
//! ## HTML
//!
//! GFM footnote definitions do not, on their own, relate to anything in HTML.
//! When matched with a [label end][label_end], which in turns matches to a
//! [GFM label start (footnote)][label_start_footnote], the definition
//! relates to several elements in HTML.
//!
//! When one or more definitions are called, a footnote section is generated
//! at the end of the document, using `<section>`, `<h2>`, and `<ol>` elements:
//!
//! ```html
//! <section data-footnotes="" class="footnotes"><h2 id="footnote-label" class="sr-only">Footnotes</h2>
//! <ol>…</ol>
//! </section>
//! ```
//!
//! Each definition is generated as a `<li>` in the `<ol>`, in the order they
//! were first called:
//!
//! ```html
//! <li id="user-content-fn-1">…</li>
//! ```
//!
//! Backreferences are injected at the end of the first paragraph, or, when
//! there is no paragraph, at the end of the definition.
//! When a definition is called multiple times, multiple backreferences are
//! generated.
//! Further backreferences use an extra counter in the `href` attribute and
//! visually in a `<span>` after `↩`.
//!
//! ```html
//! <a href="#user-content-fnref-1" data-footnote-backref="" class="data-footnote-backref" aria-label="Back to content">↩</a> <a href="#user-content-fnref-1-2" data-footnote-backref="" class="data-footnote-backref" aria-label="Back to content">↩<sup>2</sup></a>
//! ```
//!
//! See
//! [*§ 4.5.1 The `a` element*][html_a],
//! [*§ 4.3.6 The `h1`, `h2`, `h3`, `h4`, `h5`, and `h6` elements*][html_h],
//! [*§ 4.4.8 The `li` element*][html_li],
//! [*§ 4.4.5 The `ol` element*][html_ol],
//! [*§ 4.4.1 The `p` element*][html_p],
//! [*§ 4.3.3 The `section` element*][html_section], and
//! [*§ 4.5.19 The `sub` and `sup` elements*][html_sup]
//! in the HTML spec for more info.
//!
//! ## Recommendation
//!
//! When authoring markdown with footnotes, it’s recommended to use words
//! instead of numbers (or letters or anything with an order) as calls.
//! That makes it easier to reuse and reorder footnotes.
//!
//! It’s recommended to place footnotes definitions at the bottom of the document.
//!
//! ## Bugs
//!
//! GitHub’s own algorithm to parse footnote definitions contains several bugs.
//! These are not present in this project.
//! The issues relating to footnote definitions are:
//!
//! * [Footnote reference call identifiers are trimmed, but definition identifiers aren’t](https://github.com/github/cmark-gfm/issues/237)\
//!   — initial and final whitespace in labels causes them not to match
//! * [Footnotes are matched case-insensitive, but links keep their casing, breaking them](https://github.com/github/cmark-gfm/issues/239)\
//!   — using uppercase (or any character that will be percent encoded) in identifiers breaks links
//! * [Colons in footnotes generate links w/o `href`](https://github.com/github/cmark-gfm/issues/250)\
//!   — colons in identifiers generate broken links
//! * [Character escape of `]` does not work in footnote identifiers](https://github.com/github/cmark-gfm/issues/240)\
//!   — some character escapes don’t work
//! * [Footnotes in links are broken](https://github.com/github/cmark-gfm/issues/249)\
//!   — while `CommonMark` prevents links in links, GitHub does not prevent footnotes (which turn into links) in links
//! * [Footnote-like brackets around image, break that image](https://github.com/github/cmark-gfm/issues/275)\
//!   — images can’t be used in what looks like a footnote call
//! * [GFM footnotes: line ending in footnote definition label causes text to disappear](https://github.com/github/cmark-gfm/issues/282)\
//!   — line endings in footnote definitions cause text to disappear
//!
//! ## Tokens
//!
//! * [`DefinitionMarker`][Name::DefinitionMarker]
//! * [`FootnoteDefinition`][Name::FootnoteDefinition]
//! * [`FootnoteDefinitionLabel`][Name::FootnoteDefinitionLabel]
//! * [`FootnoteDefinitionLabelMarker`][Name::FootnoteDefinitionLabelMarker]
//! * [`FootnoteDefinitionLabelText`][Name::FootnoteDefinitionLabelText]
//! * [`FootnoteDefinitionMarker`][Name::FootnoteDefinitionMarker]
//! * [`FootnoteDefinitionPrefix`][Name::FootnoteDefinitionPrefix]
//! * [`SpaceOrTab`][Name::SpaceOrTab]
//!
//! ## References
//!
//! * [`micromark-extension-gfm-footnote`](https://github.com/micromark/micromark-extension-gfm-footnote)
//!
//! > 👉 **Note**: Footnotes are not specified in GFM yet.
//! > See [`github/cmark-gfm#270`](https://github.com/github/cmark-gfm/issues/270)
//! > for the related issue.
//!
//! [document]: crate::construct::document
//! [plain]: crate::construct::plain
//! [character_reference]: crate::construct::character_reference
//! [character_escape]: crate::construct::character_escape
//! [label]: crate::construct::parts::label
//! [label_end]: crate::construct::label_end
//! [label_start_footnote]: crate::construct::label_start_footnote
//! [commonmark_block]: https://spec.commonmark.org/0.31/#phase-1-block-structure
//! [html_a]: https://html.spec.whatwg.org/multipage/text-level-semantics.html#the-a-element
//! [html_h]: https://html.spec.whatwg.org/multipage/sections.html#the-h1,-h2,-h3,-h4,-h5,-and-h6-elements
//! [html_li]: https://html.spec.whatwg.org/multipage/grouping-content.html#the-li-element
//! [html_ol]: https://html.spec.whatwg.org/multipage/grouping-content.html#the-ol-element
//! [html_p]: https://html.spec.whatwg.org/multipage/grouping-content.html#the-p-element
//! [html_section]: https://html.spec.whatwg.org/multipage/sections.html#the-section-element
//! [html_sup]: https://html.spec.whatwg.org/multipage/text-level-semantics.html#the-sub-and-sup-elements
//! [`normalize_label`]: crate::util::classes::normalize_label

use crate::construct::blank_line;
use crate::construct::parts::space_or_tab::{
    space_or_tab_min_max, space_or_tab_with_options, Options as SpaceOrTabOptions,
};
use crate::event::{Content, Link, Name};
use crate::state::{Name as StateName, State};
use crate::tokenizer::Tokenizer;
use crate::util::{
    classes::normalize_label,
    constant::{LINK_REFERENCE_SIZE_MAX, TAB_SIZE},
    skip,
    slice::{Position, Slice},
};

/// Start of GFM footnote definition.
///
/// ```markdown
/// > | [^a]: b
///     ^
/// ```
fn start(tokenizer: &mut Tokenizer) -> State {
    tokenizer.enter(Name::FootnoteDefinition);

    if matches!(tokenizer.current, Some(b'\t' | b' ')) {
        tokenizer.attempt(
            State::Next(StateName::FootnoteDefinition(Step::LabelBefore)),
            State::Nok,
        );
        State::Redo(space_or_tab_min_max(1, TAB_SIZE - 1))
    } else {
        State::Redo(StateName::FootnoteDefinition(Step::LabelBefore))
    }
}

/// Before definition label (after optional whitespace).
///
/// ```markdown
/// > | [^a]: b
///     ^
/// ```
fn label_before(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b'[') => {
            tokenizer.enter(Name::FootnoteDefinitionPrefix);
            tokenizer.enter(Name::FootnoteDefinitionLabel);
            tokenizer.enter(Name::FootnoteDefinitionLabelMarker);
            tokenizer.consume();
            tokenizer.exit(Name::FootnoteDefinitionLabelMarker);
            State::Next(StateName::FootnoteDefinition(Step::LabelAtMarker))
        }
        _ => State::Nok,
    }
}

/// In label, at caret.
///
/// ```markdown
/// > | [^a]: b
///      ^
/// ```
fn label_at_marker(tokenizer: &mut Tokenizer) -> State {
    if tokenizer.current == Some(b'^') {
        tokenizer.enter(Name::FootnoteDefinitionMarker);
        tokenizer.consume();
        tokenizer.exit(Name::FootnoteDefinitionMarker);
        tokenizer.enter(Name::FootnoteDefinitionLabelText);
        tokenizer.enter_link(
            Name::Data,
            Link {
                previous: None,
                next: None,
                content: Content::String,
            },
        );
        State::Next(StateName::FootnoteDefinition(Step::LabelInside { size: 0 }))
    } else {
        State::Nok
    }
}

/// In label.
///
/// > 👉 **Note**: `cmark-gfm` prevents whitespace from occurring in footnote
/// > definition labels.
///
/// ```markdown
/// > | [^a]: b
///       ^
/// ```
fn label_inside(tokenizer: &mut Tokenizer, size: usize) -> State {
    // Too long.
    if size > LINK_REFERENCE_SIZE_MAX
        // A label holds no whitespace, as cmark-gfm reads it; an opening
        // bracket is in it (`[^[]: a`).
        || matches!(tokenizer.current, None | Some(b'\t' | b'\n' | b' '))
        // Closing brace with nothing.
        || (matches!(tokenizer.current, Some(b']')) && size == 0)
    {
        State::Nok
    } else if matches!(tokenizer.current, Some(b']')) {
        tokenizer.exit(Name::Data);
        tokenizer.exit(Name::FootnoteDefinitionLabelText);
        tokenizer.enter(Name::FootnoteDefinitionLabelMarker);
        tokenizer.consume();
        tokenizer.exit(Name::FootnoteDefinitionLabelMarker);
        tokenizer.exit(Name::FootnoteDefinitionLabel);
        State::Next(StateName::FootnoteDefinition(Step::LabelAfter))
    } else {
        let byte = tokenizer.current.unwrap();
        // The size is in characters: continuation bytes add none.
        let size = size + usize::from(byte & 0xC0 != 0x80);
        let next = if byte == b'\\' {
            StateName::FootnoteDefinition(Step::LabelEscape { size })
        } else {
            StateName::FootnoteDefinition(Step::LabelInside { size })
        };
        tokenizer.consume();
        State::Next(next)
    }
}

/// After `\`, at a special character.
///
/// > 👉 **Note**: `cmark-gfm` currently does not support escaped brackets:
/// > <https://github.com/github/cmark-gfm/issues/240>
///
/// ```markdown
/// > | [^a\*b]: c
///         ^
/// ```
fn label_escape(tokenizer: &mut Tokenizer, size: usize) -> State {
    match tokenizer.current {
        Some(b'[' | b'\\' | b']') => {
            tokenizer.consume();
            State::Next(StateName::FootnoteDefinition(Step::LabelInside {
                size: size + 1,
            }))
        }
        _ => State::Redo(StateName::FootnoteDefinition(Step::LabelInside { size })),
    }
}

/// After definition label.
///
/// ```markdown
/// > | [^a]: b
///         ^
/// ```
fn label_after(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(b':') => {
            let end = skip::to_back(
                &tokenizer.events,
                tokenizer.events.len() - 1,
                &[Name::FootnoteDefinitionLabelText],
            );

            // Note: we don’t care about virtual spaces, so `as_str` is fine.
            let id = normalize_label(
                Slice::from_position(
                    tokenizer.parse_state.bytes,
                    &Position::from_exit_event(&tokenizer.events, end),
                )
                .as_str(),
            );

            // Note: we don’t care about uniqueness.
            // It’s likely that that doesn’t happen very frequently.
            // It is more likely that it wastes precious time.
            tokenizer.definitions.notes.push(id);

            tokenizer.enter(Name::DefinitionMarker);
            tokenizer.consume();
            tokenizer.exit(Name::DefinitionMarker);
            tokenizer.attempt(
                State::Next(StateName::FootnoteDefinition(Step::WhitespaceAfter)),
                State::Nok,
            );
            // Any whitespace after the marker is eaten, forming indented code
            // is not possible.
            // No space is also fine, just like a block quote marker.
            State::Next(space_or_tab_min_max(0, usize::MAX))
        }
        _ => State::Nok,
    }
}

/// After definition prefix.
///
/// ```markdown
/// > | [^a]: b
///           ^
/// ```
fn whitespace_after(tokenizer: &mut Tokenizer) -> State {
    tokenizer.exit(Name::FootnoteDefinitionPrefix);
    State::Ok
}

/// Start of footnote definition continuation.
///
/// ```markdown
///   | [^a]: b
/// > |     c
///     ^
/// ```
fn cont_start(tokenizer: &mut Tokenizer) -> State {
    tokenizer.check(
        State::Next(StateName::FootnoteDefinition(Step::ContBlank)),
        State::Next(StateName::FootnoteDefinition(Step::ContFilled)),
    );
    State::Redo(StateName::BlankLine(blank_line::Step::Start))
}

/// Start of footnote definition continuation, at a blank line.
///
/// ```markdown
///   | [^a]: b
/// > | ␠␠␊
///     ^
/// ```
fn cont_blank(tokenizer: &mut Tokenizer) -> State {
    if matches!(tokenizer.current, Some(b'\t' | b' ')) {
        State::Redo(indent(0, TAB_SIZE))
    } else {
        State::Ok
    }
}

/// Start of footnote definition continuation, at a filled line.
///
/// ```markdown
///   | [^a]: b
/// > |     c
///     ^
/// ```
fn cont_filled(tokenizer: &mut Tokenizer) -> State {
    if matches!(tokenizer.current, Some(b'\t' | b' ')) {
        // Consume exactly `TAB_SIZE`.
        State::Redo(indent(TAB_SIZE, TAB_SIZE))
    } else {
        State::Nok
    }
}

/// The indentation a continuation line consumes for the definition.
fn indent(min: usize, max: usize) -> StateName {
    space_or_tab_with_options(SpaceOrTabOptions {
        kind: Name::ContainerIndent,
        min,
        max,
        content: None,
        connect: false,
    })
}

/// Steps of this construct.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Start,
    LabelBefore,
    LabelAtMarker,
    LabelInside { size: usize },
    LabelEscape { size: usize },
    LabelAfter,
    WhitespaceAfter,
    ContStart,
    ContBlank,
    ContFilled,
}

impl From<Step> for StateName {
    fn from(step: Step) -> StateName {
        StateName::FootnoteDefinition(step)
    }
}

/// Run a step.
pub fn step(tokenizer: &mut Tokenizer, step: Step) -> State {
    match step {
        Step::Start => start(tokenizer),
        Step::LabelBefore => label_before(tokenizer),
        Step::LabelAtMarker => label_at_marker(tokenizer),
        Step::LabelInside { size } => label_inside(tokenizer, size),
        Step::LabelEscape { size } => label_escape(tokenizer, size),
        Step::LabelAfter => label_after(tokenizer),
        Step::WhitespaceAfter => whitespace_after(tokenizer),
        Step::ContStart => cont_start(tokenizer),
        Step::ContBlank => cont_blank(tokenizer),
        Step::ContFilled => cont_filled(tokenizer),
    }
}
