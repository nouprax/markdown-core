//! The text content type.
//!
//! **Text** contains phrasing content such as
//! [attention] (emphasis, gfm strikethrough, strong),
//! [raw (text)][crate::construct::raw_text] (code (text)), formulas, and actual text.
//!
//! The constructs found in text are:
//!
//! * [Attention][crate::construct::attention] (emphasis, gfm strikethrough, strong)
//! * [Autolink][crate::construct::autolink]
//! * [Character escape][crate::construct::character_escape]
//! * [Character reference][crate::construct::character_reference]
//! * [Comment][crate::construct::comment]
//! * [Cross link][crate::construct::cross_link]
//! * [Topic][crate::construct::topic]
//! * [Formula][crate::construct::formula]
//! * [Raw (text)][crate::construct::raw_text] (code (text))
//! * [GFM: Label start (footnote)][crate::construct::label_start_footnote]
//! * [GFM: Task list item check][crate::construct::task_list_item_check]
//! * [Hard break (escape)][crate::construct::hard_break_escape]
//! * [HTML (text)][crate::construct::html_text]
//! * [Label start (image)][crate::construct::label_start_image]
//! * [Label start (link)][crate::construct::label_start_link]
//! * [Label start (note)][crate::construct::label_start_note]
//! * [Label end][crate::construct::label_end]
//!
//! > 👉 **Note**: for performance reasons, hard break (trailing) is formed by
//! > [whitespace][crate::construct::parts::whitespace].

use crate::choice::{self, Choice, Entry, List};
use crate::construct::autolink_literal::resolve as resolve_autolink_literal;
use crate::construct::parts::whitespace::resolve_whitespace;
use crate::construct::{
    attention, autolink, autolink_literal, character_escape, character_reference, citation,
    comment, cross_link, directive_text, formula, hard_break_escape, html_text, label_end,
    label_start_footnote, label_start_image, label_start_link, label_start_note, parts, raw_text,
    topic,
};
use crate::resolve::Name as ResolveName;
use crate::state::{Name as StateName, State};
use crate::subtokenize::Subresult;
use crate::tokenizer::{LexMode, Tokenizer};

/// Constructs in text, in the order they are tried.
///
/// Data when none of these matched.
pub const CHOICE: Choice = Choice::new(
    &[
        Entry {
            starts: cross_link::STARTS,
            step: StateName::CrossLink(cross_link::Step::Start),
        },
        Entry {
            starts: label_start_image::STARTS,
            step: StateName::LabelStartImage(label_start_image::Step::Start),
        },
        Entry {
            starts: formula::STARTS,
            step: StateName::Formula(formula::Step::Start),
        },
        Entry {
            starts: raw_text::STARTS,
            step: StateName::RawText(raw_text::Step::Start),
        },
        Entry {
            starts: character_reference::STARTS,
            step: StateName::CharacterReference(character_reference::Step::Start),
        },
        Entry {
            starts: comment::STARTS,
            step: StateName::Comment(comment::Step::Start),
        },
        Entry {
            starts: autolink_literal::ADDRESS,
            step: StateName::AutolinkLiteral(autolink_literal::Step::AddressStart),
        },
        Entry {
            starts: directive_text::STARTS,
            step: StateName::DirectiveText(directive_text::Step::Start),
        },
        Entry {
            starts: citation::STARTS,
            step: StateName::Citation(citation::Step::Start),
        },
        Entry {
            starts: topic::STARTS,
            step: StateName::Topic(topic::Step::Start),
        },
        Entry {
            starts: label_start_note::STARTS,
            step: StateName::LabelStartNote(label_start_note::Step::Start),
        },
        Entry {
            starts: attention::STARTS,
            step: StateName::Attention(attention::Step::Start),
        },
        Entry {
            starts: autolink::STARTS,
            step: StateName::Autolink(autolink::Step::Start),
        },
        Entry {
            starts: html_text::STARTS,
            step: StateName::HtmlText(html_text::Step::Start),
        },
        Entry {
            starts: autolink_literal::PROTOCOL,
            step: StateName::AutolinkLiteral(autolink_literal::Step::ProtocolStart),
        },
        Entry {
            starts: autolink_literal::WWW,
            step: StateName::AutolinkLiteral(autolink_literal::Step::WwwStart),
        },
        Entry {
            starts: label_start_footnote::STARTS,
            step: StateName::LabelStartFootnote(label_start_footnote::Step::Start),
        },
        Entry {
            starts: label_start_link::STARTS,
            step: StateName::LabelStartLink(label_start_link::Step::Start),
        },
        Entry {
            starts: character_escape::STARTS,
            step: StateName::CharacterEscape(character_escape::Step::Start),
        },
        Entry {
            starts: hard_break_escape::STARTS,
            step: StateName::HardBreakEscape(hard_break_escape::Step::Start),
        },
        Entry {
            starts: label_end::STARTS,
            step: StateName::LabelEnd(label_end::Step::Start),
        },
    ],
    StateName::Text(Step::Before),
    StateName::Text(Step::BeforeData),
);

