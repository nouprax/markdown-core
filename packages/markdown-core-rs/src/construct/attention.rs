//! Attention (emphasis, strong, optionally GFM strikethrough) occurs in the
//! [text][] content type.
//!
//! ## Grammar
//!
//! Attention sequences form with the following BNF
//! (<small>see [construct][crate::construct] for character groups</small>):
//!
//! ```bnf
//! attention_sequence ::= 1*'*' | 1*'_'
//! gfm_attention_sequence ::= 1*'~'
//! ```
//!
//! Sequences are matched together to form attention based on which character
//! they contain, how long they are, and what character occurs before and after
//! each sequence.
//! Otherwise they are turned into data.
//!
//! ## HTML
//!
//! When asterisk/underscore sequences match, and two markers can be “taken”
//! from them, they together relate to the `<strong>` element in HTML.
//! When one marker can be taken, they relate to the `<em>` element.
//! See [*§ 4.5.2 The `em` element*][html-em] and
//! [*§ 4.5.3 The `strong` element*][html-strong] in the HTML spec for more
//! info.
//!
//! When tilde sequences match, they together relate to the `<del>` element in
//! HTML.
//! See [*§ 4.7.2 The `del` element*][html-del] in the HTML spec for more info.
//!
//! ## Recommendation
//!
//! It is recommended to use asterisks for emphasis/strong attention when
//! writing markdown.
//!
//! There are some small differences in whether sequences can open and/or close
//! based on whether they are formed with asterisks or underscores.
//! Because underscores also frequently occur in natural language inside words,
//! while asterisks typically never do, `CommonMark` prohibits underscore
//! sequences from opening or closing when *inside* a word.
//!
//! Because asterisks can be used to form the most markdown constructs, using
//! them has the added benefit of making it easier to gloss over markdown: you
//! can look for asterisks to find syntax while not worrying about other
//! characters.
//!
//! For strikethrough attention, it is recommended to use two markers.
//! While `github.com` allows single tildes too, it technically prohibits it in
//! their spec.
//!
//! ## Tokens
//!
//! * [`Emphasis`][Name::Emphasis]
//! * [`EmphasisSequence`][Name::EmphasisSequence]
//! * [`EmphasisText`][Name::EmphasisText]
//! * [`Strikethrough`][Name::Strikethrough]
//! * [`StrikethroughSequence`][Name::StrikethroughSequence]
//! * [`StrikethroughText`][Name::StrikethroughText]
//! * [`Strong`][Name::Strong]
//! * [`StrongSequence`][Name::StrongSequence]
//! * [`StrongText`][Name::StrongText]
//!
//! > 👉 **Note**: while parsing, [`AttentionSequence`][Name::AttentionSequence]
//! > is used, which is later compiled away.
//!
//! ## References
//!
//! * [`attention.js` in `micromark`](https://github.com/micromark/micromark/blob/main/packages/micromark-core-commonmark/dev/lib/attention.js)
//! * [`micromark-extension-gfm-strikethrough`](https://github.com/micromark/micromark-extension-gfm-strikethrough)
//! * [*§ 6.2 Emphasis and strong emphasis* in `CommonMark`](https://spec.commonmark.org/0.31/#emphasis-and-strong-emphasis)
//! * [*§ 6.5 Strikethrough (extension)* in `GFM`](https://github.github.com/gfm/#strikethrough-extension-)
//!
//! [text]: crate::construct::text
//! [html-em]: https://html.spec.whatwg.org/multipage/text-level-semantics.html#the-em-element
//! [html-bold]: https://html.spec.whatwg.org/multipage/text-level-semantics.html#the-strong-element
//! [html-del]: https://html.spec.whatwg.org/multipage/edits.html#the-del-element

use crate::choice::Starts;
use crate::construct::text;
use crate::event::{Content, Event, Kind, Name, Point};
use crate::parser::ParseState;
use crate::resolve::Name as ResolveName;
use crate::state::{Name as StateName, State};
use crate::subtokenize::{feed, Subresult};
use crate::tokenizer::{SpanEnds, Tokenizer};
use crate::util::char::{
    after_index as char_after_index, before_index as char_before_index, class_opt,
    Kind as CharacterKind,
};
use std::collections::BTreeMap;

