//! Isolated `L3` GFM protocol (`http://`, `https://`, `ftp://`) & `www.` autolink literal element.

use crate::ast::{Bounds, Destination, Kind, Node};
use crate::contract::{ElemState, Feature, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::probe::{
    ByteMask, ElementSpec, InlineHooks, InlineOutcome, InlineProbe, LowerView, SemanticHooks,
};
use crate::util::parts::unpipe_cell;

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::AUTOLINK_LITERAL,
    name: "autolink_literal",
    phase: Phase::InlineLexical,
    feature: Some(Feature::AutolinkLiteral),
    starts: ByteMask::of(b"hHfFwW:"),
    before: &[
        RuleId::FORMULA_INLINE,
        RuleId::COMMENT_INLINE,
        RuleId::CROSS_LINK,
        RuleId::CITATION_INLINE,
        RuleId::DIRECTIVE_INLINE,
        RuleId::TOPIC_INLINE,
        RuleId::ATTRIBUTES_INLINE,
    ],
    after: &[],
    requires: &[],
    block: None,
    inline: Some(InlineHooks { scan, pair: None }),
    semantic: SemanticHooks {
        lower,
        slots: &[],
        spell: None,
        command: None,
    },
};

fn valid_www_prev(prev: Option<char>) -> bool {
    matches!(
        prev,
        None | Some(' ' | '\t' | '\n' | '\r' | '*' | '_' | '~' | '(')
    )
}

fn valid_protocol_prev(prev: Option<char>) -> bool {
    !prev.is_some_and(|ch| ch.is_ascii_alphabetic())
}

fn match_ci_prefix(probe: &InlineProbe<'_, '_>, prefix_lower: &[u8]) -> bool {
    let cur = probe.cursor;
    if cur.left() < prefix_lower.len() {
        return false;
    }
    for (idx, &want) in prefix_lower.iter().enumerate() {
        let Some(seen) = cur.peek_rel(idx) else {
            return false;
        };
        if seen.to_ascii_lowercase() != want {
            return false;
        }
    }
    true
}

fn scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let pos = probe.cursor.pos();
    if probe.cursor.peek() == Some(b':') {
        let (ok, read_to) = probe.ahead.scan_colon_email(pos + 1, probe.host_bounds.end);
        let reach = read_to.max(pos + 1);
        return if ok {
            InlineOutcome::Atom {
                next_pos: pos + 1,
                read_to: reach,
                state: ElemState {
                    rule: RuleId::AUTOLINK_LITERAL,
                    flag: 2,
                    word_a: 0,
                    word_b: 0,
                    aux: NONE_LINK,
                },
            }
        } else {
            InlineOutcome::Miss(Miss::Refused { at: reach })
        };
    }

    if probe.in_label {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }

    let (is_www, domain_from) = if match_ci_prefix(probe, b"www.") {
        if !valid_www_prev(probe.prev_scalar) && probe.prev_atom != Some(RuleId::INLINE_NOTE_START)
        {
            return InlineOutcome::Miss(Miss::Refused {
                at: (pos + 4).min(probe.host_bounds.end),
            });
        }
        (true, pos)
    } else if match_ci_prefix(probe, b"https://") {
        if !valid_protocol_prev(probe.prev_scalar) {
            return InlineOutcome::Miss(Miss::Refused {
                at: (pos + 8).min(probe.host_bounds.end),
            });
        }
        (false, pos + 8)
    } else if match_ci_prefix(probe, b"http://") {
        if !valid_protocol_prev(probe.prev_scalar) {
            return InlineOutcome::Miss(Miss::Refused {
                at: (pos + 7).min(probe.host_bounds.end),
            });
        }
        (false, pos + 7)
    } else if match_ci_prefix(probe, b"ftp://") {
        if !valid_protocol_prev(probe.prev_scalar) {
            return InlineOutcome::Miss(Miss::Refused {
                at: (pos + 6).min(probe.host_bounds.end),
            });
        }
        (false, pos + 6)
    } else {
        let read_to = (pos + 8).min(probe.host_bounds.end);
        return InlineOutcome::Miss(Miss::Refused { at: read_to });
    };

    let extent = probe
        .ahead
        .find_url_extent(domain_from, probe.in_bracket, probe.host_bounds.end);
    if !extent.valid || extent.end <= domain_from {
        return InlineOutcome::Miss(Miss::Refused {
            at: extent.read_to.max(domain_from),
        });
    }

    probe.emit_content(Bounds::new(pos, extent.end), false);
    InlineOutcome::Atom {
        next_pos: extent.end,
        read_to: extent.read_to.max(extent.end),
        state: ElemState {
            rule: RuleId::AUTOLINK_LITERAL,
            flag: u16::from(is_www),
            word_a: 0,
            word_b: 0,
            aux: NONE_LINK,
        },
    }
}

fn lower(view: &LowerView<'_>, state: ElemState, _children: Vec<Node>) -> Kind {
    let literal = unpipe_cell(&view.raw_str(), view.in_table_cell);
    let dest = if state.flag == 1 {
        format!("http://{literal}")
    } else {
        literal.clone()
    };
    Kind::Link {
        dest: Destination::Url(dest),
        title: None,
        content: vec![Node::new(Kind::Text { literal }, view.bounds)],
    }
}