/// Before text.
///
/// ```markdown
/// > | abc
///     ^
/// ```
fn before(tokenizer: &mut Tokenizer) -> State {
    // Raw text that the text before left open goes on at the start.
    let raw = match tokenizer.lex.0 {
        LexMode::Text => None,
        LexMode::Code { size } => Some(StateName::RawText(raw_text::Step::Resume { size })),
        LexMode::Comment => Some(StateName::Comment(comment::Step::Resume)),
        LexMode::Formula { form } => Some(StateName::Formula(formula::Step::Resume { form })),
        mode @ (LexMode::HtmlComment | LexMode::Cdata | LexMode::Instruction) => {
            Some(StateName::HtmlText(html_text::Step::Resume { mode }))
        }
    }
    .filter(|_| tokenizer.events.is_empty());
    match (tokenizer.current, raw) {
        (None, raw) => {
            if raw.is_some() {
                tokenizer.lex.1 = tokenizer.lex.0;
            }
            // A text of a paragraph tells what it holds, brackets or none.
            if tokenizer.brackets.tells {
                tokenizer.register_resolver_before(ResolveName::Label);
            }
            tokenizer.register_resolver(ResolveName::Data);
            tokenizer.register_resolver(ResolveName::Text);
            State::Ok
        }
        (Some(_), Some(step)) => {
            tokenizer.attempt(State::Next(StateName::Text(Step::Before)), State::Nok);
            State::Redo(step)
        }
        (Some(_), None) => State::Redo(choice::start(List::Text)),
    }
}

/// Before data.
///
/// ```markdown
/// > | a
///     ^
/// ```
fn before_data(tokenizer: &mut Tokenizer) -> State {
    tokenizer.attempt(State::Next(StateName::Text(Step::Before)), State::Nok);
    State::Redo(StateName::Data(parts::data::Step::Start {
        list: List::Text,
    }))
}

/// Resolve whitespace.
pub fn resolve(tokenizer: &mut Tokenizer) -> Option<Subresult> {
    resolve_whitespace(tokenizer, true, true);

    if tokenizer.has_feature(crate::session::profile::Feature::AutolinkLiteral) {
        resolve_autolink_literal(tokenizer);
    }

    tokenizer.map.consume(&mut tokenizer.events);
    None
}

/// Steps of this construct.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Before,
    BeforeData,
}

impl From<Step> for StateName {
    fn from(step: Step) -> StateName {
        StateName::Text(step)
    }
}

/// Run a step.
pub fn step(tokenizer: &mut Tokenizer, step: Step) -> State {
    match step {
        Step::Before => before(tokenizer),
        Step::BeforeData => before_data(tokenizer),
    }
}

#[cfg(test)]
mod tests {
    use crate::event::{Kind, Name, Sort};
    use crate::parser::parse;

    /// The leaves of the events of `source`: where each starts and ends,
    /// and its name.
    fn leaves(source: &str) -> Vec<(usize, usize, Name)> {
        let (events, _) = parse(source);
        let mut list = vec![];
        for pair in events.windows(2) {
            if pair[0].kind == Kind::Enter
                && pair[1].kind == Kind::Exit
                && pair[0].name == pair[1].name
                && pair[0].point.index < pair[1].point.index
            {
                list.push((pair[0].point.index, pair[1].point.index, pair[0].name));
            }
        }
        list
    }

    /// The markers of `source` that are text, and what each could have been.
    fn marks(source: &str) -> Vec<(&str, Sort)> {
        leaves(source)
            .into_iter()
            .filter(|leaf| {
                matches!(
                    leaf.2.sort(),
                    Sort::Literal
                        | Sort::Unclosed
                        | Sort::UnclosedInner
                        | Sort::Unmatched
                        | Sort::UnresolvedOpen
                        | Sort::UnresolvedClose
                )
            })
            .map(|leaf| (&source[leaf.0..leaf.1], leaf.2.sort()))
            .collect()
    }

