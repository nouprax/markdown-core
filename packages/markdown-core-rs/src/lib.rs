//! Markdown Core: the parser of the repository dialect.
//!
//! [`parse()`][] reads Markdown into the canonical AST
//! (`docs/specs/canonical-ast.json`), and [`dump::dump()`][] writes that AST
//! in the canonical dump format.

#![deny(clippy::pedantic)]
#![allow(clippy::doc_link_with_quotes)]
#![allow(clippy::missing_panics_doc)]
#![allow(clippy::must_use_candidate)]
#![allow(clippy::too_many_lines)]

pub mod ast;
#[doc(hidden)]
pub mod contract;
pub mod dump;
#[doc(hidden)]
pub mod element;
#[doc(hidden)]
pub mod features;
pub mod ffi;
#[doc(hidden)]
pub mod kernel;
pub mod session;
#[doc(hidden)]
pub mod sum;
#[doc(hidden)]
pub mod text;
mod util;
pub mod wire;

pub use session::Session;

/// Parse `source` into the canonical AST.
pub fn parse(source: &str) -> ast::Node {
    session::parse_oneshot(source)
}