/// Bytes this construct can start at.
pub const STARTS: Starts = Starts::Bytes(b"*+=^_~");

/// Byte that is transparent when looking at the neighbours of a run: the
/// character before or after a run is found past any of these.
const TRANSPARENT: u8 = b'~';

/// What a run of markers can pair into.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Rule {
    /// `*`: emphasis, strong.
    Asterisk,
    /// `_`: emphasis, strong.
    Underscore,
    /// `~~`: strikethrough.
    Strikethrough,
    /// `~`: subscript.
    Subscript,
    /// `^`: superscript.
    Superscript,
    /// `++`: insertion.
    Insertion,
    /// `==`: mark.
    Mark,
}

/// Which neighbours let a run open or close.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Flank {
    /// Left-flanking opens, right-flanking closes.
    Free,
    /// Like [`Flank::Free`][], but a run flanking both sides only opens
    /// after punctuation and only closes before punctuation.
    Bound,
}

/// What a body may contain.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Inner {
    /// Any inline content; the neighbours decide (see [`Flank`][]).
    Inline,
    /// No whitespace; every run can open and close.
    Word,
}

/// Event names of a node formed by a rule.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Names {
    whole: Name,
    sequence: Name,
    text: Name,
}

/// The grammar of a rule.
#[derive(Clone, Copy, Debug)]
struct Spec {
    /// Fewest markers a pair takes from each run.
    min: usize,
    /// Most markers a pair takes from each run.
    max: usize,
    /// Whether the rule of three applies.
    three: bool,
    /// Whether a run must be exactly `min` markers.
    exact: bool,
    flank: Flank,
    inner: Inner,
    /// Node of a pair taking one marker of each run.
    lone: Option<Names>,
    /// Node of a pair taking two markers of each run.
    double: Option<Names>,
}

const EMPHASIS: Names = Names {
    whole: Name::Emphasis,
    sequence: Name::EmphasisSequence,
    text: Name::EmphasisText,
};

const STRONG: Names = Names {
    whole: Name::Strong,
    sequence: Name::StrongSequence,
    text: Name::StrongText,
};

impl Rule {
    /// The rule of a run of `size` markers `marker`.
    fn of(marker: u8, size: usize) -> Rule {
        match marker {
            b'*' => Rule::Asterisk,
            b'_' => Rule::Underscore,
            b'~' if size == 1 => Rule::Subscript,
            b'~' => Rule::Strikethrough,
            b'^' => Rule::Superscript,
            b'+' => Rule::Insertion,
            b'=' => Rule::Mark,
            _ => unreachable!("expected attention marker"),
        }
    }

    /// The grammar of this rule.
    fn spec(self) -> Spec {
        let pair = |names| Spec {
            min: 2,
            max: 2,
            three: false,
            exact: false,
            flank: Flank::Free,
            inner: Inner::Inline,
            lone: None,
            double: Some(names),
        };
        let word = |names| Spec {
            min: 1,
            max: 1,
            three: false,
            exact: false,
            flank: Flank::Free,
            inner: Inner::Word,
            lone: Some(names),
            double: None,
        };
        match self {
            Rule::Asterisk | Rule::Underscore => Spec {
                min: 1,
                max: 2,
                three: true,
                exact: false,
                flank: if self == Rule::Asterisk {
                    Flank::Free
                } else {
                    Flank::Bound
                },
                inner: Inner::Inline,
                lone: Some(EMPHASIS),
                double: Some(STRONG),
            },
            Rule::Strikethrough => Spec {
                exact: true,
                ..pair(Names {
                    whole: Name::Strikethrough,
                    sequence: Name::StrikethroughSequence,
                    text: Name::StrikethroughText,
                })
            },
            Rule::Insertion => pair(Names {
                whole: Name::Insertion,
                sequence: Name::InsertionSequence,
                text: Name::InsertionText,
            }),
            Rule::Mark => pair(Names {
                whole: Name::Mark,
                sequence: Name::MarkSequence,
                text: Name::MarkText,
            }),
            Rule::Subscript => word(Names {
                whole: Name::Subscript,
                sequence: Name::SubscriptSequence,
                text: Name::SubscriptText,
            }),
            Rule::Superscript => word(Names {
                whole: Name::Superscript,
                sequence: Name::SuperscriptSequence,
                text: Name::SuperscriptText,
            }),
        }
    }
}

