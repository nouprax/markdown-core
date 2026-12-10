//! Isolated `L3` inline code span (`` `code` `` / ```` ``code`` ````) element.

use crate::ast::{code_whole, Bounds, Kind, Node};
use crate::contract::{ElemState, MarkRole, MarkState, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::probe::{
    ByteMask, CommandHooks, ElementSpec, InlineHooks, InlineOutcome, InlineProbe, LowerView,
    SemanticHooks,
};
use crate::util::parts::unpipe_cell;

pub const SPEC: ElementSpec = ElementSpec {
    id: RuleId::CODE_INLINE,
    name: "code_inline",
    phase: Phase::InlineLexical,
    feature: None,
    starts: ByteMask::of(b"`"),
    before: &[
        RuleId::AUTOLINK,
        RuleId::HTML_INLINE,
        RuleId::AUTOLINK_LITERAL,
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
        command: Some(CommandHooks::twin("`")),
    },
};

#[allow(clippy::cast_possible_truncation)]
fn scan(probe: &mut InlineProbe<'_, '_>) -> InlineOutcome {
    let mut cur = probe.cursor;
    let pos = cur.pos();
    if cur.peek() != Some(b'`') {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }
    // An unclosed backtick run is literal as a whole (`CommonMark` §6.1): a suffix of
    // an already-rejected backtick run cannot open a narrower code span, unless the
    // preceding backtick was consumed by a character escape (`\``).
    if pos > probe.host_bounds.start
        && cur.store().byte_at(pos - 1) == Some(b'`')
        && probe.prev_atom != Some(RuleId::CHAR_ESCAPE)
    {
        return InlineOutcome::Miss(Miss::Refused {
            at: (pos + 1).min(probe.host_bounds.end),
        });
    }

    while cur.peek() == Some(b'`') {
        cur.step(1);
    }
    let open_end = cur.pos();
    let open_ticks = open_end - pos;

    let Some(close_bounds) = probe
        .ahead
        .find_tick_run(open_end, open_ticks, probe.host_bounds.end)
    else {
        return InlineOutcome::Miss(Miss::Exhausted {
            read_to: probe.host_bounds.end,
        });
    };

    probe.emit_delimiter(
        Bounds::new(pos, open_end),
        MarkRole::Open,
        MarkState::Paired,
        RuleId::CODE_INLINE,
    );
    if open_end < close_bounds.start {
        probe.emit_content(Bounds::new(open_end, close_bounds.start), false);
    }
    probe.emit_delimiter(
        close_bounds,
        MarkRole::Close,
        MarkState::Paired,
        RuleId::CODE_INLINE,
    );

    InlineOutcome::Atom {
        next_pos: close_bounds.end,
        read_to: (close_bounds.end + 1).min(probe.host_bounds.end),
        state: ElemState {
            rule: RuleId::CODE_INLINE,
            flag: 0,
            word_a: open_ticks as u32,
            word_b: 0,
            aux: NONE_LINK,
        },
    }
}

fn lower(view: &LowerView<'_>, _state: ElemState, _children: Vec<Node>) -> Kind {
    let raw = view.content_str();
    let mut out = String::with_capacity(raw.len());
    let mut first = true;
    for part in raw.split('\n') {
        let clean = part.strip_suffix('\r').unwrap_or(part);
        if first {
            out.push_str(&unpipe_cell(clean, view.in_table_cell));
            first = false;
        } else {
            out.push(' ');
            let trimmed = clean.trim_start_matches([' ', '\t']);
            out.push_str(&unpipe_cell(trimmed, view.in_table_cell));
        }
    }
    code_whole(&mut out);
    Kind::Code { literal: out }
}
