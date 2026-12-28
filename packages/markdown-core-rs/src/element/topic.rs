//! Isolated `L3` topic / hashtag (`#topic/sub`) inline element.

use crate::ast::{Bounds, Kind, Node};
use crate::contract::{ElemState, Feature, MarkRole, MarkState, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::probe::{
    ByteMask, ElemRole, ElementSpec, InlineHooks, InlineOutcome, InlineProbe, LowerView,
    SemanticHooks, SlotSpec,
};
use crate::util::classes::{classes, DECIMAL, EMOJI, LETTER, MARK, NUMBER};

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::TOPIC_INLINE,
    name: "topic_inline",
    phase: Phase::InlineLexical,
    feature: Some(Feature::Topics),
    starts: ByteMask::of(b"#"),
    before: &[RuleId::ATTRIBUTES_INLINE],
    after: &[],
    requires: &[],
    block: None,
    inline: Some(InlineHooks {
        depends_on_bra_ctx_bytes: ByteMask::of(b"#"),
        ..InlineHooks::simple(scan, None)
    }),
    semantic: SemanticHooks {
        role: ElemRole::Inline,
        lower,
        lower_block: None,
        lower_inline: None,
        extend_folded: None,
        group_blocks: None,
        coalesce_inline: None,
        slots: &[SlotSpec::one(1, b"#")],
        spell: None,
        command: None,
    },
};

const TOPIC_JOINERS: [char; 16] = [
    '\u{200C}', '\u{200D}', '\u{A67E}', '\u{05BE}', '\u{05F3}', '\u{05F4}', '\u{FF5E}', '\u{301C}',
    '\u{309B}', '\u{309C}', '\u{30A0}', '\u{30FB}', '\u{3003}', '\u{0F0B}', '\u{0F0C}', '\u{00B7}',
];

#[derive(Clone, Copy, Eq, PartialEq)]
enum TopicPart {
    None,
    Other,
    Word,
}

fn topic_char_kind(ch: char) -> TopicPart {
    if ch == '\r' || ch == '\n' {
        return TopicPart::None;
    }
    if ch.is_ascii() {
        if ch.is_ascii_alphabetic() || ch == '_' || ch == '-' {
            TopicPart::Word
        } else if ch.is_ascii_digit() {
            TopicPart::Other
        } else {
            TopicPart::None
        }
    } else {
        let mask = classes(ch);
        if (mask & (LETTER | MARK | EMOJI)) != 0 {
            TopicPart::Word
        } else if (mask & NUMBER) != 0 || TOPIC_JOINERS.contains(&ch) {
            TopicPart::Other
        } else {
            TopicPart::None
        }
    }
}

fn topic_opens_after(prev: Option<char>) -> bool {
    match prev {
        None => true,
        Some(ch) if ch.is_ascii() => {
            ch == '-' || (topic_char_kind(ch) == TopicPart::None && ch != '&')
        }
        Some(ch) => (classes(ch) & (LETTER | MARK | DECIMAL)) == 0 && !TOPIC_JOINERS.contains(&ch),
    }
}

fn scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let mut cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() != Some(b'#') || !topic_opens_after(probe.prev_scalar) {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }

    cur.step(1);
    let name_start = cur.pos();
    let Some(first) = cur.peek_char() else {
        return InlineOutcome::Miss(Miss::Exhausted {
            read_to: probe.host_bounds.end,
        });
    };
    let first_part = topic_char_kind(first);
    if first_part == TopicPart::None {
        return InlineOutcome::Miss(Miss::Refused {
            at: (name_start + first.len_utf8()).min(probe.host_bounds.end),
        });
    }

    let mut saw_word = first_part == TopicPart::Word;
    cur.step(first.len_utf8());
    let mut name_end = cur.pos();
    let mut max_read = name_end;

    while let Some(ch) = cur.peek_char() {
        let p = topic_char_kind(ch);
        if p != TopicPart::None {
            saw_word = saw_word || p == TopicPart::Word;
            cur.step(ch.len_utf8());
            name_end = cur.pos();
            max_read = max_read.max(name_end);
            continue;
        }
        if ch == '/' {
            let mut look = cur;
            look.step(1);
            max_read = max_read.max(look.pos());
            if let Some(after_slash) = look.peek_char() {
                max_read = max_read.max(look.pos() + after_slash.len_utf8());
                let ap = topic_char_kind(after_slash);
                if ap != TopicPart::None {
                    saw_word = saw_word || ap == TopicPart::Word;
                    look.step(after_slash.len_utf8());
                    cur = look;
                    name_end = cur.pos();
                    continue;
                }
            }
        }
        break;
    }

    cur.advance_to(name_end);
    if !saw_word {
        let miss = if cur.at_end() {
            Miss::Exhausted {
                read_to: probe.host_bounds.end,
            }
        } else {
            Miss::Refused {
                at: (name_end + 1).min(probe.host_bounds.end),
            }
        };
        return InlineOutcome::Miss(miss);
    }

    // Reject trailing `#` (`#id#` block identifier!) or `://`!
    if cur.peek() == Some(b'#') {
        return InlineOutcome::Miss(Miss::Refused {
            at: (name_end + 1).min(probe.host_bounds.end),
        });
    }
    if cur.peek() == Some(b':') {
        max_read = max_read.max((name_end + 3).min(probe.host_bounds.end));
        if cur.peek_rel(1) == Some(b'/') && cur.peek_rel(2) == Some(b'/') {
            return InlineOutcome::Miss(Miss::Refused {
                at: (name_end + 3).min(probe.host_bounds.end),
            });
        }
    } else {
        max_read = max_read.max((name_end + 1).min(probe.host_bounds.end));
    }

    probe.emit_lone_delimiter(
        Bounds::new(pos, name_start),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::TOPIC_INLINE,
    );
    probe.emit_content(Bounds::new(name_start, name_end), false);

    InlineOutcome::Atom {
        next_pos: name_end,
        read_to: max_read.min(probe.host_bounds.end),
        state: ElemState {
            rule: RuleId::TOPIC_INLINE,
            flag: 0,
            word_a: 0,
            word_b: 0,
            aux: NONE_LINK,
        },
    }
}

fn lower(view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    let name = if view.whole_in_window {
        view.content_str()
    } else {
        let name_s = (view.actual_bounds.start + 1).min(view.actual_bounds.end);
        view.text
            .slice_str(Bounds::new(name_s, view.actual_bounds.end))
    };
    Kind::Topic { name }
}