/// A run of markers as its text has it: where it is among the events, and
/// what is left of it.
#[derive(Debug)]
struct Place {
    /// The index into events where the `Enter` of the run currently resides.
    index: usize,
    /// The (shifted) point where the run starts.
    start_point: Point,
    /// The (shifted) point where the run ends.
    end_point: Point,
    /// Where the node of the run starts, when a run of text before this
    /// one opens it, and where it ends, when a run of text after closes
    /// it: in the innermost node of a label that goes on from the text
    /// before, or into the text after, which the run is in.
    lead: usize,
    tail: usize,
}

/// A run of markers as what pairs runs sees it: what it is, and none of
/// where.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct Lot {
    /// The marker of the run.
    pub marker: u8,
    /// We track whether runs are in balanced events, and where the
    /// innermost of those starts (`NONE` in none), so that one attention
    /// doesn’t start in say, one link, and end in another: events nest, so
    /// the innermost decides all of them.
    ///
    /// For a run that runs of other text could pair with (`top`), as the
    /// text tells of it, this is which of the nodes that go on from the
    /// text before, or into the text after, the run is in
    /// ([`Lot::entered`], [`Lot::opened`]).
    pub stack: usize,
    /// Whether the run is in no construct that starts and ends in its
    /// text: runs of other text could pair with it.
    pub top: bool,
    /// Whitespace seen in text before this run; a word body cannot pair
    /// across whitespace.
    pub spaces: usize,
    /// The number of markers we can still use.
    pub size: usize,
    /// The number of markers in the run as written, which the rule of three
    /// counts.
    pub run: usize,
    /// Whether this run can open attention.
    pub open: bool,
    /// Whether this run can close attention.
    pub close: bool,
    /// Whether the feature of its rule is on.
    pub live: bool,
}

impl Lot {
    /// Where a run is that is in the nodes of labels which go on from the
    /// text before, after `closed` of them ended: in the innermost of
    /// those left, or in none.
    pub(crate) fn entered(closed: usize) -> usize {
        closed
    }

    /// Where a run is that is in the node of the label that the text
    /// leaves open, the one at `place` among those.
    pub(crate) fn opened(place: usize) -> usize {
        NONE - 1 - place
    }

    /// Which of the labels that its text leaves open the run is in the
    /// node of, when it is in one.
    pub(crate) fn within(&self) -> Option<usize> {
        (NONE - 1)
            .checked_sub(self.stack)
            .filter(|place| *place < NONE / 2)
    }

    /// The run as one of the runs of the lines of a paragraph: the text
    /// of the paragraph has `spaces` whitespace before the text of the
    /// run, which is in the node `node` of a label, of those that start
    /// in one text and end in another.
    pub(crate) fn placed(self, spaces: usize, node: Option<usize>) -> Self {
        Self {
            spaces: self.spaces + spaces,
            stack: node.unwrap_or(NONE),
            ..self
        }
    }

    /// What the run can pair into.
    fn rule(&self) -> Rule {
        Rule::of(self.marker, self.run)
    }

    /// Take `count` markers for a pair: a remainder too short to pair
    /// again is text, and a run with no markers left opens and closes
    /// nothing more.
    fn spend(&mut self, count: usize) {
        self.size -= count;
        if self.size < self.rule().spec().min {
            self.open = false;
            self.close = false;
        }
    }
}

/// Two runs that pair, each by its place among the runs of its text, and
/// how much markers each gives: a run that is in other text has no place.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Pair {
    pub open: Option<usize>,
    pub close: Option<usize>,
    pub take: usize,
}

