//! Isolated pre-rewrite batch parser retained solely as an independent
//! verification oracle for three-way equivalence checks.
//!
//! Production entry points (`markdown_core::parse`, `wire::parse`, and
//! `DocumentSession`) must not delegate to this module once Stage 5 cutover
//! completes.

use crate::ast::Node;
use crate::{parser, to_ast};

/// Run the monolithic pre-rewrite event parser and AST compiler as an isolated oracle.
pub fn baseline_parse(source: &str) -> Node {
    let (events, bytes) = parser::parse(source);
    to_ast::compile(&events, bytes)
}
