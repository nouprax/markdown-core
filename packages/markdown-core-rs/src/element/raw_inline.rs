//! Isolated `L3` inline code span (`` `code` `` / ```` ``code`` ````) element.

use crate::ast::{code_whole, Attributes, Bounds, Kind, Node};
use crate::contract::{ElemState, MarkRole, MarkState, Miss, Phase, RuleId, NONE_LINK};
use crate::kernel::probe::{
    attach_attrs_to_node, BuiltChild, ByteMask, CommandHooks, ElemRole, ElementSpec, InlineHooks,
    InlineNodeAction, InlineOutcome, InlineProbe, LowerView, SemanticHooks,
};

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
    inline: Some(InlineHooks {
        attaches_inline_attrs: crate::kernel::probe::accepts_inline_attrs,
        ..InlineHooks::simple(scan, None)
    }),
    semantic: SemanticHooks {
        role: ElemRole::Inline,
        lower,
        lower_block: None,
        lower_inline: Some(lower_inline),
        extend_folded: None,
        group_blocks: None,
        coalesce_inline: None,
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
    if !probe.prev_is_escape
        && cur
            .prev_pos_before(probe.host_bounds.start, pos)
            .is_some_and(|(_, pb)| pb == b'`')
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
    probe.note_opened(open_end);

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

fn lower_inline(
    view: &LowerView<'_>,
    state: ElemState,
    _children: Vec<BuiltChild>,
    block_anc: Option<String>,
    block_attrs: Attributes,
) -> InlineNodeAction {
    let mut node = Node::new(lower(view, state, Vec::new()), view.bounds);
    attach_attrs_to_node(&mut node, block_anc, block_attrs);
    InlineNodeAction::Node(node)
}

fn lower(view: &LowerView<'_>, state: ElemState, _children: Vec<Node>) -> Kind {
    let mut out = view.raw_inline_literal(true, true, true);
    if view.whole_in_window {
        code_whole(&mut out);
    } else {
        view.trim_clipped_outer_pad(&mut out, state.word_a as usize, false);
    }
    Kind::Code { literal: out }
}
