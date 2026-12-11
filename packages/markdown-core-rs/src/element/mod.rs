//! `L3` Syntax Elements registry: assembles all isolated element modules into
//! the canonical [`ElementSpec`] slice compiled into [`PhaseTable`].

pub mod attention;
pub mod attributes;
pub mod autolink;
pub mod autolink_literal;
pub mod blank_line;
pub mod block_id;
pub mod bracket;
pub mod callout;
pub mod char_ref;
pub mod citation;
pub mod code_indented;
pub mod comment;
pub mod cross_link;
pub mod def_body;
pub mod def_term;
pub mod directive_box;
pub mod directive_inline;
pub mod directive_leaf;
pub mod escape;
pub mod footnote_def;
pub mod formula;
pub mod frontmatter;
pub mod hard_break;
pub mod heading_atx;
pub mod heading_setext;
pub mod html_flow;
pub mod html_inline;
pub mod list_item;
pub mod paragraph;
pub mod quote;
pub mod raw_fence;
pub mod raw_inline;
pub mod reference_def;
pub mod table;
pub mod task_check;
pub mod thematic_break;
pub mod topic;

use crate::contract::{ProfileError, RuleId};
use crate::kernel::probe::ElementSpec;
use crate::kernel::table::{all_features_mask, PhaseTable, RuleOrderOverride};

/// All canonical `L3` [`ElementSpec`]s in the Markdown Core dialect.
pub const ALL_ELEMENTS: &[ElementSpec] = &[
    // Phase::Envelope
    frontmatter::SPEC,
    // Phase::Container
    quote::SPEC,
    list_item::SPEC,
    task_check::SPEC,
    footnote_def::SPEC,
    directive_box::SPEC,
    def_body::SPEC,
    // Phase::FlowLeaf
    blank_line::SPEC,
    code_indented::SPEC,
    callout::SPEC,
    formula::FLOW_SPEC,
    raw_fence::SPEC,
    html_flow::SPEC,
    heading_atx::SPEC,
    heading_setext::SPEC,
    thematic_break::SPEC,
    directive_leaf::SPEC,
    comment::FLOW_SPEC,
    block_id::SPEC,
    def_term::SPEC,
    table::SPEC,
    table::ROW_SPEC,
    table::CELL_SPEC,
    paragraph::SPEC,
    // Phase::ContentDef
    reference_def::SPEC,
    // Phase::InlineLexical
    formula::ESCAPE_SPEC,
    hard_break::SPEC,
    hard_break::SPACE_SPEC,
    escape::SPEC,
    char_ref::SPEC,
    raw_inline::SPEC,
    autolink::SPEC,
    html_inline::SPEC,
    autolink_literal::SPEC,
    formula::INLINE_SPEC,
    comment::INLINE_SPEC,
    cross_link::SPEC,
    citation::INLINE_SPEC,
    directive_inline::SPEC,
    directive_inline::LABEL_SPEC,
    topic::SPEC,
    attributes::SPEC,
    // Phase::Bracket
    bracket::INLINE_NOTE_SPEC,
    bracket::FOOTNOTE_CALL_SPEC,
    bracket::IMAGE_START_SPEC,
    bracket::LINK_START_SPEC,
    bracket::LABEL_END_SPEC,
    bracket::SPAN_PAIR_SPEC,
    // Phase::Delimiter
    attention::SPEC,
    // Phase::PostText
    citation::EMAIL_AUTOLINK_SPEC,
];

/// Compiles the canonical Markdown Core [`PhaseTable`] (all features enabled).
pub fn core_phase_table() -> PhaseTable {
    PhaseTable::compile(ALL_ELEMENTS, all_features_mask(), &[])
        .expect("canonical core PhaseTable must compile without conflicts")
}

/// Compiles the strict `CommonMark` 0.31.2 [`PhaseTable`] (zero optional features enabled).
pub fn commonmark_phase_table() -> PhaseTable {
    PhaseTable::compile(ALL_ELEMENTS, 0, &[])
        .expect("canonical CommonMark PhaseTable must compile without conflicts")
}

/// Compiles [`ALL_ELEMENTS`] under a custom `features_mask`, `disabled_rules`, and `overrides`.
///
/// # Errors
///
/// Returns [`ProfileError`] on missing required features/rules, duplicate rules, loops,
/// or unordered starter-byte collisions.
pub fn compile_phase_table(
    features_mask: u64,
    disabled_rules: &[RuleId],
    overrides: &[RuleOrderOverride],
) -> Result<PhaseTable, ProfileError> {
    PhaseTable::compile_with_overrides(ALL_ELEMENTS, features_mask, disabled_rules, overrides)
}