    /// Each byte is in one leaf event, and each leaf has the sort of a leaf:
    /// checked on the input of every shared fixture.
    #[test]
    fn leaves_partition_the_source() {
        let inputs = crate::samples::inputs();
        assert!(inputs.len() > 4000, "expected the fixtures");
        for source in &inputs {
            let mut at = 0;
            for (start, end, name) in leaves(source) {
                assert_eq!(start, at, "a leaf at {at} of {source:?}");
                assert!(
                    !matches!(name.sort(), Sort::Whole | Sort::Part),
                    "{name:?} is a leaf at {at} of {source:?}"
                );
                at = end;
            }
            assert_eq!(at, source.len(), "the end of {source:?}");
        }
    }

    #[test]
    fn markers_tell_their_state() {
        use Sort::{Literal, Unclosed, UnclosedInner, Unmatched, UnresolvedClose, UnresolvedOpen};
        let cases: &[(&str, &[(&str, Sort)])] = &[
            // The end of the text stopped the construct.
            ("a **b", &[("**", Unclosed)]),
            ("a ~~b", &[("~~", Unclosed)]),
            ("a ==b", &[("==", Unclosed)]),
            ("a `x", &[("`", Unclosed)]),
            ("a `` `x`", &[("``", Unclosed)]),
            ("a $x", &[("$", Unclosed)]),
            ("a %%x", &[("%%", Unclosed)]),
            ("a <https://x", &[("<", Unclosed)]),
            ("a <b c", &[("<", Unclosed)]),
            ("a &amp", &[("&", Unclosed)]),
            ("a [l", &[("[", Unclosed)]),
            ("a ![l", &[("![", Unclosed)]),
            ("a ^[n", &[("^[", Unclosed)]),
            ("a [^n", &[("[", Unclosed), ("^", Unclosed)]),
            ("a [[x", &[("[", Unclosed), ("[", Unclosed)]),
            ("a [l](u", &[("[", Unclosed), ("](", UnclosedInner)]),
            ("a ![l](u", &[("![", Unclosed), ("](", UnclosedInner)]),
            (
                "a [l](u \"t",
                &[
                    ("[", Unclosed),
                    ("](", UnclosedInner),
                    ("\"", UnclosedInner),
                ],
            ),
            (
                "a [x][r",
                &[("[", Unclosed), ("]", UnclosedInner), ("[", Unclosed)],
            ),
            ("a [x]{.c", &[("[", Unclosed), ("]{", UnclosedInner)]),
            // A closer with no partner.
            ("b** c", &[("**", Unmatched)]),
            ("**a** b**", &[("**", Unmatched)]),
            ("a ] b", &[("]", Unmatched)]),
            // Balanced brackets that resolve to nothing.
            ("a [l]", &[("[", UnresolvedOpen), ("]", UnresolvedClose)]),
            ("a [l] b", &[("[", UnresolvedOpen), ("]", UnresolvedClose)]),
            // A byte refused the construct: the last one counts as an
            // earlier one does.
            (
                "[x](u \"t\"x",
                &[
                    ("[", UnresolvedOpen),
                    ("]", UnresolvedClose),
                    ("(", Literal),
                    ("\"", Literal),
                    ("\"", Literal),
                ],
            ),
            (
                "[x](u v) w",
                &[
                    ("[", UnresolvedOpen),
                    ("]", UnresolvedClose),
                    ("(", Literal),
                ],
            ),
            ("a ** b", &[("**", Literal)]),
            ("a \\* b", &[("*", Literal)]),
            ("a < b", &[("<", Literal)]),
            ("AT&T b", &[("&", Literal)]),
            ("a ` b\n\nc", &[("`", Unclosed)]),
            ("x_y_", &[("_", Literal), ("_", Unmatched)]),
            // What formed has no marker that is text.
            ("a **b** `c` [l](u) <https://x> $x$ &amp;", &[]),
            ("a *b* *c", &[("*", Unclosed)]),
        ];
        for (source, expected) in cases {
            assert_eq!(&marks(source), expected, "{source:?}");
        }
    }

    /// A second opener in text a scan found barren misses as the first did.
    #[test]
    fn scans_keep_their_miss() {
        assert_eq!(
            marks("a $x b $z"),
            [("$", Sort::Unclosed), ("$", Sort::Unclosed)]
        );
    }
}
