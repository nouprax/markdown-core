//! Frozen pre-rewrite batch parser retained solely as an independent
//! verification oracle for three-way differential equivalence checks.
//!
//! Zero symbols from this crate enter production builds of `markdown-core` or
//! `markdown-core-lsp`.

#![allow(dead_code, clippy::all, clippy::pedantic)]

mod ahead;
mod choice;
mod construct;
mod event;
mod parser;
mod resolve;
#[cfg(test)]
mod samples;
mod state;
mod subtokenize;
mod to_ast;
mod tokenizer;
mod util;

pub(crate) use markdown_core::ast;

pub(crate) mod session {
    pub mod profile {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum Feature {
            Attributes,
            AutolinkLiteral,
            BlockIdentifiers,
            Citations,
            Comments,
            DefinitionLists,
            Directives,
            Footnotes,
            Formulas,
            Insertions,
            LooseFlanks,
            Marks,
            Spans,
            Strikethrough,
            Subscripts,
            Superscripts,
            TaskList,
        }
    }

    pub mod index {
        #[derive(Clone, Debug, Eq, PartialEq)]
        pub enum DefKey {
            LinkRef(String),
            Footnote(String),
        }
    }

    pub mod tree {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum BareRole {
            Open {
                plain: bool,
                embed: bool,
                link: bool,
                caret: bool,
            },
            Close,
            NoteOpen,
            NoteClose,
            Link,
        }
    }
}

/// Run the frozen pre-rewrite event parser and AST compiler as an isolated oracle.
#[must_use]
pub fn baseline_parse(source: &str) -> markdown_core::ast::Node {
    let (events, bytes) = parser::parse(source);
    to_ast::compile(&events, bytes)
}
