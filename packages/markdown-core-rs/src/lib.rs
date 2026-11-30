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

mod ahead;
pub mod ast;
mod choice;
mod construct;
pub mod dump;
mod event;
pub mod ffi;
mod parser;
pub mod profile;
mod resolve;
pub mod session;
mod state;
mod subtokenize;
mod to_ast;
mod tokenizer;
mod util;
pub mod wire;

/// Parse `source` into the canonical AST, with the dialect: the segmented
/// parse of an editing session, opened once.
pub fn parse(source: &str) -> ast::Node {
    session::parse(source, &profile::Profile::dialect())
}

/// The continuous parse of revision `120ddeb` (one tokenizer over the whole
/// text), kept only as the oracle that tests check the segmented parse
/// against. No production path calls it.
#[doc(hidden)]
pub mod oracle {
    /// Parse `source` in one tokenizer.
    pub fn parse(source: &str) -> crate::ast::Node {
        let (events, bytes) = crate::parser::parse(source);
        crate::to_ast::compile(&events, bytes)
    }
}

/// The event stream of `source`, one line per event, for debugging.
#[doc(hidden)]
pub fn events(source: &str) -> String {
    use core::fmt::Write;
    let (events, _) = parser::parse(source);
    let mut out = String::new();
    let mut depth = 0usize;
    for event in &events {
        if event.kind == event::Kind::Exit {
            depth = depth.saturating_sub(1);
        }
        let _ = writeln!(
            out,
            "{}{:?} {:?} {}:{}@{}{}",
            "  ".repeat(depth),
            event.kind,
            event.name,
            event.point.line,
            event.point.column,
            event.point.index,
            if event.point.vs > 0 {
                format!("+{}", event.point.vs)
            } else {
                String::new()
            }
        );
        if event.kind == event::Kind::Enter {
            depth += 1;
        }
    }
    out
}