/// At start of attention.
///
/// ```markdown
/// > | **
///     ^
/// ```
fn start(tokenizer: &mut Tokenizer) -> State {
    match tokenizer.current {
        Some(marker @ (b'*' | b'+' | b'=' | b'^' | b'_' | b'~')) => {
            tokenizer.enter(Name::AttentionSequence);
            State::Redo(StateName::Attention(Step::Inside { marker, size: 0 }))
        }
        _ => State::Nok,
    }
}

/// In sequence.
///
/// A `^` is a sequence on its own: superscripts pair single markers.
///
/// ```markdown
/// > | **
///     ^^
/// ```
fn inside(tokenizer: &mut Tokenizer, marker: u8, size: usize) -> State {
    if tokenizer.current == Some(marker) && !(marker == b'^' && size == 1) {
        tokenizer.consume();
        State::Next(StateName::Attention(Step::Inside {
            marker,
            size: size + 1,
        }))
    } else {
        tokenizer.exit(Name::AttentionSequence);
        tokenizer.register_resolver(ResolveName::Attention);
        State::Ok
    }
}

/// Pair the runs `lots`, which are in the order of their text: each
/// closer takes the nearest opener that fits it. What is left of each run
/// stays in `lots`. Tells the pairs, in the order they were made, and the
/// loose ends of the text: the runs in no construct that could pair with
/// runs of other text.
pub(crate) fn pair(lots: &mut [Lot]) -> (Vec<Pair>, SpanEnds) {
    let mut pairs = vec![];
    let mut ends = SpanEnds::default();
    // The runs before the current one that can still open, in order: a
    // match takes the openers between its two runs away, as attention
    // nests, so they are a stack, and what a match takes is its top.
    let mut openers: Vec<usize> = vec![];
    // Where the search down the openers stops, per what a closer looks for:
    // the openers below where an earlier search for the same failed fail
    // for this one too, as matching only ever takes openers away.
    let mut bottoms = BTreeMap::new();

    for close in 0..lots.len() {
        while lots[close].close {
            let shut = lots[close];
            let spec = shut.rule().spec();
            let key = (shut.rule(), shut.stack, shut.open, shut.run % 3);
            let bottom = bottoms.get(&key).copied().unwrap_or(0);
            let mut found = None;
            let mut depth = openers.len();

            // Now walk down to find an opener.
            while depth > 0 && openers[depth - 1] >= bottom {
                depth -= 1;
                let open = &lots[openers[depth]];

                // A word body cannot reach past whitespace.
                if spec.inner == Inner::Word && open.spaces != shut.spaces {
                    break;
                }

                // An opener matching our closer:
                if shut.rule() == open.rule() && shut.stack == open.stack {
                    // If the opening can close or the closing can open,
                    // and the closing run *is not* a multiple of three,
                    // but the sum of the opening and closing runs *is*
                    // multiple of three, then **don’t** match: the runs
                    // as written, not what earlier matches left of them.
                    if spec.three
                        && (open.close || shut.open)
                        && !shut.run.is_multiple_of(3)
                        && (open.run + shut.run).is_multiple_of(3)
                    {
                        continue;
                    }

                    found = Some(depth);
                    break;
                }
            }

            let Some(depth) = found else {
                bottoms.insert(key, close);
                break;
            };

            // We found a match! The openers above it are between the two.
            openers.truncate(depth + 1);
            let open = openers[depth];
            // A run that opens here and could close would close what text
            // before this one opened, so it is a loose end of the text too.
            if lots[open].close && lots[open].top {
                ends.shows |= SpanEnds::attention(lots[open].marker);
            }
            // Number of markers to use from each run.
            let take = if lots[open].size >= spec.max && lots[close].size >= spec.max {
                spec.max
            } else {
                spec.min
            };
            lots[open].spend(take);
            lots[close].spend(take);
            pairs.push(Pair {
                open: Some(open),
                close: Some(close),
                take,
            });
            if !lots[open].open {
                openers.pop();
            }
        }

        if lots[close].open {
            openers.push(close);
        }
    }

    // A run in no construct with markers left is a loose end of the text:
    // text after it could close what it opens, and text before it could
    // have opened what it closes.
    for lot in lots.iter() {
        if lot.size > 0 && lot.top && lot.live {
            let sort = SpanEnds::attention(lot.marker);
            if lot.open {
                ends.offers |= sort;
            }
            if lot.close {
                ends.shows |= sort;
            }
        }
    }
    (pairs, ends)
}

