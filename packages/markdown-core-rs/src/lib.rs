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
#[cfg(any(test, feature = "kernel-harness"))]
#[doc(hidden)]
pub mod contract;
#[cfg(not(any(test, feature = "kernel-harness")))]
mod contract;
pub mod dump;
#[cfg(any(test, feature = "kernel-harness"))]
#[doc(hidden)]
pub mod element;
mod event;
#[cfg(any(test, feature = "kernel-harness"))]
#[doc(hidden)]
pub mod features;
#[cfg(not(any(test, feature = "kernel-harness")))]
mod features;
pub mod ffi;
#[cfg(any(test, feature = "kernel-harness"))]
#[doc(hidden)]
pub mod kernel;
#[doc(hidden)]
pub mod oracle;
mod parser;
mod resolve;
#[cfg(test)]
mod samples;
pub mod session;
mod state;
mod subtokenize;
#[cfg(any(test, feature = "kernel-harness"))]
#[doc(hidden)]
pub mod sum;
#[cfg(not(any(test, feature = "kernel-harness")))]
mod sum;
#[cfg(any(test, feature = "kernel-harness"))]
#[doc(hidden)]
pub mod text;
#[cfg(not(any(test, feature = "kernel-harness")))]
mod text;
mod to_ast;
mod tokenizer;
mod util;
pub mod wire;

pub use session::Session;

/// Parse `source` into the canonical AST.
pub fn parse(source: &str) -> ast::Node {
    session::parse_oneshot(source)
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
