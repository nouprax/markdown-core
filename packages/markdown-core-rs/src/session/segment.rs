//! Segments: the unit of block replay, sharing and ownership.
//!
//! A segment is the part of the document one fresh block tokenizer parses,
//! from the document start or a clean boundary to the next clean boundary
//! (`construct::document`). It is parsed in a *window*: the bytes from one
//! before its start (the line ending before it, which constructs that look
//! at the previous character see) to some line end after it. Its events are
//! in window coordinates; its nodes are relative to its start.

use crate::ast::Node;
use crate::event::Event;
use crate::parser::{self, Asked, Defined};
use crate::to_ast;

/// The block phase of a segment.
#[derive(Debug)]
pub struct BlockPart {
    /// Its length in bytes.
    pub len: usize,
    /// Bytes of the window before its start: 0 at the document start, else
    /// 1.
    pub prefix: usize,
    /// One past the furthest byte it read, from its start; past `len` when
    /// it looked ahead, `len + 1` and more when it saw the end.
    pub reach: usize,
    /// Whether it ends at a clean boundary (else at the end of the window).
    pub cut: bool,
    /// Its events after the block phase, in window coordinates.
    pub events: Vec<Event>,
    /// The link labels it defines, normalized, in order.
    pub links: Vec<String>,
    /// The footnote labels it defines, normalized, in order.
    pub notes: Vec<String>,
    /// The lines it holds.
    pub lines: usize,
}

/// Run the block phase of the segment that starts `prefix` bytes into
/// `window`.
pub fn parse_block(window: &[u8], prefix: usize) -> BlockPart {
    let blocks = parser::block(window, prefix, true);
    let len = blocks.end - prefix;
    let lines = window[prefix..blocks.end]
        .iter()
        .enumerate()
        .filter(|(index, byte)| {
            **byte == b'\n'
                || (**byte == b'\r' && window.get(prefix + index + 1) != Some(&b'\n'))
        })
        .count()
        .max(1);
    BlockPart {
        len,
        prefix,
        reach: blocks.reach.saturating_sub(prefix).max(len),
        cut: blocks.cut,
        events: blocks.events,
        links: blocks.definitions.links,
        notes: blocks.definitions.notes,
        lines,
    }
}

/// Whether a block part parsed in a window of `window_len` bytes, which is
/// not the end of the document, read too little of it to be known: it was
/// not cut, or it saw the window's end.
pub fn needs_more(part: &BlockPart, window_len: usize) -> bool {
    !part.cut || part.prefix + part.reach > window_len
}

/// Run the inline phase on a copy of `events`, asking `definitions`.
pub fn parse_inline(events: &[Event], window: &[u8], definitions: &dyn Defined) -> (Vec<Event>, Vec<Asked>) {
    let mut events = events.to_vec();
    let asked = parser::inline(&mut events, window, definitions);
    (events, asked)
}

/// Build the nodes of a segment, relative to its start, and the document's
/// metadata when it is the first segment.
pub fn compile(events: &[Event], window: &[u8], prefix: usize) -> (Vec<Node>, Option<Node>) {
    let (mut nodes, mut metadata) = to_ast::compile_blocks(events, window);
    for node in &mut nodes {
        to_ast::shift(node, prefix, false);
    }
    if let Some(node) = &mut metadata {
        to_ast::shift(node, prefix, false);
    }
    (nodes, metadata)
}