/// Resolve sequences.
pub fn resolve(tokenizer: &mut Tokenizer) -> Option<Subresult> {
    // Find all sequences, gather info about them.
    let (mut places, mut lots, told, seen) = read_sequences(tokenizer);
    // What the text makes of them alone tells its loose ends.
    let (mut pairs, ends) = pair(&mut lots.clone());
    tokenizer.ends = tokenizer.ends.with(ends);
    // The runs in no construct are those that runs of other text could
    // pair with.
    let tops: Vec<usize> = (0..lots.len()).filter(|at| lots[*at].top).collect();
    tokenizer.lots = told;
    tokenizer.spaces = Some(seen);
    // The text around tells how they pair: the runs in a construct pair
    // as the text alone has them, which is in the construct.
    if let Some(ties) = &tokenizer.ties {
        let place = |at: Option<usize>| at.and_then(|at| tops.get(at).copied());
        pairs.retain(|each| each.open.is_some_and(|open| !lots[open].top));
        pairs.extend(ties.iter().map(|tie| Pair {
            open: place(tie.open),
            close: place(tie.close),
            take: tie.take,
        }));
    }
    for each in &pairs {
        form(tokenizer, &mut places, &mut lots, *each);
    }

    // The remaining sequences are text, and each says what it could have
    // been: those taken out have no markers left.
    // A sequence that could open is unclosed: the end of the text stopped
    // it. One that could only close found no partner, and one that could
    // do neither is literal.
    for (place, lot) in places.iter().zip(&lots) {
        if lot.size == 0 {
            continue;
        }
        let state = if !lot.live {
            // A sequence of a feature that is off is text, and no marker.
            Name::Data
        } else if lot.open {
            Name::MarkerUnclosed
        } else if lot.close {
            Name::MarkerUnmatched
        } else {
            Name::MarkerLiteral
        };
        tokenizer.events[place.index].name = state;
        tokenizer.events[place.index + 1].name = state;
    }

    tokenizer.map.consume(&mut tokenizer.events);
    None
}

/// Classify the character next to a run, past transparent bytes; the
/// edges of the text, `bounds`, are whitespace, as for a directive label
/// or a table cell, whose text is its own.
fn near(
    bytes: &[u8],
    bounds: (usize, usize),
    index: usize,
    after: bool,
    skip_tilde: bool,
) -> CharacterKind {
    let mut index = index;
    if after {
        while skip_tilde && index < bytes.len() && bytes[index] == TRANSPARENT {
            index += 1;
        }
        if index >= bounds.1 {
            return CharacterKind::Whitespace;
        }
        class_opt(char_after_index(bytes, index))
    } else {
        while skip_tilde && index > 0 && bytes[index - 1] == TRANSPARENT {
            index -= 1;
        }
        if index <= bounds.0 {
            return CharacterKind::Whitespace;
        }
        class_opt(char_before_index(bytes, index))
    }
}

/// Whether a run with these neighbours can open and close.
///
/// `CommonMark` has a run next to punctuation open or close when its other
/// neighbour is whitespace or punctuation too, which keeps `**Note:**text`
/// literal. With `loose`, whitespace alone decides: a run opens when what
/// follows is not whitespace, and closes when what is before is not. The
/// word rule of `_` ([`Flank::Bound`][]) is the same in both.
fn flanks(
    flank: Flank,
    loose: bool,
    before: &CharacterKind,
    after: &CharacterKind,
) -> (bool, bool) {
    let space_before = *before == CharacterKind::Whitespace;
    let space_after = *after == CharacterKind::Whitespace;
    let punct_before = *before == CharacterKind::Punctuation;
    let punct_after = *after == CharacterKind::Punctuation;
    let left = !space_after && (loose || !punct_after || space_before || punct_before);
    let right = !space_before && (loose || !punct_before || space_after || punct_after);
    match flank {
        Flank::Free => (left, right),
        Flank::Bound => (
            left && (!right || punct_before),
            right && (!left || punct_after),
        ),
    }
}

/// Whether the bytes in an event are not text: a resource or reference,
/// attributes, or a token that owns a literal body.
fn hides(name: Name) -> bool {
    matches!(
        name,
        Name::Resource
            | Name::Reference
            | Name::CodeText
            | Name::Formula
            | Name::HtmlText
            | Name::Comment
            | Name::CrossLink
            | Name::Attributes
            | Name::CustomToken
    )
}

/// Count whitespace in the text of an event in `events`: data with a space,
/// tab, or line ending, and line endings.
/// A space after a backslash is not whitespace: it is how a word body holds
/// one.
/// The chunks of a nested field, such as a directive label, are text to be
/// parsed: their whitespace is that of their own text.
fn spaces(parse_state: &ParseState, events: &[Event], index: usize, lookups: &mut usize) -> usize {
    let event = &events[index];
    match event.name {
        Name::LineEnding => 1,
        _ if event.link.is_some() => {
            let link = event.link.as_ref().expect("expected link");
            if link.previous.is_some() || !matches!(link.content, Content::Text | Content::Cell) {
                return 0;
            }
            let mut field = Tokenizer::new(event.point.clone(), parse_state);
            let state = feed(
                &mut field,
                events,
                index,
                State::Next(StateName::Text(text::Step::Before)),
            );
            field.flush(state, false);
            *lookups += field.lookups;
            text_spaces(parse_state, &field.events, lookups)
        }
        Name::Data => {
            let end = events[index + 1].point.index;
            let bytes = &parse_state.bytes[event.point.index..end];
            // A backslash that escapes none is a marker of its own
            // before the data.
            let slash = index > 0
                && events[index - 1].name == Name::MarkerLiteral
                && parse_state.bytes[event.point.index - 1] == b'\\';
            usize::from(bytes.iter().enumerate().any(|(at, byte)| match byte {
                b'\t' | b'\n' => true,
                b' ' if at == 0 => !slash,
                b' ' => bytes[at - 1] != b'\\',
                _ => false,
            }))
        }
        _ => 0,
    }
}

/// Count whitespace in the text of `events`, past what [`hides`][] hides.
pub(crate) fn text_spaces(
    parse_state: &ParseState,
    events: &[Event],
    lookups: &mut usize,
) -> usize {
    let mut hidden = 0;
    let mut seen = 0;
    for (index, event) in events.iter().enumerate() {
        if hides(event.name) {
            if event.kind == Kind::Enter {
                hidden += 1;
            } else {
                hidden -= 1;
            }
        } else if hidden == 0 && event.kind == Kind::Enter {
            seen += spaces(parse_state, events, index, lookups);
        }
    }
    seen
}

fn rule_enabled(tokenizer: &Tokenizer, rule: Rule) -> bool {
    use crate::session::profile::Feature;
    match rule {
        Rule::Asterisk | Rule::Underscore => true,
        Rule::Strikethrough => tokenizer.has_feature(Feature::Strikethrough),
        Rule::Subscript => tokenizer.has_feature(Feature::Subscripts),
        Rule::Superscript => tokenizer.has_feature(Feature::Superscripts),
        Rule::Insertion => tokenizer.has_feature(Feature::Insertions),
        Rule::Mark => tokenizer.has_feature(Feature::Marks),
    }
}

/// Get sequences: where each is, and what it is, those that runs of other
/// text could pair with as the text tells of them, and how much whitespace
/// the text has.
fn read_sequences(tokenizer: &mut Tokenizer) -> (Vec<Place>, Vec<Lot>, Vec<Lot>, usize) {
    use crate::session::profile::Feature;
    let skip_tilde =
        tokenizer.has_feature(Feature::Strikethrough) || tokenizer.has_feature(Feature::Subscripts);
    let loose = tokenizer.has_feature(Feature::LooseFlanks);
    let bytes = tokenizer.parse_state.bytes;
    let bounds = match (tokenizer.events.first(), tokenizer.events.last()) {
        (Some(first), Some(last)) => (first.point.index, last.point.index),
        _ => (0, bytes.len()),
    };
    let mut index = 0;
    let mut stack = vec![];
    let mut places = vec![];
    let mut lots = vec![];
    let mut seen = 0;
    // Inside a resource, a reference, or a literal body, data is not text.
    let mut hidden = 0;
    // The nodes of brackets that go on from the text before are the
    // first events, and those of brackets that go on into the text after
    // end with the last ones: three events each, of which the innermost
    // is what holds the text, of a label or of a part of a citation.
    let len = tokenizer.events.len();
    let (entered, left) = (tokenizer.halves.0 / 3, tokenizer.halves.1 / 3);
    // Where the text of each label that goes on starts, the innermost
    // first.
    let mut opened: Vec<usize> = vec![];

    while index < tokenizer.events.len() {
        let enter = &tokenizer.events[index];

        if enter.name == Name::AttentionSequence {
            if enter.kind == Kind::Enter {
                let end = index + 1;
                let exit = &tokenizer.events[end];
                let marker = bytes[enter.point.index];
                let size = exit.point.index - enter.point.index;
                let rule = Rule::of(marker, size);
                let spec = rule.spec();
                let live = rule_enabled(tokenizer, rule);
                let (open, close) = if !live {
                    (false, false)
                } else if spec.inner == Inner::Word {
                    (true, true)
                } else if size < spec.min || (spec.exact && size != spec.min) {
                    (false, false)
                } else {
                    // What is before a sequence that starts a line is its
                    // line ending, not the prefixes of the containers around.
                    let start = index.checked_sub(1).map_or(enter.point.index, |prior| {
                        tokenizer.events[prior].point.index
                    });
                    let before = near(bytes, bounds, start, false, skip_tilde);
                    let after = near(bytes, bounds, exit.point.index, true, skip_tilde);
                    flanks(spec.flank, loose, &before, &after)
                };

                places.push(Place {
                    index,
                    start_point: enter.point.clone(),
                    end_point: exit.point.clone(),
                    lead: 0,
                    tail: len,
                });
                lots.push(Lot {
                    marker,
                    stack: stack.last().copied().unwrap_or(NONE),
                    spaces: seen,
                    size,
                    run: size,
                    open,
                    close,
                    live,
                    top: false,
                });
            }
        } else if enter.kind == Kind::Enter {
            if hides(enter.name) {
                hidden += 1;
            } else if hidden == 0 {
                let mut lookups = 0;
                seen += spaces(
                    tokenizer.parse_state,
                    &tokenizer.events,
                    index,
                    &mut lookups,
                );
                tokenizer.lookups += lookups;
            }
            stack.push(index);
        } else {
            if hides(enter.name) {
                hidden -= 1;
            }
            let start = stack.pop();
            if index >= len - 3 * left && (index + 3 * left - len).is_multiple_of(3) {
                opened.extend(start);
            }
        }

        index += 1;
    }

    // A run in the text of a label that goes on is in no construct that
    // starts and ends here.
    let mut told = vec![];
    for (place, lot) in places.iter_mut().zip(&mut lots) {
        let within = if lot.stack == NONE {
            Some(Lot::entered(entered))
        } else if lot.stack < 3 * entered && lot.stack % 3 == 2 {
            place.lead = lot.stack + 1;
            Some(Lot::entered(entered - 1 - lot.stack / 3))
        } else if let Some(depth) = opened.iter().position(|start| *start == lot.stack) {
            // The node ends before the text of the label does.
            place.tail = len - 3 * (left - depth);
            Some(Lot::opened(left - 1 - depth))
        } else {
            None
        };
        if let Some(stack) = within {
            lot.top = true;
            told.push(Lot { stack, ..*lot });
        }
    }

    (places, lots, told, seen)
}

/// Make the node of `pair` in the events: the markers that each of its
/// runs gives are a sequence of the node, and what is between them is its
/// text. A run that is in other text leaves the node open at that end of
/// this text: it starts where the text does, or ends where it does.
fn form(tokenizer: &mut Tokenizer, places: &mut [Place], lots: &mut [Lot], pair: Pair) {
    let Some(side) = pair.open.or(pair.close) else {
        return;
    };
    let spec = lots[side].rule().spec();
    let take = pair.take;
    let names = if take == 1 { spec.lone } else { spec.double }
        .expect("expected a node for the markers taken");
    let (group_name, seq_name, text_name) = (names.whole, names.sequence, names.text);
    let event = |kind: Kind, name: Name, point: &Point| Event {
        kind,
        name,
        point: point.clone(),
        link: None,
    };

    // Opening.
    if let Some(open) = pair.open {
        let open_index = places[open].index;
        let open_exit = places[open].end_point.clone();
        // No need to worry about `VS`, because sequences are only actual characters.
        lots[open].spend(take);
        places[open].end_point.column -= take;
        places[open].end_point.index -= take;
        let start = &places[open].end_point;
        tokenizer.map.add_before(
            // Add after the current sequence (it might remain).
            open_index + 2,
            0,
            vec![
                event(Kind::Enter, group_name, start),
                event(Kind::Enter, seq_name, start),
                event(Kind::Exit, seq_name, &open_exit),
                event(Kind::Enter, text_name, &open_exit),
            ],
        );
        // A sequence with no markers left is taken out.
        if lots[open].size == 0 {
            tokenizer.map.add(open_index, 2, vec![]);
        } else {
            tokenizer.events[open_index + 1].point = places[open].end_point.clone();
        }
    } else if let Some(first) = tokenizer.events.first() {
        let start = first.point.clone();
        tokenizer.map.add_before(
            pair.close.map_or(0, |close| places[close].lead),
            0,
            vec![
                event(Kind::Enter, group_name, &start),
                event(Kind::Enter, text_name, &start),
            ],
        );
        tokenizer.halves.0 += 2;
    }

    // Closing.
    if let Some(close) = pair.close {
        let close_index = places[close].index;
        let close_enter = places[close].start_point.clone();
        lots[close].spend(take);
        places[close].start_point.column += take;
        places[close].start_point.index += take;
        let end = &places[close].start_point;
        tokenizer.map.add(
            close_index,
            0,
            vec![
                event(Kind::Exit, text_name, &close_enter),
                event(Kind::Enter, seq_name, &close_enter),
                event(Kind::Exit, seq_name, end),
                event(Kind::Exit, group_name, end),
            ],
        );
        if lots[close].size == 0 {
            tokenizer.map.add(close_index, 2, vec![]);
        } else {
            // Shift remaining closing sequence forward.
            // Do it here because a sequence can open and close different
            // other sequences, and the remainder can be on any side or
            // somewhere in the middle.
            tokenizer.events[close_index].point = places[close].start_point.clone();
        }
    } else if let Some(last) = tokenizer.events.last() {
        let end = last.point.clone();
        tokenizer.map.add(
            pair.open
                .map_or(tokenizer.events.len(), |open| places[open].tail),
            0,
            vec![
                event(Kind::Exit, text_name, &end),
                event(Kind::Exit, group_name, &end),
            ],
        );
        tokenizer.halves.1 += 2;
    }
}

/// No index: the innermost balanced event of a sequence in none.
const NONE: usize = usize::MAX;

/// Steps of this construct.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Start,
    Inside { marker: u8, size: usize },
}

impl From<Step> for StateName {
    fn from(step: Step) -> StateName {
        StateName::Attention(step)
    }
}

/// Run a step.
pub fn step(tokenizer: &mut Tokenizer, step: Step) -> State {
    match step {
        Step::Start => start(tokenizer),
        Step::Inside { marker, size } => inside(tokenizer, marker, size),
    }
}
